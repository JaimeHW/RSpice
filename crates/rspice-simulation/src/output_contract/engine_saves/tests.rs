use super::*;
use rspice_simulation_contract::saved_output::SavedOutputCompatibility;

fn output(name: &str, expression: &str) -> SavedOutput {
    SavedOutput::new(
        name,
        expression,
        SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .expect("a valid output")
}

fn policy(mode: OutputSelectionMode) -> SimulationSavePolicy {
    SimulationSavePolicy {
        output_selection_mode: mode,
        ..SimulationSavePolicy::default()
    }
}

fn selected(outputs: &[SavedOutput], analyses: &[AnalysisSpec]) -> Option<EngineSaveList> {
    engine_save_list(
        &policy(OutputSelectionMode::ExplicitOnly),
        outputs,
        analyses,
    )
}

#[test]
fn a_plan_saving_everything_writes_no_save_statement() {
    let outputs = [output("gain", "db(V(out)/V(in))")];
    assert_eq!(
        engine_save_list(&policy(OutputSelectionMode::SaveAll), &outputs, &[]),
        None
    );
}

#[test]
fn selected_only_saves_every_signal_an_output_reads_saved_or_not() {
    let mut on_demand = output("ripple", "ymax(V(x1.n3)) - ymin(V(/X1/n3))");
    on_demand.save = false;
    let outputs = [
        output("gain", "db(V(out)/V(in))"),
        output("supply", "I(vin)"),
        on_demand,
        output("digital", "D(q)"),
    ];
    let list = selected(&outputs, &[]).expect("a save list");
    assert_eq!(list.signals(), ["V(out)", "V(in)", "I(vin)", "V(x1.n3)"]);
    assert_eq!(list.card(), ".SAVE V(out) V(in) I(vin) V(x1.n3)");
}

#[test]
fn an_output_naming_another_saves_what_that_one_reads() {
    let outputs = [
        output("swing", "V(out) - V(ref)"),
        output("double_swing", "2 * swing"),
        output("loop_a", "loop_b + V(a)"),
        output("loop_b", "loop_a + V(b)"),
    ];
    let list = selected(&outputs, &[]).expect("a save list");
    assert_eq!(list.signals(), ["V(out)", "V(ref)", "V(b)", "V(a)"]);
}

#[test]
fn a_fourier_and_an_fft_save_the_signals_they_read_from_the_transient() {
    let fourier = AnalysisSpec::Fourier {
        fundamental_freq: 1e3,
        num_harmonics: 9,
        num_periods: 1,
        output_node: "out".to_owned(),
        output_ref: "ref".to_owned(),
        additional_outputs: vec!["I(r1)".to_owned()],
        start_time: 0.0,
        stop_time: 1e-3,
        compute_thd: true,
        normalize: false,
    };
    let fft = AnalysisSpec::Fft {
        request: rspice_simulation_contract::config::FftRequest {
            output: "V(sense)".to_owned(),
            ..Default::default()
        },
    };
    let list = selected(&[output("gain", "V(out)")], &[fourier, fft]).expect("a save list");
    assert_eq!(
        list.signals(),
        ["V(out)", "V(out,ref)", "I(r1)", "V(sense)"]
    );
}

#[test]
fn a_braced_fft_expression_saves_what_it_reads() {
    let braced = |output: &str| AnalysisSpec::Fft {
        request: rspice_simulation_contract::config::FftRequest {
            output: output.to_owned(),
            ..Default::default()
        },
    };
    let list =
        selected(&[output("gain", "V(out)")], &[braced("{V(a)*V(b)}")]).expect("a save list");
    assert_eq!(list.signals(), ["V(out)", "V(a)", "V(b)"]);
    assert_eq!(
        selected(&[output("gain", "V(out)")], &[braced("{V(a)*}")]),
        None,
        "an expression that does not parse keeps everything"
    );
}

#[test]
fn an_output_that_does_not_parse_keeps_everything() {
    let mut bad = output("bad", "V(out)");
    bad.source_expression = "V(out".to_owned();
    assert_eq!(selected(&[bad], &[]), None);
}

/// A ladder of `rungs` resistors with a capacitor from every rung to ground,
/// driven by a pulse: `n1` sits next to the source and `n<rungs>` at the far
/// end.
fn ladder_deck(rungs: usize) -> String {
    let mut deck = String::from("Saved ladder\nV1 n0 0 PULSE(0 1 0 1n 1n 2u 4u)\n");
    for rung in 1..=rungs {
        deck.push_str(&format!(
            "R{rung} n{} n{rung} 100\nC{rung} n{rung} 0 1p\n",
            rung - 1
        ));
    }
    deck.push_str(".end\n");
    deck
}

/// The samples of the waveform named `node`'s voltage in `result`.
fn voltage(result: &crate::results::SimulationResult, node: &str) -> Vec<f64> {
    let crate::results::SimulationResult::Transient { waveforms, .. } = result else {
        panic!("a transient result");
    };
    let probe = format!("V({node})");
    let wave = waveforms
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(node) || name.eq_ignore_ascii_case(&probe))
        .map(|(_, wave)| wave)
        .unwrap_or_else(|| panic!("{node} in {:?}", waveforms.keys().collect::<Vec<_>>()));
    wave.y_values.samples(..).collect()
}

/// The two signals a plan keeps of a 300-rung ladder are all its transient
/// stores: the store holds a small part of the bytes "Save all" writes, the
/// run holds a small part of the heap, and the two signals are the same
/// samples either way.
#[test]
fn a_large_transient_saving_two_signals_holds_less_memory_and_disk_than_saving_all() {
    use rspice_simulation_contract::config::{AnalysisConfig, TransientAnalysisConfig};

    let deck = ladder_deck(300);
    let outputs = [output("near", "V(n1)"), output("far", "V(n300)")];
    let saves = selected(&outputs, &[]).expect("a save list");
    assert_eq!(saves.card(), ".SAVE V(n1) V(n300)");
    let saved = crate::netlist_preparation::splice_before_terminal_end_card(&deck, &saves.card());
    let config = AnalysisConfig::Transient(TransientAnalysisConfig {
        stop_time: 8e-6,
        step_time: 2e-9,
        max_timestep: Some(2e-9),
        ..TransientAnalysisConfig::default()
    });
    let run = |deck: &str| {
        crate::test_memory::peak_heap(|| {
            crate::engine_bridge::EngineBridge::new()
                .run(&config, deck)
                .expect("the transient runs")
        })
    };
    let (all, all_heap) = run(&deck);
    let (two, two_heap) = run(&saved);
    let bytes = |result: &crate::results::SimulationResult| {
        result
            .transient_store()
            .expect("the transient writes its results store")
            .bytes
    };
    let (all_bytes, two_bytes) = (bytes(&all), bytes(&two));
    assert!(
        two_bytes * 20 < all_bytes,
        "two signals store {two_bytes} bytes, every signal {all_bytes}"
    );
    assert!(
        two_heap * 2 < all_heap,
        "two signals hold {two_heap} bytes of heap at most, every signal {all_heap}"
    );
    for node in ["n1", "n300"] {
        let (kept, every) = (voltage(&two, node), voltage(&all, node));
        assert!(kept.len() > 1000, "{node} holds {} samples", kept.len());
        assert_eq!(kept, every, "{node} is the same either way");
    }
}
