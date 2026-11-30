# buildkit-controller Helm chart

buildkit-controller hands each CI job its own BuildKit worker in Kubernetes, behind an mTLS edge. This chart installs the controller, both CRDs (`BuildKitPool` and `BuildKitClaim`), the RBAC it needs, Gateway API routes, and a cache registry for build layers.

The full documentation is at <https://smrt-devops.github.io/buildkit-controller/latest/>. Start with [Requirements](https://smrt-devops.github.io/buildkit-controller/latest/install/requirements.html) and [Install the chart](https://smrt-devops.github.io/buildkit-controller/latest/install/install.html). Every value is in the [Helm values reference](https://smrt-devops.github.io/buildkit-controller/latest/reference/helm-values.html).

## Install

Create and label each namespace that will hold a pool first. The chart writes a Role into it and does not create it:

```sh
kubectl create namespace ci
kubectl label namespace ci pod-security.kubernetes.io/enforce=privileged
```

Then install, with the pool namespaces in `watchNamespaces`:

```sh
helm install bk oci://ghcr.io/smrt-devops/charts/buildkit-controller --version 0.7.1 \
  -n buildkit-system --create-namespace \
  --set edge.serverName=bk.example.com \
  --set 'watchNamespaces={ci}' \
  --set-json 'gateway.api.parentRefs=[{"name":"bk","namespace":"gateway-system","sectionName":"https"}]' \
  --set 'auth.oidc[0].url=https://token.actions.githubusercontent.com' \
  --set 'auth.oidc[0].audiences={buildkit-controller}'
```

`edge.serverName` is required. `gateway.api.parentRefs` (or `gateway.parentRefs`) is required unless `service.type` is `LoadBalancer` or `gateway.enabled` is `false`. A `tcp://` `edge.endpoint` also needs `gateway.edge.parentRefs`, with the same exceptions. See [Exposure](https://smrt-devops.github.io/buildkit-controller/latest/install/exposure.html) to choose how CI reaches the controller.

## Set `watchNamespaces`

List the namespaces that hold pools. The controller then gets a Role in each of them and writes nothing outside them, the release namespace and `claims.namespaces`.

The default, `[]`, serves every namespace through a ClusterRole. It can create, patch and delete pods, create Secrets, and create and patch ServiceAccounts and NetworkPolicies in every namespace, `kube-system` included. Anyone who takes over the controller can then start pods as any ServiceAccount in the cluster. Never list the release namespace, which holds the CA Secret.

## Upgrade

Helm never upgrades `crds/`. Apply the new CRDs before each `helm upgrade`:

```sh
helm show crds oci://ghcr.io/smrt-devops/charts/buildkit-controller --version 0.7.1 \
  | kubectl apply --server-side --force-conflicts -f -
```

See [Upgrade](https://smrt-devops.github.io/buildkit-controller/latest/install/upgrade.html) for the notes of each version.
