# Performance

This page records how the controller measures against its efficiency targets, how each figure was measured, and how to measure again. Every figure carries the date it was taken and, where it is known, the commit.

| Target | Checked by |
|---|---|
| Allocation with a warm pod, p50 under 150 ms | `cargo xtask perf` (kind) |
| Edge connect overhead, p99 under 5 ms | `cargo xtask perf --loopback` (kind cannot resolve it) |
| Edge build throughput at least 50% of direct on kind, at least 40% of direct on loopback | Both |
| Idle replica memory under 40 MiB RSS | `cargo xtask perf` |
| No API-server polling while idle | `cargo xtask perf` |

No result files are committed, so a figure here can be checked only by running the task again.

## Loopback benchmark

`cargo xtask perf --loopback` measures the edge on its own, without buildkit, a cluster or Docker. The benchmark is `crates/server/benches/loopback.rs`, built in release mode, and it uses only the public `edge` API. One process on 127.0.0.1 holds:

- an upstream that stands in for buildkitd: a TLS server with an internal-CA serving certificate for `<nonce>.<pod>.<pool>.<namespace>.worker.buildkit.internal` and mandatory internal-CA client authentication, which discards what it reads and sends back a requested number of bytes;
- the real edge listener and proxy, with a client certificate from the client CA whose SAN names the allocation, resolved to the upstream through a one-pod store;
- a client that talks to the edge or straight to the upstream. The direct path uses the edge client certificate, as the kind rig does.

Client, edge and upstream share one multi-threaded Tokio runtime and the same cores, so the edge competes with both ends for CPU. That makes the throughput share conservative. A connect is a full TCP and mTLS connect plus the first response byte: 2000 samples per path and concurrency level, after 200 warm-up connects. Throughput moves 512 MiB per run, split across 1 or 8 streams, after one warm-up run.

The task prints the tables and one verdict line per check, and exits non-zero on any `MISS`.

- A connect row passes when the p99 overhead (edge p99 minus direct p99) is under 5 ms. It is inconclusive when the overhead is over 5 ms but inside the direct path's own p99 minus p50 spread, and a miss when it is past both.
- A throughput row passes when the edge reaches 40% of direct. The edge decrypts and re-encrypts every byte, so about half of direct is its CPU-bound ceiling. GiB/s is reported, not judged, because it depends on the machine.

### Results, 2026-11-29

Three runs at commit `3123093` on an Apple M4 Pro with 14 cores. Other builds ran on the machine at the same time (load average about 28), so these runs are noisier than an idle machine gives. Medians of the three:

| Check | Median | Runs 1 / 2 / 3 | Verdict |
|---|---|---|---|
| Connect overhead p99, 1 at a time | +1.73 ms | +0.72 / +3.33 / +1.73 ms | Pass in all three |
| Connect overhead p99, 8 at a time | +1.97 ms | +5.26 / +1.79 / +1.97 ms | Miss in run 1, pass in runs 2 and 3 |
| Upload, 1 stream | 1.01 GiB/s, 61% of direct | 61 / 50 / 204% | Pass |
| Upload, 8 streams | 2.66 GiB/s, 53% of direct | 53 / 53 / 42% | Pass |
| Download, 1 stream | 1.26 GiB/s, 62% of direct | 62 / 87 / 58% | Pass |
| Download, 8 streams | 2.45 GiB/s, 48% of direct | 50 / 46 / 48% | Pass |

The miss in run 1 had a direct p99 spread of only 0.28 ms, so the 5.26 ms overhead counts as a miss, not as noise. The same row passed in the next two runs. Run 3's 204% for one upload stream comes from a slow direct run (0.47 GiB/s), not a fast edge. Rerun on an idle machine before treating any of these as a baseline.

### Results, 2026-10-20

Three runs on an arm64 Mac, before the first commit in this repository's history, so no commit identifies the code. Medians:

| Check | Median | Runs 1 / 2 / 3 |
|---|---|---|
| Connect overhead p99, 1 at a time | +0.42 ms (edge 0.70 ms, direct 0.28 ms) | +0.47 / +0.42 / +0.42 ms |
| Connect overhead p99, 8 at a time | +0.72 ms (edge 1.21 ms, direct 0.48 ms) | +0.71 / +0.72 / +0.74 ms |
| Throughput, 1 stream | upload 1.62, download 1.60 GiB/s, 55 to 87% of direct | upload 1.57 / 1.62 / 1.62 GiB/s |
| Throughput, 8 streams | upload 2.82, download 2.25 GiB/s, about half of direct | |

Direct, the same runs gave 2.74 GiB/s upload and 1.98 GiB/s download with one stream, and 5.23 and 4.76 GiB/s with eight. Both ends of the direct path ran on the same cores as the edge, so the edge's share of the CPU bounded the 8-stream figure.

The edge copies with `tokio::io::copy_bidirectional_with_sizes` and 64 KiB buffers per direction (`crates/server/src/edge/proxy.rs`). Neither set of runs showed a reason to change them.

## kind benchmark

`cargo xtask perf` runs the controller on a single-node kind cluster and measures allocation latency, edge overhead and throughput through a real buildkitd, idle memory and idle API traffic. The controller runs two replicas with restricted Pod Security and a read-only root filesystem, from the image `cargo xtask image` builds.

### Method

Allocation latency. The client is `curl` in a pod in the pool namespace. It sends one `POST /v1/allocations` over a new TLS connection with a projected ServiceAccount token. The clock stops when the `201` with the certificate has arrived, curl's `time_total`. That includes DNS for the API Service, the TCP connect, the TLS handshake, the token check, the bind and the certificate issue. Before each batch of 4 allocations the task waits until at least 4 free worker pods are Ready, so every allocation finds a warm pod, and it releases the batch afterwards. A p99 over 100 allocations is the second slowest sample, so it moves a lot between runs. The p50 is stable.

Edge connect overhead. Each connect is a fresh `curl --http2` with a client certificate that sends one request and stops at the first response byte, curl's `time_starttransfer`. buildkitd answers a plain HTTP/2 GET with 415, so a 415 shows the request reached buildkitd. The direct path runs from a pod in the controller namespace, which the worker NetworkPolicy admits, to the worker pod IP on port 1234 with an edge client certificate. The edge path runs from the client pod to the edge Service on port 8444 with the allocation's certificate. Both dial an IP address. The overhead is the edge percentile minus the direct percentile, and it includes the edge's second TLS handshake to the worker. On kind the direct path's tail is wider than anything the edge adds, so the p99 overhead often comes out negative and the row is inconclusive. That is why the loopback benchmark judges this target.

Throughput. The task copies a 512 MiB random file into a `FROM scratch` image with `buildctl build --no-cache`, once through the edge and once direct to the same worker. MB/s is 512 MiB over the build's wall time, so it includes BuildKit's context transfer and snapshot write. On kind the ceiling is the build path and the Docker VM, not the edge, so the task judges the edge against direct.

Idle memory. After the measurements the task releases every allocation, waits until the pool is back at 5 warm pods, waits one more minute, and runs the idle window, 300 seconds by default. At its end it reads `VmRSS` from `/proc/<pid>/status` of each controller container on the kind node, finding the PID with `crictl`.

Idle API traffic. The kind API server logs every request from the controller's ServiceAccount at the `Metadata` audit level. The task counts the audit events written during the idle window: a watch once when it starts, every other request once when it completes. Any get or list outside leader election counts as polling and fails the target.

### Results, 2026-10-20

Two runs on 2026-10-20, each on a fresh cluster, before the first commit in this repository's history and before every allocation became a claim. The rig was kind v0.32.0 in Docker Desktop on an arm64 Mac with 10 CPUs and 12 GiB for the Docker VM. Each run made 100 allocations and 1000 connects per path and concurrency level.

| Target | Run 1 | Run 2 | Verdict |
|---|---|---|---|
| Allocation p50 with a warm pod under 150 ms | p50 8.5 ms, p95 15.1 ms, p99 21.6 ms (median of the two runs) | Included in the median | Pass |
| Edge connect overhead p99, 1 at a time | +0.3 ms (p50 +0.3 ms) | -0.3 ms (p50 +0.2 ms) | Inconclusive on kind |
| Edge connect overhead p99, 8 at a time | -2.6 ms (p50 +0.5 ms) | -1.4 ms (p50 +0.5 ms) | Inconclusive on kind |
| Edge throughput at least 50% of direct | 343 MB/s edge, 364 MB/s direct | 276 MB/s edge, 333 MB/s direct | Pass, 89% of direct |
| Idle replica RSS under 40 MiB | 14.3 and 13.3 MiB | 12.9 and 13.8 MiB | Pass |
| No API-server polling while idle | 0 get or list in 300 s | 0 | Pass |

The p50 overhead, +0.2 to +0.3 ms at one connection and +0.5 ms at eight, is the better estimate of what the edge adds on kind. The direct handshake's p99 ran 6.9 to 9.9 ms against 3.9 to 4.9 ms for the edge.

Both runs logged 159 requests in the idle window:

| Request | Count | Reason |
|---|---|---|
| update leases | 150 | The leader renews its Lease every 2 seconds (`renewInterval`). |
| watch buildkitpools, pods, secrets, leases | 9 | Watches restart when the API server closes them at its watch timeout. |
| get or list | 0 | |

The code has changed since. It also watches `buildkitclaims`, so a current run counts those watch restarts too. The leader applies each pool's NetworkPolicy and ServiceAccount and the CA bundle ConfigMap again every 5 minutes, so a 300-second window can also hold one patch of each. These are watches and writes, not polling.

### Later allocation figures

One run on the same rig after allocations became claims, recorded in commit `969b066` on 2026-10-29, measured a warm allocation at p50 15.2 ms, p95 21.9 ms and p99 25.6 ms. A claim costs about three API-server writes: the claim create, the pod patch and the claim status. Two later local runs, on 2026-10-30 and 2026-11-02, measured p50 28.3 and 65.4 ms and p99 120.1 and 436.1 ms, with idle RSS up to 16.9 MiB. Their commits were not recorded. All of these pass the targets.

### The tunnel

No rig measures the tunnel against the `tcp://` edge. The only figure is a manual one: a 1 GB build context and a 1 GB image through a TLS-terminating Envoy Gateway on EKS took about 36 to 73 seconds up and about 38 seconds down, in two runs. Its date and commit were not recorded. Read it as an order of magnitude, not a rate.

## Running the benchmarks

The loopback benchmark needs only the Rust toolchain and takes about two minutes after the first build:

```sh
cargo xtask perf --loopback
```

The kind benchmark needs Docker, kind, kubectl and the `moby/buildkit:rootless` image, and takes about 15 minutes, 5 of them in the idle window:

```sh
RUSTC_WRAPPER="" SCCACHE_DISABLE=1 cargo xtask perf
```

- `--batches N` sets the number of allocation batches, 4 allocations each. The default is 25.
- `--idle-secs S` sets the idle window. The default is 300.

The task creates the kind cluster `bk-perf`, or `bk-perf-$BK_KIND_SUFFIX` when that variable is set, with a private kubeconfig under `target/perf`. It never touches `~/.kube/config` and deletes the cluster on every exit path. It prints the table and writes it to `target/perf/result-<unix time>.md`, with the raw allocation samples in `target/perf/alloc-<unix time>.txt`. The method is in `xtask/src/perf.rs`.
