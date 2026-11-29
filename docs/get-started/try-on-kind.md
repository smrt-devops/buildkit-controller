# Try it on kind

This page runs the controller on a local [kind](https://kind.sigs.k8s.io/) cluster and sends one build through it. It takes about ten minutes, most of it the first image build. It is for evaluators and contributors. To install on a real cluster, see [First build on a real cluster](first-build.md).

> [!WARNING]
> kind's default network plugin, kindnet, does not enforce NetworkPolicy. Builds on this cluster can reach every pod and the host network. Use it for trusted builds only.

You need:

- Docker with buildx, kind, `kubectl`, Helm 3.8 or later, `curl`, `jq` and `openssl`;
- a checkout of this repository, with the Rust toolchain from `rust-toolchain.toml` (rustup installs it on first use);
- free local ports 8443 and 8444.

Run every command from the root of the checkout.

## 1. Create the cluster and load the image

```sh
kind create cluster --name bk
cargo xtask image --tag buildkit-controller:dev --load-kind bk
```

`kind create cluster` points your current `kubectl` context at the new cluster, `kind-bk`. `cargo xtask image` builds the controller image for your machine's architecture and loads it into the cluster.

## 2. Install the controller

```sh
kubectl create namespace ci
kubectl label namespace ci pod-security.kubernetes.io/enforce=privileged
helm install bk helm/buildkit-controller -n buildkit-system --create-namespace \
  --set image.repository=buildkit-controller --set image.tag=dev \
  --set gateway.enabled=false --set replicaCount=1 \
  --set 'watchNamespaces={ci}' \
  --set edge.serverName=localhost --set edge.endpoint=tcp://localhost:8444
kubectl -n buildkit-system rollout status deployment/buildkit-controller
```

What the flags do:

- The `ci` namespace holds the pool. It must exist before the install, because the chart creates the controller's Role there. Rootless BuildKit needs the `privileged` Pod Security level.
- `gateway.enabled=false` renders no routes. kind has no Gateway or load balancer, so you reach the controller through a port-forward.
- `edge.serverName=localhost` is the name in the controller's serving certificate, which matches the port-forward.
- `edge.endpoint=tcp://localhost:8444` makes allocations name the edge port directly. The curl recipe below needs this, because it has no tunnel client.

The install prints a warning that `workerNetwork.clusterCIDRs` is empty. That is expected on kind. On a real cluster, list the cluster's pod and Service ranges there, as [Worker security](../install/worker-security.md) explains.

The chart also starts the build cache, a one-pod StatefulSet `buildkit-controller-registry` with a 60Gi volume from the default StorageClass. kind provides one. `kubectl -n buildkit-system get pods` shows both pods.

Forward the API and edge ports to your machine, and keep this running in the background:

```sh
kubectl -n buildkit-system port-forward svc/buildkit-controller 8443:8443 8444:8444 >/dev/null &
PF=$!
```

## 3. Create a pool

The pool admits one ServiceAccount, `builder`, in its own namespace.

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
kubectl -n ci wait buildkitpool/dev --for=condition=Ready --timeout=2m
kubectl -n ci get bkp
```

The pool is `Ready` once the controller has a CA and has applied the pool's ServiceAccount and NetworkPolicy. It starts no pods yet: `scaling.min` is 0 by default, so the first build waits for one pod to start, up to `workers.startTimeout` (2 minutes by default). Set `spec.scaling.min: 1` to keep one warm.

## 4. Run a build

[`docs/ci/buildkit-allocate.sh`](../ci/buildkit-allocate.sh) allocates a worker, creates a buildx remote builder for it, runs your command, and releases the worker when the command ends. It generates the key pair locally and sends only the public key.

Make a token for the `builder` ServiceAccount, save the controller's CA, which signed the API's certificate, and create something to build:

```sh
export TOKEN=$(kubectl -n ci create token builder --audience buildkit-controller)
DEMO=$(mktemp -d)
kubectl -n buildkit-system get configmap buildkit-controller-ca-bundle -o 'jsonpath={.data.ca\.crt}' > "$DEMO/ca.pem"
printf 'FROM alpine:3.22\nRUN echo built on buildkit-controller\n' > "$DEMO/Dockerfile"
```

Then run the build:

```sh
API=https://localhost:8443 API_CA="$DEMO/ca.pem" POOL=ci/dev \
  sh docs/ci/buildkit-allocate.sh sh -c 'docker buildx build --builder "$BUILDER" --progress plain "$0"' "$DEMO"
```

While it runs, `kubectl -n ci get pods` shows the worker `dev-<slot>` and `kubectl -n buildkit-system get bkc` shows its claim. The script prints the cache flags it got; add `$CACHE_ARGS` to the build command to use the cache. The token from `kubectl create token` lasts one hour, and it must still be valid when the script releases the worker. For a longer run, write the token to a file and pass `TOKEN_FILE` instead, so the script reads a fresh one at release.

With `$CACHE_ARGS` on the first build, BuildKit prints `ERROR: failed to configure registry cache importer` with `not found`. The cache is empty, so there is nothing to import yet; the build continues, and the second run shows `CACHED` steps.

## 5. Try the tunnel (optional)

A real install uses the tunnel by default: clients reach the edge inside a WebSocket on the API's own route, so one hostname and one HTTPS listener are enough. The GitHub Action runs the forwarder the tunnel needs. The curl recipe has none, so it stops with a message when it gets a tunnel endpoint.

To see the tunnel on kind, upgrade without the `tcp://` endpoint and forward only the API port:

```sh
kill $PF
helm upgrade bk helm/buildkit-controller -n buildkit-system --reuse-values --set edge.endpoint=
kubectl -n buildkit-system rollout status deployment/buildkit-controller
kubectl -n buildkit-system port-forward svc/buildkit-controller 8443:8443 >/dev/null &
PF=$!
```

If the new port-forward attaches to the old replica while it drains, stop it and start it again once `kubectl -n buildkit-system get pods` shows one controller pod.

Allocations now name `/v1/tunnel` as their endpoint. A GitHub-hosted runner cannot reach a port-forward on your machine, so running the Action against this cluster needs a self-hosted runner on the same machine, with `url: https://localhost:8443` and the content of `$DEMO/ca.pem` as `ca-cert`. [First build on a real cluster](first-build.md) shows the Action against a reachable install.

## 6. Clean up

```sh
kill $PF
kind delete cluster --name bk
rm -rf "$DEMO"
docker rmi buildkit-controller:dev
```

Deleting the cluster removes everything the controller made. To remove it from a cluster you keep, see [Uninstall](../install/uninstall.md).
