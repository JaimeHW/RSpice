//! Single-deck execution and contract adjudication.

use super::oracle_bundle::OracleReferences;
use super::*;
use crate::suites::ngspice::{TestRunner as NgspiceOracleRunner, TestRunnerConfig};
use rspice_core::SimulationError;
use rspice_core::analysis::FrequencyGridError;
use rspice_core::analysis::ac::try_ac_sweep_frequencies_with_abort;
use rspice_core::analysis::s_param;
use rspice_core::netlist::DcSweepSpec;

impl ExecutionRunner {
    /// Run every discovered deck, honouring the extended-cost gate.
    pub fn run_corpus(&self) -> Vec<ExecutionResult> {
        self.discover()
            .into_iter()
            .filter(|key| !(self.config.skip_extended && self.is_extended(key)))
            .map(|key| {
                let result = self.run_deck(&key);
                if self.config.verbose {
                    eprintln!(
                        "  {:<7} {key} ({} ms) — {}",
                        if result.passed { "ok" } else { "FAILED" },
                        result.duration_ms,
                        result.outcome.summary()
                    );
                }
                result
            })
            .collect()
    }

    /// Run one deck and judge it against its contract.
    pub fn run_deck(&self, key: &str) -> ExecutionResult {
        let start = Instant::now();
        let contract = self.contract_for(key);
        let (outcome, analyses, oracle_compared) = self.execute(key, start);
        let failure = adjudicate(contract, &outcome);

        ExecutionResult {
            name: key.to_string(),
            passed: failure.is_none(),
            contract,
            outcome,
            analyses,
            duration_ms: start.elapsed().as_millis(),
            oracle_compared,
            failure,
        }
    }

    /// Load, build, and run a deck, reporting how far it got.
    fn execute(&self, key: &str, start: Instant) -> (ExecutionOutcome, Vec<String>, bool) {
        let path = self.deck_path(key);

        let source = match std::fs::read_to_string(&path) {
            Ok(source) => source,
            Err(err) => {
                return (
                    rejected(format!("unreadable deck: {err}")),
                    Vec::new(),
                    false,
                );
            }
        };

        // Includes resolve relative to the deck, which is why both corpora
        // keep their upstream directory shape: ISCAS85 decks reach up two
        // levels for a shared technology file, and the paranoia decks sit
        // beside the model cards they include.
        let expanded = match Netlist::preprocess_includes(&source, &path) {
            Ok(expanded) => expanded,
            Err(err) => {
                return (
                    rejected(format!("include expansion: {err}")),
                    Vec::new(),
                    false,
                );
            }
        };

        let has_control_contract = path.with_extension("control.json").is_file();
        let has_control_oracle = path.with_extension("control.oracle.json").is_file();
        if self.is_control(key) || has_control_contract || has_control_oracle {
            if !self.is_control(key) || !has_control_contract || !has_control_oracle {
                return (
                    ExecutionOutcome::ReferenceMismatch {
                        diagnostic: "ordered control execution requires !control and both control contract/oracle sidecars".into(),
                    },
                    Vec::new(),
                    false,
                );
            }
            return self.execute_control(key, &path, &expanded, start);
        }

        // Parsed with `.control` blocks intact, deliberately. The parser
        // promotes the analysis and output commands out of the script, and
        // these corpora need that: ISCAS85's annotated decks carry no bare
        // `.tran` card at all — their only analysis request is a `tran`
        // inside an `if $?batchmode` guard — so stripping the block first
        // leaves a deck that appears to ask for nothing and would be scored
        // as vacuous coverage rather than run.
        let netlist = match Netlist::parse_with_path(&expanded, &path) {
            Ok(netlist) => netlist,
            Err(err) => {
                return (rejected(format!("parse: {err}")), Vec::new(), false);
            }
        };

        let analyses: Vec<String> = netlist.analyses.iter().map(describe).collect();

        // A deck that requests nothing has not been exercised, and reporting
        // it as a pass would be counting a file we never simulated. The
        // corpora do contain such files — include-only fragments that happen
        // to carry a deck extension — and they belong in the manifest under
        // `library_fragment` rather than in the pass column as coverage.
        if netlist.analyses.is_empty() {
            return (ExecutionOutcome::NoAnalysis, analyses, false);
        }

        let engine = self.engine();
        let abort = DeadlineAbort::new(start, self.config.max_time_per_deck_ms);
        let reference_path = path.with_extension("oracle.out");
        let references = if reference_path.is_file() {
            match std::fs::read_to_string(&reference_path)
                .map_err(|error| format!("cannot read oracle: {error}"))
                .and_then(|content| OracleReferences::parse(&content, &expanded, &netlist.analyses))
            {
                Ok(references) => Some(references),
                Err(diagnostic) => {
                    return (
                        ExecutionOutcome::ReferenceMismatch { diagnostic },
                        analyses,
                        false,
                    );
                }
            }
        } else {
            None
        };
        let mut oracle_compared = false;

        // A measures gate is declared in two places on purpose: the manifest
        // marker says the deck is judged that way, the sidecar says on what.
        // Either alone is a mistake — an undeclared sidecar would silently
        // replace a pointwise gate, and a marker without gates would judge
        // nothing — so both halves have to agree before anything runs.
        let measures = self.is_measures(key);
        let measured_traces = self.measured_traces(key).to_vec();
        let has_gates_sidecar = path.with_extension("gates.tsv").is_file();
        if (measures || !measured_traces.is_empty()) != has_gates_sidecar {
            let diagnostic = if measures {
                "manifest marks the deck !measures but no <deck>.gates.tsv sidecar declares the gates"
            } else {
                "a <deck>.gates.tsv sidecar is present but the manifest does not mark the deck !measures"
            };
            return (
                ExecutionOutcome::ReferenceMismatch {
                    diagnostic: diagnostic.to_string(),
                },
                analyses,
                false,
            );
        }

        // A tolerance the deck states was derived from the deck, so it is
        // applied exactly; the corpus-wide default keeps the comparator's
        // waveform-scale floors and timing allowances.
        let stated_tolerance = self.oracle_tolerance(key);
        let (relative_tolerance, absolute_tolerance) =
            stated_tolerance.unwrap_or((ORACLE_RELATIVE_TOLERANCE, ORACLE_ABSOLUTE_TOLERANCE));
        for (analysis, label) in netlist.analyses.iter().zip(&analyses) {
            let oracle = match references
                .as_ref()
                .map(|references| references.for_analysis(analysis))
                .transpose()
            {
                Ok(content) => content.flatten().map(|content| {
                    let config = TestRunnerConfig {
                        relative_tolerance,
                        absolute_tolerance,
                        max_mismatches: 10,
                        exact_tolerance: stated_tolerance.is_some(),
                        ..TestRunnerConfig::default()
                    };
                    NgspiceOracleRunner::new_checked_in_oracle(&self.root, config)
                        .with_checked_in_reference_content(&path, content)
                }),
                Err(diagnostic) => {
                    return (
                        ExecutionOutcome::ReferenceMismatch { diagnostic },
                        analyses,
                        false,
                    );
                }
            };
            let (analysis_outcome, compared) = self.run_analysis(
                &engine,
                &netlist,
                &path,
                analysis,
                &abort,
                oracle.as_ref(),
                measures,
                &measured_traces,
            );
            oracle_compared |= compared;
            match analysis_outcome {
                AnalysisOutcome::Completed => {}
                AnalysisOutcome::Refused(diagnostic) => {
                    return (
                        ExecutionOutcome::Refused {
                            analysis: label.clone(),
                            diagnostic,
                        },
                        analyses,
                        oracle_compared,
                    );
                }
                AnalysisOutcome::TimedOut => {
                    return (
                        ExecutionOutcome::TimedOut {
                            analysis: label.clone(),
                        },
                        analyses,
                        oracle_compared,
                    );
                }
                AnalysisOutcome::NotExecuted => {
                    return (
                        ExecutionOutcome::Unsupported {
                            directive: label.clone(),
                        },
                        analyses,
                        oracle_compared,
                    );
                }
                AnalysisOutcome::ReferenceMismatch(diagnostic) => {
                    return (
                        ExecutionOutcome::ReferenceMismatch { diagnostic },
                        analyses,
                        oracle_compared,
                    );
                }
            }
        }

        (ExecutionOutcome::Completed, analyses, oracle_compared)
    }

    /// Execute one analysis directive.
    ///
    /// The set covered here is the set these corpora actually request in
    /// bulk. Anything else reports [`AnalysisOutcome::NotExecuted`] and
    /// surfaces as a named unsupported directive, which is the honest
    /// outcome: silently skipping a directive would let a deck count as
    /// passing coverage it never received.
    #[allow(clippy::too_many_arguments)]
    fn run_analysis(
        &self,
        engine: &Engine,
        netlist: &Netlist,
        deck_path: &Path,
        analysis: &AnalysisCommand,
        abort: &DeadlineAbort,
        oracle: Option<&NgspiceOracleRunner>,
        measures: bool,
        measured_traces: &[String],
    ) -> (AnalysisOutcome, bool) {
        match analysis {
            AnalysisCommand::Op => match engine.run_dc_op_with_abort(netlist, abort) {
                Ok(result)
                    if finite(result.node_voltages.iter().chain(&result.branch_currents)) =>
                {
                    oracle.map_or((AnalysisOutcome::Completed, false), |oracle| {
                        compare_oracle(oracle.compare_dc_op_reference(deck_path, &result))
                    })
                }
                Ok(_) => (
                    AnalysisOutcome::Refused("non-finite values in results".to_string()),
                    false,
                ),
                Err(error) => (classify(Err(error)), false),
            },
            AnalysisCommand::Dc { .. } => {
                match execute_dc_sweep(engine, netlist, analysis, abort) {
                    Ok(points)
                        if points.iter().all(|(sweep, result)| {
                            sweep.is_finite()
                                && finite(
                                    result.node_voltages.iter().chain(&result.branch_currents),
                                )
                        }) =>
                    {
                        oracle.map_or((AnalysisOutcome::Completed, false), |oracle| {
                            compare_oracle(
                                oracle.compare_dc_sweep_reference(deck_path, netlist, &points),
                            )
                        })
                    }
                    Ok(_) => (
                        AnalysisOutcome::Refused("non-finite values in results".to_string()),
                        false,
                    ),
                    Err(error) => (classify(Err(error)), false),
                }
            }
            AnalysisCommand::Ac {
                variation,
                points,
                start_freq,
                stop_freq,
            } => {
                let frequencies = match checked_frequency_sweep(
                    *variation,
                    *points,
                    *start_freq,
                    *stop_freq,
                    abort,
                ) {
                    Ok(frequencies) => frequencies,
                    Err(outcome) => return (outcome, false),
                };
                match engine.run_ac_with_abort(netlist, &frequencies, abort) {
                    Ok(results)
                        if results.iter().all(|point| {
                            point.frequency.is_finite()
                                && point
                                    .voltages
                                    .iter()
                                    .chain(&point.currents)
                                    .all(|value| value.re.is_finite() && value.im.is_finite())
                        }) =>
                    {
                        oracle.map_or((AnalysisOutcome::Completed, false), |oracle| {
                            compare_oracle(
                                oracle.compare_ac_reference(deck_path, netlist, &results),
                            )
                        })
                    }
                    Ok(_) => (
                        AnalysisOutcome::Refused("non-finite values in results".to_string()),
                        false,
                    ),
                    Err(error) => (classify(Err(error)), false),
                }
            }
            AnalysisCommand::Sp {
                variation,
                points,
                start_freq,
                stop_freq,
                ..
            } => {
                let frequencies = match checked_frequency_sweep(
                    *variation,
                    *points,
                    *start_freq,
                    *stop_freq,
                    abort,
                ) {
                    Ok(frequencies) => frequencies,
                    Err(outcome) => return (outcome, false),
                };
                let ports = match s_param::collect_ports(netlist) {
                    Ok(ports) => ports,
                    Err(error) => {
                        return (AnalysisOutcome::Refused(error.to_string()), false);
                    }
                };
                match s_param::extract_s_matrix_with_abort(
                    netlist,
                    &ports,
                    &frequencies,
                    |driven| {
                        engine
                            .run_ac_with_abort(driven, &frequencies, abort)
                            .map_err(|error| error.to_string())
                    },
                    abort,
                ) {
                    Ok(parameters)
                        if parameters
                            .iter()
                            .flatten()
                            .flatten()
                            .all(|value| value.re.is_finite() && value.im.is_finite()) =>
                    {
                        oracle.map_or((AnalysisOutcome::Completed, false), |oracle| {
                            compare_oracle(oracle.compare_s_parameter_reference(
                                deck_path,
                                &frequencies,
                                &parameters,
                            ))
                        })
                    }
                    Ok(_) => (
                        AnalysisOutcome::Refused("non-finite values in results".to_string()),
                        false,
                    ),
                    Err(_) if abort.is_aborted() => (AnalysisOutcome::TimedOut, false),
                    Err(error) => (AnalysisOutcome::Refused(error.to_string()), false),
                }
            }
            AnalysisCommand::Tran {
                step,
                stop,
                max_step,
                uic,
                ..
            } => {
                let ceiling = max_step.unwrap_or_else(|| default_max_step(*step, *stop));
                // Measure gates are grid-stable engineering quantities and
                // are compared free-running, as the ngspice suite runs its
                // `measures` decks; only the pointwise comparison replays the
                // reference grid. An INTERP reference was printed on the TSTEP
                // grid, not where ngspice stepped, so it is compared
                // free-running too: replaying it would force one TSTEP step
                // out of the initial state. A deck that gates only some
                // traces on measures replays the grid too: its other traces
                // are compared point for point, and the gated ones are read
                // from the same run.
                let interpolated_reference = netlist.options.interp.unwrap_or(false);
                let locked_time_grid = match oracle
                    .filter(|_| !measures && !interpolated_reference)
                    .map(|oracle| oracle.transient_reference_grid(deck_path))
                    .transpose()
                {
                    Ok(grid) => grid.flatten(),
                    Err(error) => return (AnalysisOutcome::ReferenceMismatch(error), true),
                };
                let transient_engine = Engine::new(Self::transient_config(locked_time_grid));
                match transient_engine.run_tran_with_startup_mode_and_abort(
                    netlist,
                    *stop,
                    ceiling,
                    rspice_core::engine::TransientStartupMode::from_uic(*uic),
                    abort,
                ) {
                    Ok(result)
                        if finite(result.time.iter())
                            && result
                                .voltages
                                .iter()
                                .chain(&result.branch_currents)
                                .all(|waveform| finite(waveform.iter())) =>
                    {
                        oracle.map_or((AnalysisOutcome::Completed, false), |oracle| {
                            compare_oracle(if measures {
                                oracle.compare_transient_measures(deck_path, &result)
                            } else if measured_traces.is_empty() {
                                oracle.compare_transient_reference(deck_path, netlist, &result)
                            } else {
                                oracle.compare_transient_traces(
                                    deck_path,
                                    netlist,
                                    &result,
                                    measured_traces,
                                )
                            })
                        })
                    }
                    Ok(_) => (
                        AnalysisOutcome::Refused("non-finite values in results".to_string()),
                        false,
                    ),
                    Err(error) => (classify(Err(error)), false),
                }
            }
            AnalysisCommand::Noise {
                output_node,
                reference_node,
                input_source,
                variation,
                points,
                start_freq,
                stop_freq,
            } => {
                let frequencies = match checked_frequency_sweep(
                    *variation,
                    *points,
                    *start_freq,
                    *stop_freq,
                    abort,
                ) {
                    Ok(frequencies) => frequencies,
                    Err(outcome) => return (outcome, false),
                };
                match engine.run_noise_named_with_input_source_and_abort(
                    netlist,
                    output_node,
                    reference_node.as_deref(),
                    input_source,
                    &frequencies,
                    engine.config().temperature,
                    abort,
                ) {
                    Ok(results)
                        if results.iter().all(|point| {
                            point.frequency.is_finite() && point.output_noise_density.is_finite()
                        }) =>
                    {
                        oracle.map_or((AnalysisOutcome::Completed, false), |oracle| {
                            compare_oracle(oracle.compare_noise_reference(deck_path, &results))
                        })
                    }
                    Ok(_) => (
                        AnalysisOutcome::Refused("non-finite values in results".to_string()),
                        false,
                    ),
                    Err(error) => (classify(Err(error)), false),
                }
            }
            // Not analyses. `.temp` sets the temperature list the other
            // directives run at, and `.four` post-processes a transient that
            // has already run. Both arrive in `analyses` because that is
            // where the parser files directives, but treating them as
            // unexecutable would report a deck as gap-blocked over a setting
            // the engine already honoured.
            AnalysisCommand::Temp { .. } | AnalysisCommand::Four { .. } => {
                (AnalysisOutcome::Completed, false)
            }
            _ => (AnalysisOutcome::NotExecuted, false),
        }
    }
}

/// Outcome of a single analysis directive.
enum AnalysisOutcome {
    Completed,
    Refused(String),
    TimedOut,
    NotExecuted,
    ReferenceMismatch(String),
}

fn compare_oracle(
    comparison: Result<Vec<crate::suites::ngspice::ValueMismatch>, String>,
) -> (AnalysisOutcome, bool) {
    match comparison {
        Ok(mismatches) if mismatches.is_empty() => (AnalysisOutcome::Completed, true),
        Ok(mismatches) => {
            let diagnostic = mismatches
                .iter()
                .take(3)
                .map(|mismatch| {
                    if mismatch.expected.is_finite() && mismatch.actual.is_finite() {
                        format!(
                            "{} at {:.6e}: expected {:.6e}, got {:.6e}",
                            mismatch.node, mismatch.x_value, mismatch.expected, mismatch.actual
                        )
                    } else {
                        format!("{} at {:.6e}", mismatch.node, mismatch.x_value)
                    }
                })
                .collect::<Vec<_>>()
                .join("; ");
            (AnalysisOutcome::ReferenceMismatch(diagnostic), true)
        }
        Err(error) => (AnalysisOutcome::ReferenceMismatch(error), true),
    }
}

/// Map an engine result onto an outcome.
///
/// `Ok(false)` — a completed run carrying non-finite values — is treated as a
/// refusal rather than a completion. A NaN that propagates into results is
/// the failure mode this corpus exists to catch, and calling it success
/// because no error was returned would make the whole suite vacuous.
fn classify(result: Result<bool, SimulationError>) -> AnalysisOutcome {
    match result {
        Ok(true) => AnalysisOutcome::Completed,
        Ok(false) => AnalysisOutcome::Refused("non-finite values in results".to_string()),
        Err(SimulationError::Aborted) => AnalysisOutcome::TimedOut,
        Err(err) => AnalysisOutcome::Refused(err.to_string()),
    }
}

fn checked_frequency_sweep(
    variation: rspice_core::netlist::FreqVariation,
    points: usize,
    start: f64,
    stop: f64,
    abort: &DeadlineAbort,
) -> Result<Vec<f64>, AnalysisOutcome> {
    try_ac_sweep_frequencies_with_abort(variation, points, start, stop, abort).map_err(|error| {
        match error {
            FrequencyGridError::Aborted => AnalysisOutcome::TimedOut,
            _ => AnalysisOutcome::Refused(format!("invalid frequency sweep: {error}")),
        }
    })
}

fn finite<'a>(mut values: impl Iterator<Item = &'a f64>) -> bool {
    values.all(|value| value.is_finite())
}

/// Preserve both authored sweep specifications, including LIST ordering and
/// logarithmic spacing, before projecting the public results for comparison.
fn execute_dc_sweep(
    engine: &Engine,
    netlist: &Netlist,
    analysis: &AnalysisCommand,
    abort: &DeadlineAbort,
) -> Result<Vec<(f64, rspice_core::SimulationResult)>, SimulationError> {
    let AnalysisCommand::Dc {
        source,
        start,
        stop,
        step,
        mode,
        sweep2,
        further_sweeps,
        restart,
    } = analysis
    else {
        return Err(SimulationError::Circuit(
            "DC execution requires a DC analysis command".to_string(),
        ));
    };
    let primary = DcSweepSpec {
        start: *start,
        stop: *stop,
        step: *step,
        mode: mode.clone(),
        restart: *restart,
    };
    let outer = rspice_core::netlist::DcSecondSweep::nested(sweep2.as_ref(), further_sweeps);
    engine
        .run_nested_dc_sweep_spec_with_report_and_abort(netlist, source, &primary, &outer, abort)
        .map(|points| {
            points
                .into_iter()
                .map(|point| (point.sweep_value, point.result))
                .collect()
        })
}

/// ngspice's default ceiling when a deck gives no `tmax`.
fn default_max_step(step: f64, stop: f64) -> f64 {
    let candidate = if step > 0.0 { step } else { stop / 50.0 };
    candidate.min(stop / 50.0).max(f64::MIN_POSITIVE)
}

fn rejected(diagnostic: String) -> ExecutionOutcome {
    ExecutionOutcome::Rejected { diagnostic }
}

/// Judge an outcome against its contract.
fn adjudicate(contract: ExecutionContract, outcome: &ExecutionOutcome) -> Option<ExecutionFailure> {
    match contract {
        ExecutionContract::Executes => match outcome {
            ExecutionOutcome::Completed => None,
            _ => Some(ExecutionFailure::Unmet {
                expected: "every requested analysis completes with finite results",
            }),
        },
        ExecutionContract::ExpectedUnsupported => match outcome {
            // A rejection or a named unsupported directive is the deck
            // failing the way the manifest says it fails.
            ExecutionOutcome::Rejected { .. } | ExecutionOutcome::Unsupported { .. } => None,
            // Completing is the interesting failure: the gap closed.
            ExecutionOutcome::Completed => Some(ExecutionFailure::ContractStale {
                expected: "deck to fail on an unimplemented feature, but it ran to completion",
            }),
            // A refusal or timeout is a *different* failure from the one
            // recorded, so the entry no longer describes what happens.
            _ => Some(ExecutionFailure::ContractStale {
                expected: "deck to fail on an unimplemented feature, not to refuse numerically",
            }),
        },
        ExecutionContract::ExpectedRefusal => match outcome {
            ExecutionOutcome::Refused { .. } => None,
            ExecutionOutcome::Completed => Some(ExecutionFailure::ContractStale {
                expected: "a clean numerical refusal, but the deck completed",
            }),
            _ => Some(ExecutionFailure::Unmet {
                expected: "a clean numerical refusal",
            }),
        },
        ExecutionContract::LibraryFragment => match outcome {
            ExecutionOutcome::NoAnalysis => None,
            _ => Some(ExecutionFailure::ContractStale {
                expected: "an include fragment that parses and requests nothing",
            }),
        },
    }
}

/// A stable label for an analysis directive.
fn describe(analysis: &AnalysisCommand) -> String {
    match analysis {
        AnalysisCommand::Op => ".op".to_string(),
        AnalysisCommand::Dc { sweep2: None, .. } => ".dc".to_string(),
        AnalysisCommand::Dc { .. } => ".dc (2-D)".to_string(),
        AnalysisCommand::Ac { .. } => ".ac".to_string(),
        AnalysisCommand::Sp { .. } => ".sp".to_string(),
        AnalysisCommand::Tran { .. } => ".tran".to_string(),
        other => format!("{other:?}")
            .split_whitespace()
            .next()
            .unwrap_or("unknown")
            .trim_end_matches('{')
            .to_ascii_lowercase(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_startup_uses_the_normal_newton_budget_with_or_without_an_oracle() {
        let defaults = SimulationConfig::default();
        for grid in [None, Some(std::sync::Arc::new(vec![0.0, 1e-12]))] {
            let config = ExecutionRunner::transient_config(grid.clone());
            assert_eq!(config.max_iterations, defaults.max_iterations);
            assert_eq!(config.locked_time_grid, grid);
            assert!(config.convergence_config.gmin_stepping);
            assert!(config.convergence_config.source_stepping);
        }
    }

    #[test]
    fn dc_execution_preserves_list_logarithmic_and_nested_grids() {
        let temporary = tempfile::tempdir().unwrap();
        let runner = ExecutionRunner::new(
            ExecutionCorpus::Paranoia,
            temporary.path(),
            ExecutionConfig::default(),
        );
        let engine = runner.engine();
        for (primary, inner_values) in [
            ("V1 LIST 2 -1 2 .5", vec![2.0, -1.0, 2.0, 0.5]),
            ("DEC V1 1 100 1", vec![1.0, 10.0, 100.0]),
            ("V1 OCT 1 8 1", vec![1.0, 2.0, 4.0, 8.0]),
        ] {
            for (outer, outer_values) in
                [("", vec![3.0]), (" V2 LIST 3 -2 3", vec![3.0, -2.0, 3.0])]
            {
                let directive = format!(".dc {primary}{outer}");
                let source = format!(
                    "authored DC grids\nV1 in 0 0\nV2 out 0 3\n\
                     R1 in mid 1k\nR2 mid out 1k\n{directive}\n.end\n"
                );
                let netlist = Netlist::parse(&source).unwrap();
                let abort = DeadlineAbort::new(Instant::now(), 10_000);
                let points = execute_dc_sweep(&engine, &netlist, &netlist.analyses[0], &abort)
                    .unwrap_or_else(|error| panic!("{directive}: {error}"));
                // Expected coordinates are independent of the engine's sweep
                // generator. Repeated and descending list values must survive.
                let expected: Vec<_> = outer_values
                    .iter()
                    .flat_map(|&outer| inner_values.iter().map(move |&inner| (inner, outer)))
                    .collect();
                assert_eq!(points.len(), expected.len(), "{directive}");
                for ((sweep, result), (inner, outer)) in points.iter().zip(expected) {
                    assert!(
                        (sweep - inner).abs() < 1e-10,
                        "{directive}: {sweep} != {inner}"
                    );
                    // Equal resistors give the arithmetic mean at every bias,
                    // independently checking the nested outer-source order.
                    for (name, expected_voltage) in [
                        ("in", inner),
                        ("out", outer),
                        ("mid", (inner + outer) / 2.0),
                    ] {
                        let index = result
                            .node_names
                            .iter()
                            .position(|node| node.eq_ignore_ascii_case(name))
                            .unwrap();
                        let actual = result.node_voltages[index];
                        assert!(
                            (actual - expected_voltage).abs() < 1e-9,
                            "{directive} at ({inner}, {outer}): {name}={actual}, expected {expected_voltage}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn multiple_dc_analyses_compare_their_own_references_in_any_file_order() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("paranoia");
        std::fs::create_dir(&root).unwrap();
        let path = root.join("independent.sp");
        let source = "independent DC analyses\nV1 in 0 1\nV2 out 0 10\nR1 in out 1k\n.dc v1 0 1 1\n.dc v2 10 11 1\n.end\n";
        std::fs::write(&path, source).unwrap();
        let expanded = Netlist::preprocess_includes(source, &path).unwrap();
        let fingerprint = blake3::hash(expanded.replace("\r\n", "\n").as_bytes());
        let key1 = format!(".dc v1 {:.17e} {:.17e} {:.17e}", 0.0, 1.0, 1.0);
        let key2 = format!(".dc v2 {:.17e} {:.17e} {:.17e}", 10.0, 11.0, 1.0);
        let reference = format!(
            "# RSPICE-NGSPICE-ORACLE 2\n# ngspice: analytic voltage sources\n# input-blake3: {fingerprint}\n\
             # analysis: {key2}\nIndex v-sweep v(in) v(out)\n0 10 1 10\n1 11 1 11\n# end-analysis\n\
             # analysis: {key1}\nIndex v-sweep v(in) v(out)\n0 0 0 10\n1 1 1 10\n# end-analysis\n"
        );
        std::fs::write(path.with_extension("oracle.out"), reference).unwrap();
        let runner = ExecutionRunner::new(
            ExecutionCorpus::Paranoia,
            temporary.path(),
            ExecutionConfig::default(),
        );
        let result = runner.run_deck("independent.sp");
        assert!(result.passed, "{}", result.outcome.summary());
        assert!(result.oracle_compared);
        assert_eq!(result.analyses.len(), 2);
    }

    /// ngspice prints an INTERP deck on the TSTEP grid, interpolated from the
    /// points it stepped (here 5 ns, doubling, then 1 us), so that grid is not
    /// one to replay: pinned to it, the run leaves the UIC state with one 1 us
    /// step across ten time constants and misses the settled 1 us row by 9%.
    /// The rows are what ngspice 46 prints for this deck.
    #[test]
    fn an_interp_reference_is_compared_free_running() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("paranoia");
        std::fs::create_dir(&root).unwrap();
        let path = root.join("interp.sp");
        let source = "interpolated reference from a UIC start\nV1 in 0 1\nR1 in out 1k\nC1 out 0 0.1n\n.options interp\n.tran 1u 50u uic\n.end\n";
        std::fs::write(&path, source).unwrap();
        let expanded = Netlist::preprocess_includes(source, &path).unwrap();
        let fingerprint = blake3::hash(expanded.replace("\r\n", "\n").as_bytes());
        let key = format!(".tran {:.17e} {:.17e} uic", 1e-6, 5e-5);
        let rows = [
            0.9999986074960604,
            1.0000000015744555,
            1.0000000004260094,
            0.9999999997159934,
            1.0000000001893374,
            0.999999999873775,
            1.00000000008415,
            0.9999999999438999,
            1.0000000000373999,
            0.9999999999750665,
        ];
        let mut reference = format!(
            "# RSPICE-NGSPICE-ORACLE 2\n# ngspice: ngspice-46\n# input-blake3: {fingerprint}\n\
             # analysis: {key}\nIndex time v(out)\n"
        );
        for (index, value) in rows.into_iter().enumerate() {
            let time = (index + 1) as f64 * 1e-6;
            reference.push_str(&format!("{index} {time:.17e} {value:.17e}\n"));
        }
        reference.push_str("# end-analysis\n");
        std::fs::write(path.with_extension("oracle.out"), reference).unwrap();
        let runner = ExecutionRunner::new(
            ExecutionCorpus::Paranoia,
            temporary.path(),
            ExecutionConfig::default(),
        );
        let result = runner.run_deck("interp.sp");
        assert!(result.passed, "{}", result.outcome.summary());
        assert!(result.oracle_compared);
    }

    #[test]
    fn executes_contract_accepts_only_completion() {
        assert!(adjudicate(ExecutionContract::Executes, &ExecutionOutcome::Completed).is_none());
        for outcome in [
            rejected("parse".to_string()),
            ExecutionOutcome::Refused {
                analysis: ".tran".to_string(),
                diagnostic: "no convergence".to_string(),
            },
            ExecutionOutcome::TimedOut {
                analysis: ".tran".to_string(),
            },
        ] {
            assert!(
                matches!(
                    adjudicate(ExecutionContract::Executes, &outcome),
                    Some(ExecutionFailure::Unmet { .. })
                ),
                "{outcome:?}"
            );
        }
    }

    /// The property that keeps the manifest from rotting into a list of
    /// things that used to be broken.
    #[test]
    fn a_deck_that_outperforms_its_contract_fails_as_stale() {
        assert!(matches!(
            adjudicate(
                ExecutionContract::ExpectedUnsupported,
                &ExecutionOutcome::Completed
            ),
            Some(ExecutionFailure::ContractStale { .. })
        ));
        assert!(matches!(
            adjudicate(
                ExecutionContract::ExpectedRefusal,
                &ExecutionOutcome::Completed
            ),
            Some(ExecutionFailure::ContractStale { .. })
        ));
    }

    #[test]
    fn expected_unsupported_accepts_rejection_and_named_directives() {
        for outcome in [
            rejected("Unknown measurement type: MAX_AT".to_string()),
            ExecutionOutcome::Unsupported {
                directive: ".pz".to_string(),
            },
        ] {
            assert!(
                adjudicate(ExecutionContract::ExpectedUnsupported, &outcome).is_none(),
                "{outcome:?}"
            );
        }
    }

    /// A completed run holding NaN is a failure, not a pass.
    #[test]
    fn non_finite_results_classify_as_a_refusal() {
        assert!(matches!(
            classify(Ok(false)),
            AnalysisOutcome::Refused(diagnostic) if diagnostic.contains("non-finite")
        ));
    }

    #[test]
    fn aborted_runs_classify_as_a_timeout() {
        assert!(matches!(
            classify(Err(SimulationError::Aborted)),
            AnalysisOutcome::TimedOut
        ));
    }
}
