# Architecture

<!-- BRIEF
Reader: contributors and evaluators.
Covers: the roles of the one binary, the claim queue and the leader allocator, the data path (the mermaid diagram,
now rendered), failure handling at the design level (link to operate/ for procedures), a code map of crates/.
Sources moved below: docs/architecture.md:1-21 (intro, One binary, four roles), :29-52 (The claim queue, The leader
allocator), :59-89 (Data path), :195-200 (Failure handling).
Docs audit rows: docs/architecture.md:20, docs/architecture.md:34, docs/architecture.md:44, docs/architecture.md:61.
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from docs/architecture.md:3-21. -->

This page is the short version of how the controller works. Day-two tasks are in [operations.md](../operate/troubleshooting.md) and a first install is in [quickstart.md](../get-started/first-build.md).

## One binary, four roles

The `buildkit-controller` binary (`crates/server`) runs as one Deployment with two replicas by default. Every replica runs three roles. A fourth, the cache registry, runs as its own single pod from the same binary.

| Role | Port | Job | Runs on |
|---|---|---|---|
| API | 8443 (HTTPS) | Authenticates callers, creates and reads allocation claims, answers with the certificate once a claim is bound | every replica |
| Edge | 8444 (mTLS); also reached through the API port by the tunnel (`/v1/tunnel`) | Proxies a build connection to its worker | every replica |
| Reconciler and allocator | none | Keeps warm pods, binds queued claims to pods, signs allocation certificates, retires expired pods, manages CAs and worker certificates, writes status | the Lease holder only |
| Registry (`buildkit-controller registry`) | 5000 (mTLS), 8080 (ops) | Stores BuildKit cache for the workers | one StatefulSet pod |

Two names stay apart in this project. "Cache" is the user feature: the Helm values `cache.*`, the pool field `spec.workers.cache` and the `cache` field of an allocation. "Registry" is the component that stores it: the `registry` role, the `<fullname>-registry` objects and the `buildkit_registry_*` metrics.

Clients reach the controller through a Gateway by default, through one HTTPRoute for the API, where the gateway terminates TLS and re-encrypts to the controller. Builds ride a WebSocket tunnel on that route (`/v1/tunnel`), so the edge still checks the client certificate and the gateway sees only ciphertext. One hostname and one HTTPS route are enough behind any gateway. With a `tcp://` `edge.endpoint`, clients dial the edge port instead, through a TLS passthrough TLSRoute or a load balancer. A LoadBalancer Service is the alternative to a Gateway. See [Exposure](../install/exposure.md#exposure).

A separate ops port (8080, plain HTTP, on its own ClusterIP Service) serves `/healthz`, `/readyz` and `/metrics`. All replicas share in-memory watch caches of pools, claims and pods, so the API and edge read from memory. The API replicas hold no queue. They authenticate the caller, check the pool's access rules, and write or read a claim. Every replica loads both CA keys, because each issues its own serving certificate and edge client certificate, so a compromise of any replica exposes both CAs.


<!-- Moved from docs/architecture.md:29-52. -->

## The claim queue

An allocation is a `BuildKitClaim` that waits to be bound to a pod. The claims of a pool, oldest first, are its queue.

1. `POST /v1/allocations` authenticates the caller, checks the pool's access rules and creates a claim in the controller's own namespace. The claim is named after the allocation id, which is derived from the request's public key, and carries that key and the caller's identity. A repeated `POST` with the same key from the same caller finds the existing claim and answers for it, so the request is idempotent and a client that lost the answer sends it again. The same key from another caller gets `403`. Tenants have no write access to that namespace, and the controller honours a written `owner` only there, so a tenant cannot pass as a CI identity.
2. The API waits up to 20 seconds for the claim to bind. Bound in time, it answers `201` with the endpoint, the CA and the allocation certificate. This is the warm-pod path, one round trip. Otherwise it answers `202` with `{"id", "state": "pending", "position"}`.
3. The client then calls `GET /v1/allocations/{id}?wait=25s`. The call returns `200` with the full response once the claim is bound, `202` while it is pending, and the error JSON if the claim failed. Any replica can answer, because the state is the claim. A client that loses its connection polls again and keeps its place. No request stays open longer than 25 seconds, which is under the idle timeout of every common gateway and load balancer.
4. `DELETE /v1/allocations/{id}` deletes the claim after an owner check, and the leader retires the pod.

### The leader allocator

The Lease holder runs one loop per pool. It takes the pool's pending claims in order of `creationTimestamp`, which the API server sets, so no replica can jump the queue, and breaks ties by name. Each claim gets a free pod. If none is free and the pool is under `scaling.max`, the reconciler creates pods for the waiters. A claim still pending at its queue timeout becomes `Failed` with reason `QueueTimeout`, and the client sees `503 pool_exhausted`.

Binding is two writes, in this order:

1. A JSON patch on the pod that tests the pod's labels and sets the allocation annotations, including the claim. The test makes a double booking fail, so a deposed leader cannot claim a pod that the new leader already gave away.
2. The claim's status: `Bound`, the pod, the expiry and the certificate. The write carries the claim's `resourceVersion`.

A claim from the API holds the caller's public key, so the leader signs the allocation certificate for it and writes the certificate into the status. The private key never reaches the cluster. A claim without a public key, which is what an in-cluster pipeline creates, gets a key the leader generates and a Secret `<claim>-buildkit` that holds it.

Every 2 seconds the leader also tidies up: it expires bound claims at their TTL, marks claims whose pod is gone as `Lost`, ends delivered claims that had no edge connection for the pool's `scaling.idleTimeout` (`Expired`, reason `Idle`), deletes finished CI claims 10 minutes after they end, and retires pods whose claim is gone or ended. So `kubectl get bkc -A` shows recent history without growing forever, and a deleted claim never leaks a worker. `status.waiting` on the pool is the exact number of pending claims, and the reconciler sizes the pool from it.

A claim lives in the API server, so a replica restart loses nothing. When the leader dies, binding pauses until another replica takes the Lease (15 seconds by default). On a rollout the old leader releases the Lease at once. Pending claims are never lost.


<!-- Moved from docs/architecture.md:59-89. -->

## Data path

```mermaid
sequenceDiagram
    participant CI as CI job
    participant API as API :8443
    participant K as Kubernetes API
    participant L as Leader
    participant Edge as Edge :8444
    participant W as Worker pod (buildkitd)
    participant C as Cache registry :5000
    CI->>API: POST /v1/allocations (bearer token, public key)
    API->>API: verify OIDC JWT or ServiceAccount token, check pool access rules
    API->>K: create BuildKitClaim
    L->>K: bind a free pod, write certificate to claim status
    API-->>CI: 201, or 202 then GET ?wait=25s until 200
    CI->>Edge: buildx remote driver, mTLS with allocation certificate (default: inside a WebSocket on API :8443 /v1/tunnel, through a local forwarder)
    Edge->>Edge: verify certificate chain and URI SAN, look up pod in cache
    Edge->>W: mTLS with edge client certificate (internal CA)
    CI-->>W: build traffic, copied in both directions
    W->>C: cache import and export, mTLS with the worker's certificate
    CI->>API: DELETE /v1/allocations/{id}
    API->>K: delete claim, which retires the pod
```

The allocation certificate's URI SAN names the pod, the allocation and the pool. The edge reads those fields and finds the pod in its watch cache, so it needs no database and no per-request call to Kubernetes. When the allocation is released, expires, or the pod disappears, the edge closes its connections.

By default the build connection reaches the edge as a WebSocket upgrade on the API listener. The edge then treats the upgraded stream as an accepted connection, so the handshake, the certificate checks and everything after them are the same as over TCP. The Action runs a local forwarder on `127.0.0.1` that copies bytes between buildx and the tunnel. It holds no credentials.

Behind a gateway, the API and edge connections come from the gateway. With PROXY protocol on for a listener, the gateway prefixes each connection with the client's address, the controller reads that header before TLS from trusted gateway addresses only, and the per-address caps and logs use the client's address. See [PROXY protocol](../install/exposure.md#proxy-protocol).


<!-- Moved from docs/architecture.md:195-200. -->

## Failure handling

- Leader loss. Another replica takes the Lease within the lease duration (15 s by default). API and edge traffic on other replicas continues, and queued claims wait for the new leader.
- Replica stop. A stopping replica releases the Lease first, so leadership moves within seconds. `shutdown.delay` (5 s) after the signal, which lets endpoints converge, it closes the API listener. A long poll in flight returns `202` at once, and the claim stays queued for the client's next poll to find on another replica. The edge then stops accepting and keeps each open connection until it ends on its own (release, expiry, worker gone, certificate `notAfter`), at most 24h5m unless `shutdown.drainTimeout` caps it. Rollouts, scale-in and node drains therefore do not cut running builds; see [Stopping a replica](../operate/lifecycle.md#stopping-a-replica).
- Lost response. If a client drops its `POST` while it waits, or loses the answer, the claim stays where it is, and the client sends the same `POST` again with the same key. The retry finds the claim and keeps its place in the queue. The API stamps the claim with `seen-at` each time its caller asks for it (`POST` or `GET`, at most every 15 seconds), and with `delivered` once it answers with the bound allocation. The leader deletes a claim that was never delivered and has not been asked for in 3 minutes, pending or bound, so a client that is really gone holds no place and no worker for longer than that. The 3 minutes cover the longest gap a client leaves between requests that arrive (a 25 second poll, a 40 second client timeout on a poll lost on the way, a 30 second `Retry-After`), the 15 second refresh, and clock skew. The delete names the `resourceVersion` the leader decided on, so a client that came back since keeps its claim. `seen-at` is written with the clock of the API replica and read against the clock of the leader, so the rule assumes the nodes' clocks are synchronized (NTP) to well within a minute. A delivered claim is not deleted this way, because the controller cannot tell a client that lost the `201` from one that holds it. It lives to its TTL or its release, unless no edge connection uses it for the pool's `scaling.idleTimeout`. Every replica stamps the claim with `edge-seen-at` while its edge proxies the allocation and once after a connection closes, at most every 15 seconds, and the leader ends the claim once the later of `delivered-at` and the last stamp is older than `idleTimeout`. A claim delivered before the rule existed has no `delivered-at` and keeps its TTL. The stamps share the clock assumption of `seen-at` (see [Abandoned allocations](../operate/lifecycle.md#abandoned-allocations)). A client that lost a poll still has its id and can `GET` the allocation again, because the allocation is a stored claim.
- Cache outage. Builds that start during it run without the cache. A running build that already imported from the cache can fail when it fetches a matched layer.
