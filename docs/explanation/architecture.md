# Architecture

This page explains how the controller works inside: its roles, the path a build takes, the claim queue and the leader that serves it, and where each part lives in the code. [Concepts](../concepts.md) defines the terms. Procedures are under [Operate](../operate/lifecycle.md).

## One binary, four roles

The `buildkit-controller` binary (`crates/server`) runs as one Deployment, two replicas by default (`replicaCount`). Every replica runs the API and the edge. One replica at a time, the holder of a Lease, also runs the reconciler and the allocator. The cache registry is a fourth role from the same binary (`buildkit-controller registry`), run as a one-pod StatefulSet.

| Role | Port | What it does | Runs on |
|---|---|---|---|
| API | 8443, HTTPS | Authenticates callers, checks pool access rules, creates and reads claims, answers with the allocation once a claim is bound. Also carries the tunnel, `/v1/tunnel`. | Every replica |
| Edge | 8444, mTLS | Checks the allocation certificate and proxies the build connection to its worker. | Every replica |
| Reconciler and allocator | None | Keeps warm pods, binds pending claims to pods, signs allocation certificates, retires pods, manages the CAs and worker certificates, writes status. | The Lease holder |
| Cache registry | 5000, mTLS | Stores BuildKit layer cache for the workers. | One StatefulSet pod |

Each controller replica and the registry also serve `/healthz`, `/readyz` and `/metrics` on a plain HTTP ops port, 8080 by default (`metrics.port`), on its own ClusterIP Service.

Each replica keeps its own in-memory watch caches of pools, claims and pods, so the API and the edge answer from memory and make no Kubernetes call per request. API replicas hold no queue of their own. The state of every allocation is its claim, so any replica can answer for any allocation.

Each replica issues its own serving certificate with the client CA and its own edge client certificate with the internal CA, so every replica loads both CA keys. A compromise of any replica exposes both CAs. [Security model](security-model.md) covers the consequences.

Two words stay apart in the code and the docs. "Cache" is the user feature: the Helm values `cache.*`, the pool field `spec.workers.cache` and the `cache` field of an allocation. "Registry" is the component that stores it: the `registry` role, the `<fullname>-registry` objects and the `buildkit_registry_*` metrics.

## Data path

```mermaid
sequenceDiagram
    participant CI as CI job
    participant API as API :8443
    participant K as Kubernetes API
    participant L as Leader
    participant Edge as Edge :8444
    participant W as Worker (buildkitd)
    participant R as Cache registry :5000
    CI->>API: POST /v1/allocations (bearer token, public key)
    API->>API: verify the token, check the pool's access rules
    API->>K: create BuildKitClaim
    L->>K: patch a free pod, write the certificate to the claim status
    API-->>CI: 201, or 202 and then GET ?wait=25s until 200
    CI->>Edge: mTLS with the allocation certificate (tunnel or tcp://)
    Edge->>Edge: verify the certificate, find the pod in the watch cache
    Edge->>W: mTLS with the edge client certificate
    CI-->>W: build traffic, copied both ways
    W->>R: cache import and export, mTLS with the worker's certificate
    CI->>API: DELETE /v1/allocations/{id}
    API->>K: delete the claim
    L->>K: retire the pod
```

The allocation certificate has one URI SAN, `buildkit://<namespace>/<pool>/<pod-uid>/<allocation-id>`. The edge parses it and looks the pod up in its watch cache. The pod must still carry that allocation, be unexpired and be running. The edge then dials the worker by the name in the worker's own certificate, which differs for every pod (see [Worker identity](security-model.md#worker-identity)). When the allocation is released, expires, or loses its pod, the edge closes its connections.

By default the client reaches the edge through the tunnel. It opens a WebSocket on the API listener at `/v1/tunnel`, and the edge treats the upgraded stream as an accepted connection. The handshake and every check after it are the same as over TCP. A gateway in front of the API sees only the inner TLS, so it never sees the client certificate or the build bytes. The GitHub Action runs a local forwarder on `127.0.0.1` that copies bytes between buildx and the tunnel. The forwarder holds no token and no key. With a `tcp://` `edge.endpoint`, clients dial port 8444 instead. [Exposure](../install/exposure.md) covers both, and PROXY protocol for keeping client addresses behind a gateway.

Workers reach the cache registry directly. Each worker has a second certificate, signed by the client CA, that only the registry accepts. The registry reads the calling pod's allocation annotations and allows a pull from that allocation's scope and a push only for its trust tier.

## The claim queue

An allocation is a `BuildKitClaim` that waits to be bound to a pod. A pool's pending claims, oldest first, are its queue.

1. `POST /v1/allocations` authenticates the caller, checks the pool's access rules and creates a claim in the controller's own namespace. The claim name is the allocation id, which is a hash of the request's public key. The claim carries that key, the caller's owner string and its cache scope and tier. A repeated `POST` with the same key from the same caller finds the same claim, so a client that lost the answer can send the request again. The same key from another caller gets `404 not_found`. Tenants cannot write claims in the controller's namespace, and the leader trusts a claim's `owner` only there, so a tenant cannot pose as a CI identity.
2. The API waits up to 20 seconds for the claim to bind. If it binds, the answer is `201` with the endpoint, the CA and the allocation certificate. With a warm pod this is one round trip. Otherwise the answer is `202` with the allocation id, `"state": "pending"` and, when known, its `position` in the queue.
3. The client then calls `GET /v1/allocations/{id}?wait=25s`. The call answers `200` with the allocation once the claim is bound, `202` while it is pending, or the error that ended it. A client that loses its connection polls again and keeps its place. No allocation request stays open longer than 25 seconds, which is under the idle timeout of common gateways and load balancers. The tunnel is the only long-lived request.
4. `DELETE /v1/allocations/{id}` deletes the claim after checking the owner, and the leader retires the pod.

The status codes and bodies are in the [HTTP API reference](../reference/http-api.md).

One owner may have at most 256 open claims in one pool. A `POST` past that gets `503 pool_exhausted`. 256 is GitHub's limit on the jobs of one matrix, and all jobs of a run share one owner, so a real CI run does not reach it.

## The leader allocator

The leader runs a pass over a pool's queue whenever a claim or a pod of that pool changes. A pass takes the pending claims in order of `creationTimestamp`, which the API server sets, so no replica can move a claim forward. Ties go by uid.

The order is first in, first out, with one exception for fair sharing. An owner that already holds half of the pool's `scaling.max` (at least 1) lets other owners' claims go first while those owners hold less. Its claims are served after the rest of the queue, so a worker nobody else wants is never left idle. With nobody else waiting, one owner can take the whole pool.

Each claim gets a free, ready pod whose worker certificate outlasts the allocation by at least 5 minutes. When no pod is free and the pool is under `scaling.max`, the reconciler creates more pods: it sizes the pool from `status.waiting`, the number of pending claims. A claim still pending at its queue timeout (`allocation.queueTimeout`, 2 minutes by default) becomes `Failed` with reason `QueueTimeout`, and the client gets `503 pool_exhausted`.

Binding is two writes, in this order:

1. A JSON patch on the pod that tests the pod's uid and that its `alloc` annotation is still `free`, then writes the allocation, owner and claim annotations. If another writer got there first, the test fails, so a deposed leader cannot book a pod that the new leader already gave away.
2. The claim status: `Bound`, the pod, the expiry and the certificate. If this write loses to a newer version of the claim, the leader retries it a second later.

A claim from the API holds the caller's public key. The leader signs the allocation certificate for that key, and the private key never enters the cluster. A claim without a public key, which an in-cluster pipeline creates, gets a key the leader generates, stored in a Secret `<claim>-buildkit` in the claim's namespace.

Every 2 seconds the leader also tidies up:

- It ends bound claims at their TTL (`Expired`) and claims whose pod is gone (`Lost`).
- It ends a delivered API allocation that has had no edge connection for the pool's `scaling.idleTimeout` (`Expired`, reason `Idle`).
- It deletes an API claim whose answer was never delivered once its caller has not asked for it in 3 minutes.
- It deletes finished API claims 10 minutes after they end.
- It retires pods whose claim is gone or ended.

So `kubectl get bkc -A` shows recent history without growing forever, and a deleted claim never leaks a worker. The timers are listed in [Conditions, labels and timers](../reference/conditions-and-labels.md#certificate-lifetimes-and-timers).

## Failure handling

Claims live in the Kubernetes API, so a replica restart loses no queued or bound allocation.

- Leader loss. Another replica takes the Lease within the lease duration, 15 seconds by default. API and edge traffic on the other replicas goes on, and pending claims wait for the new leader. A stopping leader releases the Lease first, so a rollout hands over without waiting for it to expire.
- Replica stop. The replica fails `/readyz`, waits `shutdown.delay` (5 seconds) for endpoints to converge, and closes the API listener. A poll in flight answers `202` at once, and the client's next poll reaches another replica. The edge stops accepting connections and keeps each open one until it ends on its own, so rollouts and node drains do not cut running builds.
- Lost answer. A client that loses the answer to a `POST` sends it again with the same key and finds its claim, in its place in the queue. A client that never comes back holds its place and its worker for at most 3 minutes if it never got the answer, or until the pool's `scaling.idleTimeout` if it did.
- Cache outage. Builds that start while the registry is down run without the cache. A running build that already imported from the cache can fail when it fetches a matched layer.
- Kubernetes API outage. Connected builds keep their connections. The edge admits new connections from its watch caches for 60 seconds after a watch fails, then refuses them until a list succeeds again. API calls that need the Kubernetes API fail with `503 upstream_error`.

[Lifecycle and maintenance](../operate/lifecycle.md) has the drain timeouts and the rules for abandoned allocations, and [Troubleshooting](../operate/troubleshooting.md) has the outage procedures.

## Code map

| Path | What lives there |
|---|---|
| `crates/api` | The `BuildKitPool` and `BuildKitClaim` types (`v1alpha1.rs`, `claim.rs`), the HTTP API types (`dto.rs`) and an optional typed client. |
| `crates/server/src/main.rs` | Start-up order and the `registry` subcommand. |
| `crates/server/src/config` | The config file, flags and environment, and their validation. |
| `crates/server/src/http` | The HTTPS API listener, its routes and the tunnel (`tunnel.rs`). |
| `crates/server/src/auth` | OIDC and ServiceAccount token checks, owner strings and access rules (`access.rs`). |
| `crates/server/src/alloc` | Allocations: the API side (`front.rs`), the leader's queue and binding (`bind.rs`, `leader.rs`) and the cache plan (`cache.rs`). |
| `crates/server/src/edge` | The edge listener, certificate checks, pod lookup, revocation and the byte copy (`proxy.rs`). |
| `crates/server/src/reconcile` | The pool reconciler: a pure planner (`plan.rs`) and the executor that applies its actions. |
| `crates/server/src/render` | Worker pods, their ServiceAccount and NetworkPolicy, and pod validation. |
| `crates/server/src/pki` | Both CAs and every certificate profile. No I/O. |
| `crates/server/src/certs` | Loads the CA Secret and the serving Secret, and issues and renews each replica's certificates. |
| `crates/server/src/election` | The Lease loop. |
| `crates/server/src/runtime` | The Kubernetes client, the shared watch stores, readiness, metrics and ordered shutdown. |
| `crates/server/src/registry` | The cache registry role: OCI API, worker authorization, store and garbage collection. |
| `crates/server/src/net` | Connection helpers shared by the API and edge listeners, including PROXY protocol. |
| `crates/server/src/telemetry` | Logs and the ops server. |
| `helm/buildkit-controller` | The chart. The CRDs in `crds/` are generated by `cargo xtask crdgen`. |
| `action/` | The GitHub Action. `action/dist` is hand-written source with no build step. |
| `xtask/` | `cargo xtask`: image builds, kind test suites, the benchmarks and the docs build. |

[Development](../project/development.md) covers building and testing.
