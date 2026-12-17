//! Whether every shipped model survives being written as JSON.
//!
//! A project or PDK Verilog-A runtime reached the browser as two `serde_json`
//! strings, the [`CompiledModel`](crate::CompiledModel) and the
//! [`CanonicalIrArtifact`](crate::canonical_ir::CanonicalIrArtifact), until it
//! was sealed as a binary record; JSON is still how a tool or a person reads
//! one. JSON has no spelling for an infinity or a NaN, so before
//! [`crate::json_float`] existed a model carrying one either refused to decode
//! or came back with a bound silently deleted — see that module for the two
//! failure modes and why they are not hypothetical.
//!
//! This census is the corpus-wide statement about the shipped estate. For every
//! shipped module it asks two questions:
//!
//! 1. what bare non-finite float would a JSON serializer still lose, and where
//!    (the census table, printed whether or not the answer is empty); and
//! 2. does `to_string` then `from_str` reproduce the payload byte for byte?
//!
//! The second is the strong one: re-serializing what came back and comparing
//! bytes catches every value that did not survive, not only the non-finite
//! ones.
//!
//! # What it found, and why it still runs
//!
//! Run first against the compiler *before* any field was annotated, all 43
//! modules answered `bare=0` and every payload was already a fixed point of its
//! own seal. The shipped corpus carries no non-finite float at all, so no
//! shipped model's sealed bytes move and no generated digest moves with them.
//!
//! `from (0:inf)` is why that is not the contradiction it looks like: the
//! parser reads `inf` in a range bound as *the absence of a bound*
//! (`RangeBound.upper: Option<Expression>`, `None` = `+inf`), so an open range
//! never becomes a float at all. The class is reachable from a project or PDK
//! source — `$bound_step`'s `+inf` reset and `inf` named in an ordinary
//! expression — which is exactly the browser path, and those are pinned on the
//! production seal in `rspice-ui`.
//!
//! So this census is a watch, not a repair: it fails the day a shipped model
//! acquires a non-finite float in a field nobody annotated, which is the day
//! the corpus stops sealing byte-identically.
//!
//! Ignored by default and run in release, one model per process: it front-end
//! compiles shipped modules, which is minutes of work per model and far more
//! memory than one process on a workstation can hold for all of them at once.
//! It is a release-qualification statement rather than a per-commit one; the
//! protocol is on the census itself.

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::census_models::{
    CensusModel, SHIPPED_CENSUS_MODELS, shipped_catalog::shipped_catalog,
    shipped_census_models_for_env_filter, shipped_model_filter, single_census_model,
};
use crate::json_float::non_finite_floats;

/// How many field paths one model prints before the row is truncated.
const PRINTED_PATH_LIMIT: usize = 12;

/// One payload's verdict.
struct Verdict {
    /// Bare non-finite floats a JSON serializer would still lose.
    bare: Vec<String>,
    /// Bytes the sealed payload occupies.
    bytes: usize,
    /// Whether the payload carries a value that only the string encoding can
    /// express. This is the positive control: a census that never sees one is
    /// not exercising the encoding at all.
    carries_encoded_non_finite: bool,
    /// Why the round trip failed, if it did.
    failure: Option<String>,
}

fn inspect<T>(label: &str, value: &T) -> Verdict
where
    T: Serialize + DeserializeOwned,
{
    let bare = match non_finite_floats(label, value) {
        Ok(found) => found.iter().map(ToString::to_string).collect(),
        Err(error) => {
            return Verdict {
                bare: Vec::new(),
                bytes: 0,
                carries_encoded_non_finite: false,
                failure: Some(format!("{label} could not be scanned: {error}")),
            };
        }
    };

    let sealed = match serde_json::to_string(value) {
        Ok(sealed) => sealed,
        Err(error) => {
            return Verdict {
                bare,
                bytes: 0,
                carries_encoded_non_finite: false,
                failure: Some(format!("{label} could not be sealed: {error}")),
            };
        }
    };
    let carries_encoded_non_finite = sealed.contains(r#":"inf""#)
        || sealed.contains(r#":"-inf""#)
        || sealed.contains(r#":"nan""#)
        || sealed.contains(r#""inf","#)
        || sealed.contains(r#""-inf","#)
        || sealed.contains(r#""nan","#);
    let bytes = sealed.len();

    let failure = match serde_json::from_str::<T>(&sealed) {
        Err(error) => Some(format!("{label} did not decode: {error}")),
        Ok(decoded) => match serde_json::to_string(&decoded) {
            Err(error) => Some(format!("{label} did not re-seal: {error}")),
            Ok(resealed) if resealed == sealed => None,
            Ok(resealed) => Some(format!(
                "{label} changed across the seal at byte {}: sealed {}, decoded {}",
                first_difference(&sealed, &resealed),
                window(&sealed, first_difference(&sealed, &resealed)),
                window(&resealed, first_difference(&sealed, &resealed)),
            )),
        },
    };

    Verdict {
        bare,
        bytes,
        carries_encoded_non_finite,
        failure,
    }
}

fn first_difference(left: &str, right: &str) -> usize {
    left.bytes()
        .zip(right.bytes())
        .position(|(left, right)| left != right)
        .unwrap_or_else(|| left.len().min(right.len()))
}

fn window(text: &str, at: usize) -> String {
    let start = text
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|index| *index <= at.saturating_sub(40))
        .last()
        .unwrap_or(0);
    let end = text
        .char_indices()
        .map(|(index, _)| index)
        .find(|index| *index >= at + 40)
        .unwrap_or(text.len());
    format!("…{}…", &text[start..end])
}

/// The census. Prints one row per module, then refuses if any payload carries
/// a bare non-finite float or fails to survive its own seal.
///
/// # Run it one model per process
///
/// ```text
/// RSPICE_NATIVE_SHIPPED_MODEL_FILTER=juncap200 cargo test -p rspice-veriloga
///     --release --features native --lib -- --ignored --nocapture
///     every_shipped_model_survives_the_json_the_browser_worker_is_handed
/// ```
///
/// Local filters select published module names, which can cover multiple
/// revisions. A full run uses the catalog's unique aliases and checks them
/// in separate processes. This bounds front-end memory use and preserves
/// the ban on user-selected subsets in CI.
#[test]
#[ignore = "release qualification: front-end compiles the shipped catalog"]
fn every_shipped_model_survives_the_json_the_browser_worker_is_handed() {
    if let Some(filter) = shipped_model_filter() {
        let bytes = check_round_trips(&filter, shipped_census_models_for_env_filter());
        assert!(bytes > 0, "empty JSON census for {filter}");
    } else {
        check_full_catalog_in_children();
    }
}

fn check_full_catalog_in_children() {
    let exe = std::env::current_exe().unwrap();
    let mut completed = std::collections::BTreeSet::new();
    let mut sealed = 0usize;
    for case in shipped_catalog() {
        let output = std::process::Command::new(&exe)
            .args([
                "--ignored",
                "--nocapture",
                "--exact",
                "native::json_float_census::json_round_trip_child",
            ])
            .env("RSPICE_JSON_CENSUS_ALIAS", case.name)
            .output()
            .expect("start JSON census child");
        let report = String::from_utf8_lossy(&output.stderr);
        eprint!("{report}");
        assert!(
            output.status.success(),
            "{} failed: {}",
            case.name,
            String::from_utf8_lossy(&output.stdout)
        );
        let marker = format!("JSON_CENSUS_PASS {} ", case.name);
        let mut rows = report.lines().filter_map(|line| line.strip_prefix(&marker));
        sealed += rows
            .next()
            .expect("missing child receipt")
            .parse::<usize>()
            .unwrap();
        assert!(
            rows.next().is_none() && completed.insert(case.name),
            "duplicate child receipt"
        );
    }
    assert_eq!(completed.len(), SHIPPED_CENSUS_MODELS);
    assert!(
        sealed > 1_000_000_000,
        "the census sealed only {sealed} bytes"
    );
    eprintln!(
        "JSON census: {} distinct models, {sealed} bytes",
        completed.len()
    );
}

#[test]
#[ignore = "subprocess-only: one unique manifest alias per JSON census child"]
fn json_round_trip_child() {
    let alias = std::env::var("RSPICE_JSON_CENSUS_ALIAS").expect("parent-selected fixture");
    let bytes = check_round_trips(&alias, [single_census_model(&alias)]);
    eprintln!("JSON_CENSUS_PASS {alias} {bytes}");
}

fn check_round_trips(filter: &str, selected: impl IntoIterator<Item = CensusModel>) -> usize {
    let mut models = 0_usize;
    let mut carrying_non_finite = 0_usize;
    let mut bare_total = 0_usize;
    let mut sealed_bytes = 0_usize;
    let mut failures = Vec::new();
    let mut compile_seconds = 0.0;

    for shipped in selected {
        models += 1;
        compile_seconds += shipped.compile_seconds;

        let model = inspect("model", &shipped.model);
        let canonical_ir = inspect("canonical_ir", &shipped.canonical_ir);

        let bare: Vec<&String> = model.bare.iter().chain(canonical_ir.bare.iter()).collect();
        bare_total += bare.len();
        sealed_bytes += model.bytes + canonical_ir.bytes;
        if model.carries_encoded_non_finite || canonical_ir.carries_encoded_non_finite {
            carrying_non_finite += 1;
        }

        eprintln!(
            "json-float-census model={} bare={} encoded_non_finite={} model_bytes={} ir_bytes={} \
             compile_seconds={:.2} from_cache={}",
            shipped.name,
            bare.len(),
            model.carries_encoded_non_finite || canonical_ir.carries_encoded_non_finite,
            model.bytes,
            canonical_ir.bytes,
            shipped.compile_seconds,
            shipped.from_cache,
        );
        for path in bare.iter().take(PRINTED_PATH_LIMIT) {
            eprintln!("json-float-census   bare model={} {}", shipped.name, path);
        }
        if let Some(remaining) = bare.len().checked_sub(PRINTED_PATH_LIMIT)
            && remaining > 0
        {
            eprintln!(
                "json-float-census   bare model={} … and {remaining} more",
                shipped.name
            );
        }

        if !bare.is_empty() {
            failures.push(format!(
                "{} carries {} bare non-finite float(s): {}",
                shipped.name,
                bare.len(),
                bare.iter()
                    .take(PRINTED_PATH_LIMIT)
                    .map(|path| path.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
        }
        for failure in [model.failure, canonical_ir.failure].into_iter().flatten() {
            failures.push(format!("{}: {failure}", shipped.name));
        }
    }

    eprintln!(
        "json-float-census filter={} models={models} carrying_non_finite={carrying_non_finite} \
         bare_total={bare_total} sealed_bytes={sealed_bytes} failures={} \
         compile_seconds={compile_seconds:.2}",
        filter,
        failures.len()
    );

    assert!(models > 0, "{filter} matched no shipped module");
    assert!(sealed_bytes > 0, "{filter} sealed no bytes");
    assert!(
        failures.is_empty(),
        "{} shipped payload(s) do not survive the seal:\n{}",
        failures.len(),
        failures.join("\n")
    );
    sealed_bytes
}
