# Observability

<!-- BRIEF
Reader: operators on call.
Covers: scraping (the metrics Service, the ServiceMonitor), the ten metrics that matter with what each means, logs
(logLevel, logFormat, fields), health endpoints, and alert rules as a checked PrometheusRule example under examples/
instead of an unchecked table. Link to reference/metrics.md and operate/dashboards.md.
Sources moved below: docs/operations.md:472-513 (Observability).
Docs audit rows: docs/operations.md:473 (watch families come from both pods), docs/operations.md:475,
docs/operations.md:511, docs/metrics.md:7 and :54, review-docs "Duplication and structure" (Metrics starter table).
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from docs/operations.md:472-513. -->

## Observability

Metrics are on the ops port (8080, `/metrics`) through the `<fullname>-metrics` Service (`buildkit-controller-metrics` with the default naming). Set `metrics.serviceMonitor.enabled` to `true`, or `auto` to create it only when the Prometheus Operator CRD exists. The cache registry is a separate pod and serves its own `/metrics` on the `metrics` port of the `<fullname>-registry` Service. The chart's ServiceMonitor selects it as well, with the same object, so a scrape of that Service that you added by hand would scrape it twice: remove it. The registry exports only its own families, so a query on the controller metrics never sees a registry series. No metric has a per-allocation or per-pod label. Logs are JSON on stderr, so a log shipper must read stderr, and they never contain tokens, private keys or Secret data.

The [metrics reference](../reference/metrics.md) lists every metric with its labels, the values each label takes, and the histogram buckets. It is generated from the code. Counters and histograms start at 0 when the process starts, or when a pool first appears, so `rate()` and `increase()` see the first event.

Four Grafana dashboards for these metrics are in `examples/grafana`; see [Dashboards](dashboards.md).

Metrics to start with:

| Metric | Use |
|---|---|
| `buildkit_leader` | The sum across replicas must be 1. |
| `buildkit_ca_valid`, `buildkit_cert_not_after_seconds{kind}` | CA and certificate health. |
| `buildkit_allocations_total{result}` | Allocation outcomes. A rise in `pool_exhausted` (a claim hit its queue timeout) or `ca_unavailable` needs action. |
| `buildkit_pool_pods{state}`, `buildkit_pool_max`, `buildkit_pool_desired_warm`, `buildkit_pool_waiting` | Pool size against its ceiling and floor, and the queue length. Waiting claims with `allocated` at `buildkit_pool_max` mean demand above `scaling.max`. |
| `buildkit_allocation_duration_seconds{path}`, `buildkit_queue_wait_seconds{result}` | Claim creation to bind (`warm` or `cold`), and time spent queued. |
| `buildkit_allocation_held_seconds{reason}` | How long workers were held. Use it to size `scaling.max` and the TTLs. |
| `buildkit_releases_total{reason}` | Why workers were retired: `released`, `allocation_idle` (a delivered claim nobody used, see [Abandoned allocations](lifecycle.md#abandoned-allocations)), `pod_lost`, `expired`, `failed`, `start_timeout` or `ca_replaced`. |
| `buildkit_edge_connections_total{result,transport}` | Edge outcomes, for the edge port (`tcp`) and for `/v1/tunnel` (`tunnel`). Failures include `tls_error`, `expired` and `upstream_error`. A connection cap shows as `handshake_limit`, `peer_handshake_limit`, `connection_limit` (`edge.maxConnections`), `namespace_limit` (a quarter of `edge.maxConnections` for the allocations of one pool namespace) or `allocation_limit` (64 connections for one allocation on one replica). |
| `buildkit_watch_errors_total{kind}`, `buildkit_watch_namespace_unlisted{kind,namespace}` | Kubernetes watch trouble. See [Kubernetes API outages](troubleshooting.md#kubernetes-api-outages). |
| `buildkit_auth_total{result}`, `buildkit_jwks_fetch_total{result}` | Login failures and issuer reachability. |
| `buildkit_registry_stored_bytes` | The size of what the cache registry stores, on its volume or in its store (cache pod). Compare it with `cache.maxSize`. |
| `buildkit_registry_requests_total{route,method,status}` | Registry traffic. A run of `5xx` or `429` statuses means the cache is failing or uploads hit their limit. |
| `buildkit_registry_denied_total{action}` | Pushes or pulls refused for a worker's allocation. `push` denials are expected for untrusted builds. A burst of `pull` denials is not. |

Suggested alerts, with thresholds to tune:

| Alert | Expression | For |
|---|---|---|
| No leader | `sum(buildkit_leader) == 0` | 2m |
| CA unusable | `min(buildkit_ca_valid) == 0` | 2m |
| CA expiring | `min(buildkit_cert_not_after_seconds{kind=~"client_ca|internal_ca"}) - time() < 365 * 86400` | 1h |
| Pool saturated | `buildkit_pool_waiting > 0` | 10m |
| Queue timeouts | `sum(rate(buildkit_allocations_total{result="pool_exhausted"}[10m])) > 0` | 10m |
| Cache nearly at its budget (volume or store) | `buildkit_registry_stored_bytes > 0.9 * <cache.maxSize in bytes>` | 15m |
| Cache failing | `sum(rate(buildkit_registry_requests_total{status=~"5.."}[5m])) > 0` | 10m |
| Allocation failures | `sum(rate(buildkit_allocations_total{result!="ok"}[5m])) / sum(rate(buildkit_allocations_total[5m])) > 0.05` | 10m |
| JWKS fetch failing | `increase(buildkit_jwks_fetch_total{result="error"}[10m]) > 5` | 10m |

Health probes are `/healthz` (process alive) and `/readyz` (config loaded, Pool, Pod and claim caches listed and not stale, CA loaded, serving certificate loaded, listeners bound). `/readyz` also lists namespaces the replica serves without (`degraded: pod_store/<namespace>`, `claim_store/<namespace>`) while staying ready. The ops server takes 64 connections at once and closes a connection that has not sent its request head within 10 s. It has no authentication: any pod that reaches port 8080 reads the metrics, which name every pool namespace and OIDC issuer. Restrict it with a NetworkPolicy of your own that admits only your Prometheus. Leadership is not part of readiness. See [Kubernetes API outages](troubleshooting.md#kubernetes-api-outages) for when a cache counts as stale.

