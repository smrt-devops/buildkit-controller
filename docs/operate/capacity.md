# Capacity and scaling

A deployment has three parts to size: the pools, which hold the workers that run builds; the controller replicas, which carry every build's bytes through the edge; and the cache registry. This page sizes each part, explains how the reconciler scales a pool, and names the metrics that show whether the sizes hold.

## Sizing

### Pools

- Set `scaling.max` to the number of builds you want to run at once. Each build holds one worker for its whole allocation.
- Each worker pod requests 500m CPU, 1Gi memory and 1Gi ephemeral storage by default, with limits of 4Gi memory and 20Gi ephemeral storage. Override them in `spec.template.spec.containers[0].resources`. The limits must include `memory` and `ephemeral-storage`.
- A worker has no volume. Its BuildKit state is an `emptyDir` that goes with the pod, bounded by the ephemeral-storage limit. `spec.workers.stateSizeLimit` caps the `emptyDir` explicitly.
- The nodes must fit `scaling.max` workers at their requests, plus the warm floor of every other pool on them. A worker that cannot be scheduled does not become Ready within `spec.workers.startTimeout` (2 minutes), and the pool shows `Degraded=True/PodStartTimeout`.
- Worker pods count against the pool namespace's ResourceQuota. A refused create shows as `Degraded=True/PodCreateFailed`.

[Designing pools](../install/pools.md) covers platforms, schedules and pool layout.

### Controller replicas

The chart defaults are 2 replicas, each with a 100m CPU and 128Mi memory request and a 1536Mi memory limit. The edge copies the bytes of every build, so CPU is what runs out first under heavy load. Watch CPU on the replicas, and raise `replicaCount` or turn on `autoscaling` (a CPU-based HorizontalPodAutoscaler, 2 to 4 replicas at 80 percent by default). Scale-in is safe: a stopping replica keeps its builds until they end (see [Stopping a replica](lifecycle.md#stopping-a-replica)).

The memory limit must cover the worst case of the edge's caps:

```text
memory limit = 14 MiB + edge.maxConnections × 460 KiB + edge.maxHandshakes × 280 KiB
```

- 14 MiB is the baseline of an idle replica.
- 460 KiB is a tunnelled connection at worst: the 200 KiB of a `tcp://` connection (two 64 KiB copy buffers and two TLS sessions), a 64 KiB HTTP/2 stream window, up to 128 KiB of WebSocket read buffer and message, and one 65 KiB outgoing frame. A `tcp://` connection costs 200 KiB.
- 280 KiB is a TLS handshake in progress. Tunnels share the handshake budget.

At the defaults (2000 connections, 1024 handshakes) the total is about 1.16 GiB, so the 1536Mi limit leaves about 344 MiB of margin. To lower the limit, lower `edge.maxConnections` or `edge.maxHandshakes` with it. To raise the caps, raise `resources.limits.memory` with them.

### Connection caps

Each replica caps its connections, so one client or one tenant cannot use up a replica:

| Cap | Default | Value |
|---|---|---|
| `edge.maxConnections` | 2000 | Established edge connections per replica, tunnels included. |
| One pool namespace | a quarter of `edge.maxConnections` | Connections for the allocations of one pool namespace. |
| One allocation | 64 | Connections for one allocation on one replica. A plain build uses 2. |
| `edge.maxHandshakes` | 1024 | Edge connections still in the TLS handshake. |
| `edge.maxHandshakesPerIp` | 32 | Edge handshakes from one client address. |
| `api.maxConnections` | 4096 | API connections before their first request, and again after it. |
| `api.maxConnectionsPerIp` | 128 | The same, from one client address. |
| `auth.serviceAccount.maxConcurrentReviews` | 32 | TokenReviews in flight per replica. |
| `auth.serviceAccount.maxReviewsPerIp` | 4 | TokenReviews in flight from one client address. With it, 5 new reviews a second from one address. |

The edge accepts TLS 1.3 only, and closes a connection that sends no ClientHello within 2 s. Over a handshake cap it closes the oldest handshake in progress, not the new connection, so stalled clients cannot lock out new ones. The edge counts each refusal in `buildkit_edge_connections_total` as `connection_limit`, `namespace_limit`, `allocation_limit`, `handshake_limit` or `peer_handshake_limit`.

The API works the same way. A new connection over `api.maxConnections` or `api.maxConnectionsPerIp` closes the oldest connection that has not sent a request yet. A request that finds every established slot taken gets `503 not_ready` with `Retry-After: 1`, which the Action and the script retry. The two halves of each cap are counted apart, so up to twice the cap of sockets can be open at once.

A ServiceAccount token that is not cached costs a TokenReview: at most 50 start a second on each replica, 5 a second from one address. A caller over a review limit gets `503 upstream_error` with `Retry-After: 2`.

The per-address caps count the source address the controller sees. An IPv6 address counts as its /64 on the edge and its /56 on the API. They need the client's real address:

- With `service.type: LoadBalancer`, the chart sets `service.externalTrafficPolicy: Local` to keep it.
- Behind a Gateway without PROXY protocol, behind a proxy, or with many runners behind one NAT address, all clients share one address. The chart renders `edge.maxHandshakesPerIp` as 0 (no cap) behind a Gateway when the address would be the Gateway's. Turn on PROXY protocol where the proxy supports it, or raise the per-address caps, or set them to 0 to turn them off.

[Exposure](../install/exposure.md) covers PROXY protocol and the Gateway settings. Connections refused at a cap are logged at `debug`.

### Cache registry

With the default volume, the cache registry keeps its store on one PersistentVolumeClaim (`cache.persistence.size`, 60Gi, on the cluster's default StorageClass unless `cache.persistence.storageClass` is set). The volume must hold `cache.maxSize` (40Gi) plus `cache.maxUploadSize` (10Gi). Uploads in progress sit on the volume beside the stored cache until they end, and garbage collection enforces `maxSize` only on what is stored. Between collections, the registry refuses a push that would take stored and uploading bytes past that sum with `429`. When you raise `cache.maxSize`, raise `cache.persistence.size` with it. Resize the claim with your storage class's volume expansion, or recreate it, which empties the cache.

`cache.poolMaxSize` (10Gi) caps each pool that sets no `spec.workers.cache.maxSize`. The pools' budgets together may exceed `cache.maxSize`, and then the budget of the whole store decides. With an object store (`cache.store.url`) there is no volume to size. [Build cache](../install/build-cache.md) covers the store and its sizing, and [Limits and quotas](../ci/limits.md#cache-keys-and-sizes) lists every cache limit.

The registry pod requests 100m CPU and 128Mi memory, with a 512Mi memory limit (`cache.resources`).

### Load balancer and gateway

A queued allocation is a series of short polls, so no allocation request needs a long gateway timeout. Only the build connections live long. See [Exposure](../install/exposure.md) for the idle timeouts to set on each kind of load balancer.

## Scaling

The reconciler keeps `max(effective floor, pending claims)` free pods per pool, never more than `scaling.max` pods in all. The pending claims are the pool's queue.

- `scaling.min` is the floor, 0 by default. An idle pool then costs nothing, and its first build pays a pod start.
- `scaling.schedule` raises the floor in time windows: days, an `HH:MM` start and end, and a `min`. The effective floor is the largest of `scaling.min` and every open window. `scaling.timeZone` is an IANA zone and defaults to UTC.
- `scaling.idleTimeout` (10 minutes) is how long a free pod above the floor lives before the reconciler removes it. It also releases a delivered allocation that has no build connection for that long (see [Abandoned allocations](lifecycle.md#abandoned-allocations)).
- At `scaling.max`, requests wait in the pool's queue for `allocation.queueTimeout` (2 minutes), in the order they arrived, except that fair share lets other owners go first. [Limits and quotas](../ci/limits.md#workers-per-caller) describes fair share and the per-owner cap.
- A worker is used for one allocation only. When the allocation ends, the reconciler deletes the pod and starts a new one if the floor or the queue needs it.

`kubectl get bkp -A` shows each pool's Min, Max, Warm, Allocated and Waiting columns, its platforms and readiness. `kubectl get bkc -A --sort-by=.metadata.creationTimestamp` lists the queue itself in order: each claim with its pool and phase, and the recently finished ones.

## The metrics that show it

| Question | Metric |
|---|---|
| Is the pool big enough? | `buildkit_pool_pods{state="allocated"}` against `buildkit_pool_max`, and `buildkit_pool_waiting`. Waiting claims with every worker allocated mean demand above `scaling.max`. |
| Is the floor right? | `buildkit_allocation_duration_seconds{path}`: `warm` binds found a ready worker, `cold` binds waited for a pod start. Many cold binds at busy hours call for a higher `scaling.min` or a schedule window. |
| Do callers give up? | `buildkit_queue_wait_seconds{result="timeout"}` and `buildkit_allocations_total{result="pool_exhausted"}`. |
| How long are workers held? | `buildkit_allocation_held_seconds{reason}`. `scaling.max` × 3600 divided by its median in seconds is the builds per hour the pool can finish. |
| Are the replicas near a cap? | `buildkit_edge_active_connections` against `edge.maxConnections`, and the `_limit` results of `buildkit_edge_connections_total`. |
| Is the cache big enough? | `buildkit_registry_stored_bytes` against `cache.maxSize`, and `buildkit_registry_gc_evicted_manifests_total{budget}`. |

The pools dashboard shows most of these per pool. See [Dashboards](dashboards.md#capacity-against-scalingmax).
