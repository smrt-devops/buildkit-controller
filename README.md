# buildkit-controller

[![License](https://img.shields.io/badge/license-Apache%202.0-blue.svg)](LICENSE)
[![Docs](https://img.shields.io/badge/docs-latest-informational.svg)](https://smrt-devops.github.io/buildkit-controller/latest/)

buildkit-controller is a Kubernetes controller that gives each CI job its own BuildKit worker. It keeps a pool of warm worker pods, hands one to a job when it asks, queues jobs when the pool is full, and deletes the pod when the job is done. Jobs build with buildx's remote driver through an mTLS edge, and get a per-repository layer cache with no setup.

```mermaid
flowchart LR
    CI[CI job] -- allocate --> API[Controller API]
    API -- bind --> W[Worker pod]
    CI -- build over mTLS --> Edge[Controller edge] --> W
    W -- layer cache --> R[Cache registry]
```

## Install

You need Kubernetes 1.30 or later with a CNI that enforces NetworkPolicy, Helm 3 or later, and a Gateway API Gateway with an HTTPS listener (or a LoadBalancer Service instead).

```sh
kubectl create namespace ci
kubectl label namespace ci pod-security.kubernetes.io/enforce=privileged
helm install bk oci://ghcr.io/smrt-devops/charts/buildkit-controller --version 0.7.1 \
  -n buildkit-system --create-namespace \
  --set edge.serverName=bk.example.com \
  --set-json 'gateway.api.parentRefs=[{"name":"bk","namespace":"gateway-system","sectionName":"api"}]' \
  --set 'watchNamespaces={ci}' \
  --set 'auth.oidc[0].url=https://token.actions.githubusercontent.com' \
  --set 'auth.oidc[0].audiences={buildkit-controller}'
```

Then create a pool and add the Action to a workflow:

```yaml
- uses: smrt-devops/buildkit-controller/action@v0.7.1
  with:
    url: https://bk.example.com
    pools: ci/amd64
- run: docker buildx build .
```

[First build on a real cluster](https://smrt-devops.github.io/buildkit-controller/latest/get-started/first-build.html) walks through every step, and [Try it on kind](https://smrt-devops.github.io/buildkit-controller/latest/get-started/try-on-kind.html) runs it on a laptop.

## Documentation

The documentation is at <https://smrt-devops.github.io/buildkit-controller/latest/>:

- [Concepts](https://smrt-devops.github.io/buildkit-controller/latest/concepts.html): pools, claims, workers, the edge and the cache.
- [Install and configure](https://smrt-devops.github.io/buildkit-controller/latest/install/requirements.html): requirements, exposure, authentication, pools and the build cache.
- [Use from CI](https://smrt-devops.github.io/buildkit-controller/latest/ci/github-actions.html): GitHub Actions, GitLab CI, other CI systems and in-cluster claims.
- [Operate](https://smrt-devops.github.io/buildkit-controller/latest/operate/observability.html): metrics, capacity, maintenance and troubleshooting.
- [Security model](https://smrt-devops.github.io/buildkit-controller/latest/explanation/security-model.html) and [Architecture](https://smrt-devops.github.io/buildkit-controller/latest/explanation/architecture.html).

The pages are also in [`docs/`](docs/index.md).

## Contributing and security

See [CONTRIBUTING.md](CONTRIBUTING.md). Report vulnerabilities as described in [SECURITY.md](SECURITY.md), not in a public issue.

## License

Apache 2.0. See [LICENSE](LICENSE).
