//! `cargo xtask helm-test` runs `helm lint` and compares `helm template` output
//! with golden files for each values file under `xtask/fixtures/helm-test`. It
//! also checks that the chart rejects every file under `invalid/`, through
//! `values.schema.json`, `required` or `fail`. Every invalid file's first line must be
//! `# expect: <text>`, and the error must contain that text, so a fixture cannot
//! pass by failing for another reason. `--update` rewrites the goldens.
//!
//! `helm template` runs as if the cluster served the Envoy Gateway kind the chart
//! renders only when it exists ([`API_VERSIONS`]), so the goldens show it. The
//! Gateway API routes render with no API version, which the goldens pin too.
//! It also renders the files in [`EXAMPLES`] and checks the NOTES.txt lines in
//! [`NOTES`].

use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::{root, yaml_files};

const CHART: &str = "helm/buildkit-controller";
const FIXTURES: &str = "xtask/fixtures/helm-test";
/// Example values files that must render.
const EXAMPLES: [&str; 3] = [
    "examples/helm-values.yaml",
    "examples/helm-values-tcp.yaml",
    "examples/helm-values-store-s3.yaml",
];
/// Kinds the chart renders only when the cluster serves them.
const API_VERSIONS: [&str; 1] = ["gateway.envoyproxy.io/v1alpha1/BackendTrafficPolicy"];

/// A NOTES.txt line, whether the install notes of the fixture must show it, and the fixture.
const NOTES: [(&str, bool, &str); 6] = [
    ("cache.persistence is ignored", true, "cache-store"),
    ("cache.persistence is ignored", false, "default"),
    ("Builds tunnel through the API", true, "default"),
    ("Builds tunnel through the API", false, "gateway-tcp-edge"),
    ("workerNetwork.clusterCIDRs is empty", true, "default"),
    ("workerNetwork.clusterCIDRs is empty", false, "all-options"),
];

/// Whether a label selector (`matchLabels` and `matchExpressions`) selects `labels`.
fn selects(selector: &serde_json::Value, labels: &serde_json::Value) -> bool {
    let has = |k: &str| labels.get(k).and_then(|v| v.as_str());
    let by_label = selector["matchLabels"]
        .as_object()
        .is_none_or(|m| m.iter().all(|(k, v)| has(k) == v.as_str()));
    let by_expr = selector["matchExpressions"].as_array().is_none_or(|es| {
        es.iter().all(|e| {
            let values: Vec<&str> = e["values"]
                .as_array()
                .map_or_default(|a| a.iter().filter_map(|v| v.as_str()).collect());
            match (
                e["operator"].as_str(),
                has(e["key"].as_str().unwrap_or_default()),
            ) {
                (Some("In"), Some(v)) => values.contains(&v),
                (Some("NotIn"), v) => v.is_none_or(|v| !values.contains(&v)),
                (Some("Exists"), v) => v.is_some(),
                (Some("DoesNotExist"), v) => v.is_none(),
                _ => false,
            }
        })
    });
    by_label && by_expr
}

/// The names of the rendered Services that the rendered `ServiceMonitor` selects, or an
/// error when the render holds no `ServiceMonitor`.
fn monitored_services(rendered: &str) -> Result<Vec<String>> {
    let docs: Vec<serde_json::Value> =
        serde_saphyr::from_multiple(rendered).context("parsing the render")?;
    let monitor = docs
        .iter()
        .find(|d| d["kind"] == "ServiceMonitor")
        .context("the render has no ServiceMonitor")?;
    let mut names: Vec<String> = docs
        .iter()
        .filter(|d| {
            d["kind"] == "Service"
                && selects(&monitor["spec"]["selector"], &d["metadata"]["labels"])
        })
        .filter_map(|d| d["metadata"]["name"].as_str().map(str::to_owned))
        .collect();
    names.sort();
    Ok(names)
}

/// Why an invalid fixture is wrong, or `None` when it was rejected for its `# expect:` reason.
fn judge(expect: Option<&str>, accepted: bool, stderr: &str) -> Option<String> {
    match expect {
        _ if accepted => Some("was accepted".to_owned()),
        None => Some(format!(
            "has no `# expect:` first line; it failed with: {stderr}"
        )),
        Some(want) if !stderr.contains(want) => {
            Some(format!("rejected without {want:?}: {stderr}"))
        }
        Some(_) => None,
    }
}

/// The text after `# expect:` on the first line of `values`, if any.
fn expected_error(values: &Path) -> Result<Option<String>> {
    let text = std::fs::read_to_string(values).with_context(|| values.display().to_string())?;
    Ok(text
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("# expect:"))
        .map(|s| s.trim().to_owned()))
}

fn helm(root: &Path, sub: &str, values: &Path) -> Result<std::process::Output> {
    let mut c = crate::kube::helm(&crate::kube::sandbox());
    c.current_dir(root).arg(sub);
    if sub == "template" || sub == "install" {
        c.args(["bk", CHART, "--namespace", "buildkit-system"]);
        if sub == "install" {
            c.arg("--dry-run=client");
        }
        if sub == "template" {
            for v in API_VERSIONS {
                c.args(["--api-versions", v]);
            }
        }
    } else {
        c.arg(CHART);
    }
    c.arg("-f").arg(values).output().context("running helm")
}

/// Every schema field of the shipped CRDs, one path per line. `helm template` cannot
/// `lookup` a cluster, so [`crd_guard_cases`] drives `bkc.crdCheck` directly. This file
/// pins the fields the guard was last reviewed against: when a CRD gains one, the test
/// fails until someone adds a probe to `bkc.crdCheck` and runs `--update`.
const CRD_FIELDS: &str = "xtask/fixtures/helm-test/crd-fields.txt";
/// The shipped CRD files, and the `bkc.crdCheck` probes as JSON pointers below
/// `spec.properties`.
const CRDS: [&str; 2] = ["buildkitpools", "buildkitclaims"];
const POOL_PROBES: [&str; 3] = [
    "/access/properties/rules/items/properties/oidc/properties/exclude",
    "/network/properties/egress/properties/allowHosts",
    "/workers/properties/cache/properties/writers/items/properties/oidc/properties/exclude",
];
const CLAIM_PROBE: &str = "/publicKey";

fn read_crd(root: &Path, name: &str) -> Result<serde_json::Value> {
    let path = root.join(CHART).join("crds").join(format!("{name}.yaml"));
    serde_saphyr::from_str(
        &std::fs::read_to_string(&path).with_context(|| path.display().to_string())?,
    )
    .with_context(|| path.display().to_string())
}

fn collect_fields(node: &serde_json::Value, path: &str, out: &mut Vec<String>) {
    if let Some(props) = node.get("properties").and_then(|p| p.as_object()) {
        for (name, child) in props {
            let p = format!("{path}/{name}");
            out.push(p.clone());
            collect_fields(child, &p, out);
        }
    }
    if let Some(items) = node.get("items") {
        collect_fields(items, &format!("{path}[]"), out);
    }
    if let Some(extra) = node.get("additionalProperties") {
        collect_fields(extra, &format!("{path}{{}}"), out);
    }
}

/// The text of [`CRD_FIELDS`] for the CRDs under `root`.
fn crd_fields(root: &Path) -> Result<String> {
    let mut out = Vec::new();
    for name in CRDS {
        let crd = read_crd(root, name)?;
        let schema = crd
            .pointer("/spec/versions/0/schema/openAPIV3Schema")
            .with_context(|| format!("{name}: no schema in versions[0]"))?;
        collect_fields(schema, name, &mut out);
    }
    out.sort();
    Ok(out.join("\n") + "\n")
}

/// Why the CRD schema differs from [`CRD_FIELDS`], if it does.
fn crd_fields_drift(root: &Path) -> Result<Option<String>> {
    let have = crd_fields(root)?;
    let want = std::fs::read_to_string(root.join(CRD_FIELDS)).unwrap_or_default();
    if have == want {
        return Ok(None);
    }
    let diff = |a: &str, b: &str| {
        a.lines()
            .filter(|l| !b.lines().any(|m| m == *l))
            .collect::<Vec<_>>()
            .join(", ")
    };
    Ok(Some(format!(
        "the CRD schema changed (added: [{}]; removed: [{}]). Add a probe for each new field to \
         bkc.crdCheck in helm/buildkit-controller/templates/_helpers.tpl and to POOL_PROBES or \
         CLAIM_PROBE in xtask/src/helm_test.rs, then run `cargo xtask helm-test --update`",
        diff(&have, &want),
        diff(&want, &have)
    )))
}

fn remove_field(crd: &mut serde_json::Value, pointer: &str) -> Result<()> {
    let base = "/spec/versions/0/schema/openAPIV3Schema/properties/spec/properties";
    let (parent, name) = pointer.rsplit_once('/').context("probe pointer")?;
    crd.pointer_mut(&format!("{base}{parent}"))
        .and_then(|p| p.as_object_mut())
        .and_then(|p| p.remove(name))
        .with_context(|| format!("shipped CRD has no {pointer}"))?;
    Ok(())
}

/// Renders `bkc.crdCheck` in a scratch chart against CRDs cut down to look older, and
/// returns one failure line per case that got the wrong verdict. Each case names the
/// probes removed from the shipped CRDs; the guard must pass the shipped CRDs and refuse
/// every case with the `kubectl apply` command in its message.
fn crd_guard_cases(root: &Path) -> Result<(usize, Vec<String>)> {
    let dir = root.join("target/crd-guard-chart");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("templates"))?;
    std::fs::write(
        dir.join("Chart.yaml"),
        "apiVersion: v2\nname: guard\nversion: 0.0.0\n",
    )?;
    std::fs::copy(
        root.join(CHART).join("templates/_helpers.tpl"),
        dir.join("templates/_helpers.tpl"),
    )?;
    std::fs::write(
        dir.join("templates/guard.yaml"),
        "{{ include \"bkc.crdCheck\" (dict \"pools\" (.Files.Get \"pools.json\" | fromJson) \"claims\" (.Files.Get \"claims.json\" | fromJson)) }}\n",
    )?;
    let mut cases: Vec<(String, Vec<&str>, bool)> = vec![("shipped CRDs".into(), vec![], true)];
    for probe in POOL_PROBES {
        cases.push((format!("pool CRD without {probe}"), vec![probe], false));
    }
    cases.push(("0.3.0-style pool CRD".into(), POOL_PROBES.to_vec(), false));
    cases.push((
        "claim CRD without publicKey".into(),
        vec![CLAIM_PROBE],
        false,
    ));
    let (mut passed, mut failures) = (0, Vec::new());
    for (label, removed, accepted) in cases {
        let mut pool = read_crd(root, "buildkitpools")?;
        let mut claim = read_crd(root, "buildkitclaims")?;
        for probe in &removed {
            remove_field(
                if *probe == CLAIM_PROBE {
                    &mut claim
                } else {
                    &mut pool
                },
                probe,
            )?;
        }
        std::fs::write(dir.join("pools.json"), pool.to_string())?;
        std::fs::write(dir.join("claims.json"), claim.to_string())?;
        let out = crate::kube::helm(&crate::kube::sandbox())
            .current_dir(root)
            .args(["template", "guard"])
            .arg(&dir)
            .output()
            .context("running helm")?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        let verdict = if out.status.success() == accepted
            && (accepted || stderr.contains("kubectl apply --server-side --force-conflicts -f helm/buildkit-controller/crds/"))
        {
            None
        } else {
            Some(format!("crd guard, {label}: accepted={}: {stderr}", out.status.success()))
        };
        match verdict {
            None => {
                println!("PASS crd guard, {label}");
                passed += 1;
            }
            Some(f) => failures.push(f),
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok((passed, failures))
}

pub(crate) fn helm_test(update: bool) -> Result<()> {
    let root = root();
    let dir = root.join(FIXTURES);
    let mut failures = Vec::new();
    let mut passed = 0usize;
    for values in yaml_files(&dir)? {
        let name = values
            .file_stem()
            .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        let lint = helm(&root, "lint", &values)?;
        if !lint.status.success() {
            failures.push(format!(
                "lint {name}: {}",
                String::from_utf8_lossy(&lint.stdout)
            ));
            continue;
        }
        let out = helm(&root, "template", &values)?;
        if !out.status.success() {
            failures.push(format!(
                "template {name}: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
            continue;
        }
        let golden = dir.join("golden").join(format!("{name}.yaml"));
        if update {
            std::fs::write(&golden, &out.stdout)?;
        } else if std::fs::read(&golden).ok().as_deref() != Some(out.stdout.as_slice()) {
            failures.push(format!("golden {name}: output differs from {}; run `cargo xtask helm-test --update` and review", golden.display()));
            continue;
        }
        println!("PASS {name}");
        passed += 1;
    }
    let sm = dir.join("all-options.yaml");
    let rendered = helm(&root, "template", &sm)?;
    match monitored_services(&String::from_utf8_lossy(&rendered.stdout)) {
        Ok(names) if matches!(names.as_slice(), [m, r] if m.ends_with("-metrics") && r.ends_with("-registry")) => {
            println!("PASS servicemonitor selects the controller metrics and registry Services");
            passed += 1;
        }
        Ok(names) => failures.push(format!("servicemonitor selects {names:?}, want the controller metrics and registry Services only")),
        Err(e) => failures.push(format!("servicemonitor: {e:#}")),
    }
    for (line, want, fixture) in NOTES {
        let values = dir.join(format!("{fixture}.yaml"));
        let out = helm(&root, "install", &values)?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        if !out.status.success() || stdout.contains(line) != want {
            failures.push(format!(
                "notes {fixture}: expected {line:?} present={want}: {stdout}{}",
                String::from_utf8_lossy(&out.stderr)
            ));
        } else {
            println!("PASS notes {fixture}");
            passed += 1;
        }
    }
    for example in EXAMPLES {
        let out = helm(&root, "template", &root.join(example))?;
        if out.status.success() {
            println!("PASS {}", example.trim_end_matches(".yaml"));
            passed += 1;
        } else {
            failures.push(format!(
                "{example}: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    for values in yaml_files(&dir.join("invalid"))? {
        let name = values
            .file_stem()
            .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        let out = helm(&root, "template", &values)?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        let expect = expected_error(&values)?;
        if let Some(why) = judge(expect.as_deref(), out.status.success(), &stderr) {
            failures.push(format!("invalid/{name}: {why}"));
        } else {
            println!("PASS invalid/{name} rejected");
            passed += 1;
        }
    }
    if update {
        std::fs::write(root.join(CRD_FIELDS), crd_fields(&root)?)?;
    } else if let Some(why) = crd_fields_drift(&root)? {
        failures.push(why);
    } else {
        println!("PASS crd fields match the guard snapshot");
        passed += 1;
    }
    let (n, mut f) = crd_guard_cases(&root)?;
    passed += n;
    failures.append(&mut f);
    println!("helm-test: {passed} passed, {} failed", failures.len());
    if !failures.is_empty() {
        bail!("{}", failures.join("\n"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{CHART, judge};

    /// The chart's default image tag is its appVersion, and a checkout of a
    /// release tag installs from this file. It must name the release being cut.
    #[test]
    fn chart_version_is_the_workspace_version() {
        let path = crate::root().join(CHART).join("Chart.yaml");
        let chart: serde_json::Value =
            serde_saphyr::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let workspace = env!("CARGO_PKG_VERSION");
        assert_eq!(chart["version"], workspace, "Chart.yaml version");
        assert_eq!(chart["appVersion"], workspace, "Chart.yaml appVersion");
    }

    #[test]
    fn crd_schema_matches_the_guard_snapshot() {
        assert_eq!(super::crd_fields_drift(&crate::root()).unwrap(), None);
    }

    #[test]
    fn invalid_fixture_needs_an_expect_line() {
        assert!(judge(None, false, "some error").is_some());
    }

    #[test]
    fn invalid_fixture_must_fail_for_its_reason() {
        assert!(judge(Some("gateway.parentRefs"), false, "other error").is_some());
        assert!(
            judge(
                Some("gateway.parentRefs"),
                false,
                "gateway.parentRefs is required"
            )
            .is_none()
        );
        assert!(judge(Some("x"), true, "").is_some());
    }
}
