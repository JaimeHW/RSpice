//! The per-trace marker that the suites' manifests share.
//!
//! A manifest row's free-text note names the traces that a rule applies to as
//! one `<marker><trace>[,<trace>...]` token, for example
//! `!measures=v(30),v(4)` in the ngspice execution manifest or
//! `!diverges=v(X_DFF:N285734)` in the Xyce known-divergence list. One parser
//! keeps the token's form the same in every suite.

/// Read the trace list that `marker` (written with its trailing `=`) gives
/// in `note`.
///
/// Returns `None` when the note has no such token. It is an error for the
/// token to appear twice or to name an empty trace.
pub(crate) fn trace_list(note: &str, marker: &str) -> Result<Option<Vec<String>>, String> {
    let mut lists = note
        .split_whitespace()
        .filter_map(|token| token.strip_prefix(marker));
    let Some(list) = lists.next() else {
        return Ok(None);
    };
    if lists.next().is_some() {
        return Err(format!("{marker} appears twice"));
    }
    let traces: Vec<String> = list.split(',').map(str::to_owned).collect();
    if traces.iter().any(String::is_empty) {
        return Err(format!("{marker}{list} names an empty trace"));
    }
    Ok(Some(traces))
}

#[cfg(test)]
mod tests {
    use super::trace_list;

    #[test]
    fn trace_list_reads_one_marker_and_refuses_a_repeat_or_an_empty_trace() {
        assert_eq!(
            trace_list(
                "one trace wrong !diverges=v(1),v(2) !rel=1e-6",
                "!diverges="
            ),
            Ok(Some(vec!["v(1)".to_string(), "v(2)".to_string()]))
        );
        assert_eq!(trace_list("no marker here", "!diverges="), Ok(None));
        assert!(trace_list("!diverges=v(1) !diverges=v(2)", "!diverges=").is_err());
        assert!(trace_list("!diverges=v(1),,v(2)", "!diverges=").is_err());
        assert!(trace_list("!diverges=", "!diverges=").is_err());
    }
}
