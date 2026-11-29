# First build on a real cluster

This page is the shortest path from a Kubernetes cluster to a GitHub Actions job that builds on a worker from the controller. It installs release 0.5.0 behind a Gateway API Gateway, creates one pool for one repository, and runs one build.

You need:

- a cluster that meets the [requirements](../install/requirements.md), on Kubernetes 1.30 or later, with a CNI that enforces NetworkPolicy and a default StorageClass;
- the Gateway API v1.4.0 or later standard-channel CRDs and an implementation that supports HTTPRoute and BackendTLSPolicy, such as Envoy Gateway;
- a Gateway with an HTTPS listener whose certificate covers the DNS name you will use. This page assumes a Gateway `bk` in namespace `gateway-system` with the listener `api` on port 443;
- `kubectl`, Helm 3 or later, and the GitHub CLI `gh`;
- a GitHub repository where you can add a workflow.

Replace `bk.example.com` with your DNS name and `<owner>/<repo>` with your repository throughout.

## 1. Install the controller

Create the namespace for the pool first. The chart creates the controller's Role in each namespace in `watchNamespaces`, so they must exist before the install. Rootless BuildKit needs the `privileged` Pod Security level.

```sh
kubectl create namespace ci
kubectl label namespace ci pod-security.kubernetes.io/enforce=privileged
helm install bk oci://ghcr.io/smrt-devops/charts/buildkit-controller --version 0.5.0 \
  -n buildkit-system --create-namespace \
  --set edge.serverName=bk.example.com \
  --set-json 'gateway.api.parentRefs=[{"name":"bk","namespace":"gateway-system","sectionName":"api"}]' \
  --set 'watchNamespaces={ci}' \
  --set 'auth.oidc[0].url=https://token.actions.githubusercontent.com' \
  --set 'auth.oidc[0].audiences={buildkit-controller}'
kubectl -n buildkit-system rollout status deployment/buildkit-controller
kubectl -n buildkit-system get httproute
```

- `edge.serverName` is required. It is the API hostname and the name in the controller's serving certificate.
- `gateway.api.parentRefs` attaches the API's HTTPRoute to your Gateway's HTTPS listener. The Gateway terminates TLS with its own certificate and re-encrypts to the controller. Builds go through the same route, in a WebSocket tunnel, so you need no second listener.
- `watchNamespaces` limits the controller to the `ci` namespace. Leave it out and the controller gets rights to create pods and Secrets in every namespace.
- `auth.oidc` trusts GitHub's OIDC issuer for tokens with the audience `buildkit-controller`, the Action's default.

Then point `bk.example.com` at the Gateway's address. The API URL is `https://bk.example.com`.

## 2. Create a pool

Find your repository's numeric id. Rules match ids, not names, because a name can be registered again by someone else.

```sh
gh api repos/<owner>/<repo> --jq .id
```

Create a pool that admits pushes to `main` of that repository, with the id in place of `123456789`:

```sh
kubectl apply -f - <<'YAML'
apiVersion: buildkit.smrt-devops.net/v1alpha1
kind: BuildKitPool
metadata:
  name: amd64
  namespace: ci
spec:
  platforms: [linux/amd64]
  access:
    rules:
      - oidc:
          issuer: https://token.actions.githubusercontent.com
          claims:
            repository_id: "123456789"
            ref: refs/heads/main
            event_name: push
YAML
kubectl -n ci wait buildkitpool/amd64 --for=condition=Ready --timeout=2m
```

The issuer must equal the `auth.oidc` URL byte for byte, or the pool reports `Degraded=True` with reason `UnknownIssuer`. The rule admits only `push` events, because `pull_request_target` and similar events can run code from forks. Keep untrusted builds in a separate pool ([Worker security](../install/worker-security.md)). [`examples/pool-github-oidc.yaml`](../../examples/pool-github-oidc.yaml) shows rules for an organization and for release workflows.

The pool keeps no warm pods by default (`scaling.min: 0`), so the first build waits for a pod to start.

## 3. Run a build

Add `.github/workflows/build.yml` to the repository:

```yaml
name: build
on:
  push:
    branches: [main]
jobs:
  build:
    runs-on: ubuntu-latest
    permissions:
      id-token: write
      contents: read
    steps:
      - uses: actions/checkout@v7
      - uses: smrt-devops/buildkit-controller/action@v0.5.0
        with:
          url: https://bk.example.com
          pools: ci/amd64
      - run: docker buildx build --platform linux/amd64 .
```

`id-token: write` lets the job request the OIDC token the Action sends. The Action allocates a worker, makes it the default buildx builder, runs a local forwarder for the tunnel, and releases the worker in its post step, even when the job fails. Pin it to a release tag or a commit SHA. The `@v0` tag moves to each new 0.x release.

Push to `main`. While the job runs, `kubectl -n ci get pods` shows the worker and `kubectl -n buildkit-system get bkc` shows its claim.

To use the build cache, pass the Action's `cache-args` output to the build, for example `docker buildx build ${{ steps.bk.outputs.cache-args }} .` with `id: bk` on the Action step. See [GitHub Actions](../ci/github-actions.md).

## When the API certificate is not publicly trusted

With the setup above, the API presents the Gateway's certificate, and the Action needs no CA when that certificate is publicly trusted. The build connection needs none either: each allocation carries the CA for it.

You must pass a CA in two cases:

- The Gateway's certificate comes from a private CA. Pass that CA.
- The API serves the controller's own certificate: with `service.type=LoadBalancer`, or `gateway.api.mode: passthrough`. Pass the controller's CA, unless you gave the controller a publicly trusted certificate through `edge.tls.secretName`.

Store the CA in a repository variable named `BK_CA`. For the controller's CA:

```sh
kubectl -n buildkit-system get configmap buildkit-controller-ca-bundle -o 'jsonpath={.data.ca\.crt}' \
  | gh variable set BK_CA --repo <owner>/<repo>
```

Use `--org <org> --visibility all` instead of `--repo` to share it with every repository of an organization. Then add `ca-cert: ${{ vars.BK_CA }}` to the Action's `with:` block.

## Without a Gateway

Replace the `--set-json 'gateway.api.parentRefs=...'` flag with `--set service.type=LoadBalancer`, point the DNS name at the address `kubectl -n buildkit-system get svc buildkit-controller` shows, and use `https://bk.example.com:8443` as the URL. The controller then serves its own certificate, so set `ca-cert` as above. Some load balancers need a higher idle timeout ([Exposure](../install/exposure.md)).

## Next steps

- [Exposure](../install/exposure.md): the tunnel against a `tcp://` edge endpoint, which also needs a TLS passthrough listener and Gateway API v1.5.0 for TLSRoute, PROXY protocol, and the per-address caps behind a gateway.
- [Authentication and access rules](../install/authentication.md): rules for organizations, workflows and ServiceAccounts.
- [Worker security](../install/worker-security.md), [Build cache](../install/build-cache.md) and [Observability](../operate/observability.md) before production use.
- [Other CI systems](../ci/other-ci.md): the curl recipe, which needs a `tcp://` edge endpoint.
