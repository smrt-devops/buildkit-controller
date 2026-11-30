//! Logs, and the plaintext ops server.

pub mod logs;
pub mod ops;

/// Joins `items` with `", "` for one log field. Log values are plain strings and
/// numbers, never Rust `Debug` syntax, and the JSON encoder has no stable array form.
pub fn joined<I>(items: I) -> String
where
    I: IntoIterator,
    I::Item: std::fmt::Display,
{
    let mut out = String::new();
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        // Writing to a `String` cannot fail.
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{item}"));
    }
    out
}
