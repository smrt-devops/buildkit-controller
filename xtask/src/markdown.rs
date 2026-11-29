//! Small Markdown helpers shared by the docs build and the generated pages.

/// Byte ranges of the inline code spans on one line: a run of backticks up to
/// the next run of the same length. An unclosed run starts no span.
pub(crate) fn code_spans(line: &str) -> Vec<std::ops::Range<usize>> {
    let ticks = |at: usize| line[at..].bytes().take_while(|&b| b == b'`').count();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(j) = line[i..].find('`') {
        let open = i + j;
        let n = ticks(open);
        let mut k = open + n;
        let close = loop {
            match line[k..].find('`') {
                None => break None,
                Some(m) if ticks(k + m) == n => break Some(k + m),
                Some(m) => k += m + ticks(k + m),
            }
        };
        let Some(close) = close else { break };
        out.push(open..close + n);
        i = close + n;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_pair_runs_of_the_same_length() {
        let line = "a `b` c ``d`e`` f `g";
        let got: Vec<&str> = code_spans(line).into_iter().map(|r| &line[r]).collect();
        assert_eq!(got, ["`b`", "``d`e``"]);
    }
}
