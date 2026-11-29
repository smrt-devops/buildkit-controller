# Designing pools

<!-- BRIEF
Reader: platform engineers writing BuildKitPools.
Covers:
- One namespace per pool, platforms, scaling (min, max, schedules), the pod template and what the controller overrides,
  TTLs and queue timeouts, multi-platform with two single-platform pools.
- The example manifests, shown inline with {{#include}} from examples/ instead of a list of links.
- Link each field to reference/buildkitpool.md (generated).
Sources moved below: examples/README.md:1-23 (the examples list).
Docs audit rows: examples/README.md:23, examples/claim-pod.yaml:21 (poolRef name), examples/helm-values-store-s3.yaml:3,
examples/helm-values-tcp.yaml:13-15, examples/chart/values-dev.yaml:1-80 (stale dev values).
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from examples/README.md:3-23. -->

Every pool example uses the `ci` namespace, which you create first and label for privileged pods (`kubectl create namespace ci` and `kubectl label namespace ci pod-security.kubernetes.io/enforce=privileged`). The cluster's CNI must enforce NetworkPolicy; see the README requirements.

| File | What it shows |
|---|---|
| [pool-minimal.yaml](../../examples/pool-minimal.yaml) | The smallest pool. It denies every caller until you add access rules. |
| [pool-template.yaml](../../examples/pool-template.yaml) | Node selector, tolerations, resources, a weekday warm schedule and TTLs. |
| [pool-multiplatform-amd64.yaml](../../examples/pool-multiplatform-amd64.yaml), [pool-multiplatform-arm64.yaml](../../examples/pool-multiplatform-arm64.yaml) | Two single-platform pools that the Action combines into one builder. |
| [pool-github-oidc.yaml](../../examples/pool-github-oidc.yaml) | Access rules for GitHub OIDC claims and a ServiceAccount. |
| [pool-gitlab-oidc.yaml](../../examples/pool-gitlab-oidc.yaml) | Access rules for a GitLab or other generic OIDC issuer. |
| [pool-cache.yaml](../../examples/pool-cache.yaml) | Cache settings of a pool: who may write the built-in cache (here only pushes to main), and its size. |
| [pool-private-registry.yaml](../../examples/pool-private-registry.yaml) | No internet egress, with a private registry and a mirror reached by name through `allowHosts`. |
| [helm-values.yaml](../../examples/helm-values.yaml) | Chart values with an OIDC issuer, the API route on a Gateway (or a LoadBalancer Service) and a pool. Builds tunnel through the API, so one hostname and one HTTPS route are enough. |
| [helm-values-tcp.yaml](../../examples/helm-values-tcp.yaml) | The same install with a `tcp://` `edge.endpoint`: TLS passthrough for the edge instead of the tunnel, and the only mode the curl recipe supports. |
| [helm-values-store-s3.yaml](../../examples/helm-values-store-s3.yaml) | The default install with the build cache in an S3 bucket instead of a volume: no PersistentVolumeClaim, the registry reaches the bucket through its ServiceAccount role. |
| [claim-pod.yaml](../../examples/claim-pod.yaml) | A `BuildKitClaim` and a pod that runs `buildctl` with the Secret it gets, both in the namespace `apps`. Needs `apps` in `claims.namespaces` and a pool rule `claims: {namespaces: [apps]}`. |

The [grafana](../../examples/grafana) directory holds four Grafana dashboards for the controller and the cache registry. See [docs/dashboards.md](../operate/dashboards.md).

A multi-platform build needs no extra setting with the default tunnel. With a `tcp://` endpoint (helm-values-tcp.yaml) it needs `edge.allocationDomain`, with wildcard DNS for that domain pointing at the edge address. See [docs/operations.md](../operate/troubleshooting.md).

The field reference is [generated CRD](../../helm/buildkit-controller/crds/buildkitpools.yaml) (`kubectl explain bkp.spec` prints the same text). Check them with `kubectl apply --dry-run=server` against a cluster that has the CRD installed. `pool-github-oidc.yaml` and `pool-gitlab-oidc.yaml` need a matching `auth.oidc` issuer in the Helm values, or the pool shows `Degraded=True/UnknownIssuer`.
