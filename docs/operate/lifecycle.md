# Lifecycle and maintenance

<!-- BRIEF
Reader: operators.
Covers: rollouts and stopping a replica, node drains and autoscalers, leader election, CA rotation, abandoned
allocations, backup and recovery of the CA Secret.
Sources moved below: docs/operations.md:184-228 (Stopping a replica, CA rotation), :536-545 (Abandoned allocations).
Docs audit rows: docs/operations.md:202-204, docs/operations.md:208, :213, :216, SECURITY.md:24.
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from docs/operations.md:184-228. -->

## Stopping a replica

A replica that gets SIGTERM, from a rollout, an HPA scale-in, a node drain or a pod delete, does not cut a running build:

1. `/readyz` fails, so the replica leaves the Service endpoints.
2. If it leads, it stops the reconciler and releases the Lease at once. Another replica leads within a few seconds, whatever the drain takes.
3. `shutdown.delay` (5 s) after the signal, the API stops accepting connections. Requests already in flight finish. A queued allocation is a claim in the API server, not state in the replica, so it stays queued. Long polls on this replica return `202` at once, and the client's next poll reaches another replica and keeps its place.
4. The edge stops accepting connections and keeps the open ones until each ends on its own: the build finishes and the client releases the allocation, the allocation expires, the worker pod goes away, or the client certificate's `notAfter` passes. The Pod watch, revocation and certificate timers keep running until the last connection closes. Then the process exits.

With `shutdown.drainTimeout` unset (the default), the drain has no fixed budget. It is bounded by the longest a connection can live: the 24h `maxTTL` cap plus the 5-minute certificate margin, 24h5m. The chart sets `terminationGracePeriodSeconds` to `shutdown.delay` + 86700 s + 10 s, so Kubernetes does not kill a draining replica early. Set `shutdown.drainTimeout` to cap the drain instead, and the grace period becomes `shutdown.delay` + `shutdown.drainTimeout` + 10 s. The delay and the drain budget both count from the signal, and the drain ends at the signal time + `shutdown.delay` + the budget. A draining replica logs `edge draining` with its open connection count every minute.

With a cap, the edge cuts the connections still open 30 s before the drain ends (half the remaining time when the drain has under a minute left) and counts them as `buildkit_edge_revocations_total{reason="drain"}`. The replica then keeps serving `/metrics` until the cap, so one scrape sees the count. A second SIGTERM or SIGINT while the replica is stopping ends the process at once, which cuts every open build.

A replica whose component fails exits non-zero, so the kubelet restarts it, and it releases the Lease first. When the API, the edge, the certificate loader or the ops server failed, it exits at once, with no delay and no drain, which cuts the builds open through it. When other work failed, such as the leader's, it drains for at most 5 minutes.

A Deployment rollout does not wait for old replicas to finish draining: new replicas take traffic as soon as they are Ready, and the old ones exit when their last build ends. The same holds for HPA scale-in, so `autoscaling` is safe to enable. A terminating replica is not Ready, so the PodDisruptionBudget counts it as down and lets the next eviction wait for its replacement.

Node drains are bounded by whatever evicts the pod:

- `kubectl drain` waits for evicted pods to exit. Its `--timeout` (none by default) caps the wait, and on expiry it stops and leaves the node cordoned; the pod keeps draining.
- cluster-autoscaler caps the grace period of pods it evicts on scale-down at `--max-graceful-termination-sec`, 600 s by default. A build that runs longer through a replica on that node is cut. Raise the flag, or keep the controller on nodes it does not scale down (annotate the pods `cluster-autoscaler.kubernetes.io/safe-to-evict: "false"` with `podAnnotations`).
- Karpenter honours the pod's `terminationGracePeriodSeconds` when it drains a node, up to the NodePool's `terminationGracePeriod` when that is set.

## CA rotation

The controller creates its CAs on first start and stores them in the Secret `buildkit-controller-ca` in the release namespace. They are valid for 20 years. From 365 days before either CA expires, every pool shows `CAExpiringSoon=True`. Rotate during a quiet period, and before the last 25 hours of the CA's life: from then on the leader creates no worker pods, because each would be retired at once for its short certificate.

To rotate, delete the Secret.

```sh
kubectl -n buildkit-system delete secret buildkit-controller-ca
```

The leader creates a new one on its next pass. If the Secret is ever invalid (corrupted, expired, not made by the controller), the leader first copies its certificates, not its private keys, to `buildkit-controller-ca-replaced-<timestamp>` and then replaces it. The controller never deletes those copies.

What breaks:

- Every allocation in flight. Its pod was issued under the old internal CA, so the leader retires it and the edge closes its connections. Those builds fail and the job must retry.
- Clients that saved a copy of the CA bundle ConfigMap for a self-issued serving certificate must fetch the new one. Clients that trust a public CA are unaffected.
- `POST /v1/allocations` returns 503 `ca_unavailable` until the new CA loads on each replica. The Action and the curl recipe repeat the `POST` with the same key, backing off up to 30 seconds, until their budget runs out.

Several things recover on their own. Replicas reload the CA within the watch latency. Each worker pod carries its own serving certificate and Secret, issued when the pod is created, so nothing is reissued in place. The leader retires every free pod issued under the old CA (`buildkit_releases_total{reason="ca_replaced"}` counts the allocated ones it retires) and starts new ones. A request never gets a pod from the old CA, so it takes a new pod, or waits in the queue until one is Ready. Expect one reconcile pass plus one pod start. While old pods remain, pools show `Degraded=True/CAReplaced`. No pool status field gates new requests.

Worker, edge and serving certificates renew without any action. Editing only the labels or annotations of the CA Secret reissues nothing; the controller reissues certificates when a CA certificate changes.


<!-- Moved from docs/operations.md:536-545. -->

## Abandoned allocations

A CI job that is cancelled before it learns its allocation id cannot release it. The API stamps each claim with a `seen-at` annotation whenever its caller asks for it (`POST` or `GET`, at most every 15 seconds), and with `delivered` once it answers with the bound allocation. The leader deletes a claim that was never delivered and has not been asked for in 3 minutes, pending or bound, and then retires its worker. The log line is `deleted an abandoned claim`, and `buildkit_claim_reconciles_total{result="abandoned"}` counts them.

A job that got its allocation and then died without a `DELETE` would hold the worker until the TTL. To catch it, every replica stamps the claim with an `edge-seen-at` annotation while its edge holds a connection for the allocation, and once more after the connection closes, at most every 15 seconds like `seen-at`. The API stamps `delivered-at` when it delivers the allocation. The leader ends a delivered claim when the later of `delivered-at` and its last `edge-seen-at` is older than the pool's `scaling.idleTimeout` (10 minutes by default). A claim delivered before the upgrade that added the rule has no `delivered-at` and keeps its TTL. A claim delivered during that rollout whose edge connection runs on an old replica, which does not stamp, can be released after `idleTimeout`. For pools with long builds, raise `scaling.idleTimeout` for the length of that one rollout. A replica that holds a connection refreshes the stamp every 15 to 20 seconds, so a long build on an open connection keeps its worker for as long as it runs. The claim ends `Expired` with reason `Idle`, the API answers `404 not_found` for it, and the leader retires the worker. The log line is `released an idle allocation`, with the claim, pool, allocation id, pod, `idle_timeout` and `last_active` as fields. `buildkit_claim_reconciles_total{result="idle"}` counts the claims and `buildkit_releases_total{reason="allocation_idle"}` the workers.

The rule has a cost. A job that holds an allocation but opens no edge connection for longer than `idleTimeout`, for example a long test step between two builds, loses its worker. Its next build fails at the TLS handshake and the job gets a clean error. Raise `scaling.idleTimeout` on pools that run such jobs. The same field also sets how long a free pod above the floor lives.

`seen-at` and `edge-seen-at` are written with the clock of the replica that answered or proxied and compared with the clock of the leader. Keep the nodes' clocks synchronized (NTP or your cloud's time service) to well within a minute. A leader whose clock runs ahead by more than about a minute can delete the claim of a client that is still polling, which then sees `404 not_found` and fails its step, or release an allocation that went quiet a minute short of `idleTimeout`.

