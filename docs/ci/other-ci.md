# Other CI systems

Any CI system that can run a shell script can use the controller through `buildkit-allocate.sh`, a shell recipe that allocates one worker, runs your command against it, and releases it. This page covers the script and then the protocol behind it, for anyone who writes their own client.

> [!IMPORTANT]
> The script needs a controller with a `tcp://` `edge.endpoint`, such as the install in [`examples/helm-values-tcp.yaml`](../../examples/helm-values-tcp.yaml). The chart default is the tunnel, and the script has no tunnel client: against a tunnel endpoint it releases the allocation and stops with a message that says so. Only the [GitHub Action](github-actions.md) ships a tunnel client. See [Exposure](../install/exposure.md) for the `tcp://` setup.

<a id="any-other-ci"></a>

## The curl recipe

The script needs `curl` 7.55 or later, `jq`, `openssl` and the `docker` CLI with the buildx plugin. Fetch it from the release tag you run against, so it does not change under you:

```sh
curl -fsSLo buildkit-allocate.sh \
  https://raw.githubusercontent.com/smrt-devops/buildkit-controller/v0.7.1/docs/ci/buildkit-allocate.sh
```

Then run your build as its command:

```sh
export API=https://bk.example.com POOL=ci/amd64
export TOKEN_FILE=/path/to/token   # or TOKEN=<token>
sh buildkit-allocate.sh sh -c 'docker buildx build --builder "$BUILDER" $CACHE_ARGS .'
```

The script makes a P-256 key pair locally and sends only the public key. It creates a remote builder named `bk-<allocation id>`, runs the command with `$BUILDER` and `$CACHE_ARGS` set, and releases the allocation when the command ends, also after a failure, `SIGINT` or `SIGTERM`. Its exit code is the command's.

| Variable | Required | Meaning |
|---|---|---|
| `API` | yes | Controller API base URL, `https://` only. |
| `POOL` | yes | The pool, as `<namespace>/<pool>`. |
| `TOKEN` or `TOKEN_FILE` | yes | A bearer token: an OIDC token from an issuer in `auth.oidc` with one of its audiences, or a Kubernetes ServiceAccount token with an audience in `auth.serviceAccount.audiences`. |
| `TTL` | no | Allocation TTL in whole seconds. Defaults to the pool's `allocation.defaultTTL`. |
| `QUEUE_TIMEOUT` | no | Queue wait in whole seconds. Defaults to the pool's `allocation.queueTimeout`. |
| `API_CA` | no | A PEM file to trust for the API, under the same conditions as the Action's `ca-cert` (see [Trusting the API certificate](github-actions.md#trusting-the-api-certificate)). |
| `CACHE_KEY` | no | Cache tag, as the Action's `cache-key`. Defaults to the pool name. |
| `CACHE` | no | `auto` (the default) or `none`. |

The command gets two variables:

- `BUILDER`, the name of the remote builder. Pass it as `--builder "$BUILDER"`.
- `CACHE_ARGS`, the `--cache-from=...` and `--cache-to=...` flags for this build's cache access, as described in [What a build may read and write](github-actions.md#what-a-build-may-read-and-write). Leave it unquoted so that each flag is one word. The script also prints the flags to stderr.

### Tokens

The script reads `TOKEN` once and unsets it, so the command does not inherit it. It puts the token in a header file, so it never shows in `curl`'s arguments. Mask the token in your CI system's logs anyway.

The token must still be valid when the script releases the allocation after the command. For a short-lived token, such as a CI OIDC token or one from `kubectl create token`, keep a fresh token in a file and set `TOKEN_FILE`. The script reads the file again before every request. If the release fails, for example with a `401` from an expired token, the worker stays held until the pool's `scaling.idleTimeout` passes without a build connection (10 minutes by default) or until its TTL, whichever comes first.

From a pod in the cluster, a ServiceAccount token is the simplest credential:

```sh
kubectl create token builder -n ci --audience buildkit-controller > /tmp/bk-token
TOKEN_FILE=/tmp/bk-token API=https://bk.example.com POOL=ci/amd64 \
  sh buildkit-allocate.sh sh -c 'docker buildx build --builder "$BUILDER" .'
```

A pool admits that ServiceAccount with an access rule `serviceAccount: {name: builder}`, as in [`examples/pool-github-oidc.yaml`](../../examples/pool-github-oidc.yaml). A pod in the cluster can also skip the HTTP API and use a [BuildKitClaim](in-cluster.md).

### What the script does not do

- It handles one pool per run. A multi-platform builder with one native worker per platform needs the [GitHub Action](github-actions.md#multi-platform-builders).
- It cannot use the tunnel.
- A job that is killed with `SIGKILL` skips the release. The worker then ends at the pool's idle timeout or its TTL, whichever comes first.

### Finding a pool

`GET /v1/pools` lists the pools whose access rules admit the token, with their size, readiness, platforms and defaults:

```sh
curl -sS -H "Authorization: Bearer $(cat "$TOKEN_FILE")" https://bk.example.com/v1/pools | jq '.pools[] | {namespace, name, ready, platforms, queueTimeoutSeconds}'
```

A pool missing from the list does not exist, or no rule admits this token. The API does not tell the two apart.

## The allocation protocol

The Action and the script follow the same protocol. [HTTP API](../reference/http-api.md) has every field and error code.

### How an allocation completes

1. `GET /v1/pools` finds the pool and its default queue timeout, `queueTimeoutSeconds`. The Action also stops here when a pool is not listed or not Ready. The script reads only the default.
2. `POST /v1/allocations` creates the allocation, named after the request's public key. If a worker binds within about 20 seconds, the answer is `201` with the full allocation, so a warm pool costs one round trip.
3. Otherwise the answer is `202` with `{"id", "state": "pending", "position"}`. The allocation waits in the pool's queue, and the client keeps the id.
4. The client calls `GET /v1/allocations/{id}?wait=25s` until it gets a final answer. `200` is the full allocation. `202` means it is still queued: the client asks again at once, or after 1 to 2 seconds when the `202` came back within a second. No poll stays open longer than 25 seconds, so gateway and load balancer timeouts never cut the wait. A client that loses its connection asks again and keeps its place.
5. When the build ends, `DELETE /v1/allocations/{id}` releases the allocation. A `404` counts as released.

The response carries the endpoint, the edge's TLS server name, the CA to trust for the edge (or `null` for public roots), the client certificate for the client's own key, the expiry and the cache flags. The client creates a buildx remote builder from them:

```sh
docker buildx create --name bk --driver remote \
  --driver-opt cacert=ca.pem,cert=cert.pem,key=key.pem,servername=<serverName> \
  tcp://bk.example.com:8444
```

### The retry budget

The whole allocation shares one budget: the queue timeout plus 60 seconds. It covers the first `POST`, every poll and any new `POST` after a queue timeout. The queue timeout is the client's own value, else the pool's `queueTimeoutSeconds` from `GET /v1/pools`, else 1 hour (the largest a pool allows). A poll and a `POST` each have a 40 second socket timeout. Each new `POST` asks for only the queue time left in the budget, so a busy pool never doubles the total wait.

A release and the pool listing never queue, so they have a budget of their own, 60 seconds each.

### Retries

The client makes a new key pair for each allocation, and the controller derives the allocation id from the public key. A `POST` repeated with the same key by the same caller finds the allocation the first one made and answers for it as for a new one: `201` when it is bound, else `202` after up to 20 seconds. It never makes a second allocation. So a `POST` whose answer was lost, through a reset, a timeout or a `5xx` from a gateway, is safe to send again, and the allocation keeps its place in the queue. The same key from another caller gets `404 not_found`, as an unknown allocation does.

Repeat within 3 minutes. The controller deletes an allocation whose caller has not asked for it, by `POST` or `GET`, for 3 minutes, unless it has already answered with the bound allocation. That frees the queue place and the worker of a job that was cancelled before it learned its id. The Action and the script never leave a gap that long while they keep trying.

Here "caller" means the allocation owner: one workflow run attempt for a GitHub token, one pipeline for a GitLab token, one ServiceAccount (or one pod, for a pod-bound token), or one claim. [Limits and quotas](limits.md#who-counts-as-one-owner) has the details.

#### Which answers to retry

| Answer | The client |
|---|---|
| `201` on `POST`, `200` on `GET` | is done. |
| `202` | polls the id again. |
| A connection error or timeout, or any `5xx` not listed below, on `POST` | repeats the `POST` with the same key after `Retry-After`, else after 1, 2, 4 and up to 30 seconds. |
| The same on `GET` | polls the same id again after `Retry-After`, else after 2 seconds. |
| `503 upstream_error` | retries after `Retry-After`: 2 seconds when a Kubernetes API call or a TokenReview failed, 30 seconds when an OIDC issuer's keys could not be fetched. This holds for `POST`, `GET` and `DELETE`. |
| `503 not_ready` | retries like any other `5xx`. The pool is not Ready, or the API replica is at its connection cap, which answers with `Retry-After: 1`. |
| `503 ca_unavailable` | retries with backoff. It carries no `Retry-After`. |
| `503 pool_exhausted` (`Retry-After: 5`) | treats the key as spent. On `POST` it means the queue timeout ran out, or the caller already holds or waits for 256 allocations of the pool. On `GET` it means the queue timeout ran out. The client waits, then sends a new `POST` with a new key while the budget leaves time to queue. |
| `503 pod_lost` | fails. The worker went away and the id is dead. |
| `404 not_found` on `GET`, and any other `4xx` | fails. |

The API never answers `429`. Every retry stops once the next wait would pass the budget. The clients clamp `Retry-After` to between 1 and 30 seconds and log each retry. The Action reuses its OIDC token until 60 seconds before it expires, and the script reads `TOKEN_FILE` again before each request.

Releases and the pool listing retry connection errors and any `5xx` the same way, with their own 60 second budget, because repeating them is safe.
