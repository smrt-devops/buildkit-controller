# Lifecycle and maintenance

This page covers the day-two work on a running install: rollouts and node drains, leader election, CA rotation and backup, and how the controller cleans up allocations that their jobs abandoned. Names below use the default naming, where `<fullname>` is `buildkit-controller`, and the release namespace `buildkit-system`.

## Stopping a replica

A replica that gets `SIGTERM`, from a rollout, an HPA scale-in, a node drain or a pod delete, does not cut a running build. It stops in this order:

1. `/readyz` fails, so the replica leaves the Service endpoints.
2. If it leads, it stops the reconciler, waits `kube.requestTimeout` (5 s) so that no write it already sent can land after the next leader's, and releases the Lease. Another replica leads within a few seconds, however long the drain takes.
3. `shutdown.delay` (5 s) after the signal, the API stops accepting connections. Requests in flight finish. A queued allocation is a claim in the Kubernetes API, not state in the replica, so it stays queued. A long poll on this replica returns `202` at once, and the client's next poll reaches another replica and keeps its place.
4. The edge stops accepting connections and keeps the open ones until each ends on its own: the build finishes and the client releases the allocation, the allocation expires, the worker pod goes away, or the client certificate's `notAfter` passes. Then the process exits.

With `shutdown.drainTimeout` unset (the default), the drain has no fixed budget. It is bounded by the longest a connection can live, 24h5m: the 24 hour `maxTTL` cap plus 5 minutes of headroom. The chart sets `terminationGracePeriodSeconds` to `shutdown.delay` + 86700 s + 10 s, so Kubernetes does not kill a draining replica early. Set `shutdown.drainTimeout` to cap the drain, and the grace period becomes `shutdown.delay` + `shutdown.drainTimeout` + 10 s. A draining replica logs `edge draining` with its count of open connections every minute.

With a cap, the edge cuts the connections still open 30 s before the drain ends, or at half the time left when less than a minute remains, and counts them in `buildkit_edge_revocations_total{reason="drain"}`. The replica keeps serving `/metrics` until the cap, so one scrape sees the count. A second `SIGTERM` or `SIGINT` ends the process at once and cuts every open build.

A replica whose component fails exits non-zero, after it releases the Lease, and the kubelet restarts it. When the API, the edge, the certificate loader or the ops server failed, it exits at once, with no delay and no drain, which cuts the builds open through it. When other work failed, such as the leader's, it drains for at most 5 minutes.

### Rollouts and autoscaling

A Deployment rollout does not wait for old replicas to finish draining. New replicas take traffic as soon as they are Ready, and the old ones exit when their last build ends. HPA scale-in works the same way, so `autoscaling` is safe to turn on. A terminating replica is not Ready, so the PodDisruptionBudget counts it as down and makes the next eviction wait for its replacement.

> [!WARNING]
> Because the grace period is about 24 hours by default, `helm upgrade --wait` and anything else that waits for old pods to go away can wait that long while a build runs. Set `shutdown.drainTimeout` if your tooling cannot wait.

### Node drains and autoscalers

A node drain is bounded by whatever evicts the pod:

- `kubectl drain` waits for evicted pods to exit. Its `--timeout` (none by default) caps the wait, and when it runs out, `kubectl drain` stops and leaves the node cordoned while the pod keeps draining. See the [kubectl drain reference](https://kubernetes.io/docs/reference/kubectl/generated/kubectl_drain/).
- cluster-autoscaler caps the grace period of the pods it evicts on scale-down at `--max-graceful-termination-sec`, 600 s by default ([cluster-autoscaler FAQ](https://github.com/kubernetes/autoscaler/blob/master/cluster-autoscaler/FAQ.md)). A build that runs longer through a replica on that node is cut. Raise the flag, or keep the controller on nodes the autoscaler does not remove by setting `podAnnotations: {cluster-autoscaler.kubernetes.io/safe-to-evict: "false"}`.
- Karpenter honours the pod's `terminationGracePeriodSeconds` when it drains a node, up to the NodePool's `terminationGracePeriod` when that is set ([Karpenter disruption](https://karpenter.sh/docs/concepts/disruption/)).

Worker pods are not drained this way. An evicted worker ends its allocation: the build fails, and the claim ends `Lost` with reason `WorkerLost`. Drain worker nodes during a quiet period, or cordon them and wait for their allocations to end.

## Leader election

One replica leads at a time. It runs the reconciler and binds claims to workers. Every replica serves the API and the edge. The leader holds the Lease `<fullname>-leader` in the release namespace. To see which pod it is:

```sh
kubectl -n buildkit-system get lease buildkit-controller-leader -o jsonpath='{.spec.holderIdentity}{"\n"}'
```

A stopping leader releases the Lease once its last API call has timed out, after `kube.requestTimeout` (5 s). A leader that dies without releasing it is replaced once the Lease runs out, after `leaderElection.leaseDuration` (15 s). A fresh install, or a cluster whose Lease was deleted, also gets its first leader only after 15 s, so a replica that never saw the holder cannot overlap a live leader. While no replica leads, the API still answers and running builds continue, but no claim binds, no pool scales and no worker is released. `buildkit_leader` summed over replicas shows it, and the `BuildKitNoLeader` alert fires after 2 minutes (see [Observability](observability.md#alert-rules)).

## CA rotation

The controller creates two CAs on its first start and stores them in the Secret `<fullname>-ca` in the release namespace: the client CA, which signs allocation certificates and self-issued serving certificates, and the internal CA, which signs the workers' certificates. They are valid for 20 years. From 365 days before either expires, every pool shows `CAExpiringSoon=True`. [Conditions, labels and timers](../reference/conditions-and-labels.md#certificate-lifetimes-and-timers) has every certificate's lifetime.

Rotate during a quiet period, and before the last 25 hours of a CA's life: from then on the leader creates no worker pods, because each would be retired at once for its short certificate. To rotate, delete the Secret:

```sh
kubectl -n buildkit-system delete secret buildkit-controller-ca
```

The leader creates a new one on its next pass. If the Secret is ever invalid (corrupted, expired, or not made by the controller), the leader first copies its certificates, without the private keys, to `<fullname>-ca-replaced-<timestamp>`, then replaces it. The controller never deletes those copies. Delete them yourself once you no longer need them.

What breaks:

- Every allocation in flight. Its worker was issued under the old internal CA, so the leader retires it and the edge closes its connections. Those builds fail and their jobs must run again.
- Clients that saved a copy of the CA bundle ConfigMap `<fullname>-ca-bundle`, such as a `BK_CA` variable for the Action, must fetch the new one when the API or the edge serves a self-issued certificate. Clients that trust a public CA are not affected.
- `POST /v1/allocations` answers `503 ca_unavailable` on each replica until it loads the new CA. The Action and the curl recipe retry with backoff until their budget runs out.

The rest recovers on its own. Replicas load the new CA as soon as their watch sees it. Each worker pod carries its own serving certificate, issued when the pod was created, so nothing is reissued in place. The leader retires every free pod issued under the old CA and starts new ones, and `buildkit_releases_total{reason="ca_replaced"}` counts the allocated ones it retires. A request never gets a pod from the old CA: it takes a new pod, or waits in the queue until one is Ready. Expect one reconcile pass plus one pod start. While old pods remain, pools show `Degraded=True/CAReplaced`.

Worker, edge and serving certificates renew without any action. Editing only the labels or annotations of the CA Secret reissues nothing: the controller reissues certificates only when a CA certificate changes.

## Backing up the CA

The Secret `<fullname>-ca` is the only state the controller keeps outside its claims and pools. Its data holds both CA certificates and keys and a `generated-by` marker. Losing it is a rotation: every running build fails, and every client that pinned the CA bundle must fetch a new one. Back it up with the rest of your cluster secrets, and keep the copy as secret as the original, since its keys sign every allocation and worker certificate:

```sh
kubectl -n buildkit-system get secret buildkit-controller-ca -o yaml > buildkit-controller-ca.yaml
```

To restore it into a new cluster or after the namespace was deleted, remove `metadata.uid`, `metadata.resourceVersion` and `metadata.creationTimestamp` from the copy, then apply it before you install the chart, or delete the Secret the controller created and apply the copy at once. Keep every data key: a Secret without the `generated-by` marker counts as foreign, and the leader replaces it with a new CA.

## Abandoned allocations

Two rules end allocations whose jobs went away without a `DELETE`.

A CI job that is cancelled before it learns its allocation id cannot release it. The API stamps each claim with a `seen-at` annotation whenever its caller asks for it (`POST` or `GET`, at most every 15 seconds), and with `delivered` once it answers with the bound allocation. The leader deletes a claim that was never delivered and has not been asked for in 3 minutes, pending or bound, and then retires its worker. The log line is `deleted an abandoned claim`, and `buildkit_claim_reconciles_total{result="abandoned"}` counts them.

A job that got its allocation and then died would hold the worker until the TTL. To catch it, the leader ends idle allocations. Every replica stamps the claim with `edge-seen-at` while its edge holds a connection for the allocation, and once more after the connection closes, at most every 15 seconds. The API stamps `delivered-at` when it delivers the allocation. The leader ends a delivered claim when the later of `delivered-at` and its last `edge-seen-at` is older than the pool's `scaling.idleTimeout` (10 minutes by default). A replica that holds a connection refreshes the stamp every 15 to 20 seconds, so a long build on an open connection keeps its worker for as long as it runs. The claim ends `Expired` with reason `Idle`, the API answers `404 not_found` for it, and the leader retires the worker. The log line is `released an idle allocation`, with the claim, pool, allocation id, pod, `idle_timeout` and `last_active` as fields. `buildkit_claim_reconciles_total{result="idle"}` counts the claims and `buildkit_releases_total{reason="allocation_idle"}` the workers.

The idle rule has a cost. A job that holds an allocation but opens no edge connection for longer than `idleTimeout`, for example during a long test step between two builds, loses its worker. Its next build fails at the TLS handshake. Raise `scaling.idleTimeout` on pools that run such jobs. The same field also sets how long a free pod above the floor lives. The rule applies only to allocations made through the API: in-cluster claims carry no `delivered-at`.

Both rules compare a stamp written with the clock of one replica against the clock of the leader. Keep the nodes' clocks synchronized, with NTP or your cloud's time service, to well within a minute. A leader whose clock runs more than about a minute ahead can delete the claim of a client that is still polling, which then sees `404 not_found` and fails its step, or release an allocation that went quiet a minute short of `idleTimeout`.

To release an allocation by hand, delete its claim. CI claims live in the release namespace and are named after the allocation id:

```sh
kubectl -n buildkit-system delete bkc <allocation id>
```
