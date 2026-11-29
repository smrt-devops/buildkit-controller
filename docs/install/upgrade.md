# Upgrade

## Upgrades

Upgrade one release at a time, and read the [changelog](../project/changelog.md) entry and the notes below for each release you cross.

### Procedure

1. Read the version's notes under [Per-version notes](#per-version-notes).
2. Apply the new CRDs. Helm installs `crds/` on the first install only and never upgrades them:

   ```sh
   # From the OCI chart
   helm show crds oci://ghcr.io/smrt-devops/charts/buildkit-controller --version 0.5.0 \
     | kubectl apply --server-side --force-conflicts -f -

   # From a checkout of the release tag
   kubectl apply --server-side --force-conflicts -f helm/buildkit-controller/crds/
   ```

   `--force-conflicts` takes over the fields that Helm wrote at the first install.
3. Upgrade the release with the same values file:

   ```sh
   helm upgrade bk oci://ghcr.io/smrt-devops/charts/buildkit-controller --version 0.5.0 \
     -n buildkit-system -f values.yaml
   ```

Install the chart from the release, or from a checkout of the release tag. The chart's `appVersion` picks the image, so a checkout of another commit can run an image that does not match its config.

> [!WARNING]
> Always apply the CRDs first. If the cluster keeps an older CRD, the API server silently drops the fields that the older schema lacks. A pool can then lose the `exclude` lists of its access rules and admit callers its rules were meant to refuse.

### The CRD guard

When `helm upgrade` or `helm install` runs against a cluster that already has the CRDs, the chart reads them and fails if either is older than the chart. The error names the `kubectl apply` command above. The chart probes the fields each CRD gained after its first release, the newest last:

- `BuildKitPool`: `exclude` in access rules and in cache writers, and `spec.network.egress.allowHosts`, all from 0.4.0;
- `BuildKitClaim`: `spec.publicKey`, from 0.2.0.

So the chart on `main` refuses any CRD older than 0.4.0. The 0.5.0 chart probes only the 0.2.0 fields, so with it a 0.2.0 or 0.3.0 CRD passes the check.

The guard does not catch everything:

- It checks for fields, not for the whole schema. A newer CRD that changes only validation or descriptions passes.
- `helm template`, Argo CD and Flux render without reading the cluster, so they skip the check. See [GitOps and air-gapped installs](gitops-and-air-gapped.md).

Apply the CRDs on every upgrade, whatever the guard says.

### What happens during an upgrade

- The Deployment rolls one replica at a time, and the PodDisruptionBudget keeps one replica up. A stopping replica stops taking new connections and keeps serving the open ones until their builds end. By default it may wait 24 hours 5 minutes: the termination grace period is `shutdown.delay` plus `shutdown.drainTimeout` (or 86700 s when unset) plus 10 s, which is 86715 s. A rollout, or a node drain, takes as long as the longest build on the old replicas. Set `shutdown.drainTimeout` to cap it. See [Stopping a replica](../operate/lifecycle.md#stopping-a-replica).
- Any change to the rendered config rolls the pods, as does a change of `logLevel` or `logFormat`. No pool state is lost: the state lives in pods, claims and pool status.
- A change to a pool's template changes its pod template hash. The controller retires free pods with the old hash and starts new ones. Allocated pods run to the end of their allocation.
- The cache registry is one replica. While it restarts, builds run uncached.

## Rollback

Roll the release back with Helm:

```sh
helm history bk -n buildkit-system
helm rollback bk <revision> -n buildkit-system
```

Helm does not roll the CRDs back, and you should not either: an older controller works with newer CRDs. It ignores the fields it does not know, though. Before you roll back across a release that added a field your pools use, check what the older controller does without it. For example, a controller before 0.4.0 ignores `exclude`, so a rule with `exclude` admits the callers it was meant to refuse.

Some releases need extra steps to roll back. They are in the notes below, such as the registry volume for 0.5.0.

## Per-version notes

Newest first. Each section lists what to do and what changes. The full list of changes is in the [changelog](../project/changelog.md).

### Unreleased

These notes apply to the next release, from `main`.

- Apply the CRDs first. The CRD guard now refuses any CRD older than 0.4.0.
- GitLab allocation owners now include `pipeline_id`, so one pipeline cannot release another's allocation. GitLab allocations made before the upgrade end at their TTL.
- `pull_request_target`, `issue_comment`, `workflow_run`, `deployment` and `deployment_status` runs on a base branch no longer get a writable branch cache. They read the cache only.
- The allocation API no longer answers `403`. Another caller's allocation answers `404 not_found`. The metrics `result` label for these is `not_found`. Update alerts or scripts that match on `403`.
- One owner may hold at most 256 open claims in a pool. A request over that gets `503 pool_exhausted`.
- TokenReviews are limited to 5 a second per client address. Behind a Gateway without PROXY protocol every caller shares one address; raise or zero `auth.serviceAccount.maxReviewsPerIp` (0 turns off this limit too) or turn on PROXY protocol.
- The cache registry answers a commit with `429` when stored and uploading bytes would pass `cache.maxSize` plus `cache.maxUploadSize`, until the next collection. See [Build cache](build-cache.md).
- The controller's `buildkitd.toml` entry for the cache registry host now replaces a pool's entry for that host instead of merging into it.
- A fresh install, or a cluster whose Lease was deleted, gets its first leader after one `leaseDuration` (15 s).

### 0.5.0

See the [0.5.0 changelog](../project/changelog.md#050).

- The cache registry has a new layout, so the cache starts cold. On its first start the registry deletes the 0.4 files on its volume and frees their space.
- To roll back to 0.4 on the same volume, delete the registry PVC (`data-<fullname>-registry-0`) first: 0.4 cannot read the 0.5 layout.
- `cache.store.url` can keep the cache in an object store. Moving a release between the volume and a store, either way, makes `helm upgrade` fail until you delete the registry StatefulSet with `--cascade=orphan`. The steps are in [Moving between the volume and a store](build-cache.md#moving-between-the-volume-and-a-store).
- The ServiceMonitor now selects the registry metrics port too. Remove any scrape of the registry Service you added by hand.
- If you run the `registry` role yourself, replace `--data-dir` or `BUILDKIT_CACHE_DATA_DIR=<dir>` with `BUILDKIT_CACHE_STORE_URL=file://<dir>`. `--max-size` now defaults to 40Gi, not 50Gi.
- The registry pod no longer exports the controller-only metric families, such as `buildkit_leader` and `buildkit_ca_valid`.

### 0.4.0

See the [0.4.0 changelog](../project/changelog.md#040).

- Apply the CRDs first. 0.4.0 adds `exclude` to access rules and cache writers, and `allowHosts` to egress.
- The tunnel becomes the default: with `edge.endpoint` empty, builds run inside a WebSocket on the API route. An install that sets a `tcp://` `edge.endpoint` keeps working unchanged.
- The tunnel needs Action v0.4.0 or later. Upgrade the Action before you drop `edge.endpoint` on an install that clients already use. The curl recipe still needs a `tcp://` endpoint.
- The default controller memory limit is 1536Mi. An install that overrides `resources.limits.memory` keeps its limit, and must raise it or lower `edge.maxConnections` and `edge.maxHandshakes`.
- OIDC builds with a `ref` claim that used to read the cache without writing now write a branch cache, which counts against the pool's `spec.workers.cache.maxSize`.

### 0.3.0

See the [0.3.0 changelog](../project/changelog.md#030).

- The leader releases a delivered allocation that has had no edge connection for `scaling.idleTimeout` (10 minutes by default). A job that holds an allocation with no build running for longer, such as a long test step between two builds, loses its worker. Raise `scaling.idleTimeout` for such pools.

### From 0.1.0 to 0.2.0

0.2.0 replaces the per-replica queues with the claim queue, and both cache layers with the built-in cache registry. See the [0.2.0 changelog](../project/changelog.md#020), which also describes how 0.1.0 clients behave against it. The upgrade removes things, so go in this order.

1. Update the clients first, then the controller, and keep the window short. A client from before 0.2.0 does not understand a `202`. It fails its step when an allocation queues for more than about 20 seconds, and the claim it created stays until its TTL. Set a short `queue-timeout` on old clients if you cannot update them first.
2. Edit your pools. The `local` and `registry` blocks under `spec.workers.cache` no longer exist; delete them. `spec.workers.cache` keeps `scope`, `writers` and `maxSize`. `sizeLimit` moved to `spec.workers.stateSizeLimit`, because it sizes the buildkitd state, not the cache. The API server prunes the old fields from an apply, with a warning, and kubectl's strict field validation refuses it.
3. Move any pool in the controller's namespace to a namespace of its own: the controller does not watch pools there. Then check your other pools for the new refusals, with `kubectl get bkp -A -o yaml`. Each refused pool reports `Ready=False` and gets no new pods:
   - an `allowCIDRs` entry that overlaps a protected, cluster or extra denied range (`InvalidSpec`), and, while `workerNetwork.clusterCIDRs` holds no range of its family, an IPv6 entry or a private IPv4 entry. See [Worker egress](worker-security.md#worker-egress);
   - a template annotation that Multus, Calico, Cilium, OVN, Kata or CRI-O reads (`TemplateConflict`). Remove it.
4. Edit your Helm values. `cacheDefaults` and the `cache` key of a `pools` item are gone, and the chart refuses them. The top-level `cache` block configures the registry. `claims.enabled` is gone: a non-empty `claims.namespaces` turns on in-cluster claims. `watchNamespace` is gone: write `watchNamespaces: [<namespace>]`. Neither list may hold the release namespace.
5. Apply both CRDs. The claim CRD now lives in `crds/` too. If 0.1.0 installed it as a chart template (`claims.enabled: true`), its `helm.sh/resource-policy: keep` annotation stops `helm upgrade` from deleting it and every claim with it.
6. Run `helm upgrade`. The chart now installs the `<fullname>-registry` StatefulSet with a 60Gi PVC. Check that the cluster has a default StorageClass, or set `cache.persistence.storageClass`, or set `cache.enabled: false`.

What happens next:

- Every pool's template hash changes. The controller retires each pool's free pods once and starts new ones. Allocated pods run to the end of their allocation.
- At its first leadership term, each controller process deletes the 0.1.0 cache volumes: PVCs labelled `app.kubernetes.io/name=buildkit-cache` and `app.kubernetes.io/managed-by=buildkit-controller` in the watched namespaces. It logs `deleted a cache volume of v0.1.0` for each, and keeps a labelled PVC that another controller, such as a StatefulSet, owns. The chart still grants `list` and `delete` on PVCs for this. The first builds after the upgrade run cold. With a StorageClass whose `reclaimPolicy` is `Retain`, delete the PersistentVolumes yourself.
- Allocation owners changed (see [Allocation owner](../explanation/security-model.md#allocation-owner)). Releasing an allocation made before the upgrade answers `404`, which the Action and the script count as released, and the worker is freed at the allocation's expiry. Upgrade while few builds run.
- Without `spec.workers.cache.writers`, a GitHub Actions build writes the shared cache only from a protected ref, and `merge_group` builds no longer write. See [Cache trust](build-cache.md#cache-trust).
- Metrics changed. See [Observability](../operate/observability.md#observability).
