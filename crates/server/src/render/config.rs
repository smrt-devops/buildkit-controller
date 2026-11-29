//! The worker's `buildkitd.toml`: the pool's config with the built-in cache
//! registry added, so buildkitd reaches it over mTLS with the worker's own
//! key pair.

use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, TomlError, Value};

use super::hash::sha256_hex;

/// The pool's `buildkitdConfig` with a `[registry."<registry_host>"]` entry that
/// trusts the internal CA and presents the worker's registry client certificate
/// (`client.crt`, from the client CA, which no buildkitd trusts). Without a
/// cache host, or for a config [`with_registry`] refuses, the config is
/// returned unchanged: `validate_template` reports a refused one, so no pod
/// is rendered from it.
#[must_use]
pub fn buildkitd_config(cfg: &str, registry_host: Option<&str>) -> String {
    registry_host
        .and_then(|h| with_registry(cfg, h).ok())
        .unwrap_or_else(|| cfg.to_owned())
}

/// `cfg` with the registry entry of `host`, which replaces whatever the pool
/// set for that host, or why `cfg` cannot take it: it is not TOML, or
/// `registry` is not a table. The rest keeps its formatting.
pub(super) fn with_registry(cfg: &str, host: &str) -> Result<String, String> {
    let mut doc: DocumentMut = cfg
        .parse()
        .map_err(|e: TomlError| format!("is not valid TOML: {}", e.message()))?;
    let ca = Value::Array(Array::from_iter(["/certs/ca.crt"]));
    let mut pair = InlineTable::new();
    pair.insert("key", "/certs/client.key".into());
    pair.insert("cert", "/certs/client.crt".into());
    let keypair = Value::Array(Array::from_iter([pair]));
    let registry = doc.entry("registry").or_insert_with(|| {
        let mut new = Table::new();
        new.set_implicit(true);
        Item::Table(new)
    });
    match registry {
        Item::Table(t) => {
            let mut entry = Table::new();
            entry.insert("ca", Item::Value(ca));
            entry.insert("keypair", Item::Value(keypair));
            t.insert(host, Item::Table(entry));
        }
        Item::Value(Value::InlineTable(t)) => {
            let entry = InlineTable::from_iter([("ca", ca), ("keypair", keypair)]);
            t.insert(host, Value::InlineTable(entry));
        }
        _ => return Err("sets `registry` to something other than a table".to_owned()),
    }
    Ok(doc.to_string())
}

/// The scope id of a scope name: the first 32 hex chars of its SHA-256, so
/// no caller identity is written to the cluster in clear.
#[must_use]
pub fn scope_id(name: &str) -> String {
    sha256_hex(name.as_bytes())[..32].to_owned()
}

/// The branch scope id of a caller with `git_ref` in the trusted scope named
/// `trusted`, whose repository identity is `repository`: the first 32 hex
/// chars of the SHA-256 of a tag and the parts, each prefixed with its length
/// as 8 big-endian bytes. A caller whose event can run code from forks adds
/// the event name (`fork_event`) as a last part, under another tag, so it
/// never shares a branch scope with a build of the same ref from another
/// event. A part cannot run into the next, and the tags differ in length, so
/// no ref, repository or event value yields another caller's input. The input
/// starts with a zero byte and [`scope_id`] hashes JSON text, so the two never
/// share an input.
#[must_use]
pub fn branch_scope_id(
    trusted: &str,
    repository: &str,
    git_ref: &str,
    fork_event: Option<&str>,
) -> String {
    let parts = match fork_event {
        None => vec!["branch", trusted, repository, git_ref],
        Some(e) => vec!["fork-branch", trusted, repository, git_ref, e],
    };
    let mut input = Vec::new();
    for part in parts {
        input.extend_from_slice(&(part.len() as u64).to_be_bytes());
        input.extend_from_slice(part.as_bytes());
    }
    sha256_hex(&input)[..32].to_owned()
}

/// Whether `s` is a scope id [`scope_id`] could have made: 32 lowercase hex characters.
#[must_use]
pub fn is_scope_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Bytes of a Kubernetes quantity with an optional binary or decimal suffix.
/// `None` for forms a size never takes (exponents, milli-units).
#[must_use]
pub fn quantity_bytes(q: &str) -> Option<u64> {
    const UNITS: [(&str, u64); 12] = [
        ("Ki", 1 << 10),
        ("Mi", 1 << 20),
        ("Gi", 1 << 30),
        ("Ti", 1 << 40),
        ("Pi", 1 << 50),
        ("Ei", 1 << 60),
        ("k", 1_000),
        ("M", 1_000_000),
        ("G", 1_000_000_000),
        ("T", 1_000_000_000_000),
        ("P", 1_000_000_000_000_000),
        ("E", 1_000_000_000_000_000_000),
    ];
    let (num, mult) = UNITS
        .iter()
        .find_map(|(s, m)| q.strip_suffix(s).map(|n| (n, *m)))
        .unwrap_or((q, 1));
    let (int, frac) = num.split_once('.').unwrap_or((num, ""));
    if int.is_empty()
        || !int.bytes().all(|c| c.is_ascii_digit())
        || !frac.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let whole = int.parse::<u64>().ok()?.checked_mul(mult)?;
    let scale = 10u64.checked_pow(u32::try_from(frac.len()).ok()?)?;
    let part = if frac.is_empty() {
        0
    } else {
        frac.parse::<u64>().ok()?.checked_mul(mult)? / scale
    };
    whole.checked_add(part)
}
