//! Placeholder until its generator lands: returns the committed page.

use anyhow::Result;

pub(crate) fn render() -> Result<String> {
    Ok(std::fs::read_to_string(
        crate::root().join("docs/reference/conditions-and-labels.md"),
    )?)
}
