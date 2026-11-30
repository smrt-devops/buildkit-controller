# GitOps and air-gapped installs

## Rendering without a cluster

`helm install` and `helm upgrade` read the cluster while they render. `helm template` does not, and neither does a GitOps tool that renders with it. Three parts of the chart depend on what Helm can see.

### CRDs

`helm template` leaves out `crds/` unless you pass `--include-crds`. Helm itself only creates CRDs on the first install and never upgrades them (see [Upgrade](upgrade.md)). Whatever tool you use, make sure the CRDs in the cluster match the chart before the controller starts: apply them with `--include-crds` output, with `helm show crds`, or with your tool's own CRD setting. For example, a Flux `HelmRelease` replaces CRDs on upgrade with `spec.upgrade.crds: CreateReplace`.

### Envoy policies and the ServiceMonitor

Two features render only when Helm's capabilities list the API they need:

| Value | Needs | Without it |
|---|---|---|
| `gateway.envoy.enabled: true` | `gateway.envoyproxy.io/v1alpha1/BackendTrafficPolicy` | no BackendTrafficPolicy |
| `metrics.serviceMonitor.enabled: auto` | `monitoring.coreos.com/v1` | no ServiceMonitor |

An offline render does not see the cluster's APIs, so it drops both without an error. `helm install` and `helm upgrade` print a warning for the Envoy case; a render does not. Pass the API versions yourself:

```sh
helm template bk oci://ghcr.io/smrt-devops/charts/buildkit-controller --version 0.7.0 \
  -n buildkit-system -f values.yaml --kube-version 1.30.0 \
  --api-versions gateway.envoyproxy.io/v1alpha1/BackendTrafficPolicy \
  --api-versions monitoring.coreos.com/v1
```

Or set `metrics.serviceMonitor.enabled: true`, which renders the ServiceMonitor whatever Helm sees. The Gateway API routes (HTTPRoute, BackendTLSPolicy, TLSRoute) always render, whether or not the cluster serves those kinds. A missing kind fails the apply.

### The two cluster checks

The chart runs two checks with Helm's `lookup`, which returns nothing in an offline render:

- The [CRD guard](upgrade.md#the-crd-guard) fails an upgrade while a CRD in the cluster is older than the chart.
- The registry check fails an upgrade that would move the registry between its volume and an object store, which the API server refuses to apply to a StatefulSet. It prints the steps in [Moving between the volume and a store](build-cache.md#moving-between-the-volume-and-a-store).

A tool that renders with `helm template`, such as Argo CD, skips both. A tool that runs Helm against the cluster, such as Flux's helm-controller, runs them. If yours skips them, apply the CRDs on every upgrade, and follow the volume and store steps by hand before you change `cache.store.url`. Otherwise the sync of the registry StatefulSet fails.

## Air-gapped installs

An air-gapped cluster needs local copies of the chart and of two images. The controller also needs to reach its OIDC issuers.

### Images

| Image | Default | Used by | Set with |
|---|---|---|---|
| The controller | `ghcr.io/smrt-devops/buildkit-controller:<appVersion>` | the controller and the cache registry | `image.repository`, `image.tag` |
| BuildKit | `moby/buildkit:v0.34.0-rootless` | worker pods | each pool's `spec.template.spec.containers[0].image` |

Copy the multi-platform images with a tool that keeps the index and its digest, such as `crane copy` or `skopeo copy --all`:

```sh
crane copy ghcr.io/smrt-devops/buildkit-controller:0.7.0 registry.internal/buildkit-controller:0.7.0
crane copy moby/buildkit:v0.34.0-rootless registry.internal/moby/buildkit:v0.34.0-rootless
```

A copy that keeps the digest lets you pin the digest from the release notes, which you can [verify](install.md#verify-a-release) before you copy:

```yaml
image:
  repository: registry.internal/buildkit-controller
  tag: 0.7.0@sha256:<digest from the release notes>
imagePullSecrets: [{name: registry-internal}]   # controller and registry pods
```

Workers do not use `imagePullSecrets`. Give each pool its own, in the pool namespace:

```yaml
spec:
  template:
    spec:
      imagePullSecrets: [{name: registry-internal}]
      containers:
        - name: buildkitd
          image: registry.internal/moby/buildkit:v0.34.0-rootless
```

Builds pull their base images through buildkitd. Point buildkitd at your mirror with `spec.workers.buildkitdConfig`, and open the mirror to the workers with `allowHosts` (see [Worker security](worker-security.md#named-hosts)).

### The chart

Copy the OCI chart into your registry and install from there:

```sh
helm pull oci://ghcr.io/smrt-devops/charts/buildkit-controller --version 0.7.0
helm push buildkit-controller-0.7.0.tgz oci://registry.internal/charts
helm install bk oci://registry.internal/charts/buildkit-controller --version 0.7.0 \
  -n buildkit-system --create-namespace -f values.yaml
```

`helm push` gives the chart a new digest in your registry, so verify the chart before you copy it. The release `.tgz` works the same way as a file.

### OIDC issuers

The controller fetches each issuer's discovery document and keys over HTTPS. For tokens from GitHub.com, it needs egress to `token.actions.githubusercontent.com`. For an issuer inside your network, such as GitHub Enterprise Server or a GitLab instance, set `auth.oidc[].caBundleConfigMap` when its certificate comes from a private CA, and `jwksUrl` when it has no discovery document. See [Authentication and access rules](authentication.md#oidc-issuers). ServiceAccount tokens need no egress: the controller checks them against the cluster's API server.

### The GitHub Action

On GitHub Enterprise Server without access to GitHub.com, mirror the `smrt-devops/buildkit-controller` repository to your instance and use the Action from there, at the same tag:

```yaml
- uses: <your-org>/buildkit-controller/action@v0.7.0
```

The repository holds the Action's built code in `action/dist`, so the mirror needs no build step. See [GitHub Actions](../ci/github-actions.md).
