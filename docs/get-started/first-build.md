# First build on a real cluster

<!-- BRIEF
Reader: platform engineers with a cluster that meets install/requirements.md, a Gateway, and a GitHub repository.
Covers, in order, with the shortest correct values:
- Create and label the pool namespace, install the chart from OCI with watchNamespaces, the Gateway parentRefs and
  the GitHub OIDC issuer, point DNS at the Gateway.
- Apply a GitHub OIDC pool (examples/pool-github-oidc.yaml) and check it is Ready.
- Add the Action to a workflow and run one build. When the API CA is needed and how to store it (BK_CA).
- Next steps: exposure choices, authentication rules, production hardening (worker security, cache, observability).
Sources moved below: docs/quickstart.md:1-3 (intro), :51-75 (On a real cluster), :122-139 (Action workflow),
:158-167 (trusting the API certificate).
Docs audit rows: docs/quickstart.md:122-137, docs/quickstart.md:3 ("helm 3": the goldens use helm 4),
README.md:28 and docs/quickstart.md:55 (tcp:// plus passthrough), the install-command drift in review-docs
"Duplication and structure" (Install command; API CA trust and BK_CA recipe, gh variable set --org against --repo).
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from docs/quickstart.md:3-3. -->

This page installs the controller, creates a pool and runs one build with the GitHub Action and with plain curl. You need `kubectl`, `helm` 3, and a cluster on Kubernetes 1.30 or later. The commands install the chart from a checkout of this repository (`helm/buildkit-controller`); the next section shows how to install it from a release instead.

<!-- Moved from docs/quickstart.md:51-75. -->

### On a real cluster

The chart exposes the controller through a Gateway API Gateway: one HTTPRoute for the API. Builds tunnel through that route, so one hostname and one HTTPS listener are enough behind any gateway, including ones that terminate TLS. You need the Gateway API v1.4.0 or later standard-channel CRDs, an implementation that supports HTTPRoute and BackendTLSPolicy, and a Gateway with an HTTPS listener whose certificate covers your DNS name. [the chart README](../install/exposure.md#exposure) has an Envoy Gateway example and the list of implementations. This page assumes a Gateway `bk` in namespace `gateway-system` with the API listener `api` on 443.

Installs that want to skip the extra hop of the tunnel can set `edge.endpoint` to a `tcp://` address and add a TLS passthrough listener for the edge. See the chart README.

Pick a DNS name, create the pool namespace, install, then point the name at the Gateway's address. The namespace must exist before `helm install`, because the chart creates a Role and RoleBinding in each namespace in `watchNamespaces`.

```sh
kubectl create namespace ci
kubectl label namespace ci pod-security.kubernetes.io/enforce=privileged
helm install bk helm/buildkit-controller -n buildkit-system --create-namespace \
  --set edge.serverName=bk.example.com \
  --set-json 'gateway.api.parentRefs=[{"name":"bk","namespace":"gateway-system","sectionName":"api"}]' \
  --set 'watchNamespaces={ci}' \
  --set 'auth.oidc[0].url=https://token.actions.githubusercontent.com' \
  --set 'auth.oidc[0].audiences={buildkit-controller}'
kubectl get httproute -n buildkit-system
```

`watchNamespaces` lists the namespaces that hold pools (`ci`, created before the install). The chart grants the controller pod and Secret access in those namespaces only, and the controller ignores pools anywhere else. Leave it out and the controller serves every namespace through a ClusterRole that can create pods and Secrets anywhere, kube-system included. The chart refuses to render without `edge.serverName` and `gateway.api.parentRefs` (or `gateway.parentRefs`). The API URL is `https://bk.example.com`. The Action runs a local forwarder for the tunnel and needs no new inputs. Without `auth.oidc`, only ServiceAccount tokens authenticate.

Behind a gateway every client reaches the controller from the gateway's addresses. The chart then turns off `edge.maxHandshakesPerIp`, because a tunnel handshake counts against the gateway's address, but `api.maxConnectionsPerIp` and `auth.serviceAccount.maxReviewsPerIp` apply to all clients together. Raise them or set them to 0 before many jobs start at once, or turn on PROXY protocol (see [operations.md](../install/exposure.md#exposure)).

Without a Gateway, use a load balancer instead: replace the `parentRefs` flag with `--set service.type=LoadBalancer`, point the DNS name at the Service address from `kubectl get svc -n buildkit-system`, and use `https://bk.example.com:8443` as the API URL. Some load balancers need a higher idle timeout. See [the chart README](../install/exposure.md#load-balancer-idle-timeout).

<!-- Moved from docs/quickstart.md:122-139. -->

## 3. First build with the GitHub Action

Add this to a workflow in a repository the pool allows. The pool above has only the ServiceAccount rule, so for GitHub Actions apply `examples/pool-github-oidc.yaml` (edit its claims first, and use `pools: ci/amd64`) and keep the `auth.oidc` issuer from step 1.

```yaml
permissions:
  id-token: write
  contents: read
steps:
  - uses: actions/checkout@v7
  - uses: smrt-devops/buildkit-controller/action@v0.5.0   # pin a release tag or a commit SHA
    with:
      url: https://bk.example.com   # https://bk.example.com:8443 with a LoadBalancer
      pools: ci/amd64
      # ca-cert: ${{ vars.BK_CA }}   # only when the API certificate is not publicly trusted; see below
  - run: docker buildx build .
```


<!-- Moved from docs/quickstart.md:158-167. -->

Behind the Gateway, the API presents the Gateway's certificate. When that certificate is publicly trusted, the Action needs no `ca-cert`. The Action runs a local forwarder for the tunnel and trusts the CA that comes with each allocation.

With a LoadBalancer, or `gateway.api.mode: passthrough`, the API serves the controller's own certificate, issued by its client CA. To trust it, read the CA from the ConfigMap the leader maintains and store it in the `BK_CA` variable that the workflow passes as `ca-cert`.

```sh
kubectl -n buildkit-system get configmap buildkit-controller-ca-bundle -o 'jsonpath={.data.ca\.crt}' \
  | gh variable set BK_CA --repo <owner>/<repo>
```

To skip this step, give the controller a certificate from a public CA through `edge.tls.secretName`. If the Gateway's own certificate comes from a private CA, store that CA in `BK_CA` instead.
