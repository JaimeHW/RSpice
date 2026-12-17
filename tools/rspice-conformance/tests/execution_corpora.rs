//! Integration gate for the ISCAS85 and Paranoia corpora.
//!
//! One test per corpus. Each runs every discovered deck, judges it against
//! `execution-manifest.tsv`, and fails on any deck that does not meet its
//! contract — in either direction. A deck that regresses fails; a deck whose
//! manifest entry has gone stale because the gap closed fails too, which is
//! what stops the manifest becoming a permanent excuse list.
//!
//! Executable decks may carry checked-in ngspice `.oracle.out` files. When
//! one is present, the runner compares the requested analysis numerically in
//! addition to enforcing the execution contract.
//!
//! # Cost
//!
//! Decks the manifest marks `!extended` are skipped by default: the
//! parasitic-annotated ISCAS85 circuits reach ~90k netlist lines and run for
//! minutes each, which does not belong in a per-commit gate. Set
//! `RSPICE_EXECUTION_EXTENDED=1` to run the whole corpus.

use rspice_conformance::suites::execution::{
    ExecutionConfig, ExecutionCorpus, ExecutionResult, ExecutionRunner, ExecutionStatistics,
    ORACLE_ABSOLUTE_TOLERANCE, ORACLE_RELATIVE_TOLERANCE,
};
use rspice_conformance::suites::perturb::{self, BlindCase};
use std::path::PathBuf;

#[test]
fn iscas85_corpus_meets_its_execution_contracts() {
    run_corpus(ExecutionCorpus::Iscas85);
}

#[test]
fn paranoia_corpus_meets_its_execution_contracts() {
    run_corpus(ExecutionCorpus::Paranoia);
}

/// Run only the paranoia decks named in `RSPICE_PROBE_DECK` (`;`-separated
/// corpus-relative keys) and require each to meet its contract. Inert when
/// the variable is unset; with it, one deck answers in seconds instead of
/// the whole corpus run.
#[test]
fn paranoia_decks_named_by_env_meet_their_contracts() {
    let Ok(keys) = std::env::var("RSPICE_PROBE_DECK") else {
        println!("RSPICE_PROBE_DECK is unset; no deck probed");
        return;
    };
    let runner = ExecutionRunner::new(ExecutionCorpus::Paranoia, &tests_dir(), config());
    let mut failures = Vec::new();
    for key in keys.split(';').map(str::trim).filter(|key| !key.is_empty()) {
        let result = runner.run_deck(key);
        eprintln!(
            "{} {key}: {}",
            if result.passed { "ok" } else { "FAILED" },
            result.outcome.summary()
        );
        if !result.passed {
            failures.push(key.to_owned());
        }
    }
    assert!(
        failures.is_empty(),
        "probed decks did not meet their contract: {}",
        failures.join(", ")
    );
}

/// Actual producer/consumer qualification is opt-in; ordinary tests only read
/// checked-in references and never invoke an external simulator.
#[test]
#[ignore = "requires RSPICE_NGSPICE_EXE pointing to an explicitly selected console binary"]
fn analysis_oracle_capture_matches_independent_linear_circuits() {
    use rspice_conformance::suites::execution::capture_ngspice_oracles;
    let executable = PathBuf::from(
        std::env::var_os("RSPICE_NGSPICE_EXE").expect("RSPICE_NGSPICE_EXE is required"),
    );
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("paranoia");
    std::fs::create_dir(&root).unwrap();
    for (name, source, expected_analyses) in [
        (
            "dc.sp",
            "two independent DC analyses\nV1 in 0 1\nV2 out 0 10\nR1 in out 1k\n.dc v1 0 1 1\n.dc v2 10 11 1\n.end\n",
            2,
        ),
        (
            "linear.sp",
            "linear circuit analyses\nVIN in 0 DC 1 AC 1\nR1 in out 1k\nC1 out 0 1n\n.op\n.ac lin 3 1k 3k\n.ac dec 2 10k 100k\n.tran 1u 10u\n.print ac im(VIN) idb(VIN) ip(VIN) vp(out)\n.print tran v(out)\n.end\n",
            4,
        ),
        (
            "noise.sp",
            "thermal noise\nVIN in 0 DC 0 AC 1\nR1 in out 1k\nR2 out 0 1k\n.noise v(out) VIN lin 2 100 1000\n.print noise onoise_spectrum\n.end\n",
            1,
        ),
    ] {
        let path = root.join(name);
        std::fs::write(&path, source).unwrap();
        let capture = capture_ngspice_oracles(
            ExecutionCorpus::Paranoia,
            temporary.path(),
            &executable,
            Some(name),
            30_000,
            true,
        )
        .unwrap();
        assert_eq!(capture.written, 1, "{capture:?}");
        assert_eq!(capture.failed(), 0, "{capture:?}");
        let content = std::fs::read_to_string(path.with_extension("oracle.out")).unwrap();
        assert!(content.starts_with("# RSPICE-NGSPICE-ORACLE 2\n"));
        assert_eq!(
            content
                .lines()
                .filter(|line| line.starts_with("# analysis: "))
                .count(),
            expected_analyses
        );
        let runner = ExecutionRunner::new(
            ExecutionCorpus::Paranoia,
            temporary.path(),
            ExecutionConfig::default(),
        );
        let result = runner.run_deck(name);
        assert!(result.passed, "{name}: {}", result.outcome.summary());
        assert!(result.oracle_compared, "{name}");
        assert_eq!(result.analyses.len(), expected_analyses, "{name}");
        eprintln!("qualified {name}: {expected_analyses} independently captured analyses");
        if name == "dc.sp" {
            let mut lines: Vec<String> = content.lines().map(str::to_owned).collect();
            let row = lines
                .iter_mut()
                .find(|line| line.starts_with("0 "))
                .unwrap();
            let mut fields: Vec<_> = row.split_whitespace().collect();
            *fields.last_mut().unwrap() = "999";
            *row = fields.join(" ");
            std::fs::write(path.with_extension("oracle.out"), lines.join("\n")).unwrap();
            let corrupted = runner.run_deck(name);
            assert!(!corrupted.passed, "a changed numerical output must fail");
            assert!(corrupted.oracle_compared);
            let prior = std::fs::read(path.with_extension("oracle.out")).unwrap();
            std::fs::write(&path, "invalid recapture\n.tran bogus invalid\n.end\n").unwrap();
            let refused = capture_ngspice_oracles(
                ExecutionCorpus::Paranoia,
                temporary.path(),
                &executable,
                Some(name),
                30_000,
                true,
            )
            .unwrap();
            assert_eq!(refused.failed(), 1, "{refused:?}");
            assert_eq!(refused.written, 0);
            assert_eq!(
                std::fs::read(path.with_extension("oracle.out")).unwrap(),
                prior,
                "a failed recapture must preserve the prior reference"
            );
        }
    }
}

fn run_corpus(corpus: ExecutionCorpus) {
    let runner = ExecutionRunner::new(corpus, &tests_dir(), config());

    let decks = runner.discover();
    assert!(
        !decks.is_empty(),
        "{} corpus is empty at {} — the vendored corpus is missing, and an \
         empty suite passes vacuously",
        corpus.label(),
        runner.root().display()
    );

    // A manifest row with no deck behind it keeps asserting something about a
    // file that is gone, which is how a re-vendoring silently drops coverage.
    let orphans = runner.orphaned_manifest_entries();
    assert!(
        orphans.is_empty(),
        "{} manifest names decks that do not exist: {}",
        corpus.label(),
        orphans.join(", ")
    );

    let results = runner.run_corpus();
    if !config().skip_extended {
        assert!(
            results.iter().map(|row| &row.name).eq(&decks),
            "{} extended run did not cover precisely the discovered decks",
            corpus.label()
        );
    }
    let stats = ExecutionStatistics::collect(&results);
    report(corpus, &stats, &results, decks.len());

    // A perturbed run answers one question instead of the contracts: did
    // every deck compared with its ngspice oracle fail once RSpice's values
    // moved? A deck without an oracle compares no number to move.
    if let Some(perturbation) = perturb::active() {
        assert_no_blind_decks(corpus, perturbation, &results);
    } else {
        assert_every_contract_met(corpus, &stats, &results);
    }
}

/// Every deck compared with its oracle failed under `perturbation`.
fn assert_no_blind_decks(
    corpus: ExecutionCorpus,
    perturbation: perturb::Perturbation,
    results: &[ExecutionResult],
) {
    let checked: Vec<&ExecutionResult> = results
        .iter()
        .filter(|result| result.oracle_compared)
        .collect();
    if checked.is_empty() {
        // ISCAS85's decks are all `!extended`, so a default run has none.
        println!(
            "{}: no deck compared with an oracle; nothing to perturb",
            corpus.label()
        );
        return;
    }
    let blind: Vec<BlindCase> = checked
        .iter()
        .filter(|result| result.passed)
        .map(|result| {
            BlindCase::new(
                &result.name,
                format!(
                    "{}; oracle rel {ORACLE_RELATIVE_TOLERANCE:e} abs {ORACLE_ABSOLUTE_TOLERANCE:e}, or its gates",
                    result.contract.token()
                ),
            )
        })
        .collect();
    perturb::assert_no_blind_cases(corpus.label(), perturbation, checked.len(), &blind);
}

fn assert_every_contract_met(
    corpus: ExecutionCorpus,
    stats: &ExecutionStatistics,
    results: &[ExecutionResult],
) {
    let failures: Vec<&ExecutionResult> = results.iter().filter(|result| !result.passed).collect();
    assert!(
        failures.is_empty(),
        "{} corpus: {} of {} decks did not meet their contract\n{}",
        corpus.label(),
        failures.len(),
        stats.total,
        failures
            .iter()
            .map(|result| format!(
                "  {} [{}] expected {}, got {}",
                result.name,
                result.contract.token(),
                match &result.failure {
                    Some(rspice_conformance::suites::execution::ExecutionFailure::Unmet {
                        expected,
                    })
                    | Some(
                        rspice_conformance::suites::execution::ExecutionFailure::ContractStale {
                            expected,
                        },
                    ) => *expected,
                    None => "unreachable",
                },
                result.outcome.summary()
            ))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

fn config() -> ExecutionConfig {
    let defaults = ExecutionConfig::default();
    ExecutionConfig {
        skip_extended: !matches!(
            std::env::var("RSPICE_EXECUTION_EXTENDED").as_deref(),
            Ok("1")
        ),
        verbose: matches!(
            std::env::var("RSPICE_EXECUTION_VERBOSE").as_deref(),
            Ok("1")
        ),
        // Overridable because the budget is the only knob that separates
        // "slow" from "hung" on these corpora, and the right value depends on
        // the machine running them. Lowering it is also how a deck's cost
        // tier gets measured before it is written into the manifest.
        max_time_per_deck_ms: std::env::var("RSPICE_EXECUTION_DECK_TIMEOUT_MS")
            .ok()
            .and_then(|raw| raw.parse().ok())
            .unwrap_or(defaults.max_time_per_deck_ms),
    }
}

fn report(
    corpus: ExecutionCorpus,
    stats: &ExecutionStatistics,
    results: &[ExecutionResult],
    discovered: usize,
) {
    // The skipped count is printed even when it is zero. ISCAS85 is entirely
    // `!extended`, so a routine run reports no decks at all — and a bare
    // "0 decks" reads as a missing corpus rather than a deliberately deferred
    // one. Saying what was skipped, and how to run it, is the difference
    // between a suite that looks broken and one that looks bounded.
    let skipped = discovered.saturating_sub(stats.total);
    println!(
        "\n{} — {discovered} decks discovered, {} run ({skipped} deferred as extended), \
         {} completed, {} numerically compared, {} known-unsupported, {} adjudicated-refusal, {} include fragments, \
         {:.1}% meeting contract in {:.1}s",
        corpus.label(),
        stats.total,
        stats.completed,
        stats.oracle_compared,
        stats.expected_unsupported,
        stats.expected_refusal,
        stats.library_fragments,
        stats.pass_rate(),
        stats.total_time_ms as f64 / 1000.0,
    );
    if skipped > 0 {
        println!(
            "  set RSPICE_EXECUTION_EXTENDED=1 to run the deferred decks \
             (raise RSPICE_EXECUTION_DECK_TIMEOUT_MS with it)"
        );
    }

    // The slowest decks are the ones that decide whether this corpus can stay
    // in a per-commit gate, so they are worth printing even on a green run.
    let mut by_duration: Vec<&ExecutionResult> = results.iter().collect();
    by_duration.sort_by_key(|result| std::cmp::Reverse(result.duration_ms));
    for result in by_duration.iter().take(5) {
        println!("  {:>8} ms  {}", result.duration_ms, result.name);
    }
}

/// The workspace `tests/` root, where corpora are vendored.
fn tests_dir() -> PathBuf {
    PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"))
        .parent() // tools/
        .and_then(|path| path.parent()) // workspace root
        .expect("workspace root")
        .join("tests")
}
