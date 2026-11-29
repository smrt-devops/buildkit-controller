# Troubleshooting

<!-- BRIEF
Reader: operators on call and CI users with a failed build.
Covers: a symptom index first (pool not Ready, build queued forever, 503s, tunnel failures, cache misses), then pool
and claim conditions (link to reference/conditions-and-labels.md), API errors (link to reference/http-api.md),
Kubernetes API outages and stalled watches, cache outages, useful kubectl commands, debug logging.
Sources moved below: docs/operations.md:546-593 (Troubleshooting), :514-535 (Kubernetes API outages, Stalled
connections), :415-428 (When the store fails), :468-471 (When the cache pod restarts).
Docs audit rows: docs/operations.md:518 and :521 (claim_store), docs/operations.md:523, docs/operations.md:584,
docs/operations.md:412 and :531.
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from docs/operations.md:546-593. -->

## Troubleshooting

Start with the pool conditions.

```sh
kubectl get bkp -n ci <pool> -o jsonpath='{range .status.conditions[*]}{.type}={.status}/{.reason}: {.message}{"\n"}{end}'
```

| Condition and reason | Cause | Fix |
|---|---|---|
| `Ready=False/InvalidSpec` | The controller rejected the spec, for example an unknown `scaling.timeZone`, or an `allowCIDRs` entry it refuses ([Worker egress](../install/worker-security.md#worker-egress)). | Fix the field named in the message. |
| `Ready=False/TemplateConflict` | The template sets a key the controller owns, such as a reserved label, volume name, mount path, a CPU architecture that contradicts `platforms`, an annotation that changes the pod's network or runtime ([Who may write a pool](../install/authentication.md#who-may-write-a-pool)), or (with the cache registry on) a `buildkitdConfig` that is not valid TOML or sets `registry` to something other than a table. The controller's entry for the cache registry replaces any entry the pool set for that host. | Remove the fields named in the message. No pod is created while this is set. |
| `Ready=False/CAUnavailable` | No valid CA is loaded yet. | Check the leader's logs and the Secret. The leader repairs it by itself. |
| `Ready=False/SandboxPending` | The worker ServiceAccount or NetworkPolicy could not be applied, at creation or in the 5-minute re-apply. | Check the message and the pool namespace for admission webhooks that reject them. |
| `Degraded=True/PodCreateFailed` | Pod creation failed (quota, admission, API error). | `kubectl get events -n <ns>`, then fix quota or policy. The controller retries with backoff. |
| `Degraded=True/PodStartTimeout` | A pod that never became Ready was not Ready within `workers.startTimeout`. | Check scheduling, image pull and node resources. Raise `startTimeout` for slow image pulls. A free pod that was Ready and then stayed unready for `startTimeout` is replaced without `Degraded`. |
| `Degraded=True/PodFailed` | A pod ended in phase `Failed` or `Succeeded`. | Read the pod's logs. |
| `Degraded=True/UnknownIssuer` | An `oidc` rule names an issuer that is not in `auth.oidc`. | Match `issuer` to the Helm `auth.oidc[].url` byte for byte, or add the issuer. The rule never matches until you do. |
| `Degraded=True/HostNotPermitted` | Every known address of an `allowHosts` name is refused ([Named hosts](../install/worker-security.md#named-hosts)). The pool stays Ready. | Point the name at an allowed address, or have the operator list it in `workerNetwork.permittedHosts`. |
| `Degraded=True/UnresolvedHost` | An `allowHosts` name did not resolve in the leader's latest lookup. Its last known addresses stay in the policy. The pool stays Ready. | Check the name and the controller's DNS. It clears on the next lookup that succeeds, within 30 seconds. |
| `Degraded=True/SlotTaken` | A pod named `<pool>-<n>` exists that the pool does not own. | Delete or rename it. |
| `Degraded=True/CAReplaced` | The CA was replaced and old pods remain. | Clears when the old pods retire. |
| `CAExpiringSoon=True` | A CA expires within a year. | Rotate as described above. |

Errors the API returns to clients, and the usual cause:

- 401 `unauthenticated`. The token is invalid, expired, has the wrong audience, or comes from an issuer that is not configured. Check `buildkit_auth_total`. The refusal log is sampled at 10 lines a second, so count with the metric, not the log. Each line has a `detail` field with a fixed reason text and never token or claim data.
- 503 `upstream_error` with `Retry-After: 2` on authentication. A ServiceAccount token could not be reviewed: the API server timed out (`kube.requestTimeout`), throttled the controller (429), or the replica hit a review limit: 50 a second, `auth.serviceAccount.maxConcurrentReviews` in flight, or 4 in flight for one address. A sustained rate usually means a flood of SA-shaped tokens. Look at `buildkit_auth_total{method="serviceaccount",result="error"}`.
- 503 `upstream_error` with `Retry-After: 30` on authentication. The keys of an OIDC issuer could not be fetched. The message reads "token issuer keys unavailable". It also answers for a token signed with a key id the controller has not fetched yet, while a recent fetch holds the next one back. Check that the controller can reach the issuer's `jwksUrl` and look at `buildkit_jwks_fetch_total{result="error"}`. The Action and the curl recipe retry it.
- 503 `upstream_error` with `Retry-After: 2` on `POST` or `DELETE /v1/allocations/{id}`. The API server throttled the request (429 or 408), answered with a 5xx, or did not answer, so the controller does not know the outcome. Repeating either is safe (a `POST` with the same key finds the claim the first one made), so the Action and the curl recipe retry it. If the retries run out, they log a warning and the worker drains at the allocation's expiry.
- 404 `pool_not_found`. The pool does not exist, or no access rule matches the caller. The API never answers 403 for this, so pools cannot be probed.
- 503 `pool_exhausted`. The pool is at `scaling.max` and the claim was still pending when its queue timeout ran out (`QueueTimeout` on the claim). It carries `Retry-After: 5`. Raise `max`, or `queueTimeout`. On a `POST` it can also mean the caller already holds or waits for 256 claims of the pool, which the API logs as `allocation refused` with `result=pool_exhausted`.
- 202 `{"state": "pending"}` is not an error: the claim is queued. The client polls `GET /v1/allocations/{id}?wait=25s` with the returned id. Each answer carries the claim's `position` in the queue. `kubectl get bkc -n <release namespace>` shows the claim.
- 503 `pod_lost`. The worker pod of a bound allocation is gone. It is final for that id. Run the job again.
- 404 `not_found` on `GET` or `DELETE /v1/allocations/{id}`. The id is unknown, its claim finished and was cleaned up (10 minutes after it ended), or it belongs to another caller. The API does not tell these apart, so a leaked id says nothing about a live allocation. A claim that another replica created a moment ago is waited for up to 2 seconds.
- 503 `upstream_error` on `GET`, from a replica that has started to stop. The client's next poll reaches another replica.
- 400 `invalid_request`. The request is malformed, for example a `publicKey` over 1024 bytes.
- 503 `ca_unavailable`. No valid CA is loaded on that replica, for example while the CA Secret is being replaced. It also answers when the internal CA ends before the allocation would, because no worker certificate could outlive the allocation. It carries no `Retry-After`. The Action and the curl recipe repeat the `POST` with backoff until their budget runs out, then fail. Run the job again.

A client that cannot connect to the edge usually has a certificate problem. Check `buildkit_edge_connections_total` for `tls_error`, `bad_san` and `expired`, and set `--set logLevel=debug` on the chart to see handshake failures. The curl recipe can use `API_CA` to trust a self-issued certificate.

A build that stalls or times out in `docker buildx` with the default tunnel usually means the WebSocket never opened. The Action's forwarder writes one line per failed open (time, URL, HTTP status or error code) to a log file, and the post step prints it as the collapsed group "buildkit tunnel forwarder errors" at the end of the job. Read it first:

- 426 on `/v1/tunnel`. The request reached the controller as a plain request, not a WebSocket upgrade, so a gateway or proxy in front of it has no WebSocket support or drops the `Upgrade` headers. Use an implementation that passes upgrades (Envoy Gateway is the tested one), or set `edge.endpoint` to a `tcp://` address.
- 503 `not_ready`. The edge on that replica has no serving certificate yet, or it is stopping. Retry after the replica is ready; `kubectl get pods` and the readiness of the `edge_listener` check show which.
- A TLS error or a connection error code instead of a status. The Action does not trust the API's certificate (set `ca-cert`, or point `NODE_EXTRA_CA_CERTS` or `SSL_CERT_FILE` at the CA file), or the gateway is unreachable from the runner.
- No log lines and no tunnel traffic. Check `buildkit_edge_connections_total{transport="tunnel"}`: it counts the connections that came through `/v1/tunnel` and their outcomes (`tls_error`, `expired`, and the rest), while `transport="tcp"` counts the edge port. A build that shows only `tcp` is not tunnelling.


<!-- Moved from docs/operations.md:514-535. -->

## Kubernetes API outages

Each replica keeps in-memory caches of pools, pods and claims, fed by watches. When a watch fails, for example while the API server restarts, the replica keeps its last list and starts a new watch after 1, 2, 4, 8, 16 and then every 30 s. Each new watch lists everything again. An API server blip reaches every replica at once, so the replicas ride it out instead of all leaving the Service together.

- For 60 s after the first watch error the replica stays Ready and the edge keeps admitting new connections from the cache. Five retries fit in that window, so an outage of up to about 30 s shows only in `buildkit_watch_errors_total`.
- If no new list completes within 60 s, `/readyz` fails naming `pool_store` or `pod_store`, and the edge refuses new connections with `store_stale`. By then the cache may have missed too many changes to vouch for an allocation.
- The first completed list makes the replica Ready again and the edge admits again.
- Builds already connected keep their connections throughout. A release or pod deletion during the outage closes its connection once the cache catches up.
- At startup there is no grace: a replica is not Ready until both caches have listed once.

With several `watchNamespaces`, each namespace has its own watch, and one namespace that cannot be listed does not stop the others. A namespace that has failed for 30 s is left out of the cache. The claim watch does the same for each `claims.namespaces` entry, and the leader leaves the claims of a namespace it cannot list alone. The replica keeps the objects it last listed for it, logs a warning, sets `buildkit_watch_namespace_unlisted{kind,namespace}` to 1 and lists `pool_store/<namespace>` or `pod_store/<namespace>` as `degraded:` on `/readyz`, which still answers 200. Every replica sees the same failure, so failing readiness would empty the Service. When every namespace fails, the replica stops being Ready after 60 s. A later successful list clears the gauge and the line.

Inside the 60 s the cache can miss a release or a deletion. Workers are single-use, so that can only admit the client that already held the worker. Expiry is checked against the clock, so an expired allocation is refused anyway. If a deleted pod's IP now belongs to another pod, the connection fails at the upstream handshake, because each worker's serving certificate names its own pod and nonce.

### Stalled connections

A watch can also hang without failing, for example when the API server freezes or a load balancer drops the flow without closing it. The controller's Kubernetes client fails any request that receives nothing for 90 s: no response headers within 90 s of sending it, or no data for 90 s after that. The limit belongs to each request, so a request sent on a connection that sat idle still gets the full 90 s. A watch that fails this way is handled like any other watch error. A stalled watch therefore goes unnoticed for at most 90 s. If no list completes after that, the 60 s bound above applies, so `/readyz` fails and the edge refuses with `store_stale` at most 150 s after the API server last sent anything. Until then a release or pod deletion can be missed, so a released allocation's open connection can stay up that long.

- A healthy watch is never silent for 90 s. The API server sends a bookmark on every watch about once a minute, and 90 s leaves 30 s of margin.
- If the API server runs with the watch cache disabled (`--watch-cache=false`), there are no bookmarks. A watch that sees no change then fails after 90 s and starts again; for the Pool and Pod caches that means a full list, so expect one extra list of each every 90 s on each replica. The replica stays Ready through these relists, but `buildkit_watch_errors_total` counts each one.
- The timeout covers every request on the client: the Pool, Pod, Secret, Lease and claim watches, each namespace's watch when `watchNamespaces` lists several, and every write. It counts silence, not duration, so a large list that keeps streaming is not cut. Allocation, reconcile, TokenReview and Lease calls give up after `kube.requestTimeout`. The controller refuses a `kube.requestTimeout` of 90 s or more, because the 90 s limit would end those calls first and the setting would have no effect. The default is 5 s. The chart renders no `kube` key, so the default applies to a chart install. In practice the 90 s limit ends only stalled watches and lists, and calls that have no timeout of their own.


<!-- Moved from docs/operations.md:415-428. -->

#### When the store fails

| Situation | What happens |
|---|---|
| The store is unreachable at start, or the bucket does not exist | The registry retries with a back-off from 1 s to 30 s and logs each failure at `warn`. `/readyz` reports `registry_store` not ready, so the Service has no endpoint and builds run uncached. `/healthz` stays healthy, so the pod is not restarted. |
| A bad URL or option at start | The process exits and names the key. |
| The store fails after start | A GET or write answers `503` with `Retry-After: 5`, after the client's retries within 15 s. The volume answers the same for a disk error. |
| HEAD of a blob or manifest | Answered from memory, so it works during an outage. |
| An upload or a manifest push fails | `503`. The upload is aborted, nothing enters the index, and the keys the push wrote are deleted later. |

Exports carry `ignore-error=true`, so an outage costs cache writes, never a build. A build that is importing from the cache when the store fails can fail: a long layer download cannot resume after a transient error once it has run for 15 s, so the worker sees a truncated body and that import step fails. This is the same as a registry restart.

Readiness never clears once the registry is up. During an outage after start the pod stays in the Service and answers `503`, so a one-replica cache does not turn an outage into refused connections.


<!-- Moved from docs/operations.md:468-471. -->

### When the cache pod restarts

The registry is one pod, with one volume or one store. Builds that start while it restarts run uncached. A running build that imported from it before the restart can fail when it fetches a layer it matched, because `ignore-error=true` covers only the export. A node drain moves the pod, so drain during a quiet period. The cache survives the restart, on its volume or in its store, and the pod is ready again once it has rebuilt its index (see [Sizing a store](../install/build-cache.md#sizing-a-store)). To empty the cache on a volume, scale the StatefulSet to zero, delete the PVC `data-<fullname>-registry-0`, and scale it back to one. To empty it in a store, scale the StatefulSet to zero, delete every object under the URL's prefix with the provider's tools, and scale it back to one.

