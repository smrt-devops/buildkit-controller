# Try it on kind

<!-- BRIEF
Reader: evaluators and contributors with Docker, kind, helm and a checkout. Goal: one build in about ten minutes.
Covers:
- Create the kind cluster, build and load the image, label the pool namespace, install with the smallest values.
- Say plainly that kindnet does not enforce NetworkPolicy, so this cluster is for trusted builds only.
- A ServiceAccount pool, a ServiceAccount token, and one build with the curl script over a tcp:// endpoint.
- Optionally the Action's tunnel instead of tcp://.
- Clean up (link to install/uninstall.md for a real cluster).
Sources moved below: docs/quickstart.md:77-97 (On kind), :99-120 (Create a pool), :178-193 (First build with curl).
Docs audit rows: docs/quickstart.md:182-190 (curl step needs the kind install or a tcp:// install),
docs/quickstart.md:87 (fullnameOverride), docs/quickstart.md:122-137 (the Action step does not apply to kind as written).
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from docs/quickstart.md:77-97. -->

### On kind

kind has no load balancer, so this installs without exposure and uses a port-forward and a local name. kind's default CNI, kindnet, does not enforce NetworkPolicy, so this cluster suits a trial with trusted builds only.

```sh
kind create cluster --name bk
cargo xtask image --tag buildkit-controller:dev --load-kind bk
kubectl create namespace ci
kubectl label namespace ci pod-security.kubernetes.io/enforce=privileged
helm install bk helm/buildkit-controller -n buildkit-system --create-namespace \
  --set fullnameOverride=buildkit-controller \
  --set image.repository=buildkit-controller --set image.tag=dev \
  --set gateway.enabled=false --set replicaCount=1 \
  --set 'watchNamespaces={ci}' \
  --set edge.endpoint=tcp://localhost:8444 --set edge.serverName=localhost
kubectl -n buildkit-system port-forward svc/buildkit-controller 8443:8443 8444:8444 &
```

This install sets `edge.endpoint=tcp://localhost:8444` so the curl recipe in step 4 works, because the recipe has no tunnel client yet. Leave `edge.endpoint` out and forward only port 8443 to use the Action's tunnel instead.

The chart also starts the build cache: a one-pod StatefulSet `buildkit-controller-registry` with a 60Gi volume, from your default StorageClass. kind has one. (To keep the cache in an object store instead, see [Build cache](../install/build-cache.md#build-cache).) Check it with `kubectl -n buildkit-system get pods`. To run without a cache, add `--set cache.enabled=false`.

<!-- Moved from docs/quickstart.md:99-120. -->

## 2. Create a pool

```sh
kubectl -n ci create serviceaccount builder
kubectl apply -f - <<'YAML'
apiVersion: buildkit.smrt-devops.net/v1alpha1
kind: BuildKitPool
metadata:
  name: dev
  namespace: ci
spec:
  access:
    rules:
      - serviceAccount:
          name: builder
YAML
kubectl get bkp -n ci
```

`READY` turns `True` when the spec is valid, the controller has a CA and the pool's sandbox objects (ServiceAccount and NetworkPolicy) are applied. With the default `scaling.min: 0` the pool starts no pods until the first request, so the first build waits for one pod start (up to `workers.startTimeout`, 2 minutes by default). Set `scaling.min: 1` to keep one warm.

A caller that matches no rule gets 404 `pool_not_found`.

<!-- Moved from docs/quickstart.md:178-193. -->

## 4. First build with curl

The script `docs/ci/buildkit-allocate.sh` needs `curl`, `jq`, `openssl` and `docker buildx`. It works only with a `tcp://` `edge.endpoint`, such as the one in the kind install above, until a client binary ships: with the default tunnel endpoint it stops with a clear message. It generates a P-256 key, sends only the public key, creates a remote builder, runs your command, and releases the allocation on exit.

On a cluster, a ServiceAccount token is the simplest credential. The pool above already allows the `builder` ServiceAccount. Run these commands.

```sh
export TOKEN=$(kubectl -n ci create token builder --audience buildkit-controller)
export API=https://bk.example.com POOL=ci/dev   # :8443 with a LoadBalancer, https://localhost:8443 on kind
# Only when the API serves the controller's certificate (LoadBalancer, passthrough, kind):
kubectl -n buildkit-system get configmap buildkit-controller-ca-bundle -o 'jsonpath={.data.ca\.crt}' > /tmp/bk-ca.pem
export API_CA=/tmp/bk-ca.pem
sh docs/ci/buildkit-allocate.sh sh -c 'docker buildx build --builder "$BUILDER" .'
```

The `TTL` and `QUEUE_TIMEOUT` variables (seconds) are optional. Mask `TOKEN` in any CI log. The token must still be valid when the script releases the allocation at the end, and `kubectl create token` lasts 1 hour by default. For a longer build, pass `--duration`, or keep a fresh token in a file and set `TOKEN_FILE`, which the script reads before every request.
