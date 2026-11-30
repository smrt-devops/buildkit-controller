//! JSON log encoding with the spec's standard fields.
//!
//! One object per line: `timestamp`, `level`, `target`, `message`, `replica`,
//! then the event's fields and the fields of every enclosing span (inner
//! spans win). Never log secrets; this layer does not filter them.

use std::fmt;

use serde_json::{Map, Value};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::format::{FormatEvent, FormatFields, JsonFields, Writer};
use tracing_subscriber::fmt::time::{FormatTime, SystemTime};
use tracing_subscriber::fmt::{FmtContext, FormattedFields};
use tracing_subscriber::registry::LookupSpan;

use crate::config::LogFormat;

#[derive(Default)]
struct Collect(Map<String, Value>);

impl Visit for Collect {
    fn record_debug(&mut self, f: &Field, v: &dyn fmt::Debug) {
        self.0
            .insert(f.name().into(), Value::String(format!("{v:?}")));
    }
    fn record_str(&mut self, f: &Field, v: &str) {
        self.0.insert(f.name().into(), Value::String(v.into()));
    }
    fn record_i64(&mut self, f: &Field, v: i64) {
        self.0.insert(f.name().into(), v.into());
    }
    fn record_u64(&mut self, f: &Field, v: u64) {
        self.0.insert(f.name().into(), v.into());
    }
    fn record_bool(&mut self, f: &Field, v: bool) {
        self.0.insert(f.name().into(), v.into());
    }
}

/// Formats events as flat JSON objects carrying `replica`.
pub struct JsonWithReplica {
    replica: String,
}

impl JsonWithReplica {
    /// A formatter that stamps `replica` on every line.
    #[must_use]
    pub fn new(replica: &str) -> Self {
        Self {
            replica: replica.to_owned(),
        }
    }
}

impl<S, N> FormatEvent<S, N> for JsonWithReplica
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut w: Writer<'_>,
        ev: &Event<'_>,
    ) -> fmt::Result {
        let mut out = Map::new();
        let mut ts = String::new();
        SystemTime.format_time(&mut Writer::new(&mut ts))?;
        out.insert("timestamp".into(), ts.into());
        out.insert(
            "level".into(),
            ev.metadata().level().as_str().to_lowercase().into(),
        );
        out.insert("target".into(), ev.metadata().target().into());
        out.insert("replica".into(), self.replica.clone().into());
        let mut spans = Map::new();
        if let Some(scope) = ctx.event_scope() {
            for span in scope.from_root() {
                let ext = span.extensions();
                if let Some(f) = ext.get::<FormattedFields<N>>()
                    && let Ok(Value::Object(m)) = serde_json::from_str::<Value>(f.fields.as_str())
                {
                    spans.extend(m);
                }
            }
        }
        let mut fields = Collect::default();
        ev.record(&mut fields);
        out.extend(spans);
        out.extend(fields.0);
        writeln!(w, "{}", Value::Object(out))
    }
}

/// Install the global subscriber.
pub fn init(level: &str, format: LogFormat, replica: &str) -> anyhow::Result<()> {
    let filter =
        EnvFilter::try_new(level).map_err(|e| anyhow::anyhow!("bad log level `{level}`: {e}"))?;
    let b = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    match format {
        LogFormat::Json => b
            .fmt_fields(JsonFields::new())
            .event_format(JsonWithReplica::new(replica))
            .try_init(),
        LogFormat::Text => b.try_init(),
    }
    .map_err(|e| anyhow::anyhow!("init tracing: {e}"))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    /// Fields recorded with `?` put Rust `Debug` syntax into the JSON. Use `%`, a plain
    /// value, or `crate::telemetry::joined` instead. Entries are `path:line` prefixes.
    const ALLOWED: &[&str] = &[];

    fn sources(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                sources(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                let name = p.file_name().unwrap().to_string_lossy();
                if !(name.starts_with("tests") || name.starts_with("test_")) {
                    out.push(p);
                }
            }
        }
    }

    fn debug_field(line: &str) -> bool {
        let t = line.trim_start();
        if t.starts_with("//") {
            return false;
        }
        let b = line.as_bytes();
        let starts_ident = |i: usize| {
            b.get(i)
                .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        };
        let after = |pat: &str| {
            line.match_indices(pat)
                .any(|(i, _)| starts_ident(i + pat.len()))
        };
        after("= ?")
            || (t.starts_with('?') && starts_ident(line.len() - t.len() + 1))
            || (line.contains("!(") && (after("(?") || after(", ?")))
    }

    #[test]
    fn no_log_field_is_recorded_with_debug() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        sources(&root, &mut files);
        let mut found = Vec::new();
        for f in files {
            let text = std::fs::read_to_string(&f).unwrap();
            let live = text.split("#[cfg(test)]").next().unwrap_or_default();
            for (n, line) in live.lines().enumerate() {
                if debug_field(line) {
                    let rel = f.strip_prefix(&root).unwrap().display();
                    let at = format!("{rel}:{}", n + 1);
                    if !ALLOWED.iter().any(|a| at.starts_with(a)) {
                        found.push(format!("{at}: {}", line.trim()));
                    }
                }
            }
        }
        assert!(found.is_empty(), "`?` log fields:\n{}", found.join("\n"));
    }

    #[test]
    fn the_scan_sees_debug_fields() {
        assert!(debug_field("info!(a = ?b, \"m\");"));
        assert!(debug_field("info!(?names, \"m\");"));
        assert!(debug_field("info!(x = 1, ?names, \"m\");"));
        assert!(debug_field("    ?names,"));
        assert!(!debug_field("    ?;"));
        assert!(!debug_field("info!(a = %b, \"m\");"));
        assert!(!debug_field("    // info!(a = ?b)"));
    }
}
