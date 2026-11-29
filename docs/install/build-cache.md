# Build cache

<!-- BRIEF
Reader: platform engineers setting up and sizing the cache.
Covers:
- How the cache works in one section (registry role, flags in the allocation response, scopes and trust tiers),
  then the settings: volume or object store (S3, MinIO, GCS, Azure, option keys, credentials, lifecycle rule),
  sizing the volume and a store, cache trust (the event lists, generated or included from the code), moving between
  volume and store, the 0.5.0 layout change.
- Keep one copy of each fact: the trust event lists appear in five places today.
- Outage behaviour lives in operate/troubleshooting.md; link to it.
Sources moved below: docs/architecture.md:105-171 (Build cache), docs/operations.md:229-414 (Build cache through
Sizing a store) and :429-467 (Moving, Upgrading to 0.5.0, Sizing the volume, Cache trust),
helm/buildkit-controller/README.md:266-295 (Build cache).
Docs audit rows: docs/operations.md:244, docs/operations.md:412 and :531, helm/buildkit-controller/README.md:9, :252
and values.yaml:258 (registry NetworkPolicy), helm/buildkit-controller/values.yaml:276-277 (IRSA),
docs/architecture.md:168, SECURITY.md:17 (missing external_pull_request_event), review-docs "Generated-reference
candidates" item 6 (trust lists from alloc/cache.rs).
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from docs/architecture.md:105-171. -->

## Build cache

Builds get a cache from the cache registry, a built-in role of the controller binary. It runs as a one-replica StatefulSet `<fullname>-registry` with one volume, or with an object store in its place (`cache.store.url`), and the chart turns it on by default (`cache.enabled`). It serves the part of the OCI distribution API that BuildKit's registry cache exporter and importer use: blob upload, blob and manifest read, and manifest write. It serves nothing else, and it verifies each blob against its digest as the blob streams in.

The allocation response carries the cache flags, and the client passes them to buildx. A trusted build gets:

```
--cache-from type=registry,ref=<registry>/<namespace>/<pool>/<scope>:<tag>
--cache-to   type=registry,ref=<registry>/<namespace>/<pool>/<scope>:<tag>,mode=max,ignore-error=true,oci-mediatypes=true
```

An untrusted build with a branch scope (see [Scope and trust tiers](#scope-and-trust-tiers)) reads and exports its branch cache only:

```
--cache-from type=registry,ref=<registry>/<namespace>/<pool>/<branch-scope>:<tag>
--cache-to   type=registry,ref=<registry>/<namespace>/<pool>/<branch-scope>:<tag>,mode=max,ignore-error=true,oci-mediatypes=true
```

When the branch cache lacks a manifest or a layer, the registry answers the read from the caller's shared cache, so a branch's first run starts warm. There is one source, not two, because BuildKit does not reliably follow cached steps across two cache imports. Once a branch has its own cache manifest, it sees newer shared entries only for the steps it rebuilds.

Any other untrusted build gets the first `--cache-from` of the trusted form and no `--cache-to`.

`<tag>` is the request's `cacheKey`, or the pool name when there is none. `ignore-error=true` covers the export: a cache that cannot take the export never fails the build. The import is different. BuildKit reads the cache manifest at the start and fetches the layers it matched later, so a registry that restarts, or garbage collection that removes those layers, during the build can fail it. A client that does not pass the flags builds without a cache. A request that sets `cache: none` gets no flags.

### Who may reach it

Only worker pods can, and mTLS is the boundary: the registry accepts a connection only with a valid worker client certificate, and a NetworkPolicy that admits worker pods to its port is an extra layer, not the check. Each worker has two certificates. Its serving certificate comes from the internal CA and is for serverAuth only, so it cannot be used as a client. A second leaf, issued by the client CA for the worker's DNS name and valid for clientAuth only, is the one the worker's `buildkitd.toml` presents to the registry. buildkitd trusts the internal CA alone and the edge wants an allocation URI, so no certificate a worker holds opens any buildkitd or the edge. The registry's serving certificate is from the internal CA and its trust anchor for clients is the client CA; the leader reissues the serving certificate when either CA changes. There are no credentials for a build to steal or an operator to manage.

The registry identifies the worker by its certificate and finds the pod in its watch cache, as the edge does. It reads the pod's live allocation: the pool, the caller's cache scope, the trust tier and, for an untrusted allocation, its branch scope. The leader wrote them on the pod as the annotations `buildkit.smrt-devops.net/scope`, `buildkit.smrt-devops.net/tier` and `buildkit.smrt-devops.net/branch-scope`. It then allows:

| Action | Allowed when |
|---|---|
| Pull from `<namespace>/<pool>/<scope>` | the pod holds a live allocation of that pool and scope, either tier |
| Push to it | the same, and the allocation's tier is `trusted` |
| Pull from or push to `<namespace>/<pool>/<branch-scope>` | the pod's allocation is untrusted and that branch scope is its own |

A pull from the branch scope that finds nothing there is answered from the allocation's own scope, for HEAD and GET, by tag or digest, with ranges. Pushes never fall back, and nothing else does: a trusted or read-only worker, another branch's scope and another repository are never read this way.

A trusted allocation never gets a branch scope, even when its pod carries the annotation. A worker with no live allocation gets nothing. A build cannot read or write another scope's or another branch's cache, whatever `--cache-to` it passes. The registry never mounts a blob from one repository into another. A layer reaches a cache by an upload into it, with one exception. A manifest pushed to a branch scope may reference a layer that the allocation's own scope holds, and the registry then links that layer into the branch scope. BuildKit needs this, because its HEAD for the layer succeeds through the fallback and it skips the upload. The branch could already read that layer, so the link exposes nothing. The registry refuses a layer that only another repository or another branch holds. It stores each layer once, however many caches link it. The registry trusts the annotations on the pod, so anyone who may patch pods in a pool namespace can write any cache of that pool. Grant `pods/patch` there only to cluster admins.

### Scope and trust tiers

The scope says whose cache it is. `spec.workers.cache.scope` sets how scopes are drawn:

- `identity`, the default, gives each caller its own scope. An OIDC token with a `repository_id` claim (GitHub Actions) is scoped to that repository id, one with only a `repository` claim to that name, and any other OIDC token to its `sub`. The token's issuer is always part of the scope. A ServiceAccount is scoped to its namespace and name, and a `BuildKitClaim` to its namespace. Every run, branch and pull request of one repository shares that repository's scope. An untrusted one also has a branch scope of its own (below).
- `pool` puts every caller the pool admits in one scope. Use it only when the pool's access rules admit a single trust domain.

The tier says whether the caller may write the scope's shared cache. `spec.workers.cache.writers` lists the callers that may, in the syntax of `access.rules`.

- Unset, a GitHub Actions caller is trusted when its `event_name` claim is `push`, `schedule` or `workflow_dispatch` and its `ref_protected` claim is `true`. Every branch shares the repository's scope, so an unprotected branch that anyone with push access can write must not feed the protected branch's builds. `merge_group` is not trusted by default, because its queue ref is never protected. Every ServiceAccount and `BuildKitClaim` caller is trusted. A pull request is not, so a fork build starts warm from its own repository's cache and cannot change it. A caller whose token has no `event_name` claim, such as a GitLab job, is untrusted until you list it in `writers`.
- Builds from `pull_request`, `pull_request_target`, `workflow_run`, `issue_comment`, `pull_request_review`, `pull_request_review_comment`, `deployment` and `deployment_status` events are always untrusted, whatever `writers` says, and so are GitLab pipelines whose `pipeline_source` is `merge_request_event`, `external_pull_request_event` or `parent_pipeline`.
- Pin `event_name` and `ref_protected` in every `writers` rule. A rule without them lets any branch write the cache that the protected branch reads.
- `writers: []` trusts nobody.

An untrusted OIDC caller whose token has a `ref` claim (`refs/heads/<branch>`, `refs/pull/<n>/merge`, a GitLab ref) also has a branch scope: the first 32 hex characters of the SHA-256 of the scope's name, the caller's repository identity, the ref and, for an event that can run code from forks (the events and GitLab pipeline sources listed above), the event, each prefixed with its length, so no crafted ref or repository value can reach another caller's branch scope. Every branch and every pull request has its own, and a `pull_request_target` or `workflow_run` build does not share one with a push to its base ref. An untrusted caller without a `ref` claim has none.

- A trusted allocation gets `--cache-to` and `--cache-from` for its scope.
- An untrusted allocation with a branch scope gets `--cache-to` and `--cache-from` for the branch scope, and the registry falls back to the scope for what the branch lacks. The response has the same shape as a trusted one, so the Action logs the same line for both.
- An untrusted allocation without one gets `--cache-from` for its scope only, and the Action logs that the cache is read only for the build.

### Limits and garbage collection

- `spec.workers.cache.maxSize` caps what a pool's caches hold together. A pool without it gets the chart's `cache.poolMaxSize`. The chart's `cache.maxSize` caps the whole store, the volume or the object store.
- Every manifest records its last pull or push time. A pull that a branch scope falls back for records the use on the shared manifest and layers it read, and creates nothing in the branch scope. Garbage collection (`cache.gcInterval`, 10 minutes by default) keeps the newest first while they fit the budget: manifests by last use, and blobs of uploads that no manifest references yet by upload time, which count against the budget too. An item that does not fit is removed and the scan goes on, so one oversized push cannot empty a pool. A mark and sweep then deletes the blobs that nothing references. While the registry cannot list pools, it evicts nothing for a pool budget.
- A blob over `cache.maxBlobSize` is refused. Upload sessions expire after 1 hour idle. `cache.maxUploadSize` bounds the bytes that uploads in progress hold together, so on a volume, size it to `cache.maxSize` plus `cache.maxUploadSize` ([sizing](../operate/capacity.md#sizing)).
- One replica means one volume or one store. Builds that start while the cache pod restarts run uncached, and a build that imported from it before the restart can fail when it fetches a layer. The cache is an accelerator, so the allocation does not wait for it.


<!-- Moved from docs/operations.md:229-414. -->

## Build cache

The chart runs the cache registry by default (`cache.enabled`). How it works is in [architecture.md](build-cache.md#build-cache). This section is what an operator sets and watches.

| Value | Default | Meaning |
|---|---|---|
| `cache.enabled` | `true` | `false` removes the registry. Allocations then carry no cache flags and builds run uncached. |
| `cache.maxSize` | `40Gi` | Budget of the whole store. Over it, the least recently used manifests go first. |
| `cache.poolMaxSize` | `10Gi` | Budget of a pool that sets no `spec.workers.cache.maxSize`. |
| `cache.maxBlobSize` | `5Gi` | A larger layer is refused. |
| `cache.maxUploadSize` | `10Gi` | Bytes that uploads in progress may hold together. One worker may hold a quarter of it, or one `cache.maxBlobSize` if that is larger, and a worker gets `429` beyond that. |
| `cache.gcInterval` | `10m` | Time between garbage collections. |
| `cache.persistence.size`, `.storageClass` | `60Gi`, cluster default | The volume. Used only when `cache.store.url` is empty. |
| `cache.store.url`, `.options`, `.secretName` | empty (the volume) | An object store instead of the volume. See [Choosing the volume or a store](#choosing-the-volume-or-a-store). |
| `cache.serviceAccount.annotations`, `cache.podLabels` | `{}` | Annotations on the registry ServiceAccount, and labels on the registry pod. The labels serve workload identity (Azure needs one) and also telemetry and policy selectors. |

Each value is also a flag of the `registry` role (`--max-size`, `--pool-max-size`, `--max-blob-size`, `--max-upload-size`, `--gc-interval`) with the environment variable `BUILDKIT_CACHE_MAX_SIZE` and so on, if you run the role yourself. The flags have the chart's defaults, except `--max-size`, the budget of the whole store, which defaults to 40Gi, so set it to fit your volume or store. The role finds its store through `BUILDKIT_CACHE_STORE_URL` (`--store-url`), default `file:///var/lib/buildkit-cache`; it refuses to start while the old `BUILDKIT_CACHE_DATA_DIR` is set. The volume directory belongs to the registry, and start-up deletes anything in it that is not a store key.

The registry takes at most 64 connections from one address and gives each TLS handshake 5 s. It holds at most 16 manifest bodies in memory at once. A manifest push that finds no free slot gets `429` at once, and its body must arrive within 30 s. A trusted caller keeps its share of the upload space until its uploads end or expire after 1 hour idle, so one trusted tenant can make other tenants' exports fail with `429` for that long. Exports carry `ignore-error=true`, so those builds still succeed, uncached.
### Choosing the volume or a store

The registry keeps its data in one of two places, and the chart picks which from `cache.store.url`.

| | Volume (`cache.store.url` empty, the default) | Object store (`s3://`, `gs://` or `az://`) |
|---|---|---|
| Where the data lives | One PVC (`cache.persistence`) on the registry pod's node pool | A bucket or container, under the URL's prefix |
| Pod | StatefulSet with a `volumeClaimTemplates` entry | StatefulSet with no volume claim and no data volume; the root filesystem stays read-only |
| Pod or node loss | The cache survives on the PVC | The cache survives in the store |
| What you size | The volume, to `cache.maxSize` plus `cache.maxUploadSize` | Nothing on the cluster; see [Sizing a store](#sizing-a-store) |
| Credentials | None | Workload identity or a Secret |

Both forms run one replica. Pick the volume when you have a fast StorageClass and no cloud account to give the registry. Pick a store when you want the cache to outlive the node pool, or the cluster has no suitable StorageClass. The registry needs only the store's list, get, put and delete rights under its prefix; the controller's RBAC does not change.

Set the URL and, where the store needs them, options and credentials:

| Value | Meaning |
|---|---|
| `cache.store.url` | `s3://<bucket>[/<prefix>]`, `gs://<bucket>[/<prefix>]` or `az://<container>[/<prefix>]`. Empty keeps the volume. The registry refuses every other scheme. |
| `cache.store.options` | Provider settings, such as `region` or `endpoint`. One registry variable `BUILDKIT_CACHE_STORE_OPT_<key>` per entry. Values are strings. |
| `cache.store.secretName` | A Secret in the release namespace. The kubelet passes its keys to the registry with the same `BUILDKIT_CACHE_STORE_OPT_` prefix, so a key is an option. Use it for static credentials. |
| `cache.serviceAccount.annotations` | Annotations on the registry ServiceAccount `<fullname>-registry`, for workload identity. |
| `cache.podLabels` | Extra labels on the registry pod, for platforms whose webhook selects pods by label. |

With a store URL the chart ignores `cache.persistence`, and the install notes say so. Do not set a store URL and also expect a volume.

Use a prefix, or a bucket of its own, that nothing else writes to. The registry trusts what it finds under its prefix when it rebuilds its index at start, so anyone who can write there can plant cache content. Its credentials should name that prefix and nothing wider.

#### Option keys

Options are the provider's own configuration keys: `region`, `endpoint`, `allow_http`, `access_key_id`, `secret_access_key` and `session_token` for S3; `service_account_key` for GCS; `account_name` and `account_key` for Azure. Names are matched in lower case, so `ACCESS_KEY_ID` and `access_key_id` name the same key.

The S3-compatible and Azure Blob paths are verified on kind against MinIO and Azurite (`cargo xtask registry-verify --store minio` and `--store azure`). This project does not test the GCS path, because fake-gcs-server does not serve the XML listing API the client uses; real GCS serves it.

The registry reads each `BUILDKIT_CACHE_STORE_OPT_<key>` variable and refuses to start, naming the key, when:

- the key is not one its provider knows. A typo fails at start-up and never silently does nothing;
- two names are aliases of one key, such as `region` and `aws_region`;
- the key sets the bucket or container, because the URL owns it;
- the URL is a `file` URL, which takes no options.

The same name in `cache.store.options` and in the Secret is not caught: the kubelet lets the explicit option win before the registry starts, so it sees one variable. Do not set a name in both. Two spellings of one key (`region` in the options and `REGION` in the Secret, which the registry reads as two variables) fail start-up.

The registry's own settings of the store client come first, and your options override them. Credentials the platform injects (web identity tokens, container credentials, the instance metadata service, GKE Workload Identity, Azure workload identity) are found without any option. A misspelt raw provider variable such as `AWS_ALLOW_HTTP` is ignored without a word, because platforms inject variables the registry does not know, so set settings through `cache.store.options`, where a typo is an error. The chart never sets raw provider variables. Logs name option keys and never print their values.

#### AWS S3

Create the bucket, then give the registry a role. The policy below limits it to one bucket and the prefix `buildkit/`. Replace `example-build-cache` and the prefix with yours:

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Sid": "ListPrefix",
      "Effect": "Allow",
      "Action": "s3:ListBucket",
      "Resource": "arn:aws:s3:::example-build-cache",
      "Condition": {"StringLike": {"s3:prefix": ["buildkit", "buildkit/*"]}}
    },
    {
      "Sid": "ObjectsUnderPrefix",
      "Effect": "Allow",
      "Action": ["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:AbortMultipartUpload"],
      "Resource": "arn:aws:s3:::example-build-cache/buildkit/*"
    }
  ]
}
```

With EKS Pod Identity, let the Pod Identity agent hand the role to the registry's ServiceAccount. The role's trust policy names the service principal `pods.eks.amazonaws.com` with `sts:AssumeRole` and `sts:TagSession`. Associate the role with the ServiceAccount:

```bash
aws eks create-pod-identity-association --cluster-name <cluster> \
  --namespace <release namespace> --service-account <fullname>-registry \
  --role-arn arn:aws:iam::<account>:role/<registry role>
```

`<fullname>` is `buildkit-controller` with the default naming. Pod Identity needs no annotation. With IRSA, set `cache.serviceAccount.annotations` to `eks.amazonaws.com/role-arn: <role arn>` instead. The values:

```yaml
cache:
  store:
    url: s3://example-build-cache/buildkit
    options:
      region: eu-west-1
```

A full file is [`examples/helm-values-store-s3.yaml`](../../examples/helm-values-store-s3.yaml). It uses IRSA, so for Pod Identity drop its `role-arn` annotation: the IRSA webhook would otherwise inject a token that the credential chain prefers.

Add the lifecycle rule from [Lifecycle rule](#lifecycle-rule) to the bucket before the first build.

#### MinIO and other S3-compatible stores

Point the registry at the endpoint and give it keys from a Secret. MinIO over plain HTTP needs `allow_http`:

```yaml
cache:
  store:
    url: s3://build-cache/buildkit
    options:
      endpoint: http://minio.minio.svc:9000
      region: us-east-1
      allow_http: "true"
    secretName: buildkit-cache-store
```

```bash
kubectl -n buildkit-system create secret generic buildkit-cache-store \
  --from-literal=access_key_id=<key> --from-literal=secret_access_key=<secret>
```

Create the bucket first, and give the key list, get, put, delete and multipart rights under the prefix. Leave out `allow_http` for an `https://` endpoint.

#### Google Cloud Storage

Bind the registry's Kubernetes ServiceAccount to a Google service account with Workload Identity, and annotate it:

```yaml
cache:
  store:
    url: gs://example-build-cache/buildkit
  serviceAccount:
    annotations:
      iam.gke.io/gcp-service-account: registry@<project>.iam.gserviceaccount.com
```

The Google service account needs `roles/iam.workloadIdentityUser` for the member `serviceAccount:<project>.svc.id.goog[<release namespace>/<fullname>-registry]`, and a role on the bucket that lists, reads, creates and deletes objects (`roles/storage.objectUser` does). Use a bucket of its own, so that the grant does not reach other data. The registry finds the credentials through the metadata server.

#### Azure Blob Storage

The account name is an option, and the container is the first part of the URL. For workload identity, annotate the ServiceAccount with the identity's client ID and label the pod so that the platform's webhook injects the token:

```yaml
cache:
  store:
    url: az://build-cache/buildkit
    options:
      account_name: examplecachestore
  serviceAccount:
    annotations:
      azure.workload.identity/client-id: <client id>
  podLabels:
    azure.workload.identity/use: "true"
```

The identity needs a role that reads, writes and deletes blobs in the container, such as Storage Blob Data Contributor scoped to it, and a federated credential for the subject `system:serviceaccount:<release namespace>:<fullname>-registry`.

#### Lifecycle rule

An upload that is in progress when the registry stops leaves an incomplete multipart upload that no listing shows, and that the store bills for. Add a rule to the bucket that aborts incomplete multipart uploads one day after they start. For S3:

This command replaces the bucket's whole lifecycle configuration. On a bucket that already has rules, merge this rule into them instead of running it as written.

```bash
aws s3api put-bucket-lifecycle-configuration --bucket example-build-cache \
  --lifecycle-configuration '{"Rules":[{"ID":"abort-incomplete-uploads","Status":"Enabled","Filter":{"Prefix":"buildkit/"},"AbortIncompleteMultipartUpload":{"DaysAfterInitiation":1}}]}'
```

Use the same rule in any S3-compatible store that supports it. GCS needs one too (`AbortIncompleteMultipartUpload`, age 1 day): after a crash, the XML multipart uploads that `object_store` uses on GCS stay billed. Azure has no abort: uncommitted blocks expire after 7 days by themselves.

#### Sizing a store

There is no disk to size. The registry still enforces `cache.maxSize` on what it has stored, and still gives each pool `cache.poolMaxSize` unless the pool sets its own budget, so those values decide how much the bucket holds. Between garbage collections the stored cache can grow past `maxSize`, and uploads in progress hold up to `cache.maxUploadSize` more. Pick a bucket quota, if you set one, above their sum. The registry keeps its index in memory (a few hundred bytes per blob). Upload part buffers are capped at a fixed 48 uploads (12 per worker) of 5 MiB each. An upload beyond that gets `429` with `Retry-After: 1` and the client retries. None of this is configurable.

At start the registry lists the store and reads each manifest record once, and the pod is not ready until that is done. The wait grows with the number of manifests, and a cache of several thousand manifests takes seconds.


<!-- Moved from docs/operations.md:429-467. -->

#### Moving between the volume and a store

The API server refuses any change to a StatefulSet's `volumeClaimTemplates`, and switching between the two forms adds or drops one. `helm upgrade` therefore fails up front, in either direction, and prints steps like these:

```bash
kubectl -n <namespace> delete statefulset <fullname>-registry --cascade=orphan
# rerun your helm upgrade with the new cache.store.url (empty for the volume)
kubectl -n <namespace> delete pvc data-<fullname>-registry-0   # volume to store only, once the new pod is Ready
```

The orphaned pod keeps serving until the new StatefulSet replaces it. The chart sets no retention policy, so the PVC stays until the third command. No data moves in either direction, and the cache starts cold after the switch. A switch from a store to the volume has no third step, because the store's objects stay in the bucket: delete them when you no longer need them.

#### Upgrading to 0.5.0 and rolling back

The 0.5.0 registry uses a new layout, and every 0.4 cache starts cold. On a volume, the first start deletes the 0.4 files, which frees their space. Rolling back to 0.4 on the same volume needs the PVC deleted first, because 0.4 would read the 0.5 directories as blobs: scale the StatefulSet to zero, delete `data-<fullname>-registry-0`, then install 0.4. The `registry` role's `--data-dir` and `BUILDKIT_CACHE_DATA_DIR` are replaced by `--store-url` and `BUILDKIT_CACHE_STORE_URL`, and the role refuses to start while the old variable is set.

### Sizing the volume

This section is about the default volume. With a store URL, see [Sizing a store](#sizing-a-store).

Size `cache.persistence.size` to at least `cache.maxSize` plus `cache.maxUploadSize`. The defaults are 40Gi plus 10Gi, so the 60Gi volume has 10Gi to spare. Garbage collection holds the stored cache to `maxSize` every `gcInterval`, but between runs the store can grow past it, and uploads in progress add up to `maxUploadSize` more on top. A pool budget (`spec.workers.cache.maxSize`) cuts only that pool. Blobs of uploads that no manifest references yet count against both budgets. When the volume is full, pushes fail and pulls keep working.

### Cache trust

A pool decides which callers may write a repository's shared cache with `spec.workers.cache.writers`, in the syntax of `access.rules`. By default a GitHub Actions build writes it when its `event_name` is `push`, `schedule` or `workflow_dispatch` and its `ref_protected` claim is `true`, and every ServiceAccount and `BuildKitClaim` caller writes it. A `merge_group` build does not write it by default, because its queue ref is never protected. A caller whose token has no `event_name` claim, such as a GitLab job, does not write it; list it in `writers` to let it. `writers: []` lets nobody write the shared cache.

Some builds never write the shared cache, whatever `writers` says, because they can run code from forks or from unreviewed refs:

- GitHub Actions events `pull_request`, `pull_request_target`, `workflow_run`, `issue_comment`, `pull_request_review`, `pull_request_review_comment`, `deployment` and `deployment_status`;
- GitLab pipelines whose `pipeline_source` is `merge_request_event`, `external_pull_request_event` or `parent_pipeline`.

An OIDC build that may not write the shared cache and whose token has a `ref` claim writes a branch cache instead. Its id is a hash of the shared cache's scope, the repository, the ref and, for the events above, the event, so each branch and each pull request (`refs/pull/<n>/merge`) has its own, and a `pull_request_target` build never shares one with a push to its base ref. The build reads and writes its branch cache only. When the branch cache lacks a manifest or a layer, the registry answers the read from the shared cache, so the first run of a branch starts warm. Once a branch has its own cache, it sees newer shared entries only for the steps it rebuilds. A build of another branch cannot read or write it, and a trusted build never reads any branch cache, so nothing an unprotected branch or a fork writes reaches a trusted build. An untrusted build without a `ref` claim only reads the shared cache. The pod carries the branch cache's id in the annotation `buildkit.smrt-devops.net/branch-scope`, next to `scope` and `tier`. There is no setting for branch caches.

Every branch of a repository shares its shared cache, so pin `event_name` and `ref_protected: "true"` in every GitHub `writers` rule, and `ref_protected` and `pipeline_source` in every GitLab one. A rule that matches only the repository lets a build of any branch plant what the protected branch then reads. See [`examples/pool-cache.yaml`](../../examples/pool-cache.yaml).

The rights come from the worker pod's live allocation, so they end with it, and a build cannot read or write the cache of another repository. Anyone who may patch pods in a pool namespace can change that allocation, and so write any cache of the pool. Within one repository's shared cache, the untrusted builds of the repository read everything that a trusted build exported, intermediate stages included (`mode=max`). Keep secrets out of every build stage that a trusted build caches. `spec.workers.cache.scope: pool` makes every caller of a pool share one cache: use it only when they are one trust domain. Branch caches stay per repository under it.

Branch caches count against the pool's budget (`spec.workers.cache.maxSize`) with everything else, and the least recently used manifests go first. A burst of pull request builds can therefore evict older manifests of the shared cache. The registry stores a layer once, however many caches of the store link it. A branch build does not upload a layer that the shared cache already holds. Its manifest may reference that layer, and the registry links it into the branch cache. The registry links only layers of the build's own shared cache. The build uploads a layer that another repository or branch holds, because the registry does not mount blobs across repositories.


<!-- Moved from helm/buildkit-controller/README.md:266-295. -->

## Build cache

`cache.enabled` (on by default) runs the cache registry, a one-replica
StatefulSet that only worker pods reach, with one volume (`cache.persistence`) or, with `cache.store.url`, an object store,
over mTLS with the internal CA. Allocations carry `--cache-to` and
`--cache-from` flags for it. A caller that a pool's `spec.workers.cache.writers`
rules do not trust never writes the shared cache. With a `ref` claim it writes a
cache of its own branch or pull request, and the registry answers what that
lacks from the shared one; without one it gets `--cache-from` only. By default pushes, schedules and
`workflow_dispatch` runs on a protected ref and in-cluster callers write the
shared cache. Each repository has its own cache unless the pool sets
`spec.workers.cache.scope: pool`. `cache.maxSize` bounds the whole store and
`cache.poolMaxSize` each pool without `spec.workers.cache.maxSize`. A volume
needs room for `cache.maxSize` plus `cache.maxUploadSize`; a store has no disk to size.

With `cache.store.url` the registry keeps the cache in an object store and the pod has no
volume (`examples/helm-values-store-s3.yaml`). Give it credentials through the platform
(`cache.serviceAccount.annotations`) or a Secret (`cache.store.secretName`). A key in
`cache.store.options` that the provider does not know stops the registry at start-up. Worked examples for S3, MinIO, GCS and Azure, the bucket lifecycle rule and the outage behaviour are in [operations.md](build-cache.md#choosing-the-volume-or-a-store).

The API server refuses any change to a StatefulSet's volume claims, so switching an existing
release between the volume and a store (either way) makes `helm upgrade` fail with the
steps to take. The cache starts cold after the switch and no data moves:

1. `kubectl -n <ns> delete statefulset <fullname>-registry --cascade=orphan`
2. Rerun `helm upgrade` with the new `cache.store.url` (empty for the volume).
3. Volume to store only, once the new pod is Ready: `kubectl -n <ns> delete pvc data-<fullname>-registry-0`.

Rolling back to 0.4 on a volume needs the PVC deleted first, and every upgrade to 0.5.0 starts the cache cold ([operations.md](build-cache.md#upgrading-to-050-and-rolling-back)).

