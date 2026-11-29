# Uninstall

<!-- BRIEF
Reader: platform engineers removing a release.
Covers: what helm uninstall removes and leaves (CRDs, pools, claims, the CA Secret if kept, the cache PVC or bucket data,
the CA bundle ConfigMap), the order to delete them, and the kind cleanup.
Sources moved below: docs/quickstart.md:195-203 (Clean up).
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from docs/quickstart.md:195-203. -->

## Clean up

```sh
helm uninstall bk -n buildkit-system
kubectl delete bkp --all -A
kind delete cluster --name bk
```

Helm does not remove the CRDs. Delete them with `kubectl delete crd buildkitpools.buildkit.smrt-devops.net buildkitclaims.buildkit.smrt-devops.net` when you no longer need them. On the default volume, the cache is a PVC in `buildkit-system`; `helm uninstall` leaves it, so delete it with `kubectl -n buildkit-system delete pvc -l app.kubernetes.io/name=buildkit-registry` if you want the space back. With an object store there is no PVC; delete the bucket or its prefix instead.
