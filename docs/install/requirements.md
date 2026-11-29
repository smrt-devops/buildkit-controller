# Requirements

Check each item before you install. Each one says how to check it and what breaks without it.

> [!WARNING]
> Two of these failures are silent. On a CNI that does not enforce NetworkPolicy, or on an IPv6 cluster without `workerNetwork.clusterCIDRs`, a pool reports `Ready` while its builds are not isolated or have no IPv6 egress.

## Kubernetes 1.30 or later

The chart sets `kubeVersion: ">=1.30.0-0"`, so Helm refuses an older cluster. Check with `kubectl version`.

## A CNI that enforces NetworkPolicy

The worker sandbox is a NetworkPolicy per pool. A CNI that ignores NetworkPolicy, such as kindnet or the default EKS VPC CNI, lets a build reach every pod and the cloud metadata endpoint. The pool still reports `Ready`.

To check, deny all egress in a test namespace and try a DNS lookup. On an enforcing CNI the lookup fails:

```sh
kubectl create namespace np-test
kubectl -n np-test apply -f - <<'EOF'
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: {name: deny-egress}
spec: {podSelector: {}, policyTypes: [Egress]}
EOF
kubectl -n np-test run probe --rm -i --restart=Never --image=busybox:1.36 -- nslookup kubernetes.default
kubectl delete namespace np-test
```

## A privileged Pod Security level on each pool namespace

Rootless BuildKit needs unconfined seccomp and AppArmor profiles, which the `baseline` and `restricted` levels refuse. Label each pool namespace:

```sh
kubectl label namespace ci pod-security.kubernetes.io/enforce=privileged
```

Check with `kubectl get namespace ci --show-labels`. Without the label, the pool reports `Degraded=True` with reason `PodCreateFailed` and the PodSecurity error.

## One namespace per pool

Give each pool its own namespace, with no other workloads, Secrets or NetworkPolicies. NetworkPolicies add up, so another policy that selects the worker pods widens the sandbox. `kubectl -n ci get networkpolicy` should list only the policy the controller creates for the pool.

Never put a pool in the release namespace, which holds the CA Secret. The controller does not watch pools there, so such a pool gets no status and no pods. See [Designing pools](pools.md) and [Who may write a pool](authentication.md#who-may-write-a-pool).

## The cluster's address ranges in `workerNetwork.clusterCIDRs`

List the cluster's pod, service and node ranges, both IPv4 and IPv6, in `workerNetwork.clusterCIDRs`. Until the list holds an IPv6 range, workers get no IPv6 egress, so on an IPv6-only cluster every image pull fails. The list also stops a pool's `allowCIDRs` from opening those ranges. While it is empty, `helm install` prints a warning and the controller logs one at startup. See [Worker egress](worker-security.md#worker-egress).

## A default StorageClass, or an object store

With the default values the cache registry asks for a 60Gi `ReadWriteOnce` volume from the default StorageClass. Check with `kubectl get storageclass` (one class shows `(default)`). Without one, the registry pod stays `Pending` and builds run uncached. Set `cache.persistence.storageClass`, or keep the cache in an object store with `cache.store.url`. See [Build cache](build-cache.md).

## Gateway API and a Gateway

The default exposure is Gateway API. You bring the Gateway and its listeners, and the chart renders routes for them:

| Route | Gateway API version | Needed for |
|---|---|---|
| HTTPRoute | v1.0 or later | the API in `terminate` mode (the default) |
| BackendTLSPolicy | v1.4 or later | the API in `terminate` mode |
| TLSRoute | v1.5 or later | a `tcp://` edge endpoint, or the API in `passthrough` mode |

All three are in the standard channel. Check the installed version with:

```sh
kubectl get crd httproutes.gateway.networking.k8s.io \
  -o jsonpath='{.metadata.annotations.gateway\.networking\.k8s\.io/bundle-version}{"\n"}'
```

A missing CRD fails the apply. A LoadBalancer Service or an in-cluster install needs no Gateway. See [Exposure](exposure.md).

## Optional CRDs

- `metrics.serviceMonitor.enabled: true` needs the Prometheus Operator CRD `monitoring.coreos.com/v1` ServiceMonitor. `auto` renders the ServiceMonitor only when Helm sees that CRD.
- `gateway.envoy.enabled: true` needs the Envoy Gateway CRDs `gateway.envoyproxy.io/v1alpha1`.

Both are read from the cluster at render time. A render that cannot see the cluster leaves them out; see [GitOps and air-gapped installs](gitops-and-air-gapped.md).

## Client tools

- `kubectl` for your cluster version.
- Helm 3.8 or later (the first release that installs charts from OCI registries). Helm 4 works too.
- `cosign` and `gh`, only to [verify a release](install.md#verify-a-release).

## Node settings for worker nodes

A worker pod has no process limit of its own. Set the kubelet's `podPidsLimit` on the nodes that run workers, so a fork bomb in a build stops at that limit. See [Running untrusted builds](worker-security.md#running-untrusted-builds).
