# Observability

The controller and the cache registry export Prometheus metrics, write JSON logs, and answer health probes. This page covers what to scrape, the ten metrics to watch first, the example alert rules, the logs and the probes. [Metrics](../reference/metrics.md) lists every metric with its labels and buckets, and [Dashboards](dashboards.md) has four Grafana dashboards built on them.

## Scraping

Two processes serve `GET /metrics` in the Prometheus text format, each on its own Service:

| Service | Port | What it serves |
|---|---|---|
| `<fullname>-metrics` | `metrics` (`metrics.port`, 8080 by default) | The controller replicas. |
| `<fullname>-registry` | `metrics` | The cache registry pod. |

With the default naming the Services are `buildkit-controller-metrics` and `buildkit-controller-registry`. With the Prometheus Operator, set `metrics.serviceMonitor.enabled` to `true`, or to `auto` to create the ServiceMonitor only when its CRD exists. The one ServiceMonitor selects both Services. `metrics.serviceMonitor.interval` (30s) and `metrics.serviceMonitor.labels` set its interval and labels. Without the operator, add a scrape job for each Service. Do not scrape the registry Service by hand next to the chart's ServiceMonitor, or its series are collected twice.

Some facts shape every query:

- Only the leader exports the pool gauges (`buildkit_pool_*`), `buildkit_claims`, and the reconcile and claim counters. Aggregate over replicas with `max` or `sum`, so a query still works after a failover.
- Both pods export `buildkit_watch_errors_total` and `buildkit_watch_namespace_unlisted`. Select by your scrape's `job` or `service` label to tell the controller's watches from the registry's.
- No metric has a per-allocation or per-pod label, so the number of series grows with the number of pools, not with builds.
- A counter or histogram whose labels all take a fixed list of values starts at 0 when the process starts, and the per-pool ones when the pool first appears, so `rate()` and `increase()` see the first event. Families with an open label (`buildkit_jwks_fetch_total{issuer}`, `buildkit_http_requests_total{status}`, `buildkit_registry_requests_total{status}`) get a series only on first use. On the registry, `buildkit_watch_errors_total` also appears only after its first error.

The ops port has no authentication. Any pod that reaches it reads the metrics, which name every pool namespace and OIDC issuer. Restrict it with a NetworkPolicy of your own that admits only your Prometheus. The ops server takes 64 connections at once and closes a connection that has not sent its request head within 10 s.

## The ten metrics to watch

| Metric | What it tells you |
|---|---|
| `buildkit_leader` | 1 on the replica that holds the leader Lease. The sum over replicas must be 1. At 0, no claim binds and no pool scales. |
| `buildkit_ca_valid` | 1 when the replica's CA loads and is usable. At 0 the API answers `503 ca_unavailable`. |
| `buildkit_cert_not_after_seconds{kind}` | Expiry, in Unix seconds, of the client CA, the internal CA and this replica's edge certificates. The CAs do not renew themselves. See [CA rotation](lifecycle.md#ca-rotation). |
| `buildkit_pool_waiting` | Claims waiting for a worker, per pool. With `buildkit_pool_pods{state="allocated"}` at `buildkit_pool_max`, demand is above `scaling.max`. |
| `buildkit_allocations_total{result}` | How allocations end. `ok` is a bind. `pool_exhausted` is a queue timeout or the per-owner cap. `ca_unavailable`, `upstream_error` and `internal` need action. `unauthenticated` and `pool_not_found` are callers with a wrong token or rule. |
| `buildkit_queue_wait_seconds{result}` | Time claims spent queued. `timeout` counts the ones that gave up. |
| `buildkit_releases_total{reason}` | Why workers were retired: `released`, `allocation_idle` (a delivered allocation nobody used, see [Abandoned allocations](lifecycle.md#abandoned-allocations)), `pod_lost`, `expired`, `failed`, `start_timeout` or `ca_replaced`. A rise in `pod_lost` or `failed` means builds lose their workers. |
| `buildkit_edge_connections_total{result,transport}` | Build connections by outcome, for the edge port (`tcp`) and the tunnel (`tunnel`). `tls_error`, `bad_san` and `expired` are certificate problems. `store_stale` means the Kubernetes API is unreachable. The `_limit` results are connection caps (see [Capacity and scaling](capacity.md#connection-caps)). |
| `buildkit_auth_total{method,result}` | Token checks. `invalid` and `unknown_issuer` are callers. `error` means an issuer's keys or a TokenReview were unavailable: look at `buildkit_jwks_fetch_total{result="error"}` next. |
| `buildkit_registry_stored_bytes` | Bytes in the cache store. Compare it with `cache.maxSize`. With it, watch `buildkit_registry_requests_total{status}`: `5xx` means the store fails, `429` means the cache is full or busy. |

`buildkit_allocation_duration_seconds{path}` and `buildkit_allocation_held_seconds{reason}` size the pools. [Capacity and scaling](capacity.md#the-metrics-that-show-it) shows how.

## Alert rules

[`examples/prometheus-rules.yaml`](../../examples/prometheus-rules.yaml) is a PrometheusRule with the alerts below. A test runs every expression through the same checker as the dashboards, so each one names metrics and labels the code declares. Each alert carries a `runbook_url` to the section of these docs that explains it. Set the threshold of `BuildKitCacheNearBudget` to your `cache.maxSize`, and remove `BuildKitCacheAbsent` when the cache is off.

| Alert | Fires when |
|---|---|
| `BuildKitControllerAbsent` | No controller replica is scraped for 5 minutes. |
| `BuildKitNoLeader` | No replica holds the Lease for 2 minutes. |
| `BuildKitCAInvalid` | A replica has no usable CA for 2 minutes. |
| `BuildKitCAExpiring` | A CA expires within a year. |
| `BuildKitEdgeCertNotRenewed` | The edge serving certificate expires within 7 days. |
| `BuildKitCertLoadErrors` | A replica fails to load the CA bundle or the edge certificate. |
| `BuildKitPoolSaturated` | Claims have waited in a pool for 10 minutes. |
| `BuildKitQueueTimeouts` | Allocations in a pool run out of queue time. |
| `BuildKitAllocationErrors` | More than 5 percent of allocations fail on the controller side. |
| `BuildKitWorkersLost` | More than 3 workers of a pool are lost or fail within 30 minutes. |
| `BuildKitEdgeStoreStale` | The edge refuses connections because its caches are stale. |
| `BuildKitEdgeConnectionCaps` | The edge refuses connections at a cap. |
| `BuildKitWatchNamespaceUnlisted` | A watch cannot list a namespace for 10 minutes. |
| `BuildKitJWKSFetchFailing` | An OIDC issuer's keys cannot be fetched. |
| `BuildKitCacheAbsent` | The cache registry is not scraped. |
| `BuildKitCacheNearBudget` | The cache holds more than 90 percent of `cache.maxSize`. |
| `BuildKitCacheErrors` | The cache registry answers `5xx`. |
| `BuildKitCacheFull` | The cache registry keeps refusing pushes with `429`. |

## Logs

Both processes log to stderr, so a log shipper must read stderr. The format is set by the chart's `logFormat`: `json` (the default) or `text`. Each JSON line is one object with `timestamp`, `level`, `target`, `message` and `replica` (the pod name), then the event's own fields, such as `pool`, `namespace` or `claim`. Logs never contain tokens, private keys or Secret data.

The chart's `logLevel` (`info` by default) is a filter in the `tracing` syntax, such as `debug` or `buildkit_controller=debug`. Both values reach the pods as the variables `LOG_LEVEL` and `LOG_FORMAT`, so changing them rolls every replica:

```sh
helm upgrade <release> <chart> -n buildkit-system --reuse-values --set logLevel=debug
```

A rolling restart drains each old replica until its last build ends, for up to 24h5m by default (see [Stopping a replica](lifecycle.md#stopping-a-replica)).

## Health probes

The ops port also serves the probes, with no authentication:

- `/healthz` answers 200 while the process is alive.
- `/readyz` answers 200 once the config is loaded, the pool, pod and claim caches have listed and are not stale, the CA and the serving certificate are loaded, and the listeners are bound. A replica that is not ready leaves the Service, so clients reach the others.

`/readyz` also lists the namespaces a replica serves without, such as `degraded: pod_store/<namespace>` or `claim_store/<namespace>`, while it stays ready. Leadership is not part of readiness. [Kubernetes API outages](troubleshooting.md#kubernetes-api-outages) explains when a cache counts as stale. The registry's `/readyz` reports `registry_store` until its store is reachable.
