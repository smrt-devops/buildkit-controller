# GitHub Actions

<!-- BRIEF
Reader: CI users wiring a GitHub workflow.
Covers:
- A minimal workflow, permissions (id-token: write), pinning the Action (tag or SHA, the moving v0 tag).
- Inputs and outputs: include the generated table from reference/action.md instead of a hand copy.
- Multi-pool and multi-platform builders, trusting the API certificate (ca-cert, BK_CA), the tunnel, the post step.
- Using the cache outputs with docker buildx and docker/build-push-action, cache-key and cache-mode.
- Self-hosted runners and common error messages (link to operate/troubleshooting.md).
Sources moved below: docs/ci/README.md:1-30 (GitHub Actions, Trusting the API), :66-112 (Build cache),
docs/quickstart.md:140-156 (old inputs table, to replace with the include).
Docs audit rows: docs/quickstart.md:153 (cache-mode), docs/quickstart.md:150 (ca-cert default), action/action.yml:33,
action/action.yml:6, action/action.yml:16, docs/ci/README.md:29, docs/ci/README.md:74, docs/ci/README.md:96,
review-docs "Duplication and structure" (Action inputs table, Action outputs, API CA trust).
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from docs/ci/README.md:3-30. -->

Clients use the buildx remote driver, and there is no CLI. The GitHub Action and the `buildkit-allocate.sh` script below both call `POST /v1/allocations`, `GET /v1/allocations/{id}` and `DELETE /v1/allocations/{id}`, and the response carries the endpoint, the CA, the allocation certificate and the cache flags.

## GitHub Actions

See `action/`. The job needs `permissions: id-token: write`. Pin the Action to a release tag such as `@v0.5.0`, or to a commit SHA; the `@v0` tag moves to each new 0.x release.

```yaml
- uses: smrt-devops/buildkit-controller/action@v0.5.0
  with:
    url: https://bk.example.com
    # ca-cert: ${{ vars.BK_CA }}   # see "Trusting the API" below
    pools: |
      ci/amd64
      ci/arm64        # more than one pool needs distinct pool platforms (and edge.allocationDomain with a tcp:// endpoint)
- run: docker buildx build --platform linux/amd64,linux/arm64 .
```

The post step removes the builder and releases every allocation, even when the job fails.

### Trusting the API

`ca-cert` is the CA the Action trusts for the API listener. Without it, the Action uses the PEM file named by `NODE_EXTRA_CA_CERTS`, then the one named by `SSL_CERT_FILE`, for the API calls and for the tunnel forwarder; a named file that does not exist fails the step with an error naming the variable. `ca-cert` and `SSL_CERT_FILE` replace the trusted roots, so they must hold every CA the connection needs; `NODE_EXTRA_CA_CERTS` adds to Node's built-in roots, as it does for Node itself, so a publicly trusted gateway still verifies. With none of the three, the system roots. The forwarder runs with a stripped environment and gets the CA only through its own variable. Which certificate the API presents depends on how the chart exposes it:

- Behind a Gateway with `gateway.api.mode: terminate` (the chart's default), the Gateway's own certificate. With a publicly trusted one, leave `ca-cert` out. With a private CA, pass that CA.
- With `service.type: LoadBalancer` or `gateway.api.mode: passthrough`, the controller's serving certificate. Pass the controller's CA from the `buildkit-controller-ca-bundle` ConfigMap (key `ca.crt`), unless `edge.tls.secretName` holds a publicly trusted certificate.

The build connection needs no input. By default the Action runs a local forwarder that tunnels it through the API route (`/v1/tunnel`), so one hostname and one HTTPS route are enough behind any gateway, including ones that terminate TLS, and each allocation response carries the CA for the build connection. A controller with a `tcp://` `edge.endpoint` makes the Action dial the edge port instead, with no input either. Action versions before the tunnel cannot use a tunnel endpoint: `buildx create` refuses the path. Upgrade the Action before you drop `edge.endpoint` on an install that clients already use.


<!-- Moved from docs/ci/README.md:66-112. -->

### Build cache

The pool's built-in cache registry is on by default (see [Build cache](../install/build-cache.md#build-cache)). The controller returns the cache flags in the allocation response, and the Action turns them into outputs. A build that does not pass them on runs without the cache.

A repository has its own cache, the shared cache. A build that the pool trusts to write it (by default `push`, `schedule` and `workflow_dispatch` events on a protected ref) gets `--cache-to` and `--cache-from` for the shared cache.

Any other build with a `ref` claim, such as a `pull_request` or a push to an unprotected branch, gets a branch cache of its own: one per repository and ref, so every branch and every pull request has a separate one. It gets `--cache-to` and `--cache-from` for the branch cache. When the branch cache lacks a step, the registry reads it from the shared cache, so the first run starts warm and later runs reuse their own layers. It can never write the shared cache, and a trusted build never reads a branch cache. Both kinds of build get the same shape of flags, so the Action logs one line for them: `reads and writes the shared cache if the pool trusts this build, else this branch's own`.

A token without a `ref` claim that the pool does not trust gets `--cache-from` for the shared cache only. The Action then logs `read only for this build`, and the `cache-to` output is empty. A cache outage never fails a build, because the flags carry `ignore-error=true`.

| Input | Meaning |
|---|---|
| `cache` | `auto` (default) or `none` |
| `cache-key` | Cache tag, so one repository can keep several caches, for example `main` and `release`. Defaults to the pool name. |
| `cache-mode` | `max` or `min`, replaces the mode in `cache-to` |
| `cache-from` | extra `--cache-from` values, one per line |

| Output | Use |
|---|---|
| `cache-to`, `cache-from` | one value per line, for the inputs of the same name of `docker/build-push-action` |
| `cache-args` | `--cache-from=...` and `--cache-to=...` flags for `docker buildx build` |

With `docker/build-push-action`:

```yaml
- id: bk
  uses: smrt-devops/buildkit-controller/action@v0.5.0
  with:
    url: https://bk.example.com
    pools: ci/amd64
- uses: docker/build-push-action@v6
  with:
    builder: ${{ steps.bk.outputs.builder }}
    cache-from: ${{ steps.bk.outputs.cache-from }}
    cache-to: ${{ steps.bk.outputs.cache-to }}
    push: true
    tags: ghcr.io/org/app:${{ github.sha }}
```

With `docker buildx build`, leave the output unquoted so that each flag is one word:

```yaml
- run: docker buildx build ${{ steps.bk.outputs.cache-args }} -t ghcr.io/org/app .
```

The cache needs no registry login. The workers reach the cache registry with their own certificates, and no credential comes from the job.


<!-- Moved from docs/quickstart.md:140-156. -->

The inputs are:

| Input | Meaning |
|---|---|
| `url` | Controller API base URL. Required. |
| `pools` | Pools to allocate, one `namespace/pool` per entry. Required. |
| `ttl` | Allocation TTL, for example `3600`, `90m` or `1h`. Defaults to the pool's. |
| `queue-timeout` | How long to wait in the queue, for example `300` or `5m`. Defaults to the pool's. It also bounds the wait and the retries (see [Retries](other-ci.md#retries)). |
| `audience` | OIDC token audience. Default `buildkit-controller`. |
| `builder-name` | Name of the buildx builder. Default `bk-<first allocation id>`. |
| `ca-cert` | PEM CA to trust for the API listener. Default the system roots. |
| `cache` | `auto` (default, use the built-in cache) or `none`. |
| `cache-key` | Cache tag, so one repository can keep several caches. Defaults to the pool name. |
| `cache-mode` | `max` or `min`, replaces the pool's mode in `cache-to`. |
| `cache-from` | Extra `--cache-from` values, one per line. |

The outputs are `builder`, `platforms` (the union of the pools' platforms), `allocation-ids`, `cache-to` and `cache-from` (one value per line, for `docker/build-push-action`) and `cache-args` (the same values as flags for `docker buildx build`). The cache inputs and outputs are explained in [Using it from CI](github-actions.md#build-cache). The post step removes the builder and releases every allocation even when the job fails.
