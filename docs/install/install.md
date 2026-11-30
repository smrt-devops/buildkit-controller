# Install the chart

This page is the reference install. Check the [requirements](requirements.md) first, and choose how CI reaches the controller on the [Exposure](exposure.md) page, because that choice sets some of the values below.

## Get the chart

<a id="1-install"></a>

Each release publishes the chart in three forms. They hold the same chart.

- **The OCI chart (recommended).** `oci://ghcr.io/smrt-devops/charts/buildkit-controller`, with `--version 0.6.0`. It needs no checkout.
- **The release asset.** `https://github.com/smrt-devops/buildkit-controller/releases/download/v0.6.0/buildkit-controller-0.6.0.tgz`.
- **A checkout of the release tag.** `git checkout v0.6.0`, then install `helm/buildkit-controller`. A checkout installs the image of its `Chart.yaml` `appVersion`, so check out a tag, not a branch.

The commands on this page use the OCI chart. To use another form, replace the chart reference and drop `--version`.

### Verify a release

The release workflow signs the image and the OCI chart with cosign (keyless, through GitHub OIDC). It attaches build provenance to the image and to both forms of the chart, and an SPDX SBOM to each platform image. Each release's notes give the digests and these commands with the values filled in:

```sh
IMAGE=ghcr.io/smrt-devops/buildkit-controller DIGEST=sha256:<image digest from the release notes>
cosign verify "$IMAGE@$DIGEST" \
  --certificate-identity https://github.com/smrt-devops/buildkit-controller/.github/workflows/release.yml@refs/tags/v0.6.0 \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  --certificate-github-workflow-trigger push \
  --certificate-github-workflow-ref refs/tags/v0.6.0
gh attestation verify "oci://$IMAGE@$DIGEST" -R smrt-devops/buildkit-controller \
  --signer-workflow smrt-devops/buildkit-controller/.github/workflows/release.yml --source-ref refs/tags/v0.6.0

CHART=ghcr.io/smrt-devops/charts/buildkit-controller CHART_DIGEST=sha256:<chart digest from the release notes>
cosign verify "$CHART@$CHART_DIGEST" \
  --certificate-identity https://github.com/smrt-devops/buildkit-controller/.github/workflows/release.yml@refs/tags/v0.6.0 \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  --certificate-github-workflow-trigger push \
  --certificate-github-workflow-ref refs/tags/v0.6.0
gh attestation verify "oci://$CHART@$CHART_DIGEST" -R smrt-devops/buildkit-controller \
  --signer-workflow smrt-devops/buildkit-controller/.github/workflows/release.yml --source-ref refs/tags/v0.6.0

curl -sSfLO https://github.com/smrt-devops/buildkit-controller/releases/download/v0.6.0/buildkit-controller-0.6.0.tgz
gh attestation verify buildkit-controller-0.6.0.tgz -R smrt-devops/buildkit-controller \
  --signer-workflow smrt-devops/buildkit-controller/.github/workflows/release.yml --source-ref refs/tags/v0.6.0
```

The extra flags bind the signature to a push of a `v*` tag to this workflow. Also check that the source commit is on `main`, for example `git merge-base --is-ancestor <commit> origin/main` with the commit from `gh attestation verify --format json`. The release gate runs inside the workflow it protects, so this check is yours to make. [Security](../../SECURITY.md#what-protects-releases) says what else protects a release.

The SBOM attestations sit on the per-platform image digests, not on the index digest, so `cosign verify-attestation --type spdxjson` takes the digest of the platform you run.

To run exactly the image you verified, pin its digest with `--set image.tag=0.6.0@sha256:<digest>`.

## Prepare the pool namespaces

Create each namespace that will hold a pool before you install, and label it for privileged pods. The chart writes a Role into each namespace in `watchNamespaces`, and it does not create namespaces.

```sh
kubectl create namespace ci
kubectl label namespace ci pod-security.kubernetes.io/enforce=privileged
```

## Install

Write the values into a file. This one serves pools in the `ci` namespace, accepts GitHub Actions tokens, and puts the API on the HTTPS listener `api` of the Gateway `bk` in `gateway-system`. [Required values](#required-values) below says which keys every install needs:

```yaml
# values.yaml
edge:
  serverName: bk.example.com      # the DNS name clients use; it goes in the serving certificate
watchNamespaces: [ci]             # pool namespaces; the controller gets a Role in each
auth:
  oidc:
    - url: https://token.actions.githubusercontent.com
      audiences: [buildkit-controller]
gateway:
  api:
    parentRefs: [{name: bk, namespace: gateway-system, sectionName: api}]
workerNetwork:
  # Your cluster's pod, Service and node ranges. These are kind's defaults; on EKS, GKE
  # or AKS read them from the cluster (see Worker security). Do not copy them.
  clusterCIDRs: [10.244.0.0/16, 10.96.0.0/12, 10.0.0.0/16]
```

Then install:

```sh
helm install bk oci://ghcr.io/smrt-devops/charts/buildkit-controller --version 0.6.0 \
  -n buildkit-system --create-namespace -f values.yaml
```

The release namespace (`buildkit-system` here) holds the controller and its CA Secret. Never list it in `watchNamespaces`; the chart refuses to render if you do.

[examples/helm-values.yaml](https://github.com/smrt-devops/buildkit-controller/blob/main/examples/helm-values.yaml) is a fuller file. It adds a pool, sizes the per-address caps for a Gateway, and shows a LoadBalancer Service as the alternative to the Gateway.

> [!WARNING]
> Without `watchNamespaces`, the controller serves every namespace. The chart then renders a ClusterRole that can create, patch and delete pods, create Secrets, and create and patch ServiceAccounts and NetworkPolicies in every namespace, `kube-system` included. Anyone who takes over the controller can then start pods as any ServiceAccount in the cluster. See [Namespace scope](#namespace-scope).

### Required values

- `edge.serverName` is always required. The chart fails to render without it.
- `gateway.api.parentRefs`, or `gateway.parentRefs` for both routes, is required unless `service.type` is `LoadBalancer` or `gateway.enabled` is `false`.
- With a `tcp://` `edge.endpoint`, `gateway.edge.parentRefs` (or `gateway.parentRefs`) is required too, under the same exceptions. The API and the edge then need different listeners: HTTPS for the API and TLS passthrough for the edge. See [Exposure](exposure.md).

The chart ships no OIDC issuer. Without `auth.oidc`, only Kubernetes ServiceAccount tokens authenticate. See [Authentication and access rules](authentication.md).

`values.schema.json` checks every value and refuses keys it does not know, so a misspelt key fails `helm install` instead of being ignored. Every value, its default and its meaning are in the [Helm values reference](../reference/helm-values.md).

### Check the install

```sh
kubectl -n buildkit-system rollout status deployment/buildkit-controller
kubectl -n buildkit-system get pods
```

The install notes that `helm install` prints end with warnings for settings that need attention, such as an empty `watchNamespaces` or `workerNetwork.clusterCIDRs`. Read them before you add pools.

## What the chart installs

Object names start with `<fullname>`, which is `buildkit-controller` unless you set `nameOverride` or `fullnameOverride`. The release name is not part of it, so two releases in one namespace need different `fullnameOverride` values.

- Both CRDs, `BuildKitPool` and `BuildKitClaim`, from `crds/`. Helm applies `crds/` on the first install only. See [Upgrade](upgrade.md) for how to apply them later.
- A Deployment that runs the API, the mTLS edge and the reconciler. It has 2 replicas by default, and one of them leads. Its config file is in the ConfigMap `<fullname>-config`.
- A Service for the API and edge ports, and a ClusterIP Service `<fullname>-metrics` for the ops port.
- Gateway API routes to the Service (unless `gateway.enabled` is `false`).
- RBAC, described under [Namespace scope](#namespace-scope).
- A PodDisruptionBudget, when the replica count is above `podDisruptionBudget.minAvailable`.
- With `cache.enabled` (the default), the cache registry: a one-replica StatefulSet `<fullname>-registry` with one PersistentVolumeClaim (none with `cache.store.url`), its Service, ServiceAccount and RBAC, and a NetworkPolicy. See [Build cache](build-cache.md).
- Optionally:
  - a HorizontalPodAutoscaler (`autoscaling.enabled`);
  - a ServiceMonitor (`metrics.serviceMonitor.enabled`);
  - Envoy Gateway BackendTrafficPolicies (`gateway.envoy.enabled`);
  - the objects in `gateway.extraManifests`;
  - one `BuildKitPool` per `pools` entry.

The controller creates more objects at run time: the CA Secret `<fullname>-ca`, the CA bundle ConfigMap `<fullname>-ca-bundle`, the registry TLS Secret `<fullname>-registry-tls`, the Lease `<fullname>-leader`, and in each pool namespace a ServiceAccount, a NetworkPolicy, worker pods and their Secrets. [Uninstall](uninstall.md) lists what stays behind.

## Namespace scope

`watchNamespaces` decides where the controller serves pools and how much it may do in the cluster.

### With `watchNamespaces` set

The controller watches pools and worker pods in the listed namespaces only. A pool in any other namespace gets no status and no pods. To add a pool namespace, create and label it, add it to the list, and run `helm upgrade`. The config changes, so the Deployment rolls and the new replicas pick it up.

The chart renders a Role `<fullname>-<release namespace>-workload` and its RoleBinding in each listed namespace. The Role grants:

- `buildkitpools`: get, list and watch, and patch on `buildkitpools/status`;
- pods: get, list, watch, create, patch and delete;
- Secrets: create only. A worker Secret is owned by its pod, and the garbage collector deletes it with the pod;
- ServiceAccounts and NetworkPolicies: create and patch;
- PersistentVolumeClaims: list and delete. The leader uses this once per process, at its first leadership term, to remove cache volumes that 0.1.0 created.

When the cache is on, the registry gets a Role `<fullname>-registry-<release namespace>` in each listed namespace, with get, list and watch on `buildkitpools` and pods. It reads them to check each worker that connects.

### With `watchNamespaces: []` (the default)

The chart grants the same rights through a ClusterRole and ClusterRoleBinding, in every namespace, `kube-system` included. The registry's ClusterRole lets it read every pod in the cluster, inline environment values included. `helm install` prints a warning in this mode.

### Grants in both modes

- A ClusterRole for `create` on `tokenreviews`, to check ServiceAccount tokens. This is the only cluster-wide grant when `watchNamespaces` is set.
- A Role in the release namespace for:
  - the Lease `<fullname>-leader` (create, and get, list, watch and update by name);
  - Secrets: create, plus get, list, watch and update on `<fullname>-ca`, get and update on `<fullname>-registry-tls` when the cache is on, and get, list and watch on `edge.tls.secretName` when it is set;
  - Events: create;
  - ConfigMaps: create, and patch on `<fullname>-ca-bundle`;
  - `buildkitclaims`: get, list, watch, create, delete and patch, and get, patch and update on `buildkitclaims/status`. Every API allocation is a claim in the release namespace.
- For each namespace in `claims.namespaces`, a Role with create and delete on Secrets, without get, so the controller cannot read the Secrets there, and patch on `buildkitclaims`, to record on a claim the uid of the Secret it created. It also covers `buildkitclaims` when `watchNamespaces` is set; with `watchNamespaces: []`, a ClusterRole grants get, list and watch on `buildkitclaims` and get, patch and update on their status. See [In-cluster claims](../ci/in-cluster.md).

## Configuration

The chart renders one YAML file from the values into the ConfigMap `<fullname>-config`, and the controller reads it at startup. There is no live reload. The Deployment carries a checksum of the file, so any change rolls the pods. Each old replica drains its open builds first, for up to 24 hours and 5 minutes by default (see [Lifecycle and maintenance](../operate/lifecycle.md)).

The [configuration reference](../reference/configuration.md) lists every key of the file, its default, and whether the chart sets it. The chart does not expose `kube.*`, `leaderElection.*` (apart from the Lease name, which it sets to `<fullname>-leader`) or `edge.upstreamConnectTimeout`. They keep their defaults, and the schema refuses them as values.

### How bad values fail

Most mistakes stop `helm install` or `helm upgrade`: the schema refuses unknown keys and wrong types, and the templates fail on contradictions such as `edge.allocationDomain` without a `tcp://` endpoint.

Some checks run only in the controller. It exits with code 2 and the pod goes into `CrashLoopBackOff` when:

- a value fails validation, for example an `auth.oidc[].url` with a `?` or `#`, a `proxyProtocol.trustedCIDRs` entry shorter than /8 (IPv4) or /32 (IPv6), or a duration over its cap. The controller lists every validation error at once;
- the file does not parse, or holds an unknown key. Parsing stops at the first error;
- the file cannot be read, or `POD_NAME` or `POD_NAMESPACE` is missing (the chart sets both);
- the `edge.tls.secretName` Secret is not a valid serving certificate.

Read the reason with `kubectl -n buildkit-system logs deployment/buildkit-controller --previous`.

If `workerNetwork.clusterCIDRs` is empty, the controller starts and logs a warning, because it cannot tell the cluster's addresses from others. See [Worker egress](worker-security.md#worker-egress).

## Next steps

- [Exposure](exposure.md) and [TLS and certificates](tls.md), to finish how clients reach the controller.
- [Authentication and access rules](authentication.md), then [Designing pools](pools.md) for the first pool.
- [First build on a real cluster](../get-started/first-build.md), to run a build end to end.
