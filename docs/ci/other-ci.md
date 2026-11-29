# Other CI systems

<!-- BRIEF
Reader: CI users on any other system, and authors of a custom client.
Covers:
- The curl recipe (docs/ci/buildkit-allocate.sh, fetched by URL from the tag), its variables, tcp:// only for now.
- The allocation protocol a client follows: POST, 202 and polling with wait, DELETE, the shared retry budget,
  idempotent repeats keyed by the public key, which errors to retry. Link to reference/http-api.md for fields and codes.
Sources moved below: docs/ci/README.md:31-65 (How an allocation completes, Retries), :113-145 (Any other CI).
Docs audit rows: docs/ci/README.md:55, crates/api/src/dto.rs:230, docs/ci/README.md:53, docs/ci/README.md:143,
docs/ci/README.md:133, docs/ci/README.md:130 (two rows), docs/ci/README.md:3, docs/ci/README.md:40 and :64,
README.md:99, review-docs "Duplication and structure" (Curl recipe in three places).
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from docs/ci/README.md:31-65. -->

### How an allocation completes

The Action and the script follow the same steps.

1. `POST /v1/allocations` creates the allocation, named after the request's public key. If a worker binds within about 20 seconds, the answer is `201` with the full response, so a warm pool costs one round trip. A client that loses the answer sends the same `POST` again and finds the same allocation, in the same place in the queue.
2. Otherwise the answer is `202` with `{"id", "state": "pending", "position"}`. The allocation is queued in the pool. The client keeps the id.
3. The client calls `GET /v1/allocations/{id}?wait=25s` until it gets an answer. `200` is the full response. `202` means still pending, and the client asks again at once, or after 1 to 2 seconds when the `202` came back within a second. No request stays open longer than 25 seconds, so gateway and load-balancer timeouts never cut the wait, and a client that loses its connection asks again and keeps its place.
4. When the build ends, `DELETE /v1/allocations/{id}` releases the allocation.

The whole allocation, the first `POST`, every poll and any new `POST`, shares one budget: the queue timeout plus 60 seconds. The queue timeout is `queue-timeout` (`QUEUE_TIMEOUT` for the script), or, when that is unset, the pool's default `queueTimeoutSeconds` from `GET /v1/pools`. A controller too old to report the default leaves the budget at 1 hour (the largest queue timeout a pool allows) plus 60 seconds. A poll and a `POST` each have a 40 second timeout. A controller that does not report `queueTimeoutSeconds` is v0.1.0, which holds the `POST` open through the queue wait, so against it a `POST` waits for the whole remaining budget.

### Retries

The client makes a new key pair for each allocation, and the public key names it: the controller derives the allocation id from the key. A `POST` repeated with the same key, by the same caller, finds the allocation the first one made and answers for it as for a new one (`201` when bound, otherwise `202` after up to 20 seconds). It never makes a second allocation. So a `POST` whose answer is lost, through a reset, a timeout or a `5xx` from a gateway, is safe to send again, and the allocation keeps its place in the queue. The same key from another caller gets `403 forbidden`. Retry within 3 minutes: the controller deletes an allocation whose caller has not asked for it (by `POST` or `GET`) for 3 minutes, unless it already answered with the bound allocation. The Action and the script never leave a gap that long while they keep trying. That frees the place and the worker of a job that was cancelled before it learned its id.

Which answers the client repeats, and which end the step:

| Answer | Client does |
|---|---|
| `201` on `POST`, `200` on `GET` | Done. |
| `202` | Poll the id again. |
| Connection refused, reset or timed out on `POST`, and any other `5xx` on `POST` | Repeat the `POST` with the same key after `Retry-After`, else after 1, 2, 4 and up to 30 seconds. |
| `503 pool_exhausted` on `POST` (`Retry-After: 5`) | The allocation hit its queue timeout and that key is spent, or the caller (one workflow run) already holds or waits for 256 allocations of the pool. Wait, then `POST` again with a new key while the budget leaves time to queue. |
| `503 pool_exhausted` on `GET` | The claim hit its queue timeout and the id is dead. Same as above: a new `POST` with a new key while the budget lasts, then fail. |
| `503 upstream_error` (`Retry-After: 2`) | The controller could not reach the Kubernetes API or the issuer's keys (token review, JWKS). Repeat the request after `Retry-After`, on `POST`, `GET` and `DELETE`. |
| Other `5xx` on `GET`, and connection failures while polling | Poll the same id again after `Retry-After`, else 2 seconds. |
| `503 pod_lost` | The worker is gone. The id is dead. Fail the step. |
| `404 not_found` on `GET`, other `4xx` | Fail the step. |

Every retry stops once the next wait would pass the budget. The client waits the `Retry-After` seconds (at least 1, at most 30), logs each retry, and the Action reuses its OIDC token until 60 seconds before it expires. A retry asks for just the time left in the budget, so the total never doubles. With several pools, each pool allocates on its own; if one pool fails, the allocations that succeeded are released.

Releases (`DELETE`; a 404 counts as released) and the pool listing (`GET /v1/pools`) retry connection failures and `5xx` the same way, since repeating them is safe. They have their own budget of 60 seconds, because neither queues.

A v0.1.0 controller does not derive the id from the key, so a `POST` it received but whose answer was lost makes a second allocation when repeated. The first one ends at its TTL.


<!-- Moved from docs/ci/README.md:113-145. -->

## Any other CI

`buildkit-allocate.sh` needs `curl`, `jq`, `openssl` and `docker buildx`. It makes a P-256 key locally,
sends only the public key, creates a remote builder, runs your command with `$BUILDER` set, and releases
the allocation on exit, including after a failure or a signal.

```sh
export API=https://bk.example.com POOL=ci/amd64
export TOKEN=...   # OIDC token or service-account token with the controller audience, e.g.
                   # kubectl create token builder --audience buildkit-controller (or TOKEN_FILE, below)
sh docs/ci/buildkit-allocate.sh sh -c 'docker buildx build --builder "$BUILDER" .'
```

The script has no tunnel client yet, so it works only when the controller returns a `tcp://` endpoint (`edge.endpoint` set). Against a tunnel endpoint (a path such as `/v1/tunnel`) it releases the allocation and stops with a clear message.

Optional variables are `TTL` and `QUEUE_TIMEOUT` (seconds), `API_CA` (PEM file for the API listener, needed under the same conditions as the Action's `ca-cert`),
`CACHE_KEY` and `CACHE` (the Action's `cache-key` and `cache` inputs). The script retries the allocation
the same way as the Action (see [How an allocation completes](#how-an-allocation-completes) and [Retries](#retries)): it follows a `202` by polling, retries a 503 with `Retry-After` and a code from the table, or a curl failure to resolve or connect, and stops at the queue timeout plus 60 seconds, shrinking the queue timeout it sends on each retry. Its release and pool listing retry any 503 with `Retry-After` for 60 seconds.
Without `QUEUE_TIMEOUT` it reads the pool default from `GET /v1/pools` first, as the Action does.

The script reads `TOKEN` once and unsets it, so the command does not inherit it. The token must still be valid when the script releases the allocation after the command, and a `401` on the release leaves the worker held until its TTL. For a short-lived token, such as a CI OIDC token or `kubectl create token`, keep a fresh token in a file and set `TOKEN_FILE` instead: the script reads it again before every request.

The script prints the cache
flags to stderr and exports them to the command as `$CACHE_ARGS`. A build gets the flags for its trust level, as the Action does (see [Build cache](github-actions.md#build-cache)):

```sh
CACHE_KEY=app-main sh docs/ci/buildkit-allocate.sh \
  sh -c 'docker buildx build --builder "$BUILDER" $CACHE_ARGS .'
```

A killed job skips the trap, and the worker then drains at the allocation's `expiresAt`.
Keep `TOKEN` out of logs (mask it in your CI system). The script handles one pool per run. For multi-platform builders,
use the GitHub Action or repeat the recipe with `docker buildx create --append`.
