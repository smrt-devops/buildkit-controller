//! `cargo xtask`: repository automation.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

mod alloc_verify;
mod api_verify;
mod claim_verify;
mod dashboards;
mod docs;
mod drain_verify;
mod e2e;
mod e2e_issuer;
mod edge_verify;
mod gateway;
mod helm_test;
mod helm_verify;
mod image;
mod kind_all;
mod kube;
mod markdown;
mod perf;
mod proc;
mod proxy_verify;
mod reconcile_verify;
mod refdoc;
mod registry_verify;
mod render_verify;
mod runtime_verify;
mod soak;
mod tunnel_verify;
use alloc_verify::alloc_verify;
use api_verify::api_verify;
use claim_verify::claim_verify;
use docs::docs;
use drain_verify::drain_verify;
use e2e::e2e;
use edge_verify::edge_verify;
use helm_test::helm_test;
use helm_verify::helm_verify;
use image::{image, prune};
use perf::{perf, perf_loopback};
use proxy_verify::proxy_verify;
use reconcile_verify::reconcile_verify;
use registry_verify::registry_verify;
use render_verify::render_verify;
use runtime_verify::runtime_verify;
use soak::soak;
use tunnel_verify::tunnel_verify;

/// Repository-relative path of the generated pool CRD.
const CRD_PATH: &str = "helm/buildkit-controller/crds/buildkitpools.yaml";
/// Repository-relative path of the generated claim CRD. Both CRDs sit in the
/// chart's `crds/`: Helm installs them on first install, and an upgrade
/// applies them by hand first.
const CLAIM_CRD_PATH: &str = "helm/buildkit-controller/crds/buildkitclaims.yaml";

/// Repository automation tasks.
#[derive(Debug, Parser)]
#[command(name = "xtask")]
struct Cli {
    #[command(subcommand)]
    command: Task,
}

/// Available tasks.
#[derive(Debug, Subcommand)]
enum Task {
    /// Print the workspace root directory.
    Root,
    /// Write the CRD YAML into the Helm chart and the generated reference pages into `docs/` (`docs/reference/` and the dashboard panel tables).
    Crdgen {
        /// Do not write. Exit non-zero if the file is missing or stale.
        #[arg(long)]
        check: bool,
    },
    /// Apply the CRD to a throwaway kind cluster and dry-run the fixtures under crates/api/tests/fixtures.
    CrdVerify,
    /// Write the render fixtures under crates/server/tests/fixtures/render and server-side dry-run them on a throwaway kind cluster.
    RenderVerify,
    /// Run two controller replicas on a throwaway kind cluster. Checks that one replica leads, leadership fails over, readiness is correct and the lease is released cleanly.
    RuntimeVerify,
    /// Run the controller on a throwaway kind cluster and test the mTLS edge end to end with buildctl.
    EdgeVerify,
    /// Build a Linux container image of the controller for the host architecture, without network access.
    Image {
        /// Image tag.
        #[arg(long, default_value = "buildkit-controller:dev")]
        tag: String,
        /// Also `kind load` the image into this cluster.
        #[arg(long)]
        load_kind: Option<String>,
        /// Remove the target volumes of checkouts that no longer exist, and the old shared volume, instead of building.
        #[arg(long)]
        prune: bool,
    },
    /// Run the allocation service against a throwaway kind cluster. Covers exclusive claims, the queue, cancellation, owner-only release and the client certificate.
    AllocVerify,
    /// Serve the public HTTPS API against a throwaway kind cluster. Covers OIDC and `ServiceAccount` auth, pools, release, the queue and metrics.
    ApiVerify,
    /// Run the reconciler against a throwaway kind cluster. Covers warm pods, the pool maximum, idle and expiry handling, CA repair and replacement, the sandbox, slot holds and the absence of idle polling.
    ReconcileVerify,
    /// Run the cache registry role on a throwaway kind cluster with two real buildkitd pods. Checks a `mode=max` registry cache export, a cache hit from a fresh daemon over mTLS, and that a read-only grant cannot push.
    RegistryVerify {
        /// Keep the registry's store in this object store, run in the cluster, instead of on its volume. Adds a scenario that deletes the registry pod and expects the next build to still hit its cache.
        #[arg(long, value_enum)]
        store: Option<registry_verify::Store>,
    },
    /// Run `helm lint` and golden `helm template` tests of the chart. Needs no cluster.
    HelmTest {
        /// Rewrite the golden files.
        #[arg(long)]
        update: bool,
    },
    /// Install the chart on a throwaway kind cluster with one pool and check the replicas, the leader, the pool and readiness.
    HelmVerify,
    /// Install the chart with two replicas on a throwaway kind cluster and check that stopping a replica never cuts a live build: a long build survives a rollout, the Lease moves within seconds after the allocator has stopped, and a pending (202) claim survives a rollout of both replicas and binds once the worker is free.
    DrainVerify {
        /// Run the build past the old 300 s drain budget (390 s).
        #[arg(long)]
        long: bool,
    },
    /// Install the chart with claims on a throwaway kind cluster and check the claim lifecycle, a real build through a claim Secret, refusal, expiry and a lost worker.
    ClaimVerify,
    /// Soak the certificate lifecycle on a throwaway kind cluster. Runs continuous builds through leaf renewals, a serving certificate swap, a leader failover, and deletion and corruption of the CA Secret.
    Soak,
    /// Build the documentation site with mdBook and mdbook-mermaid into target/book/html. Fails on a broken link, include, anchor or redirect, and on a page under docs/ that SUMMARY.md does not list.
    Docs {
        /// What the site is built from: `main`, or a release tag such as v0.5.0. Sets the repository links, the site URL and the version shown on each page.
        #[arg(long = "ref", default_value = "main")]
        git_ref: String,
    },
    /// Install the chart behind Envoy Gateway with PROXY protocol on, on a throwaway kind cluster, and check that the logs and the per-address caps see client addresses, that a build through the edge works, and that an untrusted pod cannot forge its address.
    ProxyVerify,
    /// Run the end-to-end suite on a kind cluster, exposed through Envoy Gateway. Covers chart install, the Gateway API routes, OIDC and `TokenReview`, builds, an external registry cache, the built-in cache registry for trusted and untrusted callers, the v0.1.0 volume sweep, queueing, a long poll, multi-platform builds and the Envoy extras.
    E2e,
    /// Install the chart with an empty edge.endpoint behind an Envoy Gateway whose only listener terminates TLS, on a throwaway kind cluster, and build through the tunnel with the Action's forwarder: 100 MiB each way, a two-pool builder, a tunnel idle past the gateway's timeouts, release and wrong-CA refusal, and the transport label of the edge metrics.
    TunnelVerify {
        /// How long the tunnel stays idle before the next build, in seconds. The default, 75, is past the `HTTPRoute`'s 60 s timeouts and three 20 s server pings; kind-all and the checks use it.
        #[arg(long, default_value_t = 75)]
        idle_secs: u64,
    },
    /// Run every kind suite but soak and perf in one go: build once, two shared clusters, suites side by side. `--only soak,perf` runs those two, each on its own cluster. Logs go to target/kind-all/<suite>.log.
    KindAll {
        /// Run only these suites (comma-separated).
        #[arg(long, value_delimiter = ',')]
        only: Vec<String>,
        /// Leave the clusters running; run a suite on one with `BK_KIND_CLUSTER=<name> cargo xtask <suite>`.
        #[arg(long)]
        keep: bool,
        /// Delete the clusters a `--keep` run left, and run nothing.
        #[arg(long)]
        down: bool,
        /// How many suites run at once on the shared cluster; 0 runs all of them.
        #[arg(long, default_value_t = 0)]
        jobs: usize,
    },
    /// Measure the plan's efficiency targets on a throwaway kind cluster: allocation latency, edge connect overhead, edge throughput, idle RSS and idle API requests. Method in docs/explanation/performance.md.
    Perf {
        /// Run the in-process loopback benchmark (no kind, no Docker) instead of the kind rig.
        #[arg(long)]
        loopback: bool,
        /// Allocation batches. Each batch makes `perf::BATCH` allocations against warm pods.
        #[arg(long, default_value_t = 25)]
        batches: usize,
        /// Length of the idle window in seconds.
        #[arg(long, default_value_t = 300)]
        idle_secs: u64,
    },
}

/// The repository root: the parent of the xtask manifest directory. `cargo run`
/// sets `CARGO_MANIFEST_DIR` for the process, and that names the worktree being
/// run. The compile-time value would name whichever worktree last compiled the
/// binary when worktrees share a target directory, so it is only the fallback.
pub(crate) fn root() -> PathBuf {
    root_from(
        std::env::var_os("CARGO_MANIFEST_DIR").as_deref(),
        env!("CARGO_MANIFEST_DIR"),
    )
}

fn root_from(runtime: Option<&std::ffi::OsStr>, compiled: &str) -> PathBuf {
    let dir = runtime
        .filter(|v| !v.is_empty())
        .map_or(Path::new(compiled), Path::new);
    dir.parent().map_or_else(PathBuf::new, Path::to_path_buf)
}

/// Placeholders every fixture under `xtask/fixtures` may use, so an image bump
/// in code reaches the manifests too.
fn image_placeholders() -> [(&'static str, &'static str); 2] {
    [
        ("WORKER_IMAGE", image::WORKER_IMAGE),
        ("SOCAT_IMAGE", gateway::SOCAT.0),
    ]
}

/// Reads `xtask/fixtures/<rel>`, fills in the image placeholders and `subs`,
/// and writes the result under `work`. Returns the written path.
pub(crate) fn fixture(rel: &str, work: &Path, subs: &[(&str, String)]) -> Result<PathBuf> {
    let src = root().join("xtask/fixtures").join(rel);
    let mut text =
        std::fs::read_to_string(&src).with_context(|| format!("reading {}", src.display()))?;
    for (from, to) in image_placeholders() {
        text = text.replace(from, to);
    }
    for (from, to) in subs {
        text = text.replace(from, to);
    }
    let name = Path::new(rel).file_name().context("fixture file name")?;
    let path = work.join(name);
    std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

/// Builds the controller binary for the host and returns its path, wherever
/// `CARGO_TARGET_DIR` or `build.target-dir` puts it.
pub(crate) fn build_controller() -> Result<PathBuf> {
    build_controller_profile(false)
}

/// [`build_controller`] with the `--release` profile when `release` is set.
pub(crate) fn build_controller_profile(release: bool) -> Result<PathBuf> {
    let out = Command::new("cargo")
        .current_dir(root())
        .args(["build", "--locked", "-p", "buildkit-controller"])
        .args(release.then_some("--release"))
        .args(["--bin", "buildkit-controller"])
        .arg("--message-format=json-render-diagnostics")
        .stderr(std::process::Stdio::inherit())
        .output()
        .context("running cargo build")?;
    if !out.status.success() {
        bail!("cargo build failed");
    }
    executable(&String::from_utf8_lossy(&out.stdout), "buildkit-controller")
}

/// The `executable` of the `compiler-artifact` message for binary `name` in
/// `cargo build --message-format=json` output.
fn executable(messages: &str, name: &str) -> Result<PathBuf> {
    messages
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|m| m["reason"] == "compiler-artifact" && m["target"]["name"] == name)
        .find_map(|m| m["executable"].as_str().map(PathBuf::from))
        .with_context(|| format!("cargo build reported no executable for {name}"))
}

/// Render a CRD exactly as it is committed.
fn render_crd(crd: &impl serde::Serialize) -> Result<String> {
    let yaml = serde_saphyr::to_string(crd).context("serialising CRD")?;
    Ok(format!(
        "# Generated by `cargo xtask crdgen`; do not edit.\n{yaml}"
    ))
}

fn crdgen(check: bool) -> Result<()> {
    let pool = render_crd(&buildkit_controller_api::v1alpha1::crd())?;
    write_or_check(CRD_PATH, &pool, check)?;
    let claim = render_crd(&buildkit_controller_api::claim::crd())?;
    write_or_check(CLAIM_CRD_PATH, &claim, check)?;
    for page in refdoc::PAGES {
        write_or_check(page.path, &(page.render)()?, check)
            .with_context(|| format!("{} is generated from {}", page.path, page.source))?;
    }
    Ok(())
}

fn write_or_check(rel: &str, want: &str, check: bool) -> Result<()> {
    let path = root().join(rel);
    if check {
        let have = std::fs::read_to_string(&path).unwrap_or_default();
        if have != want {
            bail!("{rel} is stale; run `cargo xtask crdgen`");
        }
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, want).with_context(|| format!("writing {}", path.display()))
}

/// Repository-relative directory of the `crd-verify` fixtures.
const FIXTURES: &str = "crates/api/tests/fixtures";
/// The rendered `NetworkPolicy` of the render scenario with `allowHosts`.
const HOSTS_POLICY: &str = "crates/server/tests/fixtures/render/egress-hosts.networkpolicy.yaml";

pub(crate) fn yaml_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "yaml"))
        .collect();
    v.sort();
    Ok(v)
}

/// The namespaces the examples name, which crd-verify creates. They are on the
/// shared `kind-all` cluster too, so no other suite may own one of them.
pub(crate) const EXAMPLE_NAMESPACES: [&str; 2] = ["ci", "apps"];

/// Server-side dry run of the files the README tells users to apply
/// (`examples/pool-*.yaml`, `claim-pod.yaml`), as CI's examples job does.
/// Returns the count that passed and the failures.
fn examples_dry_run(cluster: &kube::Cluster, root: &Path) -> Result<(usize, Vec<String>)> {
    for ns in EXAMPLE_NAMESPACES {
        cluster.namespace(ns)?;
    }
    let (mut passed, mut failed) = (0usize, Vec::new());
    let files = yaml_files(&root.join("examples"))?.into_iter().filter(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("pool-") || n == "claim-pod.yaml")
    });
    for file in files {
        let arg = file.to_string_lossy().into_owned();
        let name = file
            .file_name()
            .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        let out = cluster.kubectl_raw(
            &["apply", "--dry-run=server", "--validate=strict", "-f", &arg],
            None,
        )?;
        if out.status.success() {
            println!("PASS examples/{name} -> admitted");
            passed += 1;
        } else {
            let why = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            println!("FAIL examples/{name} -> rejected: {why}");
            failed.push(format!("examples/{name}: {why}"));
        }
    }
    Ok((passed, failed))
}

/// Apply the generated CRD to a throwaway kind cluster and server-side dry-run
/// every fixture. The API server must admit `accept/*.yaml` and refuse `reject/*.yaml`.
fn crd_verify() -> Result<()> {
    let root = root();
    let work = root.join("target/crd-verify");
    std::fs::create_dir_all(&work)?;
    let cluster = kube::Cluster::for_suite("bk-crd-verify", &work)?;
    cluster.create(None, "120s")?;
    let version = cluster.kubectl(&["version", "-o", "json"])?;
    println!(
        "{}",
        version
            .lines()
            .filter(|l| l.contains("gitVersion"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    cluster
        .apply_crds()
        .context("CRDs rejected or not established")?;
    let (mut passed, mut failed) = (0usize, Vec::new());
    for (dir, want_ok) in [("accept", true), ("reject", false)] {
        for file in yaml_files(&root.join(FIXTURES).join(dir))? {
            let arg = file.to_string_lossy().into_owned();
            let out = cluster.kubectl_raw(
                &["apply", "--dry-run=server", "--validate=strict", "-f", &arg],
                None,
            )?;
            let ok = out.status.success();
            let verdict = if ok == want_ok { "PASS" } else { "FAIL" };
            let name = file
                .file_stem()
                .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
            let why = String::from_utf8_lossy(&out.stderr);
            let why = why.lines().map(str::trim).collect::<Vec<_>>().join(" | ");
            println!(
                "{verdict} {dir}/{name} -> {}{}",
                if ok { "admitted" } else { "rejected" },
                if ok || verdict == "FAIL" {
                    String::new()
                } else {
                    format!(": {why}")
                }
            );
            if ok == want_ok {
                passed += 1;
            } else {
                failed.push(format!("{dir}/{name}: {why}"));
            }
        }
    }
    // The rendered policy of a pool with `allowHosts` (one rule of /32 and /128
    // ipBlocks per name), which a unit test keeps equal to the renderer's output.
    cluster.namespace(buildkit_controller::render::fixtures::POOL_NAMESPACE)?;
    let np = root.join(HOSTS_POLICY).to_string_lossy().into_owned();
    let out = cluster.kubectl_raw(
        &["apply", "--dry-run=server", "--validate=strict", "-f", &np],
        None,
    )?;
    if out.status.success() {
        println!("PASS {HOSTS_POLICY} -> admitted");
        passed += 1;
    } else {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        println!("FAIL {HOSTS_POLICY} -> rejected: {why}");
        failed.push(format!("{HOSTS_POLICY}: {why}"));
    }
    let (ok, bad) = examples_dry_run(&cluster, &root)?;
    passed += ok;
    failed.extend(bad);
    println!("crd-verify: {passed} passed, {} failed", failed.len());
    if !failed.is_empty() {
        bail!(
            "{} fixtures misbehaved:\n{}",
            failed.len(),
            failed.join("\n")
        );
    }
    Ok(())
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Task::Root => {
            println!("{}", root().display());
            Ok(())
        }
        Task::Crdgen { check } => crdgen(check),
        Task::CrdVerify => crd_verify(),
        Task::RenderVerify => render_verify(),
        Task::RuntimeVerify => runtime_verify(),
        Task::EdgeVerify => edge_verify(),
        Task::Image { prune: true, .. } => prune(),
        Task::Image { tag, load_kind, .. } => image(&tag, load_kind.as_deref()),
        Task::AllocVerify => alloc_verify(),
        Task::ApiVerify => api_verify(),
        Task::ReconcileVerify => reconcile_verify(),
        Task::RegistryVerify { store } => registry_verify(store),
        Task::HelmTest { update } => helm_test(update),
        Task::HelmVerify => helm_verify(),
        Task::DrainVerify { long } => drain_verify(long),
        Task::ClaimVerify => claim_verify(),
        Task::Soak => soak(),
        Task::Docs { git_ref } => docs(&git_ref),
        Task::ProxyVerify => proxy_verify(),
        Task::E2e => e2e(),
        Task::TunnelVerify { idle_secs } => tunnel_verify(idle_secs),
        Task::KindAll {
            only,
            keep,
            down,
            jobs,
        } => kind_all::kind_all(&kind_all::Opts {
            only,
            keep,
            down,
            jobs,
        }),
        Task::Perf { loopback: true, .. } => perf_loopback(),
        Task::Perf {
            batches, idle_secs, ..
        } => perf(batches, idle_secs),
    }
}

/// A kind cluster name: `base`, plus `-$BK_KIND_SUFFIX` when that is set, so
/// parallel checkouts can run the same task without sharing a cluster.
fn kind_cluster(base: &str) -> String {
    match std::env::var("BK_KIND_SUFFIX") {
        Ok(s) if !s.is_empty() => format!("{base}-{s}"),
        _ => base.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// crd-verify and e2e share the `kind-all` cluster, where a namespace one
    /// creates makes the other's `kubectl create namespace` fail.
    #[test]
    fn crd_verify_namespaces_are_not_e2e_s() {
        assert!(
            !EXAMPLE_NAMESPACES.contains(&e2e::POOL_NS),
            "e2e owns namespace {}",
            e2e::POOL_NS
        );
    }

    #[test]
    fn root_prefers_the_runtime_manifest_dir() {
        use std::ffi::OsStr;
        let compiled = "/a/xtask";
        assert_eq!(
            root_from(Some(OsStr::new("/b/xtask")), compiled),
            Path::new("/b")
        );
        assert_eq!(root_from(None, compiled), Path::new("/a"));
        assert_eq!(root_from(Some(OsStr::new("")), compiled), Path::new("/a"));
    }

    /// Image references live in code; fixtures name them by placeholder, so a
    /// bump cannot leave a fixture on the old tag (pods then sit in
    /// `ErrImageNeverPull` until the suite times out).
    #[test]
    fn fixtures_name_images_by_placeholder() {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    walk(&p, out);
                } else {
                    out.push(p);
                }
            }
        }
        let mut files = Vec::new();
        walk(&root().join("xtask/fixtures"), &mut files);
        for p in files {
            // helm-test fixtures are rendered, never installed.
            if p.components().any(|c| c.as_os_str() == "helm-test") {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            for (_, image) in image_placeholders() {
                assert!(!text.contains(image), "{} names {image}", p.display());
            }
        }
    }

    #[test]
    fn fixture_fills_placeholders() {
        let work = std::env::temp_dir().join(format!("xtask-fixture-{}", std::process::id()));
        std::fs::create_dir_all(&work).unwrap();
        let p = fixture(
            "drain-verify/values.yaml",
            &work,
            &[("EDGE_PORT", "20001".into())],
        )
        .unwrap();
        let text = std::fs::read_to_string(p).unwrap();
        assert!(text.contains(image::WORKER_IMAGE), "{text}");
        assert!(text.contains("tcp://localhost:20001"), "{text}");
        assert!(!text.contains("WORKER_IMAGE") && !text.contains("EDGE_PORT"));
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn executable_comes_from_the_build_messages() {
        let msgs = r#"{"reason":"compiler-artifact","target":{"name":"buildkit_controller"},"executable":null}
not json
{"reason":"compiler-artifact","target":{"name":"buildkit-controller"},"executable":"/shared/target/debug/buildkit-controller"}
{"reason":"build-finished","success":true}"#;
        assert_eq!(
            executable(msgs, "buildkit-controller").unwrap(),
            Path::new("/shared/target/debug/buildkit-controller")
        );
        assert!(executable(r#"{"reason":"build-finished"}"#, "buildkit-controller").is_err());
    }

    #[test]
    fn parses_tasks() {
        assert!(Cli::try_parse_from(["xtask", "root"]).is_ok());
        assert!(Cli::try_parse_from(["xtask", "crdgen", "--check"]).is_ok());
        assert!(Cli::try_parse_from(["xtask", "crd-verify"]).is_ok());
        assert!(Cli::try_parse_from(["xtask", "render-verify"]).is_ok());
        assert!(Cli::try_parse_from(["xtask", "runtime-verify"]).is_ok());
        assert!(Cli::try_parse_from(["xtask", "reconcile-verify"]).is_ok());
        assert!(Cli::try_parse_from(["xtask", "soak"]).is_ok());
        assert!(Cli::try_parse_from(["xtask", "drain-verify"]).is_ok());
        assert!(Cli::try_parse_from(["xtask", "proxy-verify"]).is_ok());
        assert!(Cli::try_parse_from(["xtask", "perf", "--idle-secs", "60"]).is_ok());
        // kind-all runs tunnel-verify with no flags: its idle window is the default 75 s.
        match Cli::try_parse_from(["xtask", "tunnel-verify"]).map(|c| c.command) {
            Ok(Task::TunnelVerify { idle_secs }) => assert_eq!(idle_secs, 75),
            other => panic!("{other:?}"),
        }
    }
}
