# Uninstall

`helm uninstall` removes the objects the chart rendered. It leaves the CRDs, every object the controller created at run time, and the cache data. This page lists them and the order to delete them. The commands use the release `bk` in `buildkit-system` and the default `<fullname>`, `buildkit-controller`.

## What stays after `helm uninstall`

| Object | Where | Why it stays |
|---|---|---|
| The `BuildKitPool` and `BuildKitClaim` CRDs | cluster | Helm never deletes `crds/`. |
| Pools you applied yourself | pool namespaces | They are not chart objects. Pools from the chart's `pools` value go with the release. |
| Worker pods, their Secrets, and each pool's ServiceAccount and NetworkPolicy `<pool>-buildkit-worker` | pool namespaces | The pool owns them, so they go when the pool is deleted. |
| Claims | release namespace and `claims.namespaces` | The controller and your pipelines create them. |
| The CA Secret `buildkit-controller-ca`, and any `buildkit-controller-ca-replaced-<time>` copies | release namespace | The controller creates it at first start. |
| The CA bundle ConfigMap `buildkit-controller-ca-bundle`, the registry TLS Secret `buildkit-controller-registry-tls` and the Lease `buildkit-controller-leader` | release namespace | The controller creates them. |
| The registry volume `data-buildkit-controller-registry-0` | release namespace | A StatefulSet never deletes its volumes. |
| Cache objects under `cache.store.url` | your bucket | Nothing deletes them. |

> [!WARNING]
> The CA Secret holds the private keys of the client CA and the internal CA. A new install that finds it reuses those CAs, so clients that trust the old CA bundle keep trusting the new install. Delete it unless you plan to reinstall with the same CAs.

## Clean up

Delete the pools while the release is still installed, so the controller stops handing out workers first. Deleting a pool removes its workers through the garbage collector, whether or not the controller runs.

```sh
# 1. The pools, and with them their worker pods, Secrets, ServiceAccounts and NetworkPolicies
kubectl delete bkp --all -A

# 2. The release
helm uninstall bk -n buildkit-system

# 3. The claims left in the release namespace and in claims.namespaces
kubectl delete bkc --all -A

# 4. What the controller created in the release namespace
kubectl -n buildkit-system delete secret buildkit-controller-ca buildkit-controller-registry-tls
kubectl -n buildkit-system get secret -o name | grep '^secret/buildkit-controller-ca-replaced-' \
  | while read -r s; do kubectl -n buildkit-system delete "$s"; done
kubectl -n buildkit-system delete configmap buildkit-controller-ca-bundle
kubectl -n buildkit-system delete lease buildkit-controller-leader

# 5. The cache volume (the default) and the CRDs
kubectl -n buildkit-system delete pvc data-buildkit-controller-registry-0
kubectl delete crd buildkitpools.buildkit.smrt-devops.net buildkitclaims.buildkit.smrt-devops.net
```

Deleting the CRDs deletes every remaining pool and claim in the cluster, so do it last and only when no other release uses them. With an object store, delete the bucket or its prefix instead of the PVC. With a StorageClass whose `reclaimPolicy` is `Retain`, the PersistentVolume stays after the PVC; delete it yourself.

To remove everything at once, delete the release namespace after step 3. Pool namespaces, which the chart never creates, stay.

## On kind

The [kind walkthrough](../get-started/try-on-kind.md) uses a throwaway cluster. Delete the cluster:

```sh
kind delete cluster --name bk
```
