# Concepts

This page defines the terms the rest of the site uses. It has no procedures. [Architecture](explanation/architecture.md) explains how the parts work together.

<a id="two-crds"></a>

## Pool

A `BuildKitPool` (short name `bkp`) is a namespaced resource that describes one set of identical workers. It sets the platforms, the pod template, how many pods to keep warm (`scaling.min`, or a time-of-day schedule) and the most it may run (`scaling.max`), allocation lifetimes and queue limits, worker egress, cache settings, and the access rules that decide who may use it. A pool with no access rules admits nobody.

One install serves any number of pools in the namespaces listed in the Helm value `watchNamespaces`. Pools for amd64, arm64 or separate teams sit side by side.

Configure pools in [Designing pools](install/pools.md). Every field is in the [BuildKitPool reference](reference/buildkitpool.md).

## Worker

A worker is a plain pod that runs rootless buildkitd. There is no worker resource. The leader creates worker pods for a pool, names them `<pool>-<slot>`, and deletes them. Each worker serves one allocation and is then deleted, so no build ever runs on a pod that another build used.

A worker is in one of four states, the names the `buildkit_pool_pods` metric uses:

| State | Meaning |
|---|---|
| `warm` | Ready and free. The next allocation can take it at once. |
| `starting` | Created but not ready yet. |
| `allocated` | Held by one allocation. |
| `draining` | Retired and being deleted. |

The pod label `buildkit.smrt-devops.net/state` holds a coarser value: `free` for both `warm` and `starting`, then `allocated` or `draining`.

## Allocation and claim

An allocation is one worker lent to one caller for a bounded time. Every allocation is a `BuildKitClaim` (short name `bkc`). A CI job asks for one over the HTTP API, and the API writes the claim for it. A pipeline inside the cluster, such as Tekton or Argo, can create a claim itself ([In-cluster claims](ci/in-cluster.md)).

A claim is `Pending` while it waits, `Bound` once it holds a worker, and ends as `Expired`, `Lost` or `Failed`. The pending claims of a pool are its queue. Because the queue is a set of objects in the Kubernetes API, it survives controller restarts, and `kubectl get bkc -A` shows it.

An allocation ends when the caller releases it, when its TTL runs out (`allocation.defaultTTL`, at most `allocation.maxTTL`), when its worker disappears, or, for an allocation made over the API, when no build connection has used it for the pool's `scaling.idleTimeout`. The claim fields are in the [BuildKitClaim reference](reference/buildkitclaim.md), and the phases and reasons are in [Conditions, labels and timers](reference/conditions-and-labels.md#claim-phases).

## Owner

Every allocation records the identity that asked for it as its owner. Only the same owner can read or release it. The owner is per run, not per token:

- A GitHub Actions caller is its issuer and `sub` plus `run_id`, `run_attempt` and `job_workflow_ref`, so every job of one run attempt shares one owner.
- A GitLab caller is its issuer and `sub` plus `pipeline_id`.
- A ServiceAccount caller is its namespace and name, plus the pod's uid when the token is bound to a pod.
- An in-cluster claim is its own owner.

The owner also drives fair sharing in the queue: an owner that already holds half of `scaling.max` lets owners that hold fewer go first. [Security model](explanation/security-model.md#allocation-owner) has the exact owner strings.

## Leader

The controller runs as one Deployment, two replicas by default. Every replica serves the API and the edge. One replica, the holder of a Kubernetes Lease, is the leader. Only the leader creates and deletes worker pods, binds claims to workers, signs allocation certificates and writes status. When it stops, another replica takes the Lease within the lease duration (15 seconds by default), and pending claims wait for it.

## Edge

The edge is the mTLS proxy, on port 8444 of every replica, through which all build traffic reaches a worker. A client presents the allocation's client certificate. The edge checks it, finds the worker in its in-memory copy of the pods, and opens its own mTLS connection to that worker's buildkitd. buildkitd trusts only the controller's internal CA, so nothing but the edge can talk to a worker.

## Tunnel and `tcp://`

A client reaches the edge in one of two ways. The Helm value `edge.endpoint` decides which one the API hands out.

- The tunnel is the default (`edge.endpoint` empty). The client opens a WebSocket on the API's own route, `/v1/tunnel`, and runs the edge mTLS handshake inside it. One hostname and one HTTPS route are enough, even behind a gateway that terminates TLS, because the gateway sees only the inner ciphertext. buildx cannot dial a WebSocket, so the client needs a local forwarder. The GitHub Action runs one.
- With a `tcp://<host>:<port>` endpoint, clients dial the edge port directly, through a TLS passthrough route or a LoadBalancer Service. This saves the extra hop, needs a second listener, and is what the [curl recipe](ci/other-ci.md) needs, because it has no forwarder.

[Exposure](install/exposure.md) covers both setups.

## Build cache

The chart runs a small OCI registry, the cache registry, that stores BuildKit layer cache. Only worker pods can reach it, over mTLS with a certificate that only the registry accepts. Each allocation response carries the `--cache-from` and `--cache-to` values for the caller's cache, so builds need no cache setup. Set `cache.enabled=false` to run without it.

Each caller has a cache scope. By default it is the repository for an OIDC caller (GitHub's `repository_id`), and the namespace and name for a ServiceAccount. Within a scope, an allocation gets one of three trust tiers:

| Tier | Reads | Writes | Who gets it by default |
|---|---|---|---|
| Shared | The scope's shared cache | The shared cache | In-cluster callers, and GitHub `push`, `schedule` and `workflow_dispatch` runs on a protected ref |
| Branch | Its own branch or pull request cache, then the shared cache | Its own branch cache only | Every other OIDC caller whose token has a `ref`, fork pull requests included |
| Read only | The shared cache | Nothing | Other callers: those with no `ref` claim, and base-branch runs of events such as `pull_request_target` |

No trusted build reads a branch cache, so an untrusted build cannot poison the shared one. A pool's `spec.workers.cache.writers` changes who gets the shared tier. Events that can run fork code never get it, whatever `writers` says. The full lists are in [Cache trust lists](reference/conditions-and-labels.md#cache-trust-lists), and [Build cache](install/build-cache.md) covers setup and sizing.

## Glossary

| Term | Meaning | See |
|---|---|---|
| Allocation | One worker lent to one caller until release, TTL, loss or idle timeout. | [HTTP API](reference/http-api.md) |
| Allocation certificate | Client certificate for one allocation, signed by the client CA. Its URI SAN names the namespace, pool, pod uid and allocation id. | [Security model](explanation/security-model.md) |
| Cache registry | The built-in OCI registry that stores layer cache. Its objects are named `<fullname>-registry`. | [Build cache](install/build-cache.md) |
| Cache scope | Whose cache an allocation uses: by default the repository or the ServiceAccount. | [Build cache](install/build-cache.md) |
| Claim | A `BuildKitClaim`: the stored form of an allocation and its place in the queue. | [BuildKitClaim](reference/buildkitclaim.md) |
| Client CA | Signs allocation certificates and the controller's self-issued serving certificate. | [Security model](explanation/security-model.md#two-cas) |
| Edge | The mTLS proxy between clients and workers. | [Architecture](explanation/architecture.md) |
| Internal CA | Signs worker serving certificates and the certificate the edge presents to workers. | [Security model](explanation/security-model.md#two-cas) |
| Leader | The replica that holds the Lease and runs the reconciler and the allocator. | [Architecture](explanation/architecture.md#the-leader-allocator) |
| Owner | The identity an allocation belongs to. Only the owner can release it. | [Security model](explanation/security-model.md#allocation-owner) |
| Pool | A `BuildKitPool`: a set of identical workers with its own scaling and access rules. | [BuildKitPool](reference/buildkitpool.md) |
| Queue | The pending claims of a pool, oldest first. | [Architecture](explanation/architecture.md#the-claim-queue) |
| Trust tier | Shared, branch or read only: what an allocation may write in the cache. | [Build cache](install/build-cache.md) |
| Tunnel | The edge connection carried in a WebSocket on the API route, `/v1/tunnel`. | [HTTP API](reference/http-api.md#tunnel) |
| Worker | A pod running rootless buildkitd that serves one allocation. | [Worker security](install/worker-security.md) |
