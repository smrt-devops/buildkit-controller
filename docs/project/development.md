# Development

This page is for people who change the code. Run every command from the repository root. [Contributing](contributing.md) covers the workflow and the pull request rules, and [Documentation](docs.md) covers the book.

## Setup

You need the Rust toolchain pinned in `rust-toolchain.toml`, which rustup installs on first use. The kind suites also need Docker, `kubectl`, `kind` and `helm`. The chart checks need `helm` only.

```sh
cargo build --workspace --locked
cargo test --workspace --locked
```

## Code map

The workspace has three members and the Action.

| Path | What it holds |
|---|---|
| `crates/api` | The `BuildKitPool` and `BuildKitClaim` types (`v1alpha1.rs`, `claim.rs`), the HTTP API types (`dto.rs`), and a typed client behind the `client` feature. Their doc comments are the field reference. |
| `crates/server` | The `buildkit-controller` binary and its library. One process runs the API, the edge and the reconciler. |
| `xtask` | The task runner: code generation, the chart tests, the kind suites and the docs build. |
| `action/` | The GitHub Action. `action/dist` is dependency-free JavaScript with no build step. |

Inside `crates/server/src`:

| Module | Role |
|---|---|
| `alloc` | Allocation. Every allocation is a `BuildKitClaim`: the front door every replica runs, the leader's binding and queue, and the cache scope rules. |
| `auth` | Bearer token checks (OIDC and TokenReview) and pool access rules. |
| `http` | The public HTTPS API and the `/v1/tunnel` WebSocket route. |
| `edge` | The mTLS front of the workers: listener, client certificate checks, hot reload and drain. |
| `net` | Connection helpers shared by the API and the edge, such as PROXY protocol. |
| `pki`, `certs` | Both CAs and every certificate profile, and the loader of the CA Secret. |
| `reconcile` | The pool reconciler: a pure planner, the executor that applies its actions, and the leader's loop. |
| `render` | Pure builders for the worker pods and their sandbox. |
| `registry` | The built-in cache registry role. |
| `election` | Leader election on a Lease. |
| `runtime`, `config` | Shared stores, readiness, ordered shutdown, and the typed configuration. |
| `telemetry`, `metrics_doc.rs` | Logs and the ops server, and the metric family tables that also generate the metrics reference. |

[Architecture](../explanation/architecture.md) describes how these parts work together at run time.

## Tasks

`cargo xtask --help` lists the tasks, and `cargo xtask <task> --help` describes one. The help text is the reference. This table groups the tasks.

| Task | What it does |
|---|---|
| `crdgen` | Writes both CRDs into the chart and the generated pages under `docs/`. `--check` writes nothing and fails when a file is missing or stale. |
| `helm-test` | Runs `helm lint` and compares `helm template` output with golden files. Needs no cluster. `--update` rewrites the goldens. |
| `docs` | Builds the book into `target/book/html` and fails on a broken link, anchor, include or redirect. `--ref` builds it as a release. See [Documentation](docs.md). |
| `image` | Builds the controller image for your architecture, without network access. `--load-kind <cluster>` loads it into kind, `--tag` sets the tag, and `--prune` removes the build volumes of checkouts that no longer exist. |
| `kind-all` | Runs every kind suite except `soak` and `perf` in one go. See below. |
| `perf` | Measures allocation latency, edge overhead, throughput, idle memory and idle API requests. `--loopback` runs an in-process benchmark with no cluster. The method is in [Performance](../explanation/performance.md). |
| `root` | Prints the workspace root. |
| the `*-verify` tasks, `e2e` and `soak` | The kind suites. See below. |

Every task that makes a kind cluster names it `bk-<task>`. Set `BK_KIND_SUFFIX=foo` to get `bk-<task>-foo`, so two checkouts do not share a cluster. To run a suite on an existing cluster, such as one that `kind-all --keep` left, set `BK_KIND_CLUSTER=<name>`. The suite then attaches to that cluster and does not create or delete it. The tasks use a private kubeconfig and never touch `~/.kube/config`. They pass it to the ignored cargo tests in `BK_TEST_KUBECONFIG`, and those tests refuse any context that is not a `kind-*` cluster on loopback. A task deletes its cluster when it gets SIGINT or SIGTERM.

The image build keeps its cache in a Docker volume named from a hash of the checkout.

## Tests

`cargo test --workspace --locked` runs the unit and integration tests. Tests that need a cluster are marked ignored, and the kind suites below run them. `cargo xtask helm-test` lints the chart, compares `helm template` output with the goldens in `xtask/fixtures/helm-test`, and checks that the chart refuses every file under `invalid/`. It needs no cluster.

### The kind suites

A suite creates a throwaway kind cluster, runs a scenario against the real controller, and deletes the cluster. Do not run them all while you work. Run the suite that covers what you changed, and let the maintainers run the full sweep before a release.

| You changed | Run |
|---|---|
| Allocation, the queue, the HTTP API | `alloc-verify`, `api-verify` |
| The reconciler, worker rendering, the sandbox | `reconcile-verify`, `render-verify` |
| The edge, certificates, the CA | `edge-verify`, and `soak` for the certificate lifecycle |
| Leader election, readiness, shutdown | `runtime-verify`, and `drain-verify` for draining |
| `BuildKitClaim` handling | `claim-verify` |
| The cache registry or its store | `registry-verify`, and `registry-verify --store minio` or `--store azure` for a store |
| A CRD field | `crd-verify`, `render-verify` |
| Chart templates or values | `helm-test` always, `helm-verify` when the install changes |
| Exposure, Gateway API routes, PROXY protocol | `e2e`, `proxy-verify` |
| The tunnel, or the Action's forwarder | `tunnel-verify` |

What each one checks:

| Suite | Checks |
|---|---|
| `crd-verify` | Applies the CRDs to kind and dry-runs the fixtures in `crates/api/tests/fixtures`. |
| `render-verify` | Writes the render fixtures in `crates/server/tests/fixtures/render` and dry-runs them against a real API server. |
| `alloc-verify` | The allocation service: exclusive claims, the queue, cancellation, owner-only release and the client certificate. |
| `api-verify` | The public HTTPS API with OIDC and ServiceAccount auth, pools, release, the queue and metrics. |
| `reconcile-verify` | The reconciler: warm pods, the pool maximum, idle and expiry handling, CA repair, the sandbox, slot holds, and no idle polling. |
| `runtime-verify` | Two replicas: one leads, leadership fails over, readiness is right and the Lease is released cleanly. |
| `edge-verify` | The mTLS edge end to end with `buildctl`. |
| `claim-verify` | The claim lifecycle, a real build through a claim Secret, refusal, expiry and a lost worker. |
| `registry-verify` | Two real buildkitd pods: a `mode=max` cache export, a hit from a fresh daemon, and a refused push from a read-only worker. |
| `helm-verify` | Installs the chart with one pool and checks the replicas, the leader, the pool and readiness. |
| `drain-verify` | Stopping a replica never cuts a live build. `--long` runs a 390 second build that outlasts the old 300 second drain budget. It publishes ports 28443 and 28444, or a pair derived from `BK_KIND_SUFFIX`. |
| `proxy-verify` | The chart behind Envoy Gateway with PROXY protocol on. Client addresses reach the logs and caps, and an untrusted pod cannot forge its address. |
| `e2e` | The chart behind Envoy Gateway with real `docker buildx` builds, OIDC and TokenReview, the registry cache, queueing, a long poll and multi-platform builds. It publishes ports 18443 and 18444, or a pair derived from `BK_KIND_SUFFIX`. |
| `tunnel-verify` | Real builds through `/v1/tunnel` behind a gateway that terminates TLS, with the Action's forwarder. `--idle-secs` sets the idle window, 75 seconds by default. |
| `soak` | Continuous builds through leaf renewals, a serving certificate swap, a leader failover, and deletion and corruption of the CA Secret. |

`proxy-verify` and `e2e` use a `tcp://` `edge.endpoint`, so they cover the TLS passthrough path. `tunnel-verify` covers the default setup, where `edge.endpoint` is empty.

`kind-all` builds the image once, makes two shared clusters, and runs the suites side by side. Suite output goes to `target/kind-all/<suite>.log`, and a timing table prints at the end.

```sh
cargo xtask kind-all                          # every suite except soak and perf
cargo xtask kind-all --only e2e,helm-verify   # a subset
cargo xtask kind-all --only soak,perf         # the long runs, each on its own cluster
cargo xtask kind-all --keep                   # leave the clusters up
cargo xtask kind-all --down                   # delete what --keep left
```

`--jobs N` limits how many suites run at once, and 0, the default, runs them all. CI runs only `kind-all --only e2e`. The full sweep is a local gate before a release, see [Releasing](releasing.md).

## Generated files

Never edit these by hand. Each has a command that rewrites it, and CI fails when one is stale.

| File | Generated from | Command |
|---|---|---|
| `helm/buildkit-controller/crds/buildkitpools.yaml`, `buildkitclaims.yaml` | The types and doc comments in `crates/api/src/v1alpha1.rs` and `claim.rs` | `cargo xtask crdgen` |
| `docs/reference/buildkitpool.md`, `buildkitclaim.md` | The same types | `cargo xtask crdgen` |
| `docs/reference/helm-values.md` | `values.yaml` comments and `values.schema.json` | `cargo xtask crdgen` |
| `docs/reference/http-api.md` (the marked tables) | The types in `crates/api/src/dto.rs` | `cargo xtask crdgen` |
| `docs/reference/action.md` | `action/action.yml` | `cargo xtask crdgen` |
| `docs/reference/metrics.md` | The `TABLE` of each metrics module in `crates/server` | `cargo xtask crdgen` |
| `docs/reference/configuration.md` | `crates/server/src/config/mod.rs` | `cargo xtask crdgen` |
| `docs/reference/conditions-and-labels.md` | `crates/server/src/reconcile/plan.rs` | `cargo xtask crdgen` |
| `docs/operate/dashboards.md` (the marked tables) | The JSON files in `examples/grafana` | `cargo xtask crdgen` |
| `xtask/fixtures/helm-test/golden/*.yaml`, `crd-fields.txt` | `helm template` of each values file in `xtask/fixtures/helm-test` | `cargo xtask helm-test --update` |
| `crates/server/tests/fixtures/render/*.yaml` | The render fixtures in `crates/server/src/render` | `cargo xtask render-verify` (needs kind) |
| `target/book/html` | `docs/` | `cargo xtask docs` |

Run `cargo xtask crdgen --check` before you push. Review the diff that `crdgen` and `helm-test --update` produce, because it is what reviewers read.

## Common changes

### Add a CRD field

1. Add the field to the type in `crates/api/src/v1alpha1.rs` (or `claim.rs`) with a doc comment. The comment becomes the field's description in the CRD and in the reference page, so write it for a user. Validate it in the type, so a bad value fails on apply.
2. Run `cargo xtask crdgen`. Commit the changed CRD YAML and reference page.
3. Run `cargo xtask helm-test`. It fails when a CRD gains a field that is not listed in `xtask/fixtures/helm-test/crd-fields.txt`. That file pins the fields the chart's upgrade guard (`bkc.crdCheck` in `templates/_helpers.tpl`) was last reviewed against. If an old CRD that lacks your field would silently drop it and change what a pool allows, add a probe to the guard so `helm upgrade` refuses the old CRD. Then run `cargo xtask helm-test --update`.
4. Add a fixture to `crates/api/tests/fixtures/accept` or `reject`, run `crd-verify`, and add the field to an example under `examples/` when users should see it.
5. Write the test that fails without the field's behavior, in the crate that acts on it.
6. Describe user-visible behavior in `CHANGELOG.md` under Unreleased, and in the guide page that covers the feature.

### Add a metric

1. Add a `Def` to the `TABLE` const of the module that owns the metric, for example `crates/server/src/alloc/metrics.rs`. Set its name, role (`Controller`, `Registry` or `Both`), labels with their value sets, buckets for a histogram, and a help text that says what the number means. Update the array length in the `TABLE` type.
2. Create the metric handle in that module and pass it to `register_table` in its `register()` function. A declared family without a handle, or a handle without a declaration, fails the first test run.
3. Update the metric where the event happens.
4. Run `cargo xtask crdgen` to rewrite `docs/reference/metrics.md`. A unit test fails when the page is stale.
5. If a dashboard in `examples/grafana` should show it, edit the JSON and run `crdgen` again for the panel tables. A unit test checks every dashboard query against the declared families and labels.

### Add a Helm value

1. Add the key to `helm/buildkit-controller/values.yaml` with a comment block above it. The comment becomes the description in the reference page.
2. Add the key to `values.schema.json`. The schema refuses unknown keys, so a value that is missing here fails every install that sets it.
3. Use it in a template, and in the controller's configuration if the server reads it. A key the server reads also goes into the typed configuration in `crates/server/src/config/mod.rs`.
4. Add a values file under `xtask/fixtures/helm-test` that sets it, and a file under `invalid/` for each value the schema must refuse. An invalid file starts with a `# expect:` line that names the reason, and the test fails if the chart rejects it for another reason. Run `cargo xtask helm-test --update` and review the goldens.
5. Run `cargo xtask crdgen` to rewrite `docs/reference/helm-values.md`. If the chart README's Values table lists the key's group, update its row.
6. Add a line to `CHANGELOG.md` under Unreleased.

### Change the Action

1. Edit `action/dist` directly. There is no build step, and the files are what GitHub runs. `action/action.yml` holds the inputs and outputs.
2. Add or change a test in `action/test`, then run `(cd action && node --test test/*.test.js)`.
3. Run `cargo xtask crdgen` after you change `action.yml`, to rewrite `docs/reference/action.md`.
4. `docs/ci/buildkit-allocate.sh` is the same flow as a shell script for other CI systems. Keep its behavior in line with `action/dist/lib.js`, and run `shellcheck docs/ci/*.sh`.
5. When the change touches the tunnel forwarder, run `cargo xtask tunnel-verify`.

CI runs the Action tests, a YAML check of `action.yml` and shellcheck on every pull request that touches `action/`, `docs/ci/` or the workflow. Users run the Action through the moving major tag, which a maintainer updates at each release, see [Releasing](releasing.md).

### Change the HTTP API

1. Change the types in `crates/api/src/dto.rs` and the routes in `crates/server/src/http`. The doc comments on the types become the tables in [HTTP API](../reference/http-api.md).
2. Run `cargo xtask crdgen`. Update the hand-written text of that page when the behavior changes.
3. The golden JSON tests in `crates/api/tests/dto.rs` pin the wire format. Update them with the change.
4. Run `api-verify` and `alloc-verify`.
