//! `docs/reference/helm-values.md`, rendered from the chart's `values.yaml`
//! and `values.schema.json`.
//!
//! The structure and the defaults come from parsing `values.yaml`. The
//! descriptions are its comments: the block of comment lines right above a
//! key, plus the comment at the end of the key's line. A small line scanner
//! attaches them, by indentation, to the key path; it reads block-style maps
//! only, which is all the chart's `values.yaml` uses. The schema adds the
//! types, the validation and the keys that only it knows.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use anyhow::{Context, Result};
use serde_json::Value;

use super::cell;
use super::crd::code;

const VALUES: &str = "helm/buildkit-controller/values.yaml";
const SCHEMA: &str = "helm/buildkit-controller/values.schema.json";
/// Longest default shown inline.
const MAX_DEFAULT: usize = 60;
/// Longest list of scalars shown inline, item by item.
const MAX_LIST: usize = 300;

pub(crate) fn render() -> Result<String> {
    let root = crate::root();
    let yaml =
        std::fs::read_to_string(root.join(VALUES)).with_context(|| format!("reading {VALUES}"))?;
    let schema: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join(SCHEMA)).with_context(|| format!("reading {SCHEMA}"))?,
    )
    .with_context(|| format!("parsing {SCHEMA}"))?;
    page(&yaml, &schema)
}

/// The comments of one key.
#[derive(Debug, Default, PartialEq)]
struct Comment {
    /// Prose, joined into one paragraph.
    text: String,
    /// Commented-out YAML, one line each.
    example: Vec<String>,
}

/// Every key of a block-style YAML file in file order, with its comments.
fn scan(yaml: &str) -> Vec<(String, Comment)> {
    let mut out: Vec<(String, Comment)> = Vec::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut pending = Comment::default();
    // The key whose end-of-line comment continues on the next lines, and the column of its `#`.
    let mut continues: Option<usize> = None;
    for line in yaml.lines() {
        let indent = line.len() - line.trim_start().len();
        let trimmed = line.trim();
        if trimmed.is_empty() {
            pending = Comment::default();
            continues = None;
            continue;
        }
        if let Some(text) = trimmed.strip_prefix('#') {
            let text = text.strip_prefix(' ').unwrap_or(text);
            match continues {
                Some(col) if indent >= col => {
                    if let Some((_, c)) = out.last_mut() {
                        push_text(&mut c.text, text);
                    }
                }
                _ => {
                    continues = None;
                    if is_yaml(text) {
                        pending.example.push(text.to_owned());
                    } else {
                        push_text(&mut pending.text, text);
                    }
                }
            }
            continue;
        }
        continues = None;
        let Some((key, rest)) = key_of(trimmed) else {
            pending = Comment::default();
            continue;
        };
        while stack.last().is_some_and(|(i, _)| *i >= indent) {
            stack.pop();
        }
        let path = stack
            .iter()
            .map(|(_, k)| k.as_str())
            .chain([key])
            .collect::<Vec<_>>()
            .join(".");
        let mut comment = std::mem::take(&mut pending);
        if let Some(at) = comment_start(rest) {
            push_text(&mut comment.text, rest[at + 1..].trim());
            continues = Some(indent + trimmed.len() - rest.len() + at);
        }
        stack.push((indent, key.to_owned()));
        out.push((path, comment));
    }
    out
}

/// `key` and the rest of the line for a `key: ...` line.
fn key_of(trimmed: &str) -> Option<(&str, &str)> {
    let (key, rest) = trimmed.split_once(':')?;
    let ok = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    (ok && (rest.is_empty() || rest.starts_with(' '))).then_some((key, rest))
}

/// Byte offset of an end-of-line comment in a YAML value, outside quotes.
fn comment_start(value: &str) -> Option<usize> {
    let mut quote = None;
    let mut prev = ' ';
    for (i, c) in value.char_indices() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, '#') if prev.is_whitespace() => return Some(i),
            _ => {}
        }
        prev = c;
    }
    None
}

/// Whether a comment line is commented-out YAML rather than prose.
fn is_yaml(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("- ") || (t.len() < text.len() && key_of(t).is_some())
}

fn push_text(to: &mut String, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    if !to.is_empty() {
        to.push(' ');
    }
    to.push_str(text);
}

/// One row of the page.
struct Row {
    path: String,
    default: String,
    ty: String,
    description: String,
    validation: String,
}

fn page(yaml: &str, schema: &Value) -> Result<String> {
    let values: Value =
        serde_saphyr::from_str(yaml).with_context(|| format!("parsing {VALUES}"))?;
    let keys = scan(yaml);
    let comments: BTreeMap<&str, &Comment> = keys.iter().map(|(p, c)| (p.as_str(), c)).collect();
    let defs = &schema["definitions"];

    // Rows in file order. A block map with children gets no row of its own; a
    // flow map such as `{a: 1}` is expanded into its keys.
    let mut groups: Vec<(String, String, Vec<Row>)> = Vec::new();
    let mut general = Vec::new();
    for (path, comment) in &keys {
        let value = lookup(&values, path);
        let is_block = keys.iter().any(|(p, _)| p.starts_with(&format!("{path}.")));
        if !path.contains('.') && is_block {
            groups.push((path.clone(), describe(comment), Vec::new()));
            continue;
        }
        let rows = match groups.last_mut() {
            Some((top, _, rows)) if path.starts_with(&format!("{top}.")) => rows,
            _ => &mut general,
        };
        let flow = matches!(value, Some(Value::Object(m)) if !m.is_empty()) && !is_block;
        let described = !comment.text.is_empty() || !comment.example.is_empty();
        if is_block || flow {
            if described {
                let mut r = row(path, value, Some(comment), schema, defs);
                r.default = String::new();
                rows.push(r);
            }
            if is_block {
                continue;
            }
        } else {
            rows.push(row(path, value, Some(comment), schema, defs));
        }
        if let Some(Value::Object(m)) = value.filter(|_| flow) {
            for (k, v) in m {
                rows.push(row(&format!("{path}.{k}"), Some(v), None, schema, defs));
            }
        }
    }

    // Keys that only the schema knows, such as the fields of list items, each
    // after the rows of its parent.
    let mut extra = Vec::new();
    schema_only(schema, "", defs, &comments, &values, &mut extra);
    for p in extra {
        let r = row(&p, None, None, schema, defs);
        let top = p.split(['.', '[']).next().unwrap_or_default();
        let rows = match groups.iter_mut().find(|(t, _, _)| t == top) {
            Some((_, _, rows)) => rows,
            None => &mut general,
        };
        let parent = p.rfind(['.', '[']).map_or("", |i| &p[..i]);
        let at = rows
            .iter()
            .rposition(|row| {
                row.path == parent
                    || row.path.starts_with(&format!("{parent}."))
                    || row.path.starts_with(&format!("{parent}[]"))
            })
            .map_or(rows.len(), |i| i + 1);
        rows.insert(at, r);
    }

    let mut out = super::header(
        "Helm values",
        "`helm/buildkit-controller/values.yaml` and `values.schema.json`",
    );
    if let Some(intro) = first_comment(yaml) {
        writeln!(out, "\n{intro}")?;
    }
    out.push_str(
        "\nA default of \"not set\" marks a key that `values.yaml` leaves out and the schema accepts. \
         The schema refuses keys it does not list.\n",
    );
    table(&mut out, "General", "", &general)?;
    for (top, intro, rows) in &groups {
        table(&mut out, &format!("`{top}`"), intro, rows)?;
    }
    Ok(out)
}

fn table(out: &mut String, title: &str, intro: &str, rows: &[Row]) -> Result<()> {
    writeln!(out, "\n## {title}\n")?;
    if !intro.is_empty() {
        writeln!(out, "{intro}\n")?;
    }
    out.push_str("| Key | Default | Type | Description | Validation |\n|---|---|---|---|---|\n");
    for r in rows {
        writeln!(
            out,
            "| {} | {} | {} | {} | {} |",
            code(&r.path),
            r.default,
            cell(&r.ty),
            r.description,
            r.validation
        )?;
    }
    Ok(())
}

fn row(
    path: &str,
    value: Option<&Value>,
    comment: Option<&Comment>,
    schema: &Value,
    defs: &Value,
) -> Row {
    let node = schema_at(schema, path, defs);
    let ty = node
        .map(|n| schema_type(n, defs))
        .filter(|t| !t.is_empty())
        .or_else(|| value.map(value_type))
        .unwrap_or_default();
    let description = match comment {
        Some(c) => describe(c),
        None if value.is_none() => "Only in `values.schema.json`.".to_owned(),
        None => String::new(),
    };
    Row {
        path: path.to_owned(),
        default: value.map_or_else(|| "not set".to_owned(), default_of),
        ty,
        description,
        validation: {
            let mut v = node.map_or_else(String::new, |n| validation(n, defs));
            if required(schema, path, defs) {
                v.insert_str(
                    0,
                    if v.is_empty() {
                        "required"
                    } else {
                        "required<br>"
                    },
                );
            }
            v
        },
    }
}

/// Whether the schema lists the last key of `path` as required in its parent.
fn required(schema: &Value, path: &str, defs: &Value) -> bool {
    let (parent, key) = path.rsplit_once('.').unwrap_or(("", path));
    let node = if parent.is_empty() {
        Some(schema)
    } else {
        schema_at(schema, parent, defs)
    };
    node.map(|n| resolve(n, defs))
        .and_then(|n| n["required"].as_array())
        .is_some_and(|r| r.iter().any(|k| k == key))
}

/// A comment as one table cell: the prose, then the example lines as code.
fn describe(c: &Comment) -> String {
    let mut s = cell(&c.text);
    if !c.example.is_empty() {
        let lines: Vec<String> = c.example.iter().map(|l| code(l)).collect();
        if !s.is_empty() {
            s.push_str("<br>");
        }
        s.push_str(&lines.join("<br>"));
    }
    s
}

fn first_comment(yaml: &str) -> Option<String> {
    let mut text = String::new();
    for line in yaml.lines().map(str::trim) {
        match line.strip_prefix('#') {
            Some(t) => push_text(&mut text, t),
            None => break,
        }
    }
    (!text.is_empty()).then_some(text)
}

fn lookup<'v>(values: &'v Value, path: &str) -> Option<&'v Value> {
    path.split('.').try_fold(values, |v, k| v.get(k))
}

fn default_of(v: &Value) -> String {
    if let Value::Array(items) = v
        && !items.is_empty()
        && items.iter().all(|i| !i.is_object() && !i.is_array())
    {
        let list: Vec<String> = items.iter().map(scalar).collect();
        let joined = list.iter().map(|s| code(s)).collect::<Vec<_>>().join(", ");
        if joined.len() <= MAX_LIST {
            return joined;
        }
    }
    let s = match v {
        Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null => scalar(v),
        _ => serde_json::to_string(v).unwrap_or_default(),
    };
    if s.len() > MAX_DEFAULT {
        "see `values.yaml`".to_owned()
    } else {
        code(&s)
    }
}

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) if s.is_empty() => "\"\"".to_owned(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn value_type(v: &Value) -> String {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
    .to_owned()
}

/// `node` with a `$ref` to the schema's definitions resolved.
fn resolve<'s>(node: &'s Value, defs: &'s Value) -> &'s Value {
    node["$ref"]
        .as_str()
        .and_then(|r| r.strip_prefix("#/definitions/"))
        .and_then(|name| defs.get(name))
        .unwrap_or(node)
}

/// The schema of a key path; `[]` steps into array items.
fn schema_at<'s>(schema: &'s Value, path: &str, defs: &'s Value) -> Option<&'s Value> {
    let mut node = schema;
    for part in path.split('.') {
        let (key, items) = part.strip_suffix("[]").map_or((part, false), |k| (k, true));
        node = resolve(resolve(node, defs).get("properties")?.get(key)?, defs);
        if items {
            node = resolve(node.get("items")?, defs);
        }
    }
    Some(node)
}

fn schema_type(node: &Value, defs: &Value) -> String {
    let node = resolve(node, defs);
    match &node["type"] {
        Value::String(t) if t == "array" => match node.get("items") {
            Some(i) => format!("array of {}", schema_type(i, defs)),
            None => "array".to_owned(),
        },
        Value::String(t) => t.clone(),
        Value::Array(ts) => ts.iter().map(scalar).collect::<Vec<_>>().join(" or "),
        _ if node.get("enum").is_some() => "enum".to_owned(),
        _ => String::new(),
    }
}

fn validation(node: &Value, defs: &Value) -> String {
    let node = resolve(node, defs);
    let mut v = Vec::new();
    if let Some(e) = node["enum"].as_array() {
        let vals: Vec<String> = e.iter().map(|x| code(&scalar(x))).collect();
        v.push(format!("one of {}", vals.join(", ")));
    }
    for (key, what) in [
        ("minimum", "minimum"),
        ("maximum", "maximum"),
        ("minLength", "min length"),
        ("maxLength", "max length"),
        ("minItems", "min items"),
        ("maxItems", "max items"),
    ] {
        if let Some(n) = node.get(key) {
            v.push(format!("{what} {n}"));
        }
    }
    if node["uniqueItems"] == true {
        v.push("unique items".to_owned());
    }
    if let Some(p) = node["pattern"].as_str() {
        v.push(format!("pattern {}", code(p)));
    }
    if let Some(items) = node.get("items").map(|i| resolve(i, defs))
        && let Some(p) = items["pattern"].as_str()
    {
        v.push(format!("items match {}", code(p)));
    }
    v.join("<br>")
}

/// Paths of schema properties with no key in the values, below `prefix`.
fn schema_only(
    node: &Value,
    prefix: &str,
    defs: &Value,
    comments: &BTreeMap<&str, &Comment>,
    values: &Value,
    out: &mut Vec<String>,
) {
    let node = resolve(node, defs);
    if let Some(props) = node["properties"].as_object() {
        for (k, child) in props {
            let p = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            let known = comments.contains_key(p.as_str()) || lookup(values, &p).is_some();
            if !known {
                out.push(p.clone());
            }
            schema_only(child, &p, defs, comments, values, out);
        }
    }
    if let Some(items) = node.get("items")
        && resolve(items, defs).get("properties").is_some()
    {
        schema_only(items, &format!("{prefix}[]"), defs, comments, values, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SNIPPET: &str = "\
# The chart.

# Image settings.
image:
  repository: ghcr.io/x   # where from
  tag: \"\"
# Detached comment.

replicaCount: 2           # replicas
                          # per release
# Issuers. Example:
# - url: https://a.b
#   audiences: [x]
oidc: []
nested:
  inner:
    # Deep value.
    leaf: {a: 1}
";

    #[test]
    fn scan_attaches_comments_by_path() {
        let got = scan(SNIPPET);
        let paths: Vec<&str> = got.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            [
                "image",
                "image.repository",
                "image.tag",
                "replicaCount",
                "oidc",
                "nested",
                "nested.inner",
                "nested.inner.leaf"
            ]
        );
        assert_eq!(got[0].1.text, "Image settings.");
        assert_eq!(got[1].1.text, "where from");
        assert_eq!(got[2].1, Comment::default());
        // The blank line cuts "Detached comment." off from replicaCount.
        assert_eq!(got[3].1.text, "replicas per release");
        assert_eq!(got[4].1.text, "Issuers. Example:");
        assert_eq!(got[4].1.example, ["- url: https://a.b", "  audiences: [x]"]);
        assert_eq!(got[7].1.text, "Deep value.");
    }

    #[test]
    fn page_lists_values_and_schema_only_keys() {
        let schema = serde_json::json!({
            "properties": {
                "replicaCount": {"type": "integer", "minimum": 1},
                "oidc": {"type": "array", "items": {"type": "object", "properties": {
                    "url": {"type": "string", "pattern": "^https://"}
                }}},
                "image": {"$ref": "#/definitions/image"}
            },
            "definitions": {"image": {"properties": {"pullPolicy": {"enum": ["Always", "Never"]}}}}
        });
        let page = page(SNIPPET, &schema).unwrap();
        assert!(page.contains("The chart."), "{page}");
        assert!(
            page.contains("| `replicaCount` | `2` | integer | replicas per release | minimum 1 |"),
            "{page}"
        );
        assert!(page.contains("| `oidc[].url` | not set | string | Only in `values.schema.json`. | pattern `^https://` |"), "{page}");
        assert!(
            page.contains("| `image.pullPolicy` | not set | enum |"),
            "{page}"
        );
        assert!(page.contains("| `nested.inner.leaf.a` | `1` |"), "{page}");
        assert!(page.contains("## `image`\n\nImage settings."), "{page}");
    }

    #[test]
    fn end_of_line_comments_skip_quotes() {
        assert_eq!(comment_start(r#" "a # b"  # c"#), Some(10));
        assert_eq!(comment_start(" a#b"), None);
    }

    #[test]
    fn every_top_level_value_is_on_the_page() {
        let page = render().unwrap();
        let yaml = std::fs::read_to_string(crate::root().join(VALUES)).unwrap();
        let values: Value = serde_saphyr::from_str(&yaml).unwrap();
        for key in values.as_object().unwrap().keys() {
            assert!(page.contains(&format!("`{key}")), "{key} is missing");
        }
    }
}
