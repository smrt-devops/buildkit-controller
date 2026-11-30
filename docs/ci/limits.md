# Limits and quotas

This page collects every limit a CI job can hit: how long an allocation lives and waits, how many workers one caller may take, the sizes the API and the cache accept, and the rules for cache keys. Each row says where the limit is set. The pool fields are in [BuildKitPool](../reference/buildkitpool.md), the chart values in [Helm values](../reference/helm-values.md) and the fixed timers in [Conditions, labels and timers](../reference/conditions-and-labels.md#certificate-lifetimes-and-timers).

## Time

| Limit | Default | Bounds | Set by |
|---|---|---|---|
| Allocation TTL | 1 hour | 60 s to the pool's `maxTTL` | Pool `spec.allocation.defaultTTL`. A request asks with the Action's `ttl`, the script's `TTL`, the API's `ttlSeconds` or a claim's `spec.ttl`. |
| Longest TTL | 24 hours | at most 24 hours | Pool `spec.allocation.maxTTL`. |
| Queue timeout | 2 minutes | 0 s to the pool's `maxQueueTimeout` | Pool `spec.allocation.queueTimeout`. A request asks with `queue-timeout`, `QUEUE_TIMEOUT`, `queueTimeoutSeconds` or a claim's `spec.queueTimeout`. `0s` fails at once when no worker is free. |
| Longest queue timeout | 10 minutes | at most 1 hour | Pool `spec.allocation.maxQueueTimeout`. |
| Client retry budget | queue timeout + 60 s | | Fixed, in the Action and the script. See [The retry budget](other-ci.md#the-retry-budget). |
| `POST` wait for a worker | 20 s | | Fixed. Then the answer is `202` and the client polls. |
| Longest poll | 25 s | | Fixed. `GET /v1/allocations/{id}?wait=` above 25 s is cut to 25 s. |
| Abandoned allocation | 3 minutes | | Fixed. An allocation whose caller never received it, and has not asked for it for this long, is deleted. |
| Idle allocation | 10 minutes | 1 minute to 24 hours | Pool `spec.scaling.idleTimeout`. An allocation the API delivered that has no build connection for this long is released. |
| Finished CI allocation kept | 10 minutes | | Fixed. After that `GET` answers `404 not_found`. |

The TTL counts from the moment the allocation wins a worker, after any queue wait, so a cold pod start comes out of the TTL. A request above `maxTTL` or `maxQueueTimeout` gets `400 invalid_request`, and a claim gets `Failed` with reason `InvalidRequest`. A request still queued at its queue timeout ends with `503 pool_exhausted`, or reason `QueueTimeout` on a claim.

The idle timeout is the one most likely to surprise a job. A job that holds an allocation but opens no build connection for longer than `scaling.idleTimeout`, for example during a long test step between two builds, loses its worker, and its next build fails at the TLS handshake. Raise `scaling.idleTimeout` on pools that run such jobs. The same field sets how long a free pod above the floor lives. It applies only to allocations made through the API. A connection that stays open keeps the allocation alive for as long as it runs. [Lifecycle and maintenance](../operate/lifecycle.md#abandoned-allocations) has the details.

## Workers per caller

| Limit | Value | Set by |
|---|---|---|
| Fair share | half of `scaling.max`, at least 1 | Pool `spec.scaling.max`. |
| Open allocations per owner and pool | 256 | Fixed. |
| Pool size | `scaling.max`, default 10 | Pool `spec.scaling.max`. |

Requests wait in one queue per pool, in the order they arrived, with one exception. While a claim of another owner waits for the pool, an owner that already holds half of `scaling.max` workers (at least 1) binds no more. The next free worker goes to the other owner first, even when this owner's claim is older. With nobody else waiting, one owner may take the whole pool, so a single tenant or one wide CI matrix is not capped. Fair share never takes back a bound worker, and it never fails a request: it only changes the order of the queue.

An owner may hold or wait for at most 256 allocations of one pool at once. A `POST` over that gets `503 pool_exhausted`, and the API logs `allocation refused` with `result=pool_exhausted`. 256 is GitHub Actions' limit on the jobs of one matrix, and all jobs of a run share an owner, so a real CI run never reaches it. The cap only stops one caller from filling the cluster with claims.

### Who counts as one owner

| Caller | Owner |
|---|---|
| GitHub Actions token | One workflow run attempt: the issuer, `sub`, `run_id`, `run_attempt` and `job_workflow_ref`. Every job of the run is one owner. |
| GitLab CI token | One pipeline: the issuer, `sub` and `pipeline_id`. |
| Any other OIDC token | The issuer and `sub`, plus any of those claims the token carries. |
| ServiceAccount token | The ServiceAccount: every job that uses its token is one owner. A token bound to a pod (a projected token) makes each pod its own owner. |
| In-cluster claim | The claim itself. |

An owner can read and release only its own allocations. Another owner's allocation id, or a `publicKey` another owner already used, gets `404 not_found`.

## Sizes

| Limit | Value | What happens over it |
|---|---|---|
| Request body of `POST /v1/allocations` | 16 KiB, arriving within 10 s | `413 payload_too_large` |
| `publicKey` | 1024 bytes, a PEM ECDSA P-256 key | `400 invalid_request` |
| Bearer token | 16 KiB | `401 unauthenticated` |
| Pool name | 52 characters, a DNS label | `404 pool_not_found` |
| Build connections per allocation | 64 on each controller replica | The edge refuses the connection, counted as `allocation_limit`. A plain build uses 2. |
| Tunnel message | 64 KiB | The tunnel closes. |

[HTTP API](../reference/http-api.md) has the full request rules. The connection caps of the controller as a whole are in [Capacity and scaling](../operate/capacity.md).

### Build connections

The edge drops nothing for being quiet. A connection lives until the build closes it, the allocation is released or expires, or its client certificate passes its `notAfter`, 5 minutes after the allocation's `expiresAt`. Through the tunnel the controller pings every 20 seconds. It closes a tunnel after two pings in a row have gone out unanswered while nothing else arrived from the client, so a slow link behind a large backlog stays open. Gateways and load balancers in front of the API must allow an idle time above 30 seconds. See [Exposure](../install/exposure.md).

## Cache keys and sizes

A cache key (the Action's `cache-key`, the script's `CACHE_KEY`, the API's `cacheKey`, a claim's `spec.cacheKey`) is 1 to 63 characters of `A-Z a-z 0-9 . _ -`, and starts and ends with a letter or digit. It defaults to the pool name. The key names a cache inside the caller's scope, so two repositories with the same key never share a cache.

| Limit | Default | Set by | What happens over it |
|---|---|---|---|
| Whole store | 40Gi | Chart `cache.maxSize` | Garbage collection evicts branch caches first, oldest first, then the oldest shared caches. |
| One pool's caches | 10Gi | Pool `spec.workers.cache.maxSize`, else chart `cache.poolMaxSize` | Garbage collection evicts that pool's least recently used caches first. |
| One blob (layer) | 5Gi | Chart `cache.maxBlobSize` | `413 SIZE_INVALID` from the registry. |
| Uploads in progress | 10Gi together, half of it for one pool, a quarter for one worker | Chart `cache.maxUploadSize` | `429 TOOMANYREQUESTS` from the registry. |
| Store plus uploads between collections | `maxSize` + `maxUploadSize` | Chart | `429 TOOMANYREQUESTS` until the next collection. |
| One manifest | 4 MiB | Fixed | `413 SIZE_INVALID` from the registry. |

Garbage collection runs at start-up and every `cache.gcInterval` (10 minutes). Each index entry (a tag, a manifest or a reference between them) counts as 64 KiB against the budgets, so many tags or tiny manifests are evicted sooner. A refused cache export never fails the build, because `--cache-to` carries `ignore-error=true`. [Build cache](../install/build-cache.md) covers sizing the volume or the object store.
