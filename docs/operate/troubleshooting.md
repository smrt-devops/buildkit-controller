# Troubleshooting

Start with the symptom in the index, then follow its section. Commands use the default naming (`<fullname>` is `buildkit-controller`), the release namespace `buildkit-system` and the pool namespace `ci`. Replace them with yours.

## Symptom index

| Symptom | First check | Section |
|---|---|---|
| The Action says a pool is not ready, or a pool shows `Ready=False` | The pool's conditions | [Pool conditions](#pool-conditions) |
| A job waits, then fails with `503 pool_exhausted` | `kubectl get bkp -n ci` | [Builds wait in the queue](#builds-wait-in-the-queue) |
| A job fails with `401`, `404` or another `503` | The error code in the job log | [API errors](#api-errors) |
| `docker buildx` stalls or fails to connect through the tunnel | The job's "buildkit tunnel forwarder errors" group | [Tunnel failures](#tunnel-failures) |
| The gateway logs `ConfigMap ... ca-bundle not found` just after `helm install` | Wait a few seconds | [Gateway errors on a fresh install](#gateway-errors-on-a-fresh-install) |
| TLS errors on a `tcp://` endpoint | `buildkit_edge_connections_total` | [Certificate errors](#certificate-errors) |
| A build fails part-way through | `buildkit_releases_total` | [Builds fail mid-way](#builds-fail-mid-way) |
| A `BuildKitClaim` stays `Pending` or ends `Failed` | The claim's `Bound` condition | [Claims that do not bind](#claims-that-do-not-bind) |
| A worker stays allocated after its job ended | The claim of the allocation | [Stuck allocations](#stuck-allocations) |
| Nothing binds and no pool scales | The leader Lease | [No leader](#no-leader) |
| The edge refuses connections with `store_stale`, or `/readyz` fails | `buildkit_watch_errors_total` | [Kubernetes API outages](#kubernetes-api-outages) |
| Builds run uncached, or the cache answers `5xx` or `429` | The registry pod and its `/readyz` | [Cache outages](#cache-outages) |

## Useful commands

```sh
# Pools, their size and queue, and their conditions
kubectl get bkp -A
kubectl -n ci get bkp <pool> -o jsonpath='{range .status.conditions[*]}{.type}={.status}/{.reason}: {.message}{"\n"}{end}'

# Claims in queue order, and one claim's condition
kubectl get bkc -A --sort-by=.metadata.creationTimestamp
kubectl -n <namespace> get bkc <claim> -o jsonpath='{.status.phase} {.status.conditions[0].reason}: {.status.conditions[0].message}{"\n"}'

# Worker pods of a pool with their state and allocation
kubectl -n ci get pods -l buildkit.smrt-devops.net/pool=<pool> \
  -o custom-columns='NAME:.metadata.name,STATE:.metadata.labels.buildkit\.smrt-devops\.net/state,ALLOC:.metadata.annotations.buildkit\.smrt-devops\.net/alloc,EXPIRES:.metadata.annotations.buildkit\.smrt-devops\.net/expires-at'

# The leader, and the controller and registry logs
kubectl -n buildkit-system get lease buildkit-controller-leader -o jsonpath='{.spec.holderIdentity}{"\n"}'
kubectl -n buildkit-system logs deploy/buildkit-controller --all-containers --prefix
kubectl -n buildkit-system logs statefulset/buildkit-controller-registry

# Events in the pool namespace, newest last
kubectl -n ci get events --sort-by=.lastTimestamp
```

[Conditions, labels and timers](../reference/conditions-and-labels.md) lists every label and annotation the controller writes on pods and claims.

## Pool conditions

A pool has three conditions: `Ready`, `Degraded` and `CAExpiringSoon`. No pod is created while `Ready` is False.

| Condition and reason | Cause | Fix |
|---|---|---|
| `Ready=False/InvalidSpec` | The controller refused the spec, for example an unknown `scaling.timeZone` or an `allowCIDRs` entry it refuses. | Fix the field the message names. See [Worker security](../install/worker-security.md). |
| `Ready=False/TemplateConflict` | The template sets something the controller owns: a reserved label, volume name or mount path, a CPU architecture that contradicts `platforms`, an annotation that changes the pod's network or runtime, or, with the cache on, a `buildkitdConfig` that is not valid TOML or sets `registry` to something other than a table. | Remove the fields the message names. The controller's entry for the cache registry replaces any entry the pool sets for that host. |
| `Ready=False/CAUnavailable` | No valid CA is loaded yet. | Read the leader's logs and check the Secret `<fullname>-ca`. The leader repairs it by itself. |
| `Ready=False/SandboxPending` | The worker ServiceAccount or NetworkPolicy could not be applied, at creation or in the 5-minute re-apply. | Read the message, and look for admission webhooks in the pool namespace that reject them. |
| `Degraded=True/PodCreateFailed` | A pod create failed: a quota, an admission policy or an API error. | `kubectl -n ci get events`, then fix the quota or policy. The controller retries with backoff. |
| `Degraded=True/PodStartTimeout` | A new pod was not Ready within `spec.workers.startTimeout` (2 minutes). | Check scheduling, image pulls and node resources. Raise `startTimeout` for slow image pulls. A free pod that was Ready and then stayed unready that long is replaced without `Degraded`. |
| `Degraded=True/PodFailed` | A pod ended in phase `Failed` or `Succeeded`. | Read the pod's logs. |
| `Degraded=True/UnknownIssuer` | An `oidc` rule names an issuer that is not in `auth.oidc`. The rule never matches. | Make `issuer` equal the Helm `auth.oidc[].url` byte for byte, or add the issuer. |
| `Degraded=True/HostNotPermitted` | Every known address of an `allowHosts` name is refused. The pool stays Ready. | Point the name at an allowed address, or have the operator list it in `workerNetwork.permittedHosts`. |
| `Degraded=True/UnresolvedHost` | An `allowHosts` name did not resolve in the leader's latest lookup. Its last known addresses stay in the policy. The pool stays Ready. | Check the name and the controller's DNS. It clears on the next lookup that succeeds, within 30 seconds. |
| `Degraded=True/SlotTaken` | A pod named `<pool>-<n>` exists that the pool does not own. | Delete or rename that pod. |
| `Degraded=True/CAReplaced` | The CA was replaced and pods under the old CA remain. | Nothing. It clears when the old pods retire. |
| `CAExpiringSoon=True` | A CA expires within a year. | Rotate it, see [CA rotation](lifecycle.md#ca-rotation). |

A pool in the controller's own namespace is ignored: it gets no status and no pods. [Conditions, labels and timers](../reference/conditions-and-labels.md#pool-conditions) lists every reason.

## Builds wait in the queue

A pool at `scaling.max` queues new requests for their queue timeout (`allocation.queueTimeout`, 2 minutes by default). A request still queued then fails with `503 pool_exhausted`, and the claim ends `Failed` with reason `QueueTimeout`. `kubectl get bkp -n ci` shows the queue in the Waiting column. Waiting above 0 with Allocated at Max means demand is above `scaling.max`. Waiting above 0 with Allocated below Max means workers start too slowly: look at `Degraded`, the pod events and `buildkit_allocation_duration_seconds{path="cold"}`.

Fixes, in order of cost: raise `scaling.max` if the nodes have room; raise `scaling.min` or add a schedule window so workers are warm at busy hours; raise the job's `queue-timeout`, up to the pool's `allocation.maxQueueTimeout`.

A `POST` also gets `503 pool_exhausted` when its owner, such as one workflow run, already holds or waits for 256 allocations of the pool. The API logs it as `allocation refused` with `result=pool_exhausted`. Fair share never fails a request, but it can make a run that already holds half the pool wait behind other runs. See [Limits and quotas](../ci/limits.md#workers-per-caller).

## Claims that do not bind

A claim carries one condition, `Bound`, whose reason says why it waits or failed. `Queued` is a normal wait. A claim younger than 30 s can show `PoolNotFound` while its pool appears. [In-cluster claims](../ci/in-cluster.md#phases-and-conditions) has a table of every reason with its fix. The CI claims that the API creates live in the release namespace and are named after the allocation id, so `kubectl -n buildkit-system get bkc <allocation id>` shows the claim behind a job.

`Expired`, `Lost` and `Failed` are final. Create a new claim; the controller never rebinds one.

## API errors

The controller API answers every error with `{"error": {"code", "message"}}`. [HTTP API](../reference/http-api.md#errors) lists every code with its status and `Retry-After`. The Action and the curl recipe retry the `5xx` answers by themselves (see [Which answers to retry](../ci/other-ci.md#which-answers-to-retry)), so a job fails on one only when the retries ran out. The API never answers `403` or `429`; the `429`s you may see come from the cache registry ([Cache outages](#cache-outages)).

- `401 unauthenticated`. The token is invalid, expired, has the wrong audience, or comes from an issuer that is not configured. Count with `buildkit_auth_total{result}`, not the log: the refusal log is sampled at 10 lines a second. Each line has a `detail` field with a fixed reason text, never token or claim data.
- `404 pool_not_found`. The pool does not exist, or no access rule matches the caller. The API does not tell the two apart, so pools cannot be probed. Compare the rules with the token's claims.
- `404 not_found` on `GET` or `DELETE /v1/allocations/{id}`. The id is unknown, its claim finished and was cleaned up 10 minutes after it ended, or it belongs to another caller. A claim that another replica created a moment ago is waited for up to 2 seconds first. A `POST` whose `publicKey` another caller already used gets the same answer.
- `400 invalid_request`. The request is malformed, for example a `publicKey` over 1024 bytes, or a TTL or queue timeout outside the pool's bounds. The message says which.
- `503 upstream_error` with `Retry-After: 2`. A Kubernetes API call or a TokenReview failed: the API server timed out (`kube.requestTimeout`), throttled the controller, or answered with a `5xx`, or the replica hit a TokenReview limit (50 a second, `auth.serviceAccount.maxConcurrentReviews` in flight, or for one address 5 a second and `auth.serviceAccount.maxReviewsPerIp` in flight). A sustained rate from TokenReviews usually means a flood of ServiceAccount-shaped tokens: look at `buildkit_auth_total{method="serviceaccount",result="error"}`. On `POST` or `DELETE` the controller does not know whether the write happened, and repeating either is safe.
- `503 upstream_error` with `Retry-After: 30`. An OIDC issuer's keys could not be fetched. The message reads "token issuer keys unavailable". It also answers for a token signed with a key id the controller has not fetched yet while a recent fetch holds the next one back. Check that the controller reaches the issuer's keys, and look at `buildkit_jwks_fetch_total{result="error"}`.
- `503 upstream_error` on `GET` from a replica that has started to stop. The client's next poll reaches another replica.
- `503 pool_exhausted` with `Retry-After: 5`. See [Builds wait in the queue](#builds-wait-in-the-queue).
- `503 not_ready`. The pool's `Ready` condition is not True, or, with `Retry-After: 1`, the API replica is at `api.maxConnections` or `api.maxConnectionsPerIp` (see [Capacity and scaling](capacity.md#connection-caps)).
- `503 ca_unavailable`. No valid CA is loaded on that replica, for example while the CA Secret is replaced. It also answers when the internal CA ends before the allocation would, because no worker certificate could outlive the allocation. It carries no `Retry-After`.
- `503 pod_lost`. The worker of a bound allocation is gone. It is final for that id. Run the job again.
- `202` with `{"state": "pending"}` is not an error. The allocation is queued, and the client polls with the id.

## Tunnel failures

A build that stalls or times out in `docker buildx` with the default tunnel usually means the WebSocket to `/v1/tunnel` never opened. The Action's forwarder writes one line per failed open (the time, the URL, and the HTTP status or error code), and the post step prints it as the collapsed group "buildkit tunnel forwarder errors" at the end of the job. Read it first:

- `426` on `/v1/tunnel`. The request reached the controller as a plain request, not a WebSocket upgrade, so a gateway or proxy in front of it has no WebSocket support or drops the `Upgrade` headers. Use one that passes upgrades (Envoy Gateway is the tested one), or set a `tcp://` `edge.endpoint`.
- `503 not_ready`. The edge on that replica has no serving certificate yet, or it is stopping. It clears once the replica is ready. `kubectl get pods` and the replica's `/readyz` show which.
- A TLS error or a connection error code instead of a status. The Action does not trust the API's certificate (set `ca-cert`, or point `NODE_EXTRA_CA_CERTS` or `SSL_CERT_FILE` at the CA file), or the gateway is unreachable from the runner.
- No log lines at all. Check `buildkit_edge_connections_total{transport="tunnel"}`, which counts the connections that came through `/v1/tunnel` and their outcomes. `transport="tcp"` counts the edge port. A build that shows only `tcp` is not tunnelling.

A tunnel that opened and then closed mid-build was idle for longer than a gateway allows, or lost its client. The controller pings every 20 seconds and closes a tunnel only after two pings in a row went unanswered with nothing else from the client, so check the gateway's idle timeouts first (see [Exposure](../install/exposure.md)).

## Gateway errors on a fresh install

On a fresh install, Envoy Gateway (or another gateway that resolves `BackendTLSPolicy` CA references) can log `failed to process CACertificateRef for BackendTLSPolicy ... ConfigMap "buildkit-controller-ca-bundle" not found`. `helm install` creates the `buildkit-controller-api` policy before the controller, once it is leader, creates its CA and writes that ConfigMap. The errors last a few seconds and stop on their own. The API route has no ready backend in that window anyway.

If they continue after the controller has started, check that a replica holds the [leader Lease](#no-leader) and that the ConfigMap exists: `kubectl -n buildkit-system get configmap buildkit-controller-ca-bundle`.

## Certificate errors

A client that cannot connect to the edge usually has a certificate problem. `buildkit_edge_connections_total` names it:

- `tls_error`: the handshake failed. The client does not trust the edge's CA, or sent no client certificate.
- `bad_san`: the client certificate names no allocation.
- `expired`: the allocation is past its `expiresAt`, which is also its certificate's `notAfter`, or its worker pod is being deleted. Raise the TTL for long builds.
- `pod_not_found`, `alloc_mismatch`, `pod_not_ready`: the allocation's worker pod failed a check: it is gone, serves another allocation, or is not ready.

`buildkit_cert_load_errors_total{cert}` counts replicas that cannot load the CA bundle or the edge serving certificate, and `buildkit_cert_not_after_seconds{kind}` shows when each certificate ends. A self-issued edge certificate renews with a third of its 30 days left, so one with under 10 days left has failed to renew: read the replica's logs. With `edge.tls.secretName`, renewing that Secret is yours to do. To see handshake failures, turn on [debug logging](#debug-logging).

## Builds fail mid-way

`buildkit_releases_total{reason}` says why workers ended:

- `pod_lost`, `failed`: the worker pod was evicted, deleted or exited. Check node pressure, the pod's events and its logs. The claim ends `Lost` with `WorkerLost`.
- `expired`: the build outlived its TTL. Raise `ttl`.
- `allocation_idle`: the allocation had no build connection for `scaling.idleTimeout`, so the job lost its worker between two builds. Raise the pool's `scaling.idleTimeout`. See [Abandoned allocations](lifecycle.md#abandoned-allocations).
- `ca_replaced`: the CA was rotated. Run the job again.

`buildkit_edge_revocations_total{reason="drain"}` counts connections cut because a stopping replica ran out of `shutdown.drainTimeout`. A build that imported from the cache can also fail when the cache registry restarts under it (see [When the cache pod restarts](#when-the-cache-pod-restarts)).

## Stuck allocations

An allocation that its job did not release ends by itself: after 3 minutes when the job never received it, after the pool's `scaling.idleTimeout` without a build connection when it did, and at its TTL in any case. To free the worker at once, delete the claim:

```sh
kubectl -n buildkit-system delete bkc <allocation id>
```

The leader retires the worker within a few seconds. A worker pod's `buildkit.smrt-devops.net/alloc` annotation names the allocation it serves, and `buildkit.smrt-devops.net/claim` the claim.

## No leader

When `sum(buildkit_leader)` is 0, the API still answers and running builds continue, but no claim binds, no pool scales and no worker is released. Check the replicas with `kubectl -n buildkit-system get pods`, then the Lease holder (see [Useful commands](#useful-commands)) and the replicas' logs. A holder that names a pod that no longer exists means the Lease has not expired yet: a new leader takes it within `leaderElection.leaseDuration` (15 s). A replica that cannot write the Lease logs the API error. See [Leader election](lifecycle.md#leader-election).

## Kubernetes API outages

Each replica keeps in-memory caches of pools, pods and claims, fed by watches. When a watch fails, for example while the API server restarts, the replica keeps its last list and starts a new watch after 1, 2, 4, 8 and 16 s and then every 30 s. Each new watch lists everything again. An API server blip reaches every replica at once, so the replicas keep serving through it instead of all leaving the Service together.

- For 60 s after the first watch error the replica stays Ready, and the edge keeps admitting new connections from its cache. Five retries fit in that window, so an outage of up to about 30 s shows only in `buildkit_watch_errors_total`.
- If no new list completes within 60 s, `/readyz` fails and names `pool_store`, `pod_store` or `claim_store`. For a stale pool or pod cache, the edge also refuses new connections with `store_stale`: by then the cache may have missed too many changes to vouch for an allocation.
- The first list that completes makes the replica Ready again, and the edge admits again.
- Connected builds keep their connections throughout. A release or pod deletion during the outage closes its connection once the cache catches up.
- At startup there is no grace: a replica is not Ready until all three caches have listed once.

Inside the 60 s the cache can miss a release or a deletion. Workers are single-use, so that can only admit the client that already held the worker. Expiry is checked against the clock, so an expired allocation is refused anyway. If a deleted pod's IP now belongs to another pod, the connection fails at the upstream handshake, because each worker's serving certificate names its own pod and nonce.

### One namespace cannot be listed

With several `watchNamespaces`, each namespace has its own watch, and a namespace that cannot be listed does not stop the others. The claim watch does the same for each `claims.namespaces` entry. A namespace that has failed for 30 s is marked as unlisted: the replica keeps the objects it last listed there, logs a warning, sets `buildkit_watch_namespace_unlisted{kind,namespace}` to 1, and lists `pool_store/<namespace>`, `pod_store/<namespace>` or `claim_store/<namespace>` as `degraded:` on `/readyz`, which still answers 200. Every replica sees the same failure, so failing readiness would empty the Service. The leader neither binds claims nor reconciles pools in an unlisted namespace until it lists again. When every namespace fails, the replica stops being Ready after 60 s. A later list that succeeds clears the gauge and the line. Check that the controller's Role in that namespace still exists.

### Stalled connections

A watch can also hang without failing, for example when the API server freezes or a load balancer drops the flow without closing it. The controller's Kubernetes client fails any request that receives nothing for 90 s: no response headers within 90 s of sending it, or no data for 90 s after that. The limit is per request, so a request sent on a connection that sat idle still gets the full 90 s. A watch that fails this way is handled like any other watch error, so a stalled watch goes unnoticed for at most 90 s. If no list completes after that, the 60 s bound above applies: `/readyz` fails and the edge refuses with `store_stale` at most 150 s after the API server last sent anything. Until then a release or pod deletion can be missed, so a released allocation's open connection can stay up that long.

- A healthy watch is not silent for 90 s, because the Kubernetes API server sends a bookmark on each watch about once a minute. That rate is API server behaviour, not something the controller sets.
- With the API server's watch cache off (`--watch-cache=false`), there are no bookmarks. A watch that sees no change then fails after 90 s and starts again, and for the pool and pod caches that means a full list. Expect one extra list of each every 90 s on each replica. The replica stays Ready through these relists, but `buildkit_watch_errors_total` counts each one.
- The 90 s limit covers every request of the client, writes included. It counts silence, not duration, so a large list that keeps streaming is not cut. Allocation, reconcile, TokenReview and Lease calls give up earlier, after `kube.requestTimeout` (5 s). That key is in the controller's config file, which the chart does not expose, and the controller refuses a value of 90 s or more.

## Cache outages

Cache exports carry `ignore-error=true`, so a cache outage costs cache writes, not builds. A build that is importing from the cache when it fails can still fail.

### When the store fails

| Situation | What happens |
|---|---|
| The store is unreachable at start, or the bucket does not exist | The registry retries with a back-off from 1 s to 30 s and logs each failure at `warn`. `/readyz` reports `registry_store` not ready, so the Service has no endpoint and builds run uncached. `/healthz` stays healthy, so the pod is not restarted. |
| A bad URL or option at start | The process exits and names the key. |
| The store fails after start | A read or write answers `503` with `Retry-After: 5`, after the store client's own retries within 15 s. The volume answers the same for a disk error. |
| A HEAD of a blob or manifest | Answered from memory, so it works during an outage. |
| An upload or a manifest push fails | `503`. The upload is aborted, nothing enters the index, and the keys the push wrote are deleted later. |

Once the registry has been ready, it stays ready. During an outage after start the pod stays in the Service and answers `503`, so a one-replica cache does not turn an outage into refused connections. A long layer download cannot resume after a transient error once it has run for 15 s, so a build that imports from the cache when the store fails sees a truncated body, and that import step fails.

### When the cache is full

The registry answers `429 TOOMANYREQUESTS` when a push would take stored and uploading bytes past `cache.maxSize` plus `cache.maxUploadSize`, until the next garbage collection (every `cache.gcInterval`, 10 minutes). It also answers `429` when uploads in progress reach `cache.maxUploadSize` (half of it for one pool, a quarter for one worker), and, with `Retry-After: 1`, when too many manifest pushes or store part uploads run at once. The export is skipped and the build goes on. If it lasts, raise `cache.maxSize` and the volume with it (see [Capacity and scaling](capacity.md#cache-registry)).

### When the cache pod restarts

The registry is one pod with one volume or one store. Builds that start while it restarts run uncached. A running build that imported from it before the restart can fail when it fetches a layer it matched, because `ignore-error=true` covers only the export. A node drain moves the pod, so drain during a quiet period. The cache survives the restart, on its volume or in its store, and the pod is ready again once it has rebuilt its index (see [Build cache](../install/build-cache.md)).

To empty the cache on a volume, scale the StatefulSet `<fullname>-registry` to zero, delete the PVC `data-<fullname>-registry-0`, and scale it back to one. To empty it in a store, scale the StatefulSet to zero, delete every object under the URL's prefix with the provider's tools, and scale it back to one.

### Cache misses

A step that came from the cache shows as `CACHED` in the build log. When builds miss that should hit:

- Check that the build passes the cache flags (`cache-args`, `cache-from`, `cache-to`, or `$CACHE_ARGS`). A build without them runs uncached.
- Check the Action's cache line. `read only for this build` means the build cannot write, so the next build gets nothing new from it.
- A branch build reads its own branch cache first and the shared cache for what that lacks. A first build on a new base image misses either way.
- `buildkit_registry_denied_total{action="pull"}` above 0 means a worker asked for a cache its allocation may not read. `push` denials are normal for read-only builds.
- `buildkit_registry_gc_evicted_manifests_total` that grows all day means the budget is too small for the caches in use.

## Debug logging

Set the chart's `logLevel` to `debug`, or to `buildkit_controller=debug` for the controller's own code only. It reaches the pods as `LOG_LEVEL`, so the change rolls every replica, and each old replica drains for up to 24h5m by default:

```sh
helm upgrade <release> <chart> -n buildkit-system --reuse-values --set logLevel=debug
```

Debug logs show failed handshakes and connections closed at a cap. Set it back the same way when you are done. See [Observability](observability.md#logs) for the log format.
