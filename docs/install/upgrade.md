# Upgrade

<!-- BRIEF
Reader: platform engineers upgrading a release.
Covers:
- The generic procedure: read the changelog entry, apply crds/ first (from a checkout and from the OCI chart), then
  helm upgrade; what the CRD guard catches and what it does not (audit row below, high severity).
- Rollback, and the 24 h drain of running builds during a rollout.
- Per-version notes, newest first, each linking to its changelog entry: 0.5.0 (cache layout, volume and store switch),
  0.2.0 (claim queue).
Sources moved below: docs/operations.md:154-183 (Upgrades, From 0.1.0 to 0.2.0). CHANGELOG.md "Upgrading from" sections.
Docs audit rows: docs/operations.md:156 (CRD guard only catches pre-0.2.0 CRDs), docs/operations.md:165 and :178,
docs/operations.md:177, docs/operations.md:29 and :177.
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from docs/operations.md:154-183. -->

## Upgrades

- Upgrade with `helm upgrade`. The Deployment rolls one replica at a time and the PodDisruptionBudget keeps one replica up. Running builds survive it: see [Stopping a replica](../operate/lifecycle.md#stopping-a-replica).
- Helm installs both CRDs (`crds/`) on first install only and never upgrades them. When a release changes `crds/`, apply them yourself before `helm upgrade` with `kubectl apply --server-side --force-conflicts -f helm/buildkit-controller/crds/`. `--force-conflicts` takes over the fields that Helm wrote at install. `helm upgrade` fails while a CRD in the cluster is older than the chart.
- Install the chart from the release, or from a checkout of the release tag. The chart's `appVersion` picks the image, so a checkout of another commit can run an image that does not match its config.
- A change to a pool's template changes its pod template hash. The reconciler retires free pods with the old hash and starts new ones. Allocated pods run to the end of their allocation.
- A config change restarts the controller. No pool state is lost, because state lives in pods and pool status.

### From 0.1.0 to 0.2.0

0.2.0 replaces the per-replica queues with the claim queue and replaces both cache layers with the built-in cache registry. The upgrade removes things, so go in this order.

1. Update the clients first, then the controller, and keep the window short. The 0.2.0 Action and `buildkit-allocate.sh` follow a `202` by polling. Against a controller that does not report `queueTimeoutSeconds` in `GET /v1/pools`, which is v0.1.0, their `POST` waits for the whole remaining budget (the queue timeout plus 60 seconds), because v0.1.0 holds the `POST` open through the queue wait and the pod start. So a slow allocation still completes. They also repeat a `POST` whose answer was lost. v0.1.0 does not name the allocation after the key, so such a repeat makes a second allocation, which ends at its TTL. A client from before 0.2.0 against a 0.2.0 controller does not understand a `202`: it fails its step when an allocation queues for more than about 20 seconds, and the claim it created stays queued or bound until its TTL, because the client never learned the id. Warm-pod allocations answer `201` in one round trip for both, so old clients work until the first queued request. Set a short `queue-timeout` on old clients during the window if you cannot update them first.
2. Edit your pools. The `local` and `registry` blocks under `spec.workers.cache` no longer exist. Delete them. What remains under `spec.workers.cache` is `scope`, `writers` and `maxSize`. `sizeLimit` moved to `spec.workers.stateSizeLimit`, because it sizes the buildkitd state, not the cache. The new CRD does not know the old fields. The API server prunes them, with a warning, from an apply that still has them, and kubectl's strict field validation (recent versions) refuses the apply.
3. Move any pool in the controller's namespace to a namespace of its own. The controller refuses to start when `watchNamespaces` lists its own namespace, and otherwise does not watch pools there, so such a pool gets no pods and no status. Then check your other pools against the new refusals. Each refused pool reports `Ready=False` and gets no new pods, so find them before the upgrade with `kubectl get bkp -A -o yaml`:
   - an `allowCIDRs` entry that overlaps a protected, cluster or extra denied range (`InvalidSpec`), and, while `workerNetwork.clusterCIDRs` holds no range of its family, an IPv6 entry or a private IPv4 entry. Narrow the entry, list the cluster's ranges in `clusterCIDRs`, or permit it in `workerNetwork.permittedCIDRs` (see [Worker egress](worker-security.md#worker-egress)). The NetworkPolicy loses refused ranges at once, also for builds already running;
   - a template annotation that Multus, Calico, Cilium, OVN, Kata or CRI-O reads (`TemplateConflict`): remove it.
4. Edit your Helm values. `cacheDefaults` and the `cache` key of a `pools` item are gone, and the chart rejects them. The new top-level `cache` block configures the registry (see [Sizing](../operate/capacity.md#sizing)). `claims.enabled` is gone: a non-empty `claims.namespaces` turns on in-cluster claims, so delete the flag. `watchNamespace` is gone: write `watchNamespaces: [<namespace>]` instead. Neither `watchNamespaces` nor `claims.namespaces` may hold the release namespace.
5. Apply both CRDs yourself, because Helm does not upgrade `crds/`: `kubectl apply --server-side --force-conflicts -f helm/buildkit-controller/crds/`. The claim CRD now lives in `crds/` as well. If v0.1.0 installed it as a chart template (`claims.enabled: true`), its `helm.sh/resource-policy: keep` annotation stops `helm upgrade` from deleting it, and every claim with it.
6. Run `helm upgrade`. The chart now installs a `<fullname>-registry` StatefulSet, Service, NetworkPolicy and ServiceAccount, and a 60Gi PVC for the cache. Check that the cluster has a default StorageClass, or set `cache.persistence.storageClass`. Set `cache.enabled: false` to run without a cache.

What happens next:

- The pool template hash changes (workers lose their volumes, drop `NET_RAW`, gain the registry entry in `buildkitd.toml` and new probe timings). The reconciler retires each pool's free pods once and starts new ones. Allocated pods run to the end of their allocation.
- The leader deletes the cache volumes of v0.1.0 once, at the start of its first term. It lists PVCs labelled `app.kubernetes.io/name=buildkit-cache` and `app.kubernetes.io/managed-by=buildkit-controller` in the watched namespaces, deletes each, and logs `deleted a cache volume of v0.1.0` with the namespace and name. It keeps a labelled PVC that a controller other than a `BuildKitPool` holds, such as a StatefulSet. If a list or delete fails, it tries again on the next term. The controller's RBAC on `persistentvolumeclaims` is only `list` and `delete` for this, and the sweep and that grant are removed in the release after 0.2.0. Those caches were per slot and cannot move into the registry, so the first builds after the upgrade run cold. If your StorageClass has `reclaimPolicy: Retain`, the PersistentVolumes stay behind; delete them yourself.
- Allocations in flight keep working. An allocation that v0.1.0 made through the API has no claim. Releasing it with `DELETE /v1/allocations/{id}` still retires its pod when the caller owns it, and otherwise it ends at its TTL. A v0.1.0 in-cluster claim's worker is retired by the leader's tidy pass once the claim is gone or ended.
- Owners changed (see [Allocation owner](../explanation/security-model.md#allocation-owner)). An OIDC owner now includes the token's run claims, `%` and `#` in the issuer and `sub` are percent-encoded, and a ServiceAccount owner includes the pod of a pod-bound token. A release of an allocation made before the upgrade then answers `404`, which the Action and the script count as released, and the worker is freed at the allocation's expiry. To avoid holding workers, upgrade while few builds are running.
- The cache writers changed. Without `spec.workers.cache.writers`, a GitHub Actions build writes only from a protected ref, and `merge_group` builds no longer write. A pool whose builds should keep writing from other refs needs `writers` rules (see [Cache trust](build-cache.md#cache-trust)).
- Metrics changed. See the list under [Observability](../operate/observability.md#observability) and the [changelog](../../CHANGELOG.md).

