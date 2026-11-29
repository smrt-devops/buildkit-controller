//! `docs/reference/configuration.md`: the command lines of both roles, from
//! their clap structs, and every key of the controller's config file, from
//! the `schemars` schema and `Default` of `Config`.
//!
//! The Chart column says whether the chart's rendered config sets a key. It
//! reads the config `ConfigMap` of every helm-test golden, so it follows the
//! chart's templates without a cluster.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result};
use buildkit_controller::config::{Cli, Config};
use buildkit_controller::registry::RegistryArgs;
use clap::CommandFactory;
use serde_json::Value;

use super::api::{description, is_object, resolve, rows, type_of, unlink};
use super::cell;

/// The helm-test golden renders.
const GOLDENS: &str = "xtask/fixtures/helm-test/golden";

pub(crate) fn render() -> Result<String> {
    let mut out = super::header(
        "Configuration",
        "the clap structs and `Config` in `crates/server/src/config/mod.rs` and \
         `crates/server/src/registry/config.rs`",
    );
    out.push_str(
        "\nThe controller reads flags, environment variables and a YAML config file. The chart \
         writes the file into a ConfigMap; the Chart column says which keys \
         the chart sets, from its own values. A key the chart does not set keeps its default.\n\n\
         ## Controller command line\n\n\
         `buildkit-controller [flags]`. The environment variables `POD_NAME` and `POD_NAMESPACE` \
         are required as well (the chart sets them from the downward API).\n\n",
    );
    out.push_str(&flags(&Cli::command()));
    out.push_str(
        "\n\n## Cache registry command line\n\n\
         `buildkit-controller registry [flags]` runs the cache registry role. It reads no config \
         file.\n\n",
    );
    out.push_str(&flags(&RegistryArgs::command()));
    out.push_str(
        "\n\n## Config file\n\n\
         Keys are camelCase. Unknown keys are refused. Durations use the CRD form, such as `90s` \
         or `1h30m`.\n\n",
    );
    let schema = serde_json::to_value(schemars::schema_for!(Config))?;
    let defaults = serde_json::to_value(Config::default())?;
    let chart = chart_keys(&crate::root().join(GOLDENS))?;
    out.push_str(&keys(&schema, &defaults, &chart));
    out.push('\n');
    Ok(out)
}

/// The flag table of one command: Flag, Environment, Default, Description.
fn flags(cmd: &clap::Command) -> String {
    let mut out = String::from("| Flag | Environment | Default | Description |\n|---|---|---|---|");
    for arg in cmd.get_arguments() {
        let Some(long) = arg.get_long() else {
            continue;
        };
        if ["help", "version"].contains(&long) {
            continue;
        }
        let env = arg
            .get_env()
            .map_or_else(String::new, |e| format!("`{}`", e.to_string_lossy()));
        let default: Vec<String> = arg
            .get_default_values()
            .iter()
            .map(|v| v.to_string_lossy().into_owned())
            .collect();
        let default = if default.is_empty() {
            "none".to_owned()
        } else {
            format!("`{}`", default.join(","))
        };
        let help = arg.get_help().map_or_else(String::new, ToString::to_string);
        let _ = write!(
            out,
            "\n| `--{long}` | {env} | {default} | {} |",
            cell(&unlink(&help))
        );
    }
    out
}

/// One key of the config file.
#[derive(Debug, PartialEq, Eq)]
struct Key {
    path: String,
    ty: String,
    default: String,
    description: String,
}

/// The table of every leaf key of the config schema.
fn keys(schema: &Value, defaults: &Value, chart: &BTreeSet<String>) -> String {
    let mut found = Vec::new();
    walk(schema, schema, "", Some(defaults), "", &mut found);
    let mut out =
        String::from("| Key | Type | Default | Chart | Description |\n|---|---|---|---|---|");
    for k in found {
        let set = if chart.contains(&k.path) { "yes" } else { "no" };
        let _ = write!(
            out,
            "\n| `{}` | {} | {} | {set} | {} |",
            k.path,
            cell(&k.ty),
            cell(&k.default),
            cell(&k.description)
        );
    }
    out
}

/// Collect the leaf keys below the object schema `s` at `prefix`. `default`
/// is the matching part of the serialized `Config::default()`, `None` inside
/// a list, whose entries have no default.
fn walk(
    s: &Value,
    root: &Value,
    prefix: &str,
    default: Option<&Value>,
    note: &str,
    out: &mut Vec<Key>,
) {
    for row in rows(s, root) {
        let path = if prefix.is_empty() {
            row.name.clone()
        } else {
            format!("{prefix}.{}", row.name)
        };
        let Some(prop) = s.get("properties").and_then(|p| p.get(&row.name)) else {
            continue;
        };
        let value = default.and_then(|d| d.get(&row.name));
        if let Some(obj) = object_of(prop, root) {
            let note = if description(prop).contains("TEST ONLY") {
                "Test only. "
            } else {
                note
            };
            walk(obj, root, &path, value, note, out);
            continue;
        }
        if let Some(item) = prop
            .get("items")
            .map(|i| resolve(i, root))
            .filter(|i| is_object(i))
        {
            walk(item, root, &format!("{path}[]"), None, note, out);
            continue;
        }
        let default = match (default, value) {
            (None, _) => "none".to_owned(),
            (Some(_), None | Some(Value::Null)) => "unset".to_owned(),
            (Some(_), Some(v)) => format!("`{v}`"),
        };
        let mut description = description(prop);
        if description.is_empty() {
            description = description_of_ref(prop, root);
        }
        out.push(Key {
            path,
            ty: type_of(prop, root),
            default,
            description: format!("{note}{description}"),
        });
    }
}

/// The object schema a property stands for, directly, by reference, or as
/// an optional (`anyOf` with `null`).
fn object_of<'a>(prop: &'a Value, root: &'a Value) -> Option<&'a Value> {
    let direct = resolve(prop, root);
    if is_object(direct) {
        return Some(direct);
    }
    prop.get("anyOf")?
        .as_array()?
        .iter()
        .map(|a| resolve(a, root))
        .find(|a| is_object(a))
}

fn description_of_ref(prop: &Value, root: &Value) -> String {
    description(resolve(prop, root))
}

/// The key paths that the chart's rendered config sets in any golden, with
/// every prefix: `auth.oidc[].url` also gives `auth.oidc[]` and `auth`.
fn chart_keys(dir: &Path) -> Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for file in crate::yaml_files(dir)? {
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("reading {}", file.display()))?;
        for config in rendered_configs(&text)? {
            paths(&config, "", &mut out);
        }
    }
    Ok(out)
}

/// The parsed `config.yaml` of every config `ConfigMap` in a multi-document render.
fn rendered_configs(render: &str) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    for doc in render.split("\n---\n") {
        if !doc.contains("kind: ConfigMap") {
            continue;
        }
        let v: Value = serde_saphyr::from_str(doc).context("parsing a golden document")?;
        let Some(text) = v.pointer("/data/config.yaml").and_then(Value::as_str) else {
            continue;
        };
        out.push(serde_saphyr::from_str(text).context("parsing a rendered config.yaml")?);
    }
    Ok(out)
}

fn paths(v: &Value, prefix: &str, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(map) => {
            for (k, child) in map {
                let path = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                out.insert(path.clone());
                paths(child, &path, out);
            }
        }
        Value::Array(items) => {
            for item in items.iter().filter(|i| i.is_object()) {
                let path = format!("{prefix}[]");
                out.insert(path.clone());
                paths(item, &path, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rendered_config_keys_include_prefixes_and_list_items() {
        let render = "# Source: a.yaml\nkind: Service\nmetadata:\n  name: x\n---\n\
                      kind: ConfigMap\ndata:\n  config.yaml: |\n    edge:\n      serverName: a\n      \
                      extraNames:\n      - b\n    auth:\n      oidc:\n      - url: https://i\n";
        let configs = rendered_configs(render).unwrap();
        assert_eq!(configs.len(), 1);
        let mut got = BTreeSet::new();
        paths(&configs[0], "", &mut got);
        let want: BTreeSet<String> = [
            "auth",
            "auth.oidc",
            "auth.oidc[]",
            "auth.oidc[].url",
            "edge",
            "edge.extraNames",
            "edge.serverName",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(got, want);
    }

    #[test]
    fn walk_flattens_nested_optional_and_list_objects() {
        let schema = json!({
            "type": "object",
            "properties": {
                "edge": {"$ref": "#/$defs/Edge", "description": "Edge."},
                "test": {"anyOf": [{"$ref": "#/$defs/Edge"}, {"type": "null"}]},
                "oidc": {"type": "array", "items": {"$ref": "#/$defs/Oidc"}}
            },
            "$defs": {
                "Edge": {"type": "object", "properties": {
                    "timeout": {"$ref": "#/$defs/Duration", "description": "Timeout."}
                }},
                "Oidc": {"type": "object", "properties": {"url": {"type": "string"}}},
                "Duration": {"type": "string", "pattern": "^[0-9]+s$"}
            }
        });
        let defaults = json!({"edge": {"timeout": "5s"}, "test": null, "oidc": []});
        let mut got = Vec::new();
        walk(&schema, &schema, "", Some(&defaults), "", &mut got);
        let pick: Vec<(&str, &str, &str)> = got
            .iter()
            .map(|k| (k.path.as_str(), k.ty.as_str(), k.default.as_str()))
            .collect();
        assert_eq!(
            pick,
            [
                ("edge.timeout", "string (Duration)", "`\"5s\"`"),
                ("oidc[].url", "string", "none"),
                ("test.timeout", "string (Duration)", "unset"),
            ]
        );
    }

    #[test]
    fn the_chart_sets_the_server_name_and_not_the_lease_duration() {
        let chart = chart_keys(&crate::root().join(GOLDENS)).unwrap();
        assert!(chart.contains("edge.serverName"), "{chart:?}");
        assert!(!chart.contains("leaderElection.leaseDuration"));
    }
}
