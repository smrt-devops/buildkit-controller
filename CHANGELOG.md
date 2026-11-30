# Changelog

All notable changes are listed here, newest first.

## Unreleased

Nothing yet.

## 0.7.1

### Fixed

- Controller JSON logs carry plain values. Lists such as a pass's `actions` are comma-joined strings, names and outcomes no longer show Rust Debug syntax such as `Some("x")`, and the pass line reports `requeue_ms` as a number in place of `requeue_s`, left out for deadlines more than 30 days away.
- The troubleshooting page explains the `BackendTLSPolicy` errors a gateway logs for a few seconds after a fresh install, until the controller writes the `<fullname>-ca-bundle` ConfigMap.

## 0.7.0

### Security

- The controller no longer has `get` on Secrets in `claims.namespaces`. The Role there grants `create` and `delete` only. Each claim records the uid of the Secret the controller created for it in the new `status.secretUid`, and the controller deletes only that Secret, by uid. A Secret of the claim's name that it did not create is never deleted: the claim waits `SecretConflict` for up to 30 s, then fails. A tenant can write annotations on its claim, so none is trusted for a delete. The CRD gains a status field, so apply the CRDs on upgrade as usual. With an older CRD the controller deletes no claim Secrets, and they go with their claims. A claim bound by 0.6.0 has no recorded uid and is treated the same way.
- A claim queued for a pool that is deleted and created again under the same name no longer binds to the new pool. The API records the pool's uid on each claim (annotation `buildkit.smrt-devops.net/pool-uid`), and a claim whose pool now has another uid fails with `PoolNotFound`. Whoever can write a claim can forge the annotation, which only fails that claim.
- The workers of one pool may hold at most half of the registry's upload slots (512) and half of its upload bytes, so one pool can no longer starve the others. The per-owner caps are unchanged.
- An upload that has received bytes and then sees no request for 2 minutes is deleted, and its space is given back, instead of being held for up to an hour. A request that finds the upload space full first deletes such idle uploads and tries once more.
- A manifest `PUT` that copies manifests from the shared cache into a branch writes their records a bounded number at a time (32), not all at once, so an image index with many children cannot start an unbounded number of store writes.

### Changed

- When the whole cache store is over `cache.maxSize`, garbage collection evicts branch caches first, oldest first, and evicts shared caches only once no branch cache is left in the room. One pool's branch builds can no longer evict another pool's shared caches. The pool's own `cache.maxSize` bound is unchanged. A manifest record of a branch cache has a new `branch` line, so an older binary drops branch caches it reads. Branch manifests written before the upgrade rank as shared until they are pushed again.
- The release verification commands (`cosign verify-attestation`, `gh attestation verify`) bind the signature to a push of a tag by `release.yml` (`--certificate-github-workflow-trigger push`, `--certificate-github-workflow-ref refs/tags/<tag>`, `--signer-workflow` and `--source-ref`). `SECURITY.md` and the install guide state that the tag ruleset protects releases and that a release tag must be an ancestor of `main`.

### Fixed

- A cold start of a `min: 0` pool no longer starts a second worker for one claim. A claim that a live allocated pod already names no longer counts as waiting.
- A stopping leader waits `min(kube.requestTimeout, leaderElection.fenceMargin)` before it releases the Lease, so a write it had already sent cannot land after the next leader starts. The wait counts inside `shutdown.delay`.
- A branch image index over manifests of the shared cache now copies those manifests into the branch, so the branch's tree stays complete after the shared cache evicts them.
- The Action no longer retries a TLS certificate verification error. It fails at once and says to set `ca-cert` or `NODE_EXTRA_CA_CERTS`.
- The documentation's version picker orders releases by semver and leaves out a release candidate once its final release exists.

## 0.6.0

### Security

- The leader no longer creates workers for a pool in the controller's own namespace. Its pool watch now leaves that namespace out, as the shared pool store already did, so a pool written there cannot mount the CA Secret.
- `helm upgrade` refuses any CRD older than 0.4.0, not only one older than 0.2.0. Before, a 0.3.0 CRD passed the check, and the API server silently dropped newer fields such as an access rule's `exclude`, so a pool could admit repositories its rules excluded. `cargo xtask helm-test` fails when a CRD gains a field the check does not probe.
- TokenReview starts are limited to 5 a second per client address (IPv6 grouped by /56), a tenth of the global 50 a second, so one address sending forged service-account tokens can no longer take the whole budget. `maxReviewsPerIp: 0` turns this off with the in-flight cap.
- One owner may hold at most 256 open claims in a pool, GitHub's matrix job limit. A `POST` over it gets `503 pool_exhausted`.
- `pull_request_target`, `issue_comment`, `workflow_run`, `deployment` and `deployment_status` runs on a base branch get no writable branch cache, because their `ref` is the base branch that every fork-triggered run shares. They read the cache only.
- The release scans each platform image with Trivy and Syft and attests each SBOM on its platform digest, not only amd64. `cosign verify-attestation` takes the platform digest. Each release run uses its own pending tag, and the publishing job installs a checksum-pinned helm.

### Changed

- A `POST` with a public key another caller already uses answers `404 not_found`, as an unknown allocation does, and another caller's allocation id answers 404 after the same 2 s wait as an unknown one. The allocation API no longer answers 403, and the metrics `result` label for these is `not_found`.
- GitLab owners include `pipeline_id`, so one pipeline cannot release another's allocation. Allocations made before the upgrade end at their TTL.
- An OIDC owner longer than the claim allows (1024 characters) is folded to `oidc:<iss>#%sha256=<hex>`, the same for every token of the run, instead of failing every allocation with 500.
- Access-rule `claims` and `exclude` patterns match boolean and number claims by their JSON text (`true`, `false`, `1`), as the cache trust checks already did. Before, an `exclude` on a boolean claim never matched, and a `*` pattern refused non-string claims.
- The cache registry refuses a blob or manifest commit with `429` when stored and uploading bytes would pass `maxSize` plus `maxUploadSize`, until the next collection. Before, nothing bounded the store between collections.
- Budgets charge 64 KiB for each index entry (tag, manifest, manifest reference, link), so many tags or tiny manifests are evicted sooner and the index stays small in memory.
- A manifest is parsed into the fields the registry reads, so a large manifest no longer costs about 12 times its size in memory. A manifest whose media type is not a visible-ASCII `type/subtype` is refused with `400 MANIFEST_INVALID`.
- When the API listener is at `api.maxConnections` or `api.maxConnectionsPerIp`, it closes the oldest connection that has not sent a request instead of refusing the new one, and closes a connection that sends no ClientHello within 2 s. A request that finds no free slot gets `503` with `Retry-After: 1`. Each cap now bounds connections before their first request and connections after it, so up to twice as many sockets can be open.
- A fresh install, or a cluster whose Lease was deleted, gets its first leader after one `leaseDuration` (15 s), so a replica that never saw the holder cannot overlap a live leader.
- The controller's entry for the cache registry in `buildkitd.toml` replaces the entry a pool sets for that host instead of merging into it.
- The chart's NOTES and the `watchNamespaces` comment list every cluster-wide right an empty `watchNamespaces` grants.

### Fixed

- A claim status write that loses to a newer claim version is retried after 1 s. Before, it was taken for a deleted claim, and the worker stayed bound to a claim that stayed `Pending`.
- Claims and pools in a namespace the controller can no longer list are left alone until it can list them again, instead of binding workers and reconciling from their last-seen state.
- A pod deleted because its Secret could not be created no longer counts as starting, so a short `startTimeout` no longer reports a false `PodStartTimeout`.
- An upload that expires while a request waits for it is gone for that request, and its reserved quota is released.
- The Action passes the CA bundle to the tunnel forwarder and the post step as a file under `RUNNER_TEMP`. A bundle over 128 KiB in an environment variable stopped both from starting, so allocations were held until their TTL. The post step releases allocations even when the forwarder never started, and signals the forwarder only when its process is still the forwarder.
- The tunnel counts a ping as unanswered only once it is sent, and any traffic from the client counts as liveness, so a slow downlink behind a large backlog no longer closes a live tunnel.
- `Client`'s `Debug` output in `buildkit-controller-api` redacts the bearer token.
- An allocation wait no longer ends early when a claim of the same name in another namespace is deleted.
- The `values.yaml` comment for the object-store role annotation names `cache.serviceAccount.annotations`, the registry's ServiceAccount.

## 0.5.0

### Added

- `cache.store.url` (`s3://`, `gs://` or `az://`), `cache.store.options` and `cache.store.secretName` keep the cache registry's data in an object store. The StatefulSet then has no volume and `cache.persistence` is ignored. The registry gets `BUILDKIT_CACHE_STORE_URL` (the volume's `file://` URL by default) and one `BUILDKIT_CACHE_STORE_OPT_<key>` per option; the Secret joins them through `envFrom`. The URL is `s3://`, `gs://` or `az://<bucket>[/<prefix>]`, and the prefix belongs to the registry alone. See `examples/helm-values-store-s3.yaml`. Each `BUILDKIT_CACHE_STORE_OPT_<key>` is checked against the provider's keys at start-up: a key the provider does not know, two names for one key (`region` and `aws_region`), or a key that sets the bucket stops the role with an error that names the key, never its value. The raw `AWS_*`, `GOOGLE_*` and `AZURE_*` variables still reach the client, so workload identity and the other ambient credentials keep working, and an option beats the same key from a raw variable. The client has no whole-request timeout, waits 60 s at most between body chunks and 5 s to connect, and retries 3 times within 15 s.
- Uploads to a bucket go through part buffers of 5 MiB, 48 at once and 12 per worker. A `PATCH` or final `PUT` that finds none free gets `429` with `Retry-After: 1` before its body is read, and its upload stays open. An upload that holds a buffer and sees no request for 2 minutes is aborted, so a reaped worker cannot strand buffers. A blob smaller than one part goes as one put. Multipart uploads left by a crash are not listed, so set a bucket lifecycle rule that aborts incomplete multipart uploads; Azure drops uncommitted blocks after 7 days by itself.
- `buildkit_registry_store_operations_total{op,result}` and `buildkit_registry_store_operation_duration_seconds{op}` count and time every call to the store, the volume included. `op` is `get`, `put`, `put_part`, `complete`, `abort`, `delete` or `list`, and `result` is `ok` or `error`.
- `cache.serviceAccount.annotations` annotates the registry ServiceAccount, for a workload-identity role.
- `helm upgrade` fails up front when it would add or drop the registry volume claims, which the API server refuses to update, and prints the steps to switch a release between the volume and a store (chart README, "Build cache").
- `cache.podLabels` adds labels to the cache registry pod.
- `docs/metrics.md` lists every metric with its type, labels, the values each label takes, and the histogram buckets. `cargo xtask crdgen` generates it from the same tables that register the metrics, and `cargo xtask crdgen --check` fails when it is stale.
- `buildkit_pool_max{namespace,pool}` exports `scaling.max`, so a dashboard can show utilisation against it. `buildkit_pool_desired_warm` already carries the effective floor, schedule windows included.
- `buildkit_allocation_held_seconds{namespace,pool,reason}` records how long a worker was held, with the same reasons as `buildkit_releases_total`.
- The API stamps the annotation `buildkit.smrt-devops.net/created-at` (RFC 3339 with milliseconds) on each claim it creates. `buildkit_allocation_duration_seconds` and `buildkit_queue_wait_seconds` measure from it, so a warm bind no longer rounds to a whole second. A claim without it falls back to `creationTimestamp`.
- Four Grafana dashboards in `examples/grafana` (overview, pools and allocations, edge and API, build cache), with a Data source variable and namespace and pool variables. A description on every panel says what it shows and what to do. `docs/dashboards.md` covers import and scraping and lists the panels, and `cargo xtask crdgen --check` fails when its panel tables are stale. A unit test checks every query against the declared metric families and labels.
- `cargo xtask registry-verify --store minio|azure` runs the registry scenarios against a MinIO or Azurite store on kind.

### Changed

- The ServiceMonitor now selects the registry metrics port as well as the controller's, with one object. Remove a hand-added scrape of the registry.
- Counters and histograms whose labels all take a closed set of values start at 0. The series without a pool exist from start-up, and a pool's series appear when the process first sees the pool and go when it is deleted. Before, a series appeared at its first event, so `rate()` and `increase()` missed that event. HTTP `status` is open, so the common statuses (200, 201, 202, 400, 401, 403, 404, 409, 429, 503) start at 0 and others appear on use.
- `buildkit_claims{phase}` is cleared when a replica's leader term ends, like the pool gauges, so it no longer stays at its last value on a replica that lost the Lease.
- The cache registry pod no longer exports controller-only families (`buildkit_leader`, `buildkit_ca_valid`, `buildkit_cert_not_after_seconds`, `buildkit_cert_load_errors_total`, `buildkit_leader_transitions_total`, `buildkit_releases_total`). It exports its own `buildkit_registry_*` families and the watch error counters of its pod and pool watches.
- Metric help text says what each series means, and `docs/operations.md` keeps a short list of metrics to start with and the alerts, and links to the reference.
- The cache registry keeps its store behind one object-store interface, with a new layout: every write goes to a fresh key, manifest records carry their references, and links are rebuilt from the records at start instead of being stored. Start-up lists the store and reads each manifest record once; it no longer reads manifest bodies or tags. Pull times are written by the garbage collection pass instead of at most once a minute, so a crash loses at most one `cache.gcInterval` of recency.
- `BUILDKIT_CACHE_STORE_URL` (`--store-url`) replaces `BUILDKIT_CACHE_DATA_DIR` (`--data-dir`). The default, `file:///var/lib/buildkit-cache`, is the same directory. The role refuses to start while `BUILDKIT_CACHE_DATA_DIR` is set and says what to set instead.
- The `registry` role's `--max-size` defaults to 40Gi, the budget of the whole store, instead of 50Gi.
- A store error answers `503` with `Retry-After: 5` instead of `500`. HEAD of a blob or manifest answers from the index, so it works while the store is down.
- When the store cannot be reached at start, or the bucket is missing, the registry retries with backoff from 1 s to 30 s instead of exiting. `/readyz` reports `registry_store` not ready until the first open succeeds, and `/healthz` stays healthy, so the pod is not restarted.
- `docs/operations.md` no longer lists `unready`, `stale_template`, `cert_expiring`, `out_of_range` and `idle` as `buildkit_releases_total` reasons. The code only writes `released`, `allocation_idle`, `pod_lost`, `expired`, `failed`, `start_timeout` and `ca_replaced`.

### Upgrading from 0.4.0

- The cache starts cold. On its first start the registry deletes the 0.4 files on its volume, which frees their space, and the first builds after the upgrade export their cache again.
- Rolling back to 0.4 on the same volume needs the registry PVC deleted first: 0.4 cannot read the 0.5 layout.
- Moving a release between the volume and an object store (`cache.store.url`, either way) makes `helm upgrade` fail until you delete the registry StatefulSet with `--cascade=orphan` and rerun it; moving from the volume to a store also leaves the PVC `data-<fullname>-registry-0` to delete once the new pod is Ready. No data moves, and the cache starts cold. See "Moving between the volume and a store" in `docs/operations.md`.
- The ServiceMonitor now selects the registry metrics port. Remove any scrape of the registry Service that you added by hand.
- If you run the `registry` role yourself, replace `--data-dir` or `BUILDKIT_CACHE_DATA_DIR=<dir>` with `BUILDKIT_CACHE_STORE_URL=file://<dir>`, and set `--max-size` if you relied on the old 50Gi default.
- The registry role no longer exports the controller-only families (`buildkit_leader`, `buildkit_ca_valid`, `buildkit_cert_not_after_seconds`, `buildkit_cert_load_errors_total`, `buildkit_leader_transitions_total`, `buildkit_releases_total`). Alerts that read `buildkit_leader` or `buildkit_ca_valid` no longer see the registry pod's constant 0 when both Services are scraped under one selector. If you relied on those series being present for the registry pod, drop that expectation.
- Allocations and queue waits from claims created before the upgrade still use `creationTimestamp` until they bind or time out.

## 0.4.0

0.4.0 makes the tunnel the default way to reach the controller. Builds run inside a WebSocket on the API route (`/v1/tunnel`), so one hostname and one HTTPS route are enough behind any gateway, including ones that terminate TLS. Read "Upgrading from 0.3.0" before upgrading.

### Added

- The tunnel at `/v1/tunnel` carries the edge byte stream inside a WebSocket on the API listener. It accepts both forms: an HTTP/1.1 upgrade (RFC 6455) and an HTTP/2 extended `CONNECT` (RFC 8441).
- `cargo xtask tunnel-verify` installs the chart with the default setup (`edge.endpoint` empty) on kind behind a Gateway that terminates TLS, and checks real `docker buildx` builds through the tunnel with the Action's own forwarder. See [CONTRIBUTING.md](CONTRIBUTING.md).
- The Action's tunnel forwarder logs each failed WebSocket open (time, target URL, HTTP status or error code, never a token, key or certificate) to a file under the runner temp directory, and the post step prints it as the collapsed group "buildkit tunnel forwarder errors" when it is not empty. A gateway without WebSocket support, a 426 or 503, or a TLS failure no longer shows only as a buildx timeout. See [Troubleshooting](docs/operate/troubleshooting.md#troubleshooting).
- With an empty `ca-cert` input, the Action trusts the PEM file named by `NODE_EXTRA_CA_CERTS`, then `SSL_CERT_FILE`, for the API calls and the tunnel forwarder. `NODE_EXTRA_CA_CERTS` adds to Node's built-in roots; `ca-cert` and `SSL_CERT_FILE` replace them. A named file that does not exist fails the step and names the variable.
- The Action runs a local forwarder when the allocation endpoint is a path and needs no new inputs.
- An `oidc` rule in `access.rules` and `cache.writers` can require that a claim is present with a value made only of `*` (a non-empty string, or an array holding one), when the same rule has another claim with a real value. It also takes `exclude`, a map from claim name to patterns, and a token that matches any of them does not match that rule (another rule in the list can still admit it): `claims: {repository_owner_id: "1", repo_property_domain: "*"}` with `exclude: {repo_property_domain: [pci]}` admits every domain of one organisation except `pci`, if no other rule admits it. A rule whose values are all `*` is still refused.
- A pool can name hosts its workers may reach in `spec.network.egress.allowHosts` (`<dns-name>` or `<dns-name>:<port>`, port 443 by default, at most 16). The leader resolves each name every 30 seconds and in each pass, and the pool's NetworkPolicy opens TCP on that port to at most 16 of its addresses. Addresses inside `workerNetwork.clusterCIDRs` or `extraDeniedCIDRs` need the name in the new Helm value `workerNetwork.permittedHosts`, and protected addresses are never opened. A name that stops resolving keeps its last addresses (`Degraded=True/UnresolvedHost`), and one that resolves only to refused addresses gets no rule (`Degraded=True/HostNotPermitted`). See [Named hosts](docs/install/worker-security.md#named-hosts).
- Every `buildkit_edge_*` series carries a `transport` label, `tcp` for the edge port and `tunnel` for a connection that came through `/v1/tunnel`. Queries that sum a series keep working; add `transport` to a selector to split them.
- Untrusted builds cache their own work. An OIDC caller that may not write the shared cache and whose token has a `ref` claim, such as a `pull_request` or a push to an unprotected branch, gets a branch cache: one per repository and ref, and for the events that can run fork code (`pull_request_target`, `issue_comment`, `workflow_run` and the others that never write the shared cache) one per event as well, so they do not share a cache with other builds of the base ref. Its allocation reads and exports the branch cache only. When the branch cache lacks a manifest or layer, the registry answers the read from the caller's shared cache, so the first run of a branch starts warm and later runs reuse their own layers. A branch export does not upload the layers the shared cache already holds. The registry links them into the branch cache, and only from the caller's own shared cache. Another branch cannot read the branch cache, a trusted build never reads any branch cache, and an untrusted build still never writes the shared cache. Once a branch has its own cache, it sees newer shared entries only for the steps it rebuilds. A caller without a `ref` claim reads only, as before. The worker pod carries the branch cache in the new annotation `buildkit.smrt-devops.net/branch-scope`. Branch caches count against the pool's `spec.workers.cache.maxSize`, so a burst of pull request builds can evict older manifests of the shared cache. There is no new setting. See [Cache trust](docs/install/build-cache.md#cache-trust).

### Changed

- `edge.endpoint` is optional and empty by default. Empty means clients tunnel through the API: the chart renders no edge TLSRoute, needs only `gateway.api.parentRefs` (or a LoadBalancer Service), and keeps the edge port on the Service for in-cluster clients. A `tcp://` endpoint renders as before. Installs that set `edge.endpoint` keep working with no change. `GET /v1/pools` reports `perAllocationEndpoints: true` under the tunnel, and a pool's `status.endpoint` is `/v1/tunnel`. With `edge.endpoint` empty, the Secret of an in-cluster claim carries the Service's `tcp://<edge.serviceName>.<namespace>.svc:<edge port>` address, never the tunnel path, and the chart fails to render when `claims.namespaces` is set and `service.ports.edge` is not the container port (8444), because that address would name a port the Service lacks. `edge.allocationDomain` with an empty endpoint fails the render, because each tunnelled allocation gets its own local port.
- The API HTTPRoute (terminate mode, empty `edge.endpoint`) gets a separate rule for the exact path `/v1/tunnel` with `timeouts.request` and `timeouts.backendRequest` of `0s`, so no gateway cuts a long build. Other paths keep `gateway.api.timeouts`. Passthrough API mode is unchanged.
- With a tunnel behind a Gateway, the chart renders `edge.maxHandshakesPerIp` as 0 unless `api.proxyProtocol` is on, because a tunnel handshake counts against the API connection's address. NOTES.txt describes the tunnel and its per-address caps.
- The examples use the tunnel default. `examples/helm-values-tcp.yaml` keeps a TCP passthrough install.
- The controller memory limit rises from 512Mi to 1536Mi. The limit is about 14 MiB plus 460 KiB per established tunnelled connection (`edge.maxConnections`) plus 280 KiB per handshake in progress (`edge.maxHandshakes`), about 1.16 GiB at the defaults, so the limit leaves about 344 MiB of margin. Lower those caps or raise the limit together with them.
- The Action logs either `reads and writes the shared cache if the pool trusts this build, else this branch's own` or `read only for this build`.
- The shell recipe (`docs/ci/buildkit-allocate.sh`) works only with a `tcp://` endpoint until a client binary ships, and it now stops with a clear message, after releasing the allocation, when the endpoint starts with `/`.

### Upgrading from 0.3.0

- Apply the CRDs first: `kubectl apply --server-side --force-conflicts -f helm/buildkit-controller/crds/`. Helm does not upgrade them, and `helm upgrade` fails while a CRD in the cluster is older than the chart.
- An install with a `tcp://` `edge.endpoint` keeps working unchanged.
- The tunnel needs Action v0.4.0 or later. Earlier Action versions cannot use a tunnel endpoint: `buildx create` refuses the path. Upgrade the Action before you drop `edge.endpoint` on an install that clients already use.
- The shell recipe needs a `tcp://` endpoint. With a tunnel endpoint it stops and tells you so.
- The default controller memory limit is now 1536Mi. An install that overrides `resources.limits.memory` keeps its limit and must raise it, or lower `edge.maxConnections` and `edge.maxHandshakes`, as the memory entry under Changed describes.
- OIDC builds with a `ref` claim that used to read the cache without writing now write a branch cache (see "Untrusted builds cache their own work" above). Branch caches count against `spec.workers.cache.maxSize`.
- During a rollout, an untrusted build whose claim an older API replica wrote, or that an older leader binds, gets no branch cache and reads only. An older registry replica neither grants the branch cache nor falls back to the shared cache, so such a build runs uncached until the registry is upgraded.

## 0.3.0

0.3.0 frees the worker of a client that died after it received its allocation. Upgrade from 0.2.0 only; clients from 0.2.0 keep working.

### Changed

- A delivered allocation whose client died without a `DELETE` no longer holds its worker until the TTL. Each replica stamps the claim with an `edge-seen-at` annotation while its edge holds a connection for the allocation and once after the connection closes, and the leader ends a delivered claim (`Expired`, reason `Idle`) once neither delivery nor any stamp is newer than the pool's `scaling.idleTimeout` (10 minutes by default). It logs `released an idle allocation` and counts the worker in `buildkit_releases_total{reason="allocation_idle"}`. A job that holds an allocation with no edge connection for longer than `idleTimeout`, such as a long test step between two builds, now loses its worker; raise `scaling.idleTimeout` for such pools. Claims delivered before the upgrade keep their TTL. A claim delivered during the rollout whose edge connection runs on an old replica can be released after `idleTimeout`, so for pools with long builds raise `scaling.idleTimeout` for the length of that one rollout. See [Abandoned allocations](docs/operate/lifecycle.md#abandoned-allocations).

## 0.2.0

0.2.0 replaces the per-replica allocation queues with one claim queue and replaces both cache layers with a built-in cache registry. Read [From 0.1.0 to 0.2.0](docs/install/upgrade.md#from-010-to-020) before upgrading.

### Breaking

- `spec.workers.cache.local` and `spec.workers.cache.registry` of `BuildKitPool` are removed, with their CEL rules, defaults and status fields. A pool that still sets them has the fields pruned by the API server, and kubectl's strict field validation refuses the apply. `spec.workers.cache` now holds `scope`, `writers` and `maxSize`.
- Workers have no volumes. The PVC per slot, the `cache-init` init container, scope binding on pods, soft affinity, spill and the wipe markers are gone. BuildKit build history is no longer turned off on any pool.
- The external cache registry layer is removed. A team that wants its own registry passes its own buildx flags.
- Helm values `cacheDefaults` and the `cache` key of a `pools` item are removed, and the chart rejects them. The chart gains a `cache` block for the registry (`cache.enabled`, `maxSize`, `poolMaxSize`, `maxBlobSize`, `maxUploadSize`, `gcInterval`, `persistence`, `resources`).
- The allocation API: `cache` accepts `auto` and `none` only (`registry` and `local` are gone), and the `201` response no longer has `cache.local`. `cache.registry` now carries `to` (absent when the caller may only read the cache) and `from`. `cacheKey` is the cache tag and defaults to the pool name; the pool `registry.defaultKey` is gone.
- The script variable `CACHE` accepts `auto` or `none`. The Action input `cache` does too, and still takes `local` and `registry` as `auto` with a deprecation warning.
- `POST /v1/allocations` may answer `202` with an id when no worker binds within about 20 seconds. A client from before 0.2.0 does not follow it. Update the Action (and `buildkit-allocate.sh`) with the controller.
- `spec.workers.cache.sizeLimit` moves to `spec.workers.stateSizeLimit`. It sizes the buildkitd state `emptyDir`, not the cache.
- Helm value `claims.enabled` is removed, and the chart rejects it. A non-empty `claims.namespaces` turns on in-cluster claims.
- Helm value `watchNamespace` and the controller config key of the same name are removed. Use `watchNamespaces: [<namespace>]`.
- The TokenReview reserve for recently seen service accounts is removed, with its two Helm values and config keys under `auth.serviceAccount`. The chart and the controller reject them.
- The claim CRD moves from a chart template to `crds/`, beside the pool CRD. Helm installs both on first install and upgrades neither, so apply `crds/` yourself before `helm upgrade`. `helm upgrade` fails while a CRD in the cluster is older than the chart. A claim CRD that v0.1.0 installed as a template carries `helm.sh/resource-policy: keep`, so the upgrade does not delete it.
- The cache registry runs as `buildkit-controller registry`, its chart template is `registry.yaml` with the label `app.kubernetes.io/component: registry`, and the controller config keys are `registry.host` and `registry.tlsSecretName`. The chart writes them; only a hand-written config needs them.
- The error codes `shutting_down` and `start_timeout` are gone from the API. The Action and `buildkit-allocate.sh` still retry them, so they keep working against a v0.1.0 controller during the upgrade.
- Metrics removed: `buildkit_queue_depth`, `buildkit_cache_affinity_total` and the volume metrics. Alert on `buildkit_pool_waiting` instead of `buildkit_queue_depth`. `buildkit_releases_total` no longer has the `cache_scope` reason.
- `BuildKitClaim` spec gains `queueTimeout`, `publicKey`, `owner`, `cacheScope` and `cacheTier`, and its status gains `certificate`. The controller honours `owner`, `cacheScope` and `cacheTier` only in its own namespace. `status.cache` no longer has a local result. Apply the regenerated CRDs.
- `GET` and `DELETE /v1/allocations/{id}` answer `404 not_found`, not `403`, for another caller's allocation, so a leaked id says nothing about a live allocation. A repeated `POST` with another caller's key still gets `403`.
- Allocation owners changed. An OIDC owner includes the token's `run_id`, `run_attempt` and `job_workflow_ref`, `%` and `#` in the issuer and `sub` are percent-encoded, and a ServiceAccount owner includes `#pod=<uid>` for a pod-bound token. A release of an allocation made before the upgrade answers `404`, and its worker is freed at its expiry.
- While another caller waits for a pool, an owner that holds half of its `scaling.max` workers (at least 1) binds no more: the waiting caller binds first. With nobody else waiting, one owner may use the whole pool.
- The default cache writers changed. A GitHub Actions build writes by default only when its `event_name` is `push`, `schedule` or `workflow_dispatch` and its `ref_protected` claim is `true`. `merge_group` builds no longer write by default.
- Builds from `pull_request`, `pull_request_target`, `workflow_run`, `issue_comment`, `pull_request_review`, `pull_request_review_comment`, `deployment` and `deployment_status` events, and GitLab pipelines whose `pipeline_source` is `merge_request_event`, `external_pull_request_event` or `parent_pipeline`, never write the cache, whatever `spec.workers.cache.writers` says.
- A pool's `allowCIDRs` entry that overlaps a protected range, `workerNetwork.clusterCIDRs` or `workerNetwork.extraDeniedCIDRs` makes the pool `Ready=False/InvalidSpec`, unless `workerNetwork.permittedCIDRs` permits it. While `clusterCIDRs` holds no range of the entry's family, an IPv6 entry and an IPv4 entry that overlaps `deniedCIDRs` are refused too. On a default install, which sets no `clusterCIDRs`, that refuses every IPv6 and private IPv4 entry.
- A pool in the controller's namespace is refused with `Ready=False/InvalidSpec`, and the controller refuses to start with its own namespace in `watchNamespaces` or `claims.namespaces`.
- A pod template annotation that Multus, Calico, Cilium, OVN, Kata or CRI-O reads is refused with `TemplateConflict`.
- The edge accepts TLS 1.3 only.
- Startup refuses a `proxyProtocol.trustedCIDRs` entry shorter than /8 (IPv4) or /32 (IPv6), a `workerNetwork.dns.cidrs` entry that holds a whole protected range, a `leaderElection.leaseDuration` over 10 minutes, a `shutdown.delay` over 1 hour, a `shutdown.drainTimeout` over 48 hours, and any other duration over 366 days.
- A `publicKey` over 1024 bytes gets `400 invalid_request`.
- A cache grant covers exactly one repository, `<namespace>/<pool>/<scope>`. Cross-repository blob mounts are gone.

### Added

- Each release also publishes the chart as `oci://ghcr.io/smrt-devops/charts/buildkit-controller`, signed with cosign and with build provenance.
- One durable, first-in, first-out queue per pool: every allocation is a `BuildKitClaim`. The API creates the claim in the controller's namespace, and the leader binds claims in order of creation, ties broken by uid. A queued request survives a replica restart or a leader change. `kubectl get bkc --sort-by=.metadata.creationTimestamp` lists it in queue order; the API answers each claim's place.
- `GET /v1/allocations/{id}?wait=25s` long-polls an allocation, and any replica answers. No API request stays open longer than 25 seconds, under every common gateway and load-balancer idle timeout. A client that loses its connection keeps its place.
- `POST /v1/allocations` is idempotent per public key: the allocation id is derived from `publicKey`, and a repeated `POST` with the same key from the same caller answers for the allocation the first one made, in its place in the queue, instead of making a second one. The same key from another caller gets `403`. A `POST` the client drops no longer deletes its claim at once: the retry finds it. The leader deletes a CI claim whose bound answer was never delivered and whose caller has not asked for it (`POST` or `GET`) for 3 minutes, so a cancelled job frees its place and its worker within about 3 minutes. The rule compares clocks of different nodes, which must be synchronized. The controller needs `patch` on `buildkitclaims` for the `seen-at` and `delivered` annotations; the chart grants it.
- The Action and `docs/ci/buildkit-allocate.sh` repeat a `POST` with the same key on any connection failure (a reset or a timeout after sending too) and on any `5xx` other than `pool_exhausted` and `pod_lost`. A queue timeout starts the next allocation with a new key. Releases and the pool listing retry connection failures and any `5xx` too.
- `queueTimeout` on a claim and the `QueueTimeout` reason when a claim stays pending too long. An in-cluster claim whose `queueTimeout` is above the pool's `maxQueueTimeout` fails with `InvalidRequest`. `status.waiting` of a pool is the exact number of pending claims.
- Finished CI claims are deleted 10 minutes after they end, so recent history shows without growing.
- The Action and `docs/ci/buildkit-allocate.sh` poll a queued allocation and share one retry budget: the queue timeout plus 60 seconds. `upstream_error` now carries `Retry-After: 2` and is retried on `DELETE` too.
- A built-in cache registry, the fourth role of the binary (`buildkit-controller registry`), run by the chart as a one-replica StatefulSet with one volume. It serves the OCI distribution subset that BuildKit's registry cache uses, over mTLS with the internal CA, and only worker pods reach it. It authorizes each worker from the pod's live allocation: a pull from the caller's own cache scope, and a push only when the pool trusts the caller.
- Trust tiers for the cache. `spec.workers.cache.writers` lists the callers that may write; by default protected-ref pushes, schedules and `workflow_dispatch` runs and in-cluster callers write, and pull requests only read, so fork builds start warm and cannot poison the cache. `spec.workers.cache.scope` (`identity` or `pool`) and `spec.workers.cache.maxSize` set the scope and the pool budget.
- Cache garbage collection by pool and volume budget. It keeps the newest first, manifests by last use and unreferenced recent uploads by upload time, removes what does not fit and goes on, then marks and sweeps unreferenced blobs. It evicts nothing for a pool budget while it cannot list pools. `cache.maxUploadSize` bounds uploads in progress, per worker identity.
- `buildkit_registry_*` metrics, `buildkit_cache_allocations_total{tier}`, `buildkit_claims`, `buildkit_claim_reconciles_total` and `buildkit_claim_conflicts_total`.
- `cargo xtask registry-verify`.
- A one-time sweep that deletes the cache PVCs of v0.1.0 when the leader starts, and logs each one. It keeps a labelled PVC that a controller other than a `BuildKitPool` holds. The sweep and the controller's `list` and `delete` rights on PVCs are removed in the release after 0.2.0.
- `buildkit-controller --version` and `buildkit-controller registry --version` print the version.
- `allowCIDRs` checks against protected ranges, `clusterCIDRs`, `extraDeniedCIDRs` and `permittedCIDRs` (see Breaking).
- `TOKEN_FILE` for `buildkit-allocate.sh`: a file the script reads again before every request, for tokens shorter-lived than the build.
- Release notes give the image digest and the `cosign` and `gh attestation verify` commands. The chart package has build provenance. The release refuses a tag that differs from the Cargo and chart versions.

### Changed

- Each worker gets a second certificate, a clientAuth-only leaf from the client CA, which the pool's `buildkitd.toml` presents to the cache registry. The serving certificate stays serverAuth only. The registry trusts the client CA for clients, and mTLS is its boundary.
- The Action and the script give a `POST` a 40 second timeout, like a poll. Against a v0.1.0 controller, which does not report `queueTimeoutSeconds`, the `POST` waits for the whole remaining budget, so a slow allocation still completes. They stop sending new `POST`s once the budget leaves no time to queue.
- After a `202` that came back within a second, the Action and the script wait 1 to 2 seconds before the next poll. The Action reuses an OIDC token until 60 seconds before it expires.
- `buildkit-allocate.sh` unsets `TOKEN` before it runs the command, and keeps the allocation id after a `401` on a poll so it can still release it.
- The claim CRD is always installed. `claims.namespaces` only adds the tenant namespaces whose claims the controller serves.
- `gateway.api.timeouts.request` and `.backendRequest` default to 60s instead of 15m, since no API request lasts longer than 25 seconds. The Envoy stream idle timeout follows them.
- Behind a Gateway without `edge.proxyProtocol`, the chart renders `edge.maxHandshakesPerIp` as 0.
- A draining replica no longer hands queued requests off. Pending claims stay pending and another replica answers the client's next poll.
- `GET` and `DELETE` of an allocation read the claim from the replica's cache only, and wait up to 2 seconds for a claim another replica just created. Only claims the leader admitted count as pool demand.
- Over a handshake cap, the edge closes the oldest handshake in progress instead of the new connection. A connection that sends no TLS ClientHello within 2 seconds is closed. The allocations of one pool namespace may hold at most a quarter of `edge.maxConnections` per replica (`namespace_limit`).
- The API's per-address caps count an IPv6 client by its /56.
- Every TokenReview shares one limit of 50 a second per replica. Over a limit, the caller gets the retryable `503 upstream_error`.
- An OIDC token signed with a key id that the controller has not fetched yet, while a recent fetch holds the next one back, gets `503 upstream_error` instead of `401`.
- Every pool's NetworkPolicy denies the protected link-local, metadata and NAT64 ranges, whatever `workerNetwork.deniedCIDRs` says.
- The leader applies a pool's ServiceAccount and NetworkPolicy before every pass that creates pods, and again every 5 minutes.
- After a refused pod create, the pass creates nothing more and the create backoff starts. A pod whose Secret create failed is deleted at once.
- In the last 25 hours of either CA's life the leader creates no worker pods.
- Worker containers drop `NET_RAW`.
- A CA Secret backup (`<name>-replaced-<timestamp>`) holds the certificates and no private keys.
- The registry reissues its TLS Secret when the key does not match the certificate. It takes at most 64 connections per address with a 5 second handshake, buffers at most 16 manifest bodies (a push that waits 5 seconds for a slot gets `429`), and needs a manifest body within 30 seconds. A failed pull record never fails a read.
- The registry pod sets `fsGroupChangePolicy: OnRootMismatch`, so a restart skips the recursive chown of the volume.
- A replica campaigns for the Lease only once its caches have synced. A replica whose component fails releases the Lease and exits non-zero: at once when the API, the edge, the certificate loader or the ops server failed, after a drain of at most 5 minutes otherwise. A deleted Lease whose holder is alive is not taken until its lease runs out, and a holder's lease duration counts at most 10 minutes.
- The claim watch relists after every error. A claims namespace that cannot be listed is left out, shown as `degraded: claim_store/<namespace>` on `/readyz`, and its claims are left alone until it lists again.
- Removed from the allocator: per-replica queues and wake-ups, API replicas creating pre-claimed pods, the provisional-expiry commit and its orphan guard, and the commit-on-body step.

## 0.1.0

The first release.
