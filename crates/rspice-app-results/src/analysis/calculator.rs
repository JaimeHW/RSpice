//! Waveform Calculator Engine
//!
//! A commercial-grade expression evaluator for simulation results.
//! Supports:
//! - Algebraic operations on waveforms and scalars
//! - Signal processing functions (deriv, integ, clip, etc.)
//! - Measurement functions (rise_time, bandwidth, etc.)
//! - Vector arithmetic handling
//! - Automatic interpolation for mismatched time bases

pub(crate) use rspice_results::calculator::typed_parser as parser;
pub(crate) use rspice_results::calculator::{
    ast, catalogue, evaluator, functions, pointwise, value,
};

use rspice_results::calculator::retained::{canonical_ground_value, find_waveform};
pub use rspice_results::calculator::retained::{magnitude_value, waveform_value};
use rspice_results::waveform::RetainedWaveform;

pub use evaluator::{CalcValue, EvaluationContext, EvaluationError};
pub use value::{ComplexValue, RealValue};

/// Evaluation context over the application's decorated retained waveforms.
pub type WaveformsContext<'a> =
    rspice_results::calculator::retained::WaveformsContext<'a, RetainedTrace>;

/// Attach application presentation to an exact derived waveform.
pub(crate) fn evaluated_waveform(
    value: CalcValue,
    name: &str,
    scalar_axis: Option<&rspice_results::waveform::WaveformValues>,
) -> Result<RetainedTrace, String> {
    Ok(evaluated_trace(
        rspice_results::calculator::retained::evaluated_waveform(value, name, scalar_axis)?,
    ))
}

/// An expression's evaluated samples, with the application's presentation.
pub(crate) fn evaluated_trace(data: RetainedWaveform) -> RetainedTrace {
    RetainedTrace {
        data,
        color: "#f5b700".to_owned(),
        visible: true,
    }
}

// =============================================================================
// Simulation Context Adapter
// =============================================================================
//
// Bridges SimulationState waveforms to the calculator EvaluationContext trait.
// This allows expressions like "V(out) * 2" to resolve V(out) from simulation.

use crate::state::{ComplexExpressionPolicy, RetainedTrace, SimulationState};
use crate::workbench::results_job::JobContext;
use rspice_results::calculator::datasets::{AbsentRun, NamedRun, RunDatasets};

/// The other runs an expression can name with `@`, held apart from the
/// results for a job: the names each is read by, its matching analysis'
/// waveforms and their X unit. A stored series is a window of its store, so
/// holding it reads nothing.
#[derive(Debug)]
pub(crate) struct HeldRuns {
    coordinate_unit: Option<String>,
    runs: Vec<HeldRun>,
    absent: Vec<AbsentRun>,
}

#[derive(Debug)]
struct HeldRun {
    names: Vec<String>,
    waveforms: Vec<RetainedTrace>,
    coordinate_unit: Option<String>,
    baseline_shift: f64,
}

impl HeldRuns {
    pub(crate) fn hold(datasets: RunDatasets<'_, RetainedTrace>) -> Self {
        Self {
            coordinate_unit: datasets.coordinate_unit.map(str::to_owned),
            runs: datasets
                .runs
                .into_iter()
                .map(|named| HeldRun {
                    names: named.names,
                    waveforms: named.waveforms.to_vec(),
                    coordinate_unit: named.coordinate_unit.map(str::to_owned),
                    baseline_shift: named.baseline_shift,
                })
                .collect(),
            absent: datasets.absent,
        }
    }

    /// The runs, beside `own`, the waveforms of the result evaluated.
    pub(crate) fn beside<'a>(&'a self, own: &'a [RetainedTrace]) -> RunDatasets<'a, RetainedTrace> {
        RunDatasets {
            own,
            coordinate_unit: self.coordinate_unit.as_deref(),
            runs: self
                .runs
                .iter()
                .map(|run| NamedRun {
                    names: run.names.clone(),
                    waveforms: run.waveforms.as_slice(),
                    coordinate_unit: run.coordinate_unit.as_deref(),
                    baseline_shift: run.baseline_shift,
                })
                .collect(),
            absent: self.absent.clone(),
        }
    }
}

/// Where an expression that names another run finds it.
enum OtherRuns<'a> {
    Of(&'a SimulationState),
    /// Held for a job; none when the expression names no run.
    Held(Option<&'a HeldRuns>),
}

/// Evaluation context backed by simulation results.
///
/// Implements the `EvaluationContext` trait to provide waveform data
/// from `SimulationState` to the calculator evaluator.
///
/// # Example Usage
///
/// ```ignore
/// let ctx = SimulationContext::new(&app_state.simulation);
/// let result = evaluator::evaluate(&parsed_expr, &ctx)?;
/// ```
pub struct SimulationContext<'a> {
    /// The shown analysis' waveforms.
    waveforms: &'a [RetainedTrace],
    runs: OtherRuns<'a>,
    complex_policy: ComplexExpressionPolicy,
    /// Where cursors A and B stand, for `xA` and `xB`.
    cursors: [Option<f64>; 2],
    /// The job evaluating, whose cancel ends the evaluation at the next
    /// signal it reads.
    job: Option<&'a JobContext>,
}

impl<'a> SimulationContext<'a> {
    /// Create a new evaluation context from simulation state
    pub fn new(simulation: &'a SimulationState) -> Self {
        Self {
            waveforms: &simulation.view.waveforms,
            runs: OtherRuns::Of(simulation),
            complex_policy: ComplexExpressionPolicy::Rectangular,
            cursors: [None, None],
            job: None,
        }
    }

    /// The context over what a job holds of the results: `waveforms`, the
    /// shown analysis' it reads, and `runs`, those it names with `@`.
    pub(crate) fn held(
        waveforms: &'a [RetainedTrace],
        runs: Option<&'a HeldRuns>,
        job: &'a JobContext,
    ) -> Self {
        Self {
            waveforms,
            runs: OtherRuns::Held(runs),
            complex_policy: ComplexExpressionPolicy::Rectangular,
            cursors: [None, None],
            job: Some(job),
        }
    }

    /// The context with cursors A and B where the reader placed them, so an
    /// expression can name them `xA` and `xB`.
    pub fn with_cursors(mut self, a: Option<f64>, b: Option<f64>) -> Self {
        self.cursors = [a, b];
        self
    }

    /// Find a waveform by signal name with flexible matching
    ///
    /// Supports several naming conventions:
    /// - Exact match: "V(out)" matches "V(out)"
    /// - Wrapped match: "out" matches "V(out)" or "I(out)"
    /// - Case-insensitive matching
    fn find_waveform(&self, signal: &str) -> Option<&RetainedWaveform> {
        find_waveform(self.waveforms, signal)
    }

    /// `signal` of the retained run `dataset` names (`V(out)@"Run 2"`), read
    /// onto the active analysis' own X axis. Nothing pins a baseline here, so
    /// `@baseline` is refused with how to name a run instead.
    fn waveform_of_run(&self, signal: &str, dataset: &str) -> Result<CalcValue, EvaluationError> {
        use rspice_results::calculator::retained::DatasetSource;

        let datasets = match self.runs {
            OtherRuns::Of(simulation) => simulation
                .active_run()
                .zip(simulation.active_analysis())
                .map(|(run, analysis)| RunDatasets {
                    own: self.waveforms,
                    ..RunDatasets::of(run, analysis, &simulation.retained.runs, None)
                }),
            OtherRuns::Held(runs) => runs.map(|runs| runs.beside(self.waveforms)),
        };
        let Some(datasets) = datasets else {
            return Err(EvaluationError::IdentifierNotFound(format!(
                "{signal}@{dataset}: no result is shown to read it onto"
            )));
        };
        let axis = self
            .waveforms
            .first()
            .ok_or_else(|| {
                EvaluationError::IdentifierNotFound(format!(
                    "{signal}@{dataset} has no X axis here to be read onto"
                ))
            })
            .and_then(|waveform| {
                rspice_results::calculator::retained::whole(&waveform.x).map(|x| x.into_owned())
            })?;
        let waveform = datasets.waveform_on(signal, dataset, &axis)?;
        waveform_value(&waveform, self.complex_policy)
    }
}

impl<'a> EvaluationContext for SimulationContext<'a> {
    fn cursor(&self, cursor: rspice_results::calculator::ast::Cursor) -> Option<f64> {
        use rspice_results::calculator::ast::Cursor;
        match cursor {
            Cursor::A => self.cursors[0],
            Cursor::B => self.cursors[1],
        }
    }

    fn get_magnitude(
        &self,
        signal: &str,
        dataset: Option<&str>,
    ) -> Result<CalcValue, EvaluationError> {
        magnitude_value(
            self.get_waveform(signal, dataset),
            self.find_waveform(signal),
        )
    }

    fn get_waveform(
        &self,
        signal: &str,
        dataset: Option<&str>,
    ) -> Result<CalcValue, EvaluationError> {
        // A cancelled job drops what it evaluates, so what it says of it is
        // read by no one.
        if self.job.is_some_and(JobContext::cancelled) {
            return Err(EvaluationError::IdentifierNotFound(signal.to_owned()));
        }
        if let Some(dataset) = dataset {
            return self.waveform_of_run(signal, dataset);
        }

        // Handle special constants
        match signal.to_uppercase().as_str() {
            "TIME" | "T" => {
                // Look for any transient waveform and return its X axis as time
                if let Some(wf) = self.waveforms.first() {
                    let x = rspice_results::calculator::retained::whole(&wf.x)?.into_owned();
                    let y = x.clone(); // TIME returns x as both x and y
                    return Ok(CalcValue::create_waveform(x, y));
                }
                return Err(EvaluationError::IdentifierNotFound(
                    "No waveforms available for TIME constant".to_string(),
                ));
            }
            "FREQ" | "FREQUENCY" => {
                // Look for AC waveform and return its X axis as frequency
                if let Some(wf) = self.waveforms.first() {
                    let x = rspice_results::calculator::retained::whole(&wf.x)?.into_owned();
                    let y = x.clone();
                    return Ok(CalcValue::create_waveform(x, y));
                }
                return Err(EvaluationError::IdentifierNotFound(
                    "No waveforms available for FREQ constant".to_string(),
                ));
            }
            _ => {}
        }

        if let Some(value) =
            canonical_ground_value(signal, self.waveforms.first().map(AsRef::as_ref))
        {
            return value;
        }

        // Find the waveform by signal name
        match self.find_waveform(signal) {
            Some(wf) => waveform_value(wf, self.complex_policy),
            None => Err(EvaluationError::IdentifierNotFound(signal.to_string())),
        }
    }

    fn stored_columns(
        &self,
        signal: &str,
        dataset: Option<&str>,
    ) -> Option<(
        &rspice_results::waveform::WaveformValues,
        &rspice_results::waveform::WaveformValues,
    )> {
        // The axis and ground are read as values, as get_waveform reads them.
        let special = matches!(
            signal.to_ascii_uppercase().as_str(),
            "TIME" | "T" | "FREQ" | "FREQUENCY" | "V(0)"
        );
        if special || dataset.is_some() {
            return None;
        }
        rspice_results::calculator::retained::stored_real_columns(self.find_waveform(signal)?)
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complex_missing_phase_allows_only_explicit_magnitude_projections() {
        let simulation = SimulationState {
            view: crate::state::SimulationViewState {
                waveforms: vec![waveform("|V(out)|", 2.0)],
                ..Default::default()
            },
            ..Default::default()
        };
        let live = SimulationContext::new(&simulation);
        let retained = WaveformsContext::new(&simulation.view.waveforms);
        for context in [&live as &dyn EvaluationContext, &retained] {
            assert!(matches!(
                context.get_waveform("V(out)", None),
                Err(EvaluationError::PhaseUnavailable(_))
            ));
            assert_eq!(
                context.get_magnitude("V(out)", None).unwrap(),
                expected(2.0)
            );
            assert!(context.get_magnitude("V(out)", Some("other-run")).is_err());
        }
        for text in [
            "mag(V(out))",
            "abs(V(out))",
            "magnitude(V(out))",
            "dB(V(out))",
        ] {
            assert!(
                evaluator::evaluate(&parser::try_parse(text).unwrap(), &retained).is_ok(),
                "{text}"
            );
        }
        for text in [
            "V(out)*2",
            "real(V(out))",
            "phase(V(out))",
            "mag(V(out)-V(out))",
        ] {
            assert!(
                evaluator::evaluate(&parser::try_parse(text).unwrap(), &retained).is_err(),
                "{text}"
            );
        }
    }

    #[test]
    fn complex_components_must_match_the_retained_axis() {
        let mut wave =
            waveform("|V(out)|", 1.0).with_complex_components("V(out)", vec![1.0; 2], vec![0.0; 2]);
        wave.complex.as_mut().unwrap().imag = vec![0.0].into();
        assert!(waveform_value(&wave, ComplexExpressionPolicy::Rectangular).is_err());
    }

    #[test]
    fn complex_and_real_arithmetic_never_turn_missing_samples_into_numbers() {
        let wave = RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![f64::NAN, 2.0], "#fff");
        let waves = [wave];
        let context = WaveformsContext::new(&waves);
        for text in ["V(out)^0", "complex(V(out),0)^0"] {
            let value = evaluator::evaluate(&parser::try_parse(text).unwrap(), &context).unwrap();
            match value {
                CalcValue::Real(RealValue::Waveform(_, values)) => assert!(values[0].is_nan()),
                CalcValue::Complex(ComplexValue::Waveform(_, values)) => {
                    assert!(values[0].re.is_nan() && values[0].im.is_nan())
                }
                _ => panic!("expected a waveform"),
            }
        }
    }

    fn waveform(name: &str, value: f64) -> RetainedTrace {
        RetainedTrace::new(name, vec![0.0, 1.0], vec![value, value], "#ffffff")
    }

    fn expected(value: f64) -> CalcValue {
        CalcValue::create_waveform(vec![0.0, 1.0], vec![value, value])
    }

    #[test]
    fn live_context_resolves_case_insensitive_wrappers_from_bare_names() {
        let simulation = SimulationState {
            view: crate::state::SimulationViewState {
                waveforms: vec![waveform("v(OUT)", 1.25), waveform("i(VdD)", 2.5)],
                ..Default::default()
            },
            ..SimulationState::default()
        };
        let context = SimulationContext::new(&simulation);

        assert_eq!(context.get_waveform("oUt", None).unwrap(), expected(1.25));
        assert_eq!(context.get_waveform("VDD", None).unwrap(), expected(2.5));
    }

    #[test]
    fn per_analysis_context_resolves_case_insensitive_wrappers_from_bare_names() {
        let waveforms = vec![waveform("|v(OUT)|", 3.75), waveform("i(VdD)", 5.0)];
        let context = WaveformsContext::with_policy(&waveforms, ComplexExpressionPolicy::Magnitude);

        assert_eq!(context.get_waveform("out", None).unwrap(), expected(3.75));
        assert_eq!(context.get_waveform("vdd", None).unwrap(), expected(5.0));
    }

    #[test]
    fn both_contexts_resolve_only_canonical_voltage_ground_on_their_own_axis() {
        let simulation = SimulationState {
            view: crate::state::SimulationViewState {
                waveforms: vec![waveform("V(00)", 2.0), waveform("I(0)", 3.0)],
                ..Default::default()
            },
            ..SimulationState::default()
        };
        let live = SimulationContext::new(&simulation);
        let retained = WaveformsContext::new(&simulation.view.waveforms);
        for context in [&live as &dyn EvaluationContext, &retained] {
            assert_eq!(context.get_waveform("V(0)", None).unwrap(), expected(0.0));
            assert_eq!(context.get_waveform("V(00)", None).unwrap(), expected(2.0));
            assert_eq!(context.get_waveform("I(0)", None).unwrap(), expected(3.0));
            assert!(context.get_waveform("V(missing)", None).is_err());
            assert!(context.get_waveform("V(GND)", None).is_err());
        }
        assert!(
            WaveformsContext::new(&[])
                .get_waveform("V(0)", None)
                .is_err()
        );
    }

    #[test]
    fn live_and_retained_calculators_bind_scopes_without_crossing_quantity_namespaces() {
        let simulation = SimulationState {
            view: crate::state::SimulationViewState {
                waveforms: vec![
                    waveform("V(X1.out)", 2.0),
                    waveform("I(X1.out)", 3.0),
                    waveform("V(X1:out)", 4.0),
                    waveform("V(out)", 5.0),
                    waveform("X2.out", 6.0),
                    waveform("I(X2.out)", 7.0),
                ],
                ..Default::default()
            },
            ..SimulationState::default()
        };
        let live = SimulationContext::new(&simulation);
        let retained = WaveformsContext::new(&simulation.view.waveforms);
        for context in [&live as &dyn EvaluationContext, &retained] {
            for (signal, value) in [
                ("V(/X1/out)", 2.0),
                ("|V(/X1/out)|", 2.0),
                ("V(X1:out)", 4.0),
                ("I(/X1/out)", 3.0),
                ("I(X1:out)", 3.0),
                ("/X1/out", 2.0),
                ("V(/out)", 5.0),
                ("V(/X2/out)", 6.0),
                ("I(/X2/out)", 7.0),
            ] {
                assert_eq!(context.get_waveform(signal, None).unwrap(), expected(value));
            }
            for signal in ["V(/missing/out)", "I(/out)", "V(//out)", "V(I(X2.out))"] {
                assert!(context.get_waveform(signal, None).is_err(), "{signal}");
            }
        }
    }
}
#[test]
fn complex_physical_difference_uses_retained_phase_in_both_contexts() {
    let waves = vec![
        RetainedTrace::new("|V(a)|", vec![1.0, 2.0], vec![1.0; 2], "#fff")
            .with_unit("V")
            .with_complex_components("V(a)", vec![1.0; 2], vec![0.0; 2]),
        RetainedTrace::new("|V(b)|", vec![1.0, 2.0], vec![1.0; 2], "#fff")
            .with_unit("V")
            .with_complex_components("V(b)", vec![-1.0; 2], vec![0.0; 2]),
    ];
    let simulation = SimulationState {
        view: crate::state::SimulationViewState {
            waveforms: waves,
            ..Default::default()
        },
        ..Default::default()
    };
    let expression = parser::try_parse("abs(V(a)-V(b))").unwrap();
    let expected = CalcValue::create_waveform(vec![1.0, 2.0], vec![2.0; 2]);
    assert_eq!(
        evaluator::evaluate(&expression, &SimulationContext::new(&simulation)).unwrap(),
        expected
    );
    assert_eq!(
        evaluator::evaluate(
            &expression,
            &WaveformsContext::new(&simulation.view.waveforms)
        )
        .unwrap(),
        expected
    );
}
