//! Per-deck contract lookup from `execution-manifest.tsv`.
//!
//! One tab-separated row per adjudicated deck:
//!
//! ```text
//! <corpus-relative path>\t<contract>[\t<note>]
//! ```
//!
//! A trailing `!extended` in the note marks a deck too expensive for a
//! routine run. A `!measures` marker says the deck's transient is judged on
//! the engineering quantities declared in `<deck>.gates.tsv` rather than
//! point for point — the same contract the ngspice suite calls `measures`,
//! for waveforms whose raw samples encode the producing binary's step
//! choices. `!measures=<trace>[,<trace>...]` judges only the named traces on
//! the sidecar's gates and every other trace point for point, from one run
//! on the reference's own grid: the form for a deck where the reference is
//! wrong on one trace and right on the rest. Decks absent from the manifest are required to execute, so the
//! file records only exceptions and stays readable as a list of known gaps
//! rather than an inventory of everything vendored.
//!
//! `!control` requires ordered execution and matching `.control.json` and
//! `.control.oracle.json` sidecars. It qualifies every declared run occurrence
//! and presentation-vector resolution, without asserting plot rendering.
//!
//! `!rel=<r> !abs=<a>` give a deck its own oracle tolerance, derived from the
//! deck (its `.options` and what its models can differ by), in place of the
//! corpus-wide default. Both are required together; a malformed or lone
//! marker is a manifest error rather than a silent fall-back to the looser
//! default. A stated tolerance is applied exactly: without the comparator's
//! waveform-scale floors or its transient timing allowances, which would
//! loosen a derived bound unseen.

use super::*;

pub(super) const FILE_NAME: &str = "execution-manifest.tsv";

/// Marks a deck whose cost puts it outside a per-commit run.
const EXTENDED_MARKER: &str = "!extended";
/// Marks a deck whose transient is gated on `<deck>.gates.tsv` measures.
const MEASURES_MARKER: &str = "!measures";
/// Names the traces gated on `<deck>.gates.tsv`, the rest compared pointwise.
const MEASURED_TRACES_MARKER: &str = "!measures=";
/// Execute the ordered script and compare every declared run occurrence.
const CONTROL_MARKER: &str = "!control";
/// A deck's own relative oracle tolerance.
const RELATIVE_MARKER: &str = "!rel=";
/// A deck's own absolute oracle tolerance.
const ABSOLUTE_MARKER: &str = "!abs=";

pub(super) fn load(root: &Path) -> HashMap<String, ManifestEntry> {
    let Ok(content) = std::fs::read_to_string(root.join(FILE_NAME)) else {
        return HashMap::new();
    };
    parse(&content, root)
}

fn parse(content: &str, root: &Path) -> HashMap<String, ManifestEntry> {
    let mut manifest = HashMap::new();
    for (index, raw) in content.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let mut fields = line.splitn(3, '\t');
        let (Some(path), Some(token)) = (fields.next(), fields.next()) else {
            continue;
        };
        let note = fields.next().unwrap_or_default();

        let Some(contract) = ExecutionContract::parse(token) else {
            // Loud but non-fatal: a typo in one row must not silently exempt
            // the deck it names, and the deck then falls back to `Executes`.
            eprintln!(
                "{}/{FILE_NAME}:{}: unknown contract '{token}'; deck must execute",
                root.display(),
                index + 1
            );
            continue;
        };

        let tolerance = match deck_tolerance(note) {
            Ok(tolerance) => tolerance,
            Err(error) => panic!("{}/{FILE_NAME}:{}: {error}", root.display(), index + 1),
        };
        let measures = note
            .split_whitespace()
            .any(|token| token == MEASURES_MARKER);
        let measured_traces = match measured_traces(note, measures) {
            Ok(traces) => traces,
            Err(error) => panic!("{}/{FILE_NAME}:{}: {error}", root.display(), index + 1),
        };
        manifest.insert(
            normalize_key(path),
            ManifestEntry {
                contract,
                extended: note.contains(EXTENDED_MARKER),
                measures,
                measured_traces,
                control: note.contains(CONTROL_MARKER),
                tolerance,
            },
        );
    }
    manifest
}

/// Read a row's `!rel=` and `!abs=` markers, which come as a pair.
fn deck_tolerance(note: &str) -> Result<Option<(f64, f64)>, String> {
    let marker = |prefix: &str| -> Result<Option<f64>, String> {
        let mut values = note
            .split_whitespace()
            .filter_map(|token| token.strip_prefix(prefix));
        let Some(value) = values.next() else {
            return Ok(None);
        };
        if values.next().is_some() {
            return Err(format!("{prefix} appears twice"));
        }
        match value.parse::<f64>() {
            Ok(value) if value.is_finite() && value > 0.0 => Ok(Some(value)),
            _ => Err(format!("{prefix}{value} is not a positive number")),
        }
    };
    match (marker(RELATIVE_MARKER)?, marker(ABSOLUTE_MARKER)?) {
        (Some(relative), Some(absolute)) => Ok(Some((relative, absolute))),
        (None, None) => Ok(None),
        _ => Err(format!(
            "{RELATIVE_MARKER} and {ABSOLUTE_MARKER} must be given together"
        )),
    }
}

/// Read a row's `!measures=` trace list. A deck is gated on measures whole
/// or trace by trace, never both, and an empty trace name is an error.
fn measured_traces(note: &str, measures: bool) -> Result<Vec<String>, String> {
    let mut lists = note
        .split_whitespace()
        .filter_map(|token| token.strip_prefix(MEASURED_TRACES_MARKER));
    let Some(list) = lists.next() else {
        return Ok(Vec::new());
    };
    if lists.next().is_some() {
        return Err(format!("{MEASURED_TRACES_MARKER} appears twice"));
    }
    if measures {
        return Err(format!(
            "{MEASURES_MARKER} and {MEASURED_TRACES_MARKER} cannot be given together"
        ));
    }
    let traces: Vec<String> = list.split(',').map(str::to_owned).collect();
    if traces.iter().any(String::is_empty) {
        return Err(format!(
            "{MEASURED_TRACES_MARKER}{list} names an empty trace"
        ));
    }
    Ok(traces)
}

pub(super) fn normalize_key(path: &str) -> String {
    path.trim().replace('\\', "/")
}

impl ExecutionRunner {
    /// The contract for a deck, defaulting to [`ExecutionContract::Executes`].
    pub fn contract_for(&self, key: &str) -> ExecutionContract {
        self.manifest
            .get(&normalize_key(key))
            .map_or(ExecutionContract::Executes, |entry| entry.contract)
    }

    /// Whether the manifest marks this deck as costing more than a routine run.
    pub fn is_extended(&self, key: &str) -> bool {
        self.manifest
            .get(&normalize_key(key))
            .is_some_and(|entry| entry.extended)
    }

    /// Whether the manifest gates this deck's transient on measure sidecars.
    pub fn is_measures(&self, key: &str) -> bool {
        self.manifest
            .get(&normalize_key(key))
            .is_some_and(|entry| entry.measures)
    }

    /// The traces the manifest gates on measures while the rest of the
    /// deck's transient is compared point for point.
    pub fn measured_traces(&self, key: &str) -> &[String] {
        self.manifest
            .get(&normalize_key(key))
            .map_or(&[], |entry| entry.measured_traces.as_slice())
    }

    /// Whether this deck requires ordered, per-occurrence control conformance.
    pub fn is_control(&self, key: &str) -> bool {
        self.manifest
            .get(&normalize_key(key))
            .is_some_and(|entry| entry.control)
    }

    /// The deck's own `(relative, absolute)` oracle tolerance, when the
    /// manifest states one.
    pub fn oracle_tolerance(&self, key: &str) -> Option<(f64, f64)> {
        self.manifest
            .get(&normalize_key(key))
            .and_then(|entry| entry.tolerance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_parses_contracts_notes_and_extended_marker() {
        let manifest = parse(
            "# comment\n\
             \n\
             85/c432/c432.net\texecutes\n\
             85/c7552/c7552_ann.net\texecutes\t20k devices !extended\n\
             lines/cpl.sp\texecutes\tcoupled-line tails !measures\n\
             own.sp\texecutes\tone trace wrong !measures=v(30),v(4) !rel=1e-6 !abs=1e-9\n\
             cider\\diode.cir\texpected_unsupported\tCIDER numerical devices\n\
             bad.cir\tnot_a_contract\tignored\n",
            Path::new("corpus"),
        );

        assert_eq!(manifest.len(), 5);
        assert_eq!(
            manifest["85/c432/c432.net"].contract,
            ExecutionContract::Executes
        );
        assert!(!manifest["85/c432/c432.net"].extended);
        assert!(manifest["85/c7552/c7552_ann.net"].extended);
        assert!(!manifest["85/c7552/c7552_ann.net"].measures);
        assert!(manifest["lines/cpl.sp"].measures);
        assert!(manifest["lines/cpl.sp"].measured_traces.is_empty());
        assert!(!manifest["own.sp"].measures);
        assert_eq!(manifest["own.sp"].measured_traces, ["v(30)", "v(4)"]);
        assert!(!manifest["lines/cpl.sp"].extended);
        // Backslash-separated keys normalize, so a manifest stays portable
        // between the platform that wrote it and the one that reads it.
        assert_eq!(
            manifest["cider/diode.cir"].contract,
            ExecutionContract::ExpectedUnsupported
        );
        // An unparsable contract must not become an exemption.
        assert!(!manifest.contains_key("bad.cir"));
    }

    #[test]
    fn manifest_reads_a_deck_tolerance_only_as_a_pair() {
        let manifest = parse(
            "own.cir\texecutes\tderived bound !rel=2e-6 !abs=2e-9\n\
             default.cir\texecutes\tno marker\n",
            Path::new("corpus"),
        );
        assert_eq!(manifest["own.cir"].tolerance, Some((2e-6, 2e-9)));
        assert_eq!(manifest["default.cir"].tolerance, None);
        assert!(deck_tolerance("!rel=1e-3").is_err());
        assert!(deck_tolerance("!rel=1e-3 !abs=-1").is_err());
        assert!(deck_tolerance("!rel=x !abs=1e-9").is_err());
        assert!(deck_tolerance("!rel=1e-3 !rel=1e-4 !abs=1e-9").is_err());
    }
}
