# Build cache

The chart runs a cache registry for BuildKit's registry cache by default (`cache.enabled: true`). This page explains how it works, how to keep its data on a volume or in an object store, how to size it, and which builds may write it. Every value named here is listed with its default in [Helm values](../reference/helm-values.md#cache). For what builds see while the registry or its store is down, see [Troubleshooting](../operate/troubleshooting.md).

## How the cache works

The cache registry is a role of the controller binary. The chart runs it as a one-replica StatefulSet, `<fullname>-registry`, in the release namespace. It serves the part of the OCI distribution API that BuildKit's registry cache exporter and importer use: blob upload, blob and manifest reads, and manifest writes. It checks each blob against its digest while the blob streams in.

The allocation response carries the cache flags, and the client passes them to buildx. Repositories are named `<namespace>/<pool>/<scope>`, and `<tag>` is the request's `cacheKey`, or the pool name when the request has none. A trusted build gets:

```
--cache-from type=registry,ref=<registry>/<namespace>/<pool>/<scope>:<tag>
--cache-to   type=registry,ref=<registry>/<namespace>/<pool>/<scope>:<tag>,mode=max,ignore-error=true,oci-mediatypes=true
```

An untrusted build with a branch scope gets the same two flags with `<branch-scope>` in place of `<scope>`. An untrusted build without one gets only the `--cache-from` line for `<scope>`. A request with `cache: none` gets no flags, and a client that does not pass the flags builds without a cache.

`ignore-error=true` covers the export only, so a registry that cannot take the export never fails the build. The import is different. BuildKit reads the cache manifest at the start of the build and fetches the matched layers later. If the registry restarts, or garbage collection removes those layers, in between, the build can fail.

### Who may reach it

The registry accepts a connection only from a worker. Each worker pod holds a client certificate from the client CA, and the registry trusts no other anchor for clients. The chart also adds a NetworkPolicy that admits worker pods on port 5000 and any source on the metrics port (`metrics.port`). That policy is defence in depth only. Anyone who can create pods can forge the worker labels, so mTLS is the boundary. There are no registry credentials for a build to steal or for you to manage.

The registry finds the worker's pod from its certificate and reads the pod's live allocation. The leader writes three annotations on the pod when it binds a claim: `buildkit.smrt-devops.net/scope` (whose cache it is), `buildkit.smrt-devops.net/tier` (`trusted` or `untrusted`) and, for some untrusted builds, `buildkit.smrt-devops.net/branch-scope`. A pod with no live allocation gets nothing. [Cache trust](#cache-trust) says how the leader picks the scope and tier.

> [!WARNING]
> The registry trusts those annotations. Anyone who may patch pods in a pool namespace can write any cache of that pool. Grant `pods/patch` there only to cluster admins.

## Choosing the volume or a store

The registry keeps its data on a volume or in an object store. `cache.store.url` decides which.

| | Volume (`cache.store.url: ""`, the default) | Object store (`s3://`, `gs://` or `az://`) |
|---|---|---|
| Where the data lives | One PVC, `data-<fullname>-registry-0`, sized by `cache.persistence.size` | A bucket or container, under the URL's prefix |
| Pod | StatefulSet with a `volumeClaimTemplates` entry | StatefulSet with no volume claim and no data volume. The root filesystem stays read-only. |
| What you size | The volume (see [Sizing the volume](#sizing-the-volume)) | Nothing on the cluster (see [Sizing a store](#sizing-a-store)) |
| Credentials | None | Workload identity or a Secret |

Both forms run one replica, and both keep the cache across a pod or node loss. Pick the volume when you have a fast StorageClass and no cloud account to give the registry. Pick a store when the cache should outlive the node pool, or the cluster has no suitable StorageClass. With a store URL the chart ignores `cache.persistence`.

The store settings are:

- `cache.store.url`: `s3://<bucket>[/<prefix>]`, `gs://<bucket>[/<prefix>]` or `az://<container>[/<prefix>]`. The registry refuses every other scheme.
- `cache.store.options`: provider settings such as `region` or `endpoint`. The chart passes each entry to the registry as the variable `BUILDKIT_CACHE_STORE_OPT_<key>`. Values are strings.
- `cache.store.secretName`: a Secret in the release namespace for static credentials. The pod reads its keys through `envFrom` with the same `BUILDKIT_CACHE_STORE_OPT_` prefix, so each key is an option.
- `cache.serviceAccount.annotations`: annotations on the registry's own ServiceAccount, `<fullname>-registry`, for workload identity. The top-level `serviceAccount.annotations` goes on the controller's ServiceAccount and does not reach the registry.
- `cache.podLabels`: extra labels on the registry pod, for platforms whose webhook selects pods by label.

The registry needs list, get, put and delete rights under its prefix. The controller's RBAC does not change.

Give the registry a prefix, or a bucket, that nothing else writes to. At start the registry rebuilds its index from what it finds under the prefix, so anyone who can write there can plant cache content. Scope its credentials to that prefix.

### Option keys

Options are the provider's own configuration keys, for example:

- S3: `region`, `endpoint`, `allow_http`, `access_key_id`, `secret_access_key`, `session_token`.
- GCS: `service_account_key`.
- Azure: `account_name`, `account_key`.

The registry matches names in lower case, so `ACCESS_KEY_ID` and `access_key_id` are the same key. It refuses to start, and names the key but never its value, when:

- the provider does not know the key, so a typo fails at start-up instead of doing nothing;
- two names are aliases of one key, such as `region` and `aws_region`;
- the key sets the bucket or container, which the URL owns;
- the URL is a `file://` URL, which takes no options.

If the same name appears in `cache.store.options` and in the Secret, the kubelet keeps the explicit option and the registry sees one variable, so this is not caught. Two spellings of one key, such as `region` in the options and `REGION` in the Secret, reach the registry as two variables and fail start-up.

Your options override the registry's own client settings. Credentials that the platform injects need no option: web identity tokens, container credentials, the instance metadata service, GKE Workload Identity and Azure workload identity. The registry does not check raw provider variables such as `AWS_ALLOW_HTTP`, because platforms inject variables it does not know, so a misspelt one is ignored. Set provider settings through `cache.store.options`, where a typo is an error.

The project tests the S3 and Azure paths on kind against MinIO and Azurite (`cargo xtask registry-verify --store minio` and `--store azure`). It does not test GCS, because fake-gcs-server does not serve the XML listing API that the client uses.

### AWS S3

Create the bucket and a role for the registry. This policy limits the role to one bucket and the prefix `buildkit/`:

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

With IRSA, put the role on the registry's ServiceAccount through `cache.serviceAccount.annotations`:

```yaml
cache:
  store:
    url: s3://example-build-cache/buildkit
    options:
      region: eu-west-1
  serviceAccount:
    annotations:
      eks.amazonaws.com/role-arn: arn:aws:iam::<account>:role/<registry role>
```

[`examples/helm-values-store-s3.yaml`](../../examples/helm-values-store-s3.yaml) is a full values file with IRSA.

With EKS Pod Identity, leave out the annotation, because the IRSA webhook would inject a token that the credential chain prefers. The role's trust policy names the service principal `pods.eks.amazonaws.com` with `sts:AssumeRole` and `sts:TagSession`. Associate the role with the registry's ServiceAccount (`<fullname>` is `buildkit-controller` with the default naming):

```bash
aws eks create-pod-identity-association --cluster-name <cluster> \
  --namespace <release namespace> --service-account <fullname>-registry \
  --role-arn arn:aws:iam::<account>:role/<registry role>
```

Add the [lifecycle rule](#lifecycle-rule) to the bucket before the first build.

### MinIO and other S3-compatible stores

Set the endpoint and take the keys from a Secret. MinIO over plain HTTP needs `allow_http`. Leave it out for an `https://` endpoint.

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
kubectl -n <release namespace> create secret generic buildkit-cache-store \
  --from-literal=access_key_id=<key> --from-literal=secret_access_key=<secret>
```

Create the bucket first, and give the key list, get, put, delete and multipart rights under the prefix.

### Google Cloud Storage

Bind the registry's ServiceAccount to a Google service account with Workload Identity:

```yaml
cache:
  store:
    url: gs://example-build-cache/buildkit
  serviceAccount:
    annotations:
      iam.gke.io/gcp-service-account: registry@<project>.iam.gserviceaccount.com
```

The Google service account needs `roles/iam.workloadIdentityUser` for the member `serviceAccount:<project>.svc.id.goog[<release namespace>/<fullname>-registry]`, and a role on the bucket that lists, reads, creates and deletes objects, such as `roles/storage.objectUser`. Use a bucket of its own so the grant reaches no other data. The registry gets its credentials from the metadata server.

### Azure Blob Storage

The account name is an option, and the container is the first part of the URL. For workload identity, put the identity's client ID on the ServiceAccount and label the pod, so that the platform's webhook injects the token:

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

### Lifecycle rule

An upload that is in progress when the registry stops leaves an incomplete multipart upload. No listing shows it, and the store bills for it. Add a rule that aborts incomplete multipart uploads one day after they start.

On S3, this command replaces the bucket's whole lifecycle configuration. If the bucket already has rules, merge this one into them instead.

```bash
aws s3api put-bucket-lifecycle-configuration --bucket example-build-cache \
  --lifecycle-configuration '{"Rules":[{"ID":"abort-incomplete-uploads","Status":"Enabled","Filter":{"Prefix":"buildkit/"},"AbortIncompleteMultipartUpload":{"DaysAfterInitiation":1}}]}'
```

Use the same rule on any S3-compatible store that supports it. GCS needs one too (`AbortIncompleteMultipartUpload`, age 1 day), because the registry uses XML multipart uploads there. Azure has no abort rule, and uncommitted blocks expire on their own after 7 days.

## Sizing

### Limits and garbage collection

Two budgets bound what the cache holds:

- `cache.maxSize` (40Gi) is the budget of the whole store.
- Each pool's caches share the pool's `spec.workers.cache.maxSize`, or `cache.poolMaxSize` (10Gi) when the pool sets none ([BuildKitPool](../reference/buildkitpool.md)). The pool budgets together may exceed `cache.maxSize`, and then the whole-store budget decides.

Each item costs its blob bytes plus 64 KiB for each index entry it adds: a blob link, a manifest, each reference in a manifest, and a tag. So many tags or tiny manifests use up a budget too, and the in-memory index stays small.

Garbage collection runs at start-up and every `cache.gcInterval` (10 minutes). Per pool and then over the whole store, it keeps the newest items while they fit the budget: manifests by their last pull or push, and blobs of uploads that no manifest references yet by when they were linked or last read. An item that does not fit is removed and the scan goes on, so one oversized push cannot empty a pool. Within a pool, branch caches and the shared cache compete by age alone. Over the whole store, the shared caches of every pool are kept first and branch caches get the room that is left, so branch caches are evicted first, oldest first, and a shared cache goes only once no branch cache is left. One pool's pull request builds therefore cannot push out another pool's shared caches. A mark and sweep then deletes blobs that nothing references. While the registry cannot list pools, it evicts nothing for a pool budget.

Between collections the stored cache can grow past `cache.maxSize`, but only so far. The registry refuses a blob or manifest commit with `429` when the stored bytes plus the bytes of uploads in progress would pass `cache.maxSize` plus `cache.maxUploadSize`. It keeps refusing until the next collection brings the store back within budget, and logs a warning while it does. Exports carry `ignore-error=true`, so those builds still succeed, uncached.

Other limits:

- A blob over `cache.maxBlobSize` (5Gi) is refused.
- Uploads in progress may hold `cache.maxUploadSize` (10Gi) together. One worker may hold a quarter of it, or one `cache.maxBlobSize` if that is larger, and the workers of one pool half of it, and they get `429` beyond that. Likewise at most 1024 uploads are open at once, 64 for one worker and 512 for one pool. An upload session idle for 1 hour is deleted. An upload that has received bytes and then sees no request for 2 minutes is deleted at the next collection, or as soon as another upload needs the space, so idle uploads cannot hold the space for long.
- The registry holds at most 16 manifest pushes at once. A push that finds no free slot gets `429` with `Retry-After: 1`, and a manifest body must arrive within 30 s. A manifest whose media type is not a visible-ASCII `type/subtype` is refused with `400 MANIFEST_INVALID`.
- The registry takes at most 64 connections from one address and gives each TLS handshake 5 s.

The registry flags behind these values are listed in [Configuration](../reference/configuration.md#cache-registry-command-line), if you run the `registry` role yourself.

### Sizing the volume

Set `cache.persistence.size` to at least `cache.maxSize` plus `cache.maxUploadSize`, with some headroom for the filesystem. The commit check above keeps stored and uploading bytes within that sum. The defaults are 40Gi plus 10Gi, so the 60Gi volume has 10Gi to spare. When you raise `cache.maxSize`, raise `cache.persistence.size` with it. If the volume fills anyway, pushes fail and pulls keep working.

The volume directory belongs to the registry. At start-up the registry deletes any file in it that is not part of its layout.

### Sizing a store

A store has no disk to size, but the same budgets and commit check apply, so a bucket holds at most about `cache.maxSize` plus `cache.maxUploadSize`. If you set a bucket quota, set it above that sum.

Uploads to a bucket go through part buffers of 5 MiB. The registry has 48 of them, and one worker may hold 12. An upload that finds none free gets `429` with `Retry-After: 1`, and BuildKit retries. These numbers are fixed.

At start the registry lists the store and reads each manifest record once, and the pod is not ready until it has done so. That time grows with the number of manifests. The project has not measured it.

## Cache trust

Two pool settings decide who shares a cache and who may write it.

### Scope and trust tiers

`spec.workers.cache.scope` sets whose cache it is:

- `identity`, the default, gives each caller its own scope. A GitHub Actions token is scoped to its `repository_id` claim, another OIDC token with a `repository` claim to that name, and any other OIDC token to its `sub`. The issuer is always part of the scope. A ServiceAccount is scoped to its namespace and name, and a `BuildKitClaim` to its namespace. Every branch and pull request of one repository shares that repository's scope.
- `pool` puts every caller the pool admits in one scope. Use it only when the pool's access rules admit a single trust domain. Branch caches stay per repository under it.

`spec.workers.cache.writers` lists, in the syntax of `access.rules`, the callers whose builds are trusted to write the scope's cache:

- Unset, every ServiceAccount and `BuildKitClaim` caller is trusted. An OIDC caller is trusted when its `event_name` is one of the default trusted events (`push`, `schedule`, `workflow_dispatch`) and its `ref_protected` claim is `true`. `merge_group` is not trusted, because its queue ref is never protected. A token with no `event_name` claim, such as a GitLab job's, is untrusted until a `writers` rule matches it.
- `writers: []` trusts nobody.
- Some builds are never trusted, whatever `writers` says, because they can run code from forks or unreviewed refs. They are the GitHub events and GitLab `pipeline_source` values in [Cache trust lists](../reference/conditions-and-labels.md#cache-trust-lists), generated from the code. They include `pull_request`, `pull_request_target`, `merge_request_event` and `external_pull_request_event`.

Every branch of a repository shares the repository's cache. Pin `event_name` and `ref_protected: "true"` in every GitHub `writers` rule, and `ref_protected` and `pipeline_source` in every GitLab one. A rule that matches only the repository lets a build of any branch plant content that the protected branch then reads. [`examples/pool-cache.yaml`](../../examples/pool-cache.yaml) shows such rules.

### Branch caches

An untrusted OIDC build whose token has a `ref` claim gets a branch cache of its own instead of write access. Its id is a hash of the scope, the repository, the ref and, for a never-trusted event, the event. So each branch and each pull request (`refs/pull/<n>/merge`) has its own branch cache, and no crafted ref can reach another caller's. The build reads and writes its branch cache only. When the branch cache lacks a manifest or a layer, the registry answers the read from the shared cache, so the first run of a branch starts warm. Once a branch has its own cache manifest, it sees newer shared entries only for the steps it rebuilds. There is no setting for branch caches.

Two kinds of untrusted build get no branch cache and only read the shared cache:

- a build whose token has no `ref` claim;
- a GitHub build of a never-trusted event whose `ref` is not a pull request ref. `pull_request_target`, `issue_comment`, `workflow_run`, `deployment` and `deployment_status` runs carry the base or default branch as their `ref`, so every fork-triggered run would share one branch cache, and one run could plant content for the next.

What this guarantees:

- A trusted build never reads a branch cache, so nothing an unprotected branch or a fork writes reaches it.
- A build cannot read or write another scope's or another branch's cache, whatever `--cache-to` it passes. The rights come from the pod's live allocation and end with it.
- The registry never mounts a blob from one repository into another. It makes one exception: a manifest pushed to a branch cache may reference a layer that the shared cache of the same scope holds, and the registry links that layer in. The branch could already read it through the fallback. A layer that only another repository or branch holds must be uploaded again. Each layer is stored once, however many caches link it.
- Untrusted builds of a repository read everything a trusted build exported, intermediate stages included (`mode=max`). Keep secrets out of every build stage that a trusted build caches.

Branch caches count against the pool budget like everything else, so a burst of pull request builds can evict older manifests of the shared cache of the same pool. When the store as a whole is over `cache.maxSize`, branch caches go first (see [Limits and garbage collection](#limits-and-garbage-collection)). A branch manifest that names a manifest of the shared cache, such as an image index over the shared platform manifests, gets its own copy of those manifests, so the branch keeps the whole tree after the shared cache evicts it.

## Moving between the volume and a store

The API server refuses any change to a StatefulSet's `volumeClaimTemplates`, and a switch between the volume and a store adds or drops one. So `helm upgrade` fails up front, in either direction, and prints these steps:

```bash
kubectl -n <release namespace> delete statefulset <fullname>-registry --cascade=orphan
# rerun your helm upgrade with the new cache.store.url ("" for the volume)
kubectl -n <release namespace> delete pvc data-<fullname>-registry-0   # volume to store only, once the new pod is Ready
```

The orphaned pod keeps serving until the new StatefulSet replaces it. No data moves, and the cache starts cold. The chart sets no PVC retention policy, so the PVC stays until you delete it. After a move from a store to the volume, the old objects stay in the bucket. Delete them when you no longer need them.

The check reads the live StatefulSet with `lookup`, so `helm template`, Argo CD and Flux skip it. There the switch fails when the API server refuses the update. Run the same steps (see [GitOps and air-gapped installs](gitops-and-air-gapped.md)).

## Upgrading to 0.5.0 and rolling back

The 0.5.0 registry stores its data in a new layout, so every cache from 0.4 starts cold. On a volume, the first start of 0.5.0 deletes the 0.4 files and frees their space. Rolling back to 0.4 on the same volume needs the PVC deleted first. If you run the `registry` role yourself, `--store-url` and `BUILDKIT_CACHE_STORE_URL` replace `--data-dir` and `BUILDKIT_CACHE_DATA_DIR`, and the role refuses to start while the old variable is set. The steps are in [Upgrade](upgrade.md).
