# GitHub Actions

The Action `smrt-devops/buildkit-controller/action` gets one worker from each pool you name, turns them into a buildx remote builder, and releases the workers in its post step. It works with both edge modes: the default tunnel through the API route, and a `tcp://` `edge.endpoint`.

Before the first run you need three things:

- The controller API on an HTTPS address the runner can reach, such as `https://bk.example.com`. See [Exposure](../install/exposure.md).
- The GitHub issuer in the chart values: `auth.oidc` with `url: https://token.actions.githubusercontent.com` and `audiences: [buildkit-controller]`. See [Authentication and access rules](../install/authentication.md).
- A pool whose access rules admit the workflow, such as `ci/amd64` from [`examples/pool-github-oidc.yaml`](../../examples/pool-github-oidc.yaml), which admits pushes to `main` in one organisation, among other rules.

## A minimal workflow

```yaml
name: build
on:
  push:
    branches: [main]
permissions:
  contents: read
  id-token: write   # the Action authenticates with the job's OIDC token
jobs:
  image:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v7
      - id: bk
        uses: smrt-devops/buildkit-controller/action@v0.6.0
        with:
          url: https://bk.example.com
          pools: ci/amd64
      - run: docker buildx build ${{ steps.bk.outputs.cache-args }} .
```

The job needs `permissions: id-token: write`. Without it the Action has no token to send and fails with `OIDC unavailable`.

This workflow trusts only the runner's public certificate roots. That works when the API presents a publicly trusted certificate, for example from a Gateway with a public certificate. With the controller's own CA or a private one, add `ca-cert: ${{ vars.BK_CA }}`, as [Trusting the API certificate](#trusting-the-api-certificate) explains; without it the Action fails with a TLS error.

The Action selects its builder with `docker buildx use`, so later `docker buildx` steps in the job build on the workers without a `--builder` flag. Leave `cache-args` unquoted, so that the shell splits it into one word per flag.

Pin the Action to a release tag such as `@v0.6.0`, or to a commit SHA. The `@v0` tag moves to each new 0.x release, so a workflow pinned to it changes without a commit. Actions before 0.4.0 cannot use a tunnel endpoint: `buildx create` refuses the path. Upgrade the Action before you remove `edge.endpoint` from an install that clients already use.

## What the Action does

The main step:

1. Checks the inputs and fetches an OIDC token for the `audience` input.
2. Calls `GET /v1/pools` and stops before any allocation if a pool is missing, not visible to this token, or not Ready.
3. For each pool, makes a P-256 key pair on the runner and sends only the public key in `POST /v1/allocations`. A queued allocation is polled until a worker is bound. [Other CI systems](other-ci.md#how-an-allocation-completes) describes the protocol and its retries.
4. Writes the client certificate, the key and the CA for each allocation to `$RUNNER_TEMP/buildkit-<id>`, readable only by the runner user.
5. Starts the tunnel forwarder when the controller returns a tunnel endpoint (see [The tunnel](#the-tunnel)).
6. Creates the builder (`bk-<first allocation id>` unless you set `builder-name`), one node per pool, and runs `docker buildx use`.
7. Sets the outputs and logs one line per pool about its cache access.

The post step runs even when the job fails or is cancelled. It removes the builder, stops the forwarder, prints the forwarder's error log, releases every allocation, and deletes the key files and the CA file. If a release fails, the worker stays held until the pool's `scaling.idleTimeout` passes without a build connection (10 minutes by default) or until its TTL, whichever comes first.

## Inputs and outputs

[Action inputs and outputs](../reference/action.md) lists every input with its default and every output. It is generated from `action/action.yml`.

Durations (`ttl`, `queue-timeout`) are whole seconds, or a number with one unit: `90s`, `5m`, `1h`. A combined value such as `1h30m` is refused. Without them, the pool's `allocation.defaultTTL` and `allocation.queueTimeout` apply. [Limits and quotas](limits.md) has the bounds.

## Multi-platform builders

List one pool per platform, and the Action adds each pool's worker to the same builder as its own node:

```yaml
- id: bk
  uses: smrt-devops/buildkit-controller/action@v0.6.0
  with:
    url: https://bk.example.com
    pools: |
      ci/amd64
      ci/arm64
- run: docker buildx build --platform ${{ steps.bk.outputs.platforms }} ${{ steps.bk.outputs.cache-args }} .
```

The pools are the pair in [`examples/pool-multiplatform-amd64.yaml`](../../examples/pool-multiplatform-amd64.yaml) and [`examples/pool-multiplatform-arm64.yaml`](../../examples/pool-multiplatform-arm64.yaml). The `platforms` output is the union of the pools' platforms, joined with commas.

More than one pool has two requirements:

- Each allocation needs its own endpoint. The default tunnel gives one. With a `tcp://` `edge.endpoint`, the controller must also set `edge.allocationDomain`. `GET /v1/pools` reports this as `perAllocationEndpoints`.
- Every pool must report its platforms (`spec.platforms`, shown in `status.platforms`), and no platform may appear in two pools.

The pools allocate in parallel. If one fails, the Action releases the allocations that succeeded and fails the step.

## Trusting the API certificate

The `ca-cert` input is the PEM CA the Action trusts for the API. Which certificate the API presents depends on how the chart exposes it:

- Behind a Gateway with `gateway.api.mode: terminate` (the chart default), the API presents the Gateway's certificate. With a publicly trusted one, leave `ca-cert` out. With a private CA, pass that CA.
- With `service.type: LoadBalancer` or `gateway.api.mode: passthrough`, the API presents the controller's own serving certificate. Pass the controller's CA from the ConfigMap `<fullname>-ca-bundle` (`buildkit-controller-ca-bundle` with the default naming), key `ca.crt`, unless `edge.tls.secretName` holds a publicly trusted certificate.

Store the CA in a repository variable once:

```sh
kubectl -n buildkit-system get configmap buildkit-controller-ca-bundle \
  -o jsonpath='{.data.ca\.crt}' | gh variable set BK_CA --repo example/app
```

Use `--org example` instead of `--repo` to share it with every repository of an organisation. Then pass it to the Action:

```yaml
with:
  url: https://bk.example.com
  pools: ci/amd64
  ca-cert: ${{ vars.BK_CA }}
```

When `ca-cert` is empty, the Action reads the PEM file named by `NODE_EXTRA_CA_CERTS`, then the one named by `SSL_CERT_FILE`. With neither, it uses the system roots. `ca-cert` and `SSL_CERT_FILE` replace the trusted roots, so they must hold every CA the connection needs. `NODE_EXTRA_CA_CERTS` adds to Node's built-in roots, as it does for Node itself, so a publicly trusted Gateway still verifies. A variable that names a file the Action cannot read fails the step with an error that names the variable.

The build connection needs no CA input. Each allocation response carries the CA for the edge.

## The tunnel

With an empty `edge.endpoint` (the chart default), the controller returns the endpoint `/v1/tunnel`, a path on the API address. buildx can only dial `tcp://`, so the Action starts a small forwarder process, `dist/tunnel.js`. It listens on `127.0.0.1`, one port per tunnelled allocation, and carries each build connection inside a WebSocket to `/v1/tunnel` on the API route. One hostname and one HTTPS route are enough, even behind a gateway that terminates TLS.

The forwarder holds no token and no key. The client runs the edge mTLS handshake inside the WebSocket with the allocation's certificate. It reads the CA from a file under `$RUNNER_TEMP`, because Linux refuses to start a process with an environment variable over 128 KiB, and a full CA bundle can be larger. The forwarder outlives the main step. The post step stops it and prints its error log as the collapsed group "buildkit tunnel forwarder errors" when the log holds anything: one line per failed WebSocket open with the time, the URL and the HTTP status or error code. [Troubleshooting](../operate/troubleshooting.md#tunnel-failures) explains each one.

With a `tcp://` `edge.endpoint`, buildx dials the edge port directly and no forwarder starts. No input selects the mode. The Action follows the endpoint in each allocation response.

## Build cache

Every pool uses the chart's built-in cache registry unless the chart sets `cache.enabled: false`. The controller returns cache flags in each allocation response, and the Action turns them into the outputs `cache-to`, `cache-from` and `cache-args`. A build that does not pass them on runs without the cache. The workers reach the cache registry with their own certificates, so the job needs no registry login.

With `docker/build-push-action`:

```yaml
- id: bk
  uses: smrt-devops/buildkit-controller/action@v0.6.0
  with:
    url: https://bk.example.com
    pools: ci/amd64
- uses: docker/build-push-action@v7
  with:
    builder: ${{ steps.bk.outputs.builder }}
    cache-from: ${{ steps.bk.outputs.cache-from }}
    cache-to: ${{ steps.bk.outputs.cache-to }}
    push: true
    tags: ghcr.io/example/app:${{ github.sha }}
```

With `docker buildx build`, pass `cache-args` unquoted:

```yaml
- run: docker buildx build ${{ steps.bk.outputs.cache-args }} -t ghcr.io/example/app:${{ github.sha }} --push .
```

### What a build may read and write

Each repository has its own cache, its shared cache. What a build may do with it depends on whether the pool trusts the build to write it:

- A trusted build reads and writes the shared cache. Without `spec.workers.cache.writers`, the trusted builds are `push`, `schedule` and `workflow_dispatch` runs on a protected ref (`ref_protected: "true"`). A `writers` list replaces that rule.
- Any other build with a `ref` claim, such as a `pull_request` run or a push to an unprotected branch, reads and writes a branch cache of its own, one per repository and ref. When the branch cache lacks a step, the registry answers from the shared cache, so the first run starts warm. A branch build never writes the shared cache, and a trusted build never reads a branch cache.
- A `pull_request_target`, `issue_comment`, `workflow_run`, `pull_request_review`, `pull_request_review_comment`, `deployment` or `deployment_status` run whose `ref` is a branch, not a `refs/pull/` ref, only reads the shared cache. Such runs can run code from a fork, and their `ref` is the base branch that every fork-triggered run shares, so a writable branch cache would let one fork plant layers for the next.
- A build without a `ref` claim that the pool does not trust only reads the shared cache.

Builds in the first two groups get both flags, so the Action logs the same line for them: `reads and writes the shared cache if the pool trusts this build, else this branch's own`. A read-only build logs `read only for this build`, and its `cache-to` output is empty. [Build cache](../install/build-cache.md) covers `writers`, `scope` and sizes from the operator's side.

`--cache-to` carries `ignore-error=true`, so a failed cache export never fails a build. `--cache-from` has no such flag. A build that loses the cache registry while it pulls a cached layer can fail (see [Troubleshooting](../operate/troubleshooting.md#when-the-cache-pod-restarts)).

### Cache inputs

- `cache: none` asks for no cache flags at all.
- `cache-key` names a separate cache inside the repository's scope. Use it when one repository builds several images, so that each image keeps its own layers, for example `cache-key: api` and `cache-key: worker`. It is 1 to 63 characters of `A-Z a-z 0-9 . _ -`, and starts and ends with a letter or digit. It defaults to the pool name.
- `cache-mode: min` replaces the server's `mode=max` in `cache-to`. `min` exports only the layers of the final image, which makes the export smaller and faster but caches fewer build steps.
- `cache-from` adds more `--cache-from` sources, one per line, after the ones the controller returns.

A step that came from the cache shows as `CACHED` in the build log.

## Self-hosted runners

The Action needs the same things on a self-hosted or Actions Runner Controller runner as on a hosted one:

- The `docker` CLI with the buildx plugin on `PATH`. The workers do the build, so no BuildKit runs on the runner.
- HTTPS access to the API address. With a `tcp://` endpoint, also TCP access to the edge port.
- A writable `RUNNER_TEMP`. The key material lives there until the post step deletes it.

The tunnel forwarder is a detached `node` process. The Action passes it the runner's `RUNNER_TRACKING_ID`, so the runner's cleanup of orphan processes at the end of the job finds it even when the post step never ran. The post step signals the forwarder only after it checks that the process's command line still carries the forwarder's random id, so a recycled process id is left alone.

Behind a TLS-inspecting proxy, point `NODE_EXTRA_CA_CERTS` at the proxy's CA so that the Action keeps the public roots and adds that CA.

## Error messages

The Action fails the step with one of these messages. API errors read `<what> failed: HTTP <status> <code>: <message>`, and the [HTTP API reference](../reference/http-api.md#errors) lists every code.

| Message | Meaning and fix |
|---|---|
| `OIDC unavailable` | The job has no OIDC token. Add the permission. A `pull_request` run from a fork never gets one, so fork pull requests cannot use the Action. |
| `url must be https://` | The token is sent to `url`, so plain HTTP is refused. |
| `invalid pool "...": expected <namespace>/<pool>` | A `pools` entry is not two DNS labels joined by `/`. |
| `invalid duration`, `invalid cache`, `invalid cache-key`, `invalid cache-mode` | An input does not match its rule. The message names the rule. |
| `NODE_EXTRA_CA_CERTS names ..., which cannot be read` (or `SSL_CERT_FILE`) | The variable points at a missing file. Fix the path or set `ca-cert`. |
| `TLS certificate verification failed (UNABLE_TO_GET_ISSUER_CERT_LOCALLY)` (or another certificate code) | The runner does not trust the API certificate. The Action does not retry a certificate error. Set `ca-cert`, or point `NODE_EXTRA_CA_CERTS` at the CA. |
| `list pools failed: HTTP 401 unauthenticated` | The controller refused the token: wrong `audience`, or the issuer is not in `auth.oidc`. |
| `pool ns/name not found or not accessible` | The pool does not exist, or no access rule admits this workflow. The API does not tell the two apart. Check the rules against the token's claims. |
| `pool ns/name is not ready` | The pool's `Ready` condition is not True. See [Pool conditions](../operate/troubleshooting.md#pool-conditions). |
| `multiple pools need per-allocation endpoints` | Several pools against a `tcp://` endpoint without `edge.allocationDomain`. |
| `pool ns/name reports no platforms; required with multiple pools`, `platform ... is reported by both ...` | Set distinct `spec.platforms` on each pool. |
| `allocate ns/name failed: HTTP 503 pool_exhausted` | The allocation waited its whole queue timeout, or this run already holds or waits for 256 allocations of the pool. Raise `scaling.max` or `queue-timeout`. |
| `allocation <id> was not bound within the queue budget` | Polling ran out of budget, the queue timeout plus 60 seconds. |
| `allocate ns/name failed: HTTP 503 pod_lost` | The worker went away right after it was bound. Run the job again. |
| `tunnel forwarder did not start in time`, `tunnel forwarder exited with ...` | The forwarder could not open its local ports. The message carries its error output. |
| `docker buildx create failed: ...` | buildx refused the node. The message carries its error output. An Action before 0.4.0 against a tunnel endpoint fails here. |

The post step only warns. `some allocations were not released` means a release failed after its retries. The worker then ends at the pool's idle timeout or its TTL. [Troubleshooting](../operate/troubleshooting.md) covers what to check on the controller side.
