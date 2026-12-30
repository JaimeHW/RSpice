//! What a calculated curve reads, and that it is evaluated again for that
//! and for nothing else.

use super::super::expressions::StripReading;
use super::*;
use crate::state::ComplexExpressionPolicy;

/// Three runs of the same signals, the first of them shown.
fn three_runs() -> ResultsTestHost {
    let run = |id: u64| {
        let trace = |name: &str| {
            RetainedTrace::new(name, vec![1.0, 2.0, 3.0], vec![id as f64; 3], "#55aaff")
        };
        let mut run = crate::state::SimulationRun::new(id);
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN")
                .with_waveforms(vec![trace("V(in)"), trace("V(out)")]),
        );
        run
    };
    let mut state = ResultsTestHost::default();
    state.model.simulation.retained.runs = vec![run(1), run(2), run(3)].into();
    assert!(state.model.simulation.select_run(0));
    state
}

fn models(state: &mut ResultsTestHost) -> Arc<Vec<StripModel>> {
    cached_models(
        &state.model.simulation,
        &mut state.results.results,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        &Tokens::default(),
    )
}

/// Another run's samples, as a run going on writes them.
fn write(state: &mut ResultsTestHost, run: usize, value: f64) {
    let waveforms = &mut state.model.simulation.retained.runs[run].analyses[0].waveforms;
    waveforms[1].y.make_mut().fill(value);
}

#[test]
fn a_run_that_is_not_drawn_leaves_the_curves_of_the_one_that_is() {
    let mut state = three_runs();
    let first = models(&mut state);
    let key = first[0].analysis_key;
    assert!(
        state
            .results
            .results
            .add_expression_trace(&state.model.simulation, key, "V(out)*2".to_owned())
            .expect("the analysis is shown")
    );
    let curve = |state: &mut ResultsTestHost| {
        let models = models(state);
        let curves =
            resolve_strip_exprs(&mut state.results_parts(), &models[0], &Tokens::default());
        (curves[0].cache_key, curves[0].y.read_whole().unwrap()[0])
    };
    let drawn = curve(&mut state);
    let strips = models(&mut state);
    let samples = state.results.results.samples_generation;

    write(&mut state, 1, 5.0);
    assert!(Arc::ptr_eq(&strips, &models(&mut state)));
    assert_eq!(state.results.results.samples_generation, samples);
    assert_eq!(curve(&mut state), drawn);

    write(&mut state, 0, 5.0);
    assert!(!Arc::ptr_eq(&strips, &models(&mut state)));
    assert_ne!(state.results.results.samples_generation, samples);
    let again = curve(&mut state);
    assert_ne!(again.0, drawn.0);
    assert_eq!(again.1, 10.0);
}

/// Each case changes one thing an expression can read. It is evaluated again
/// when its text reads that, whatever the case a function is written in, and
/// not otherwise.
#[test]
fn an_expression_is_evaluated_again_for_what_it_reads_alone() {
    type Change = fn(&mut ResultsTestHost, AnalysisPresentationKey);
    let own: Change = |state, _| write(state, 0, 7.0);
    let second: Change = |state, _| write(state, 1, 7.0);
    let third: Change = |state, _| write(state, 2, 7.0);
    let cursor: Change = |state, _| state.results.results.session.cursors.a = Some(2.0);
    let scale: Change = |state, key| {
        let scales = &mut state.results.results.session.x_scales;
        scales.insert(key, XScale::Log10);
    };
    for (what, text, change, again) in [
        ("its samples", "V(out)*2", own, true),
        ("another run", "V(out)*2", second, false),
        ("the run named", r#"V(out)@"Run 2""#, second, true),
        ("a run not named", r#"V(out)@"Run 2""#, third, false),
        ("the cursor", "V(out)-xA", cursor, true),
        ("a cursor not read", "V(out)-xB", cursor, false),
        ("the scale", "avg(V(out), 1, 2)", scale, true),
        ("the scale, capitals", "AVG(V(out), 1, 2)", scale, true),
        ("a scale not read", "V(out)*2", scale, false),
    ] {
        let mut state = three_runs();
        let mut version = |change: Option<Change>, policy, with_model: bool| {
            let key = models(&mut state)[0].analysis_key;
            if let Some(change) = change {
                change(&mut state, key);
            }
            let models = models(&mut state);
            let model = with_model.then(|| &models[0]);
            let reading = StripReading::of(state.results_reads(), (key, 0), model);
            reading.version(&mut state.results_parts(), text, policy)
        };
        const COMPLEX: ComplexExpressionPolicy = ComplexExpressionPolicy::Rectangular;
        let before = version(None, COMPLEX, true);
        assert_eq!(
            version(None, COMPLEX, false),
            before,
            "{what}: the editor reads it as the strip does"
        );
        let after = version(Some(change), COMPLEX, true);
        assert_eq!(after != before, again, "{what}, read by {text}");
    }
}
