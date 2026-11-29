//! `docs/reference/buildkitpool.md` and `buildkitclaim.md`, rendered from the
//! `OpenAPI` schema of each CRD, the same schema `crdgen` writes into the chart.
//!
//! Every field gets a row: its path, type, default, description and the
//! validation the API server applies. Fields that are plain Kubernetes types
//! (affinity, tolerations, volumes and the like) get one row that names the
//! type, instead of the upstream schema copied field by field.

use std::fmt::Write as _;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::cell;

/// Fields of the pool whose children are a Kubernetes type, with that type.
const POOL_KUBE_TYPES: &[(&str, &str)] = &[
    ("spec.template.spec.affinity", "Affinity"),
    ("spec.template.spec.containers[].env", "EnvVar"),
    (
        "spec.template.spec.containers[].volumeMounts",
        "VolumeMount",
    ),
    (
        "spec.template.spec.imagePullSecrets",
        "LocalObjectReference",
    ),
    ("spec.template.spec.tolerations", "Toleration"),
    (
        "spec.template.spec.topologySpreadConstraints",
        "TopologySpreadConstraint",
    ),
    ("spec.template.spec.volumes", "Volume"),
];

/// Longest default shown inline; longer ones are left to the field's children.
const MAX_DEFAULT: usize = 60;

pub(crate) fn pool() -> Result<String> {
    let crd = serde_json::to_value(buildkit_controller_api::v1alpha1::crd())?;
    page(
        &crd,
        "BuildKitPool",
        "the schema in `crates/api/src/v1alpha1.rs`",
        POOL_KUBE_TYPES,
    )
}

pub(crate) fn claim() -> Result<String> {
    let crd = serde_json::to_value(buildkit_controller_api::claim::crd())?;
    page(
        &crd,
        "BuildKitClaim",
        "the schema in `crates/api/src/claim.rs`",
        &[],
    )
}

/// One field of the schema.
#[derive(Debug, PartialEq)]
struct Row {
    path: String,
    ty: String,
    default: String,
    description: String,
    validation: Vec<String>,
}

fn page(crd: &Value, title: &str, from: &str, kube: &[(&str, &str)]) -> Result<String> {
    let spec = &crd["spec"];
    let names = &spec["names"];
    let version = spec["versions"]
        .as_array()
        .and_then(|v| v.first())
        .context("CRD has no version")?;
    let mut out = super::header(title, from);
    let short: Vec<String> = names["shortNames"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|s| format!("`{s}`"))
        .collect();
    writeln!(
        out,
        "\n`{}/{}`, kind `{}`, {} scope, plural `{}`, short names {}.",
        text(&spec["group"]),
        text(&version["name"]),
        text(&names["kind"]),
        text(&spec["scope"]).to_lowercase(),
        text(&names["plural"]),
        if short.is_empty() {
            "none".to_owned()
        } else {
            short.join(", ")
        },
    )?;
    if let Some(cols) = version["additionalPrinterColumns"].as_array() {
        out.push_str("\n`kubectl get` columns:\n\n| Column | Type | From |\n|---|---|---|\n");
        for c in cols {
            writeln!(
                out,
                "| {} | {} | {} |",
                cell(text(&c["name"])),
                cell(text(&c["type"])),
                code(text(&c["jsonPath"]))
            )?;
        }
    }
    let root = &version["schema"]["openAPIV3Schema"];
    let mut used = Vec::new();
    for section in ["spec", "status"] {
        let Some(schema) = root["properties"].get(section) else {
            continue;
        };
        let mut rows = Vec::new();
        walk(
            schema,
            section,
            is_required(root, section),
            kube,
            &mut used,
            &mut rows,
        );
        writeln!(
            out,
            "\n## {section}\n\n| Field | Type | Default | Description | Validation |\n|---|---|---|---|---|"
        )?;
        for r in rows {
            writeln!(
                out,
                "| {} | {} | {} | {} | {} |",
                code(&r.path),
                cell(&r.ty),
                r.default,
                cell(&r.description),
                r.validation.join("<br>")
            )?;
        }
    }
    if let Some((path, _)) = kube.iter().find(|(p, _)| !used.contains(p)) {
        bail!(
            "{title}: {path} is not a field of the schema; update the Kubernetes type list in xtask/src/refdoc/crd.rs"
        );
    }
    Ok(out)
}

/// Append a row for `schema` at `path`, then rows for its children.
fn walk<'k>(
    schema: &Value,
    path: &str,
    required: bool,
    kube: &[(&'k str, &'k str)],
    used: &mut Vec<&'k str>,
    rows: &mut Vec<Row>,
) {
    let kube_type = kube.iter().find(|(p, _)| *p == path);
    let mut description = text(&schema["description"]).to_owned();
    if let Some((p, ty)) = kube_type {
        used.push(p);
        let what = if schema["type"] == "array" {
            "Each item is a"
        } else {
            "A"
        };
        if !description.is_empty() {
            description.push(' ');
        }
        let _ = write!(
            description,
            "{what} Kubernetes `{ty}`; its fields are in the [Kubernetes API reference](https://kubernetes.io/docs/reference/kubernetes-api/)."
        );
    }
    rows.push(Row {
        path: path.to_owned(),
        ty: type_of(schema),
        default: default_of(schema),
        description,
        validation: validation(schema, required),
    });
    if kube_type.is_some() {
        return;
    }
    children(schema, path, kube, used, rows);
}

fn children<'k>(
    schema: &Value,
    path: &str,
    kube: &[(&'k str, &'k str)],
    used: &mut Vec<&'k str>,
    rows: &mut Vec<Row>,
) {
    if let Some(props) = schema["properties"].as_object() {
        for (name, child) in props {
            let p = format!("{path}.{name}");
            walk(child, &p, is_required(schema, name), kube, used, rows);
        }
    }
    if let Some(items) = schema.get("items").filter(|i| has_fields(i)) {
        children(items, &format!("{path}[]"), kube, used, rows);
    }
    if let Some(values) = schema.get("additionalProperties").filter(|v| has_fields(v)) {
        children(values, &format!("{path}.*"), kube, used, rows);
    }
}

/// Whether a schema has children worth rows of their own.
fn has_fields(schema: &Value) -> bool {
    schema.get("properties").is_some()
        || schema.get("items").is_some_and(has_fields)
        || schema.get("additionalProperties").is_some_and(has_fields)
}

fn is_required(parent: &Value, name: &str) -> bool {
    parent["required"]
        .as_array()
        .is_some_and(|r| r.iter().any(|n| n == name))
}

fn type_of(schema: &Value) -> String {
    if schema["x-kubernetes-int-or-string"] == true {
        return "integer or string".to_owned();
    }
    if schema["x-kubernetes-preserve-unknown-fields"] == true && schema.get("type").is_none() {
        return "any".to_owned();
    }
    match text(&schema["type"]) {
        "array" => format!("array of {}", type_of(&schema["items"])),
        "object" if schema.get("properties").is_none() => {
            match schema.get("additionalProperties") {
                Some(v) if v.is_object() => format!("map of {}", type_of(v)),
                _ => "object".to_owned(),
            }
        }
        "" => "any".to_owned(),
        t => t.to_owned(),
    }
}

fn default_of(schema: &Value) -> String {
    let Some(d) = schema.get("default") else {
        return String::new();
    };
    let s = serde_json::to_string(d).unwrap_or_default();
    if s.len() > MAX_DEFAULT {
        "see the fields below".to_owned()
    } else {
        code(&s)
    }
}

fn validation(schema: &Value, required: bool) -> Vec<String> {
    let mut v = Vec::new();
    if required {
        v.push("required".to_owned());
    }
    if let Some(e) = schema["enum"].as_array() {
        let vals: Vec<String> = e
            .iter()
            .map(|x| code(&x.as_str().map_or_else(|| x.to_string(), str::to_owned)))
            .collect();
        v.push(format!("one of {}", vals.join(", ")));
    }
    for (key, what) in [
        ("minimum", "minimum"),
        ("maximum", "maximum"),
        ("minLength", "min length"),
        ("maxLength", "max length"),
        ("minItems", "min items"),
        ("maxItems", "max items"),
        ("minProperties", "min entries"),
        ("maxProperties", "max entries"),
    ] {
        if let Some(n) = schema.get(key) {
            let exclusive = schema[format!("exclusive{}", capitalise(key))] == true;
            let note = if exclusive { " (exclusive)" } else { "" };
            v.push(format!("{what} {}{note}", number(n)));
        }
    }
    if let Some(p) = schema["pattern"].as_str() {
        v.push(format!("pattern {}", code(p)));
    }
    if let Some(f) = schema["format"].as_str() {
        v.push(format!("format `{f}`"));
    }
    for rule in schema["x-kubernetes-validations"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let msg = text(&rule["message"]);
        let r = code(
            &rule["rule"]
                .as_str()
                .unwrap_or_default()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        );
        if msg.is_empty() {
            v.push(format!("rule {r}"));
        } else {
            v.push(format!("rule {r}: {}", cell(msg)));
        }
    }
    v
}

/// A JSON number as written in the schema source: `1`, not `1.0`.
fn number(n: &Value) -> String {
    match n.as_f64() {
        Some(f) if n.as_i64().is_none() && f.fract() == 0.0 => format!("{f:.0}"),
        _ => n.to_string(),
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| {
        f.to_ascii_uppercase().to_string() + c.as_str()
    })
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

/// `s` as inline code in a table cell. Pipes are escaped, and a value that
/// holds a backtick gets a double-backtick fence.
pub(super) fn code(s: &str) -> String {
    let s = super::one_line(s);
    if s.contains('`') {
        format!("`` {s} ``")
    } else {
        format!("`{s}`")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rows(schema: &Value, kube: &[(&str, &str)]) -> Vec<Row> {
        let mut rows = Vec::new();
        walk(schema, "spec", true, kube, &mut Vec::new(), &mut rows);
        rows
    }

    #[test]
    fn rows_carry_type_default_and_validation() {
        let schema = json!({
            "type": "object",
            "description": "The spec.",
            "required": ["mode"],
            "properties": {
                "mode": {"type": "string", "enum": ["a", "b"], "default": "a", "description": "Mode."},
                "size": {
                    "type": "integer", "minimum": 1, "maximum": 8,
                    "x-kubernetes-validations": [{"rule": "self > 0 || self < 9", "message": "in range"}]
                },
                "hosts": {
                    "type": "array", "maxItems": 16,
                    "items": {"type": "object", "properties": {"name": {"type": "string", "pattern": "^[a-z]+$"}}}
                },
                "labels": {"type": "object", "additionalProperties": {"type": "string"}}
            }
        });
        let got = rows(&schema, &[]);
        let paths: Vec<&str> = got.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "spec",
                "spec.hosts",
                "spec.hosts[].name",
                "spec.labels",
                "spec.mode",
                "spec.size"
            ]
        );
        let mode = &got[4];
        assert_eq!(mode.ty, "string");
        assert_eq!(mode.default, "`\"a\"`");
        assert_eq!(mode.validation, ["required", "one of `a`, `b`"]);
        assert_eq!(
            got[5].validation,
            [
                "minimum 1",
                "maximum 8",
                "rule `self > 0 \\|\\| self < 9`: in range"
            ]
        );
        assert_eq!(got[1].ty, "array of object");
        assert_eq!(got[1].validation, ["max items 16"]);
        assert_eq!(got[2].validation, ["pattern `^[a-z]+$`"]);
        assert_eq!(got[3].ty, "map of string");
    }

    #[test]
    fn kubernetes_types_get_one_row() {
        let schema = json!({
            "type": "object",
            "properties": {
                "tolerations": {
                    "type": "array", "description": "Tolerations.",
                    "items": {"type": "object", "properties": {"key": {"type": "string"}}}
                }
            }
        });
        let got = rows(&schema, &[("spec.tolerations", "Toleration")]);
        assert_eq!(got.len(), 2);
        assert!(
            got[1]
                .description
                .starts_with("Tolerations. Each item is a Kubernetes `Toleration`")
        );
    }

    /// Every description in `schema`, outside the Kubernetes types, by path.
    fn descriptions(schema: &Value, path: &str, out: &mut Vec<String>) {
        if let Some(d) = schema["description"].as_str() {
            out.push(cell(d));
        }
        if POOL_KUBE_TYPES.iter().any(|(p, _)| *p == path) {
            return;
        }
        if let Some(props) = schema["properties"].as_object() {
            for (k, v) in props {
                descriptions(v, &format!("{path}.{k}"), out);
            }
        }
        if let Some(props) = schema
            .get("items")
            .and_then(|i| i["properties"].as_object())
        {
            for (k, v) in props {
                descriptions(v, &format!("{path}[].{k}"), out);
            }
        }
    }

    #[test]
    fn the_pool_page_has_every_description() {
        let crd = serde_json::to_value(buildkit_controller_api::v1alpha1::crd()).unwrap();
        let page = pool().unwrap();
        let root = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"];
        let mut all = Vec::new();
        for section in ["spec", "status"] {
            descriptions(&root["properties"][section], section, &mut all);
        }
        assert!(all.len() > 50, "{}", all.len());
        for d in all {
            assert!(page.contains(&d), "missing: {d}");
        }
    }
}
