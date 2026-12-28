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

/// The save card of "Save all" (or "Selected only" when `selected`) narrowed
/// by `choose`, for a plan whose one output reads `V(out)`.
fn narrowed(selected: bool, choose: impl FnOnce(&mut SimulationSavePolicy)) -> Option<String> {
    let mut policy = policy(if selected {
        OutputSelectionMode::ExplicitOnly
    } else {
        OutputSelectionMode::SaveAll
    });
    choose(&mut policy);
    engine_save_list(&policy, None, &[output("swing", "V(out)")], &[]).map(|list| list.card())
}

fn selected(outputs: &[SavedOutput], analyses: &[AnalysisSpec]) -> Option<EngineSaveList> {
    engine_save_list(
        &policy(OutputSelectionMode::ExplicitOnly),
        None,
        outputs,
        analyses,
    )
}

#[test]
fn a_plan_saving_everything_writes_no_save_statement() {
    let outputs = [output("gain", "db(V(out)/V(in))")];
    assert_eq!(
        engine_save_list(&policy(OutputSelectionMode::SaveAll), None, &outputs, &[]),
        None
    );
}

/// "Save all" with no list keeps every node voltage and branch current but
/// no device's terminal currents, so a plan whose output reads one, as a
/// probe on a pin does, lists everything and that current.
#[test]
fn save_all_lists_a_terminal_current_an_output_reads() {
    let outputs = [output("swing", "V(out)"), output("collector", "@q1[ic]")];
    assert_eq!(
        engine_save_list(&policy(OutputSelectionMode::SaveAll), None, &outputs, &[])
            .map(|list| list.card())
            .as_deref(),
        Some(".SAVE ALL V(out) @q1[ic]")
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

/// An output takes the text of its expression for a name until it is given
/// another, so its name is also the signal it reads.
#[test]
fn an_output_named_after_its_expression_saves_its_signals() {
    let plain = output("V(out)", "V(out)");
    let ratio = output("V(out)/V(in)", "V(out)/V(in)");
    let current = output("I(vin)", "I(vin)");
    let list = selected(std::slice::from_ref(&plain), &[]).expect("a save list");
    assert_eq!(list.signals(), ["V(out)"]);
    for outputs in [
        [plain.clone(), ratio.clone(), current.clone()],
        [ratio, current, plain],
    ] {
        let list = selected(&outputs, &[]).expect("a save list");
        let mut signals = list.signals().to_vec();
        signals.sort_unstable();
        assert_eq!(signals, ["I(vin)", "V(in)", "V(out)"]);
    }
    // Two outputs that each take the other's signal for a name.
    let crossed = [output("V(a)", "V(b)"), output("V(b)", "V(a)")];
    let list = selected(&crossed, &[]).expect("a save list");
    assert_eq!(list.signals(), ["V(a)", "V(b)"]);
}

/// The same under "Save all" with a depth, which stores only what its levels
/// hold and what the outputs read.
#[test]
fn a_depth_keeps_the_signal_an_output_is_named_after() {
    let mut policy = policy(OutputSelectionMode::SaveAll);
    policy.levels = Some(0);
    let list = engine_save_list(&policy, None, &[output("V(x1.n3)", "V(x1.n3)")], &[])
        .expect("a save list");
    assert!(
        list.signals().iter().any(|signal| signal == "V(x1.n3)"),
        "{}",
        list.card()
    );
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

#[test]
fn a_depth_keeps_every_signal_of_that_many_levels_and_the_outputs_operands() {
    assert_eq!(
        narrowed(false, |policy| policy.levels = Some(0)).as_deref(),
        Some(".SAVE V(*) I(*) V(out)")
    );
    assert_eq!(
        narrowed(false, |policy| policy.levels = Some(2)).as_deref(),
        Some(".SAVE V(*) V(*.*) V(*.*.*) I(*) I(*.*) I(*.*.*) V(out)")
    );
    assert_eq!(
        narrowed(true, |policy| policy.levels = Some(0)).as_deref(),
        Some(".SAVE V(out)"),
        "selected only keeps its outputs' operands at any level"
    );
}

#[test]
fn sources_only_keeps_no_other_device_current() {
    assert_eq!(
        narrowed(false, |policy| policy.currents = SavedCurrents::Sources).as_deref(),
        Some(".SAVE V(**) I(v*) I(i*) I(**.v*) I(**.i*) V(out)")
    );
    assert_eq!(
        narrowed(false, |policy| {
            policy.currents = SavedCurrents::Sources;
            policy.levels = Some(1);
        })
        .as_deref(),
        Some(".SAVE V(*) V(*.*) I(v*) I(i*) I(*.v*) I(*.i*) V(out)")
    );
    assert_eq!(
        narrowed(true, |policy| {
            policy.currents = SavedCurrents::Sources;
            policy.power = true;
            policy.device_quantities = true;
        })
        .as_deref(),
        Some(".SAVE V(out)"),
        "selected only keeps its outputs alone"
    );
}

#[test]
fn every_terminal_adds_each_current_a_device_reports() {
    assert_eq!(
        narrowed(false, |policy| policy.currents =
            SavedCurrents::AllTerminals)
        .as_deref(),
        Some(".SAVE ALL @**[i*] V(out)")
    );
    assert_eq!(
        narrowed(false, |policy| {
            policy.currents = SavedCurrents::AllTerminals;
            policy.levels = Some(0);
        })
        .as_deref(),
        Some(".SAVE V(*) I(*) @*[i*] V(out)")
    );
}

#[test]
fn power_and_device_quantities_add_each_devices() {
    assert_eq!(
        narrowed(false, |policy| policy.power = true).as_deref(),
        Some(".SAVE ALL P(**) V(out)")
    );
    assert_eq!(
        narrowed(false, |policy| {
            policy.device_quantities = true;
            policy.levels = Some(1);
        })
        .as_deref(),
        Some(".SAVE V(*) V(*.*) I(*) I(*.*) @*[*] @*.*[*] V(out)")
    );
}

/// A source driving a resistor, a capacitor, a diode and a MOSFET's gate at
/// the top level, and a subcircuit `X1` holding a net `mid`, a current source
/// and a subcircuit `X2` holding a net `deep`.
const NESTED: &str = "Nested saves
V1 in 0 PULSE(0 1 0 1n 1n 2u 4u)
R1 in a 1k
C1 a 0 1p
D1 a 0 dm
Vdd vdd 0 2
M1 vdd a 0 0 nm
X1 a b sub
.model dm d
.model nm nmos level=1
.subckt sub p q
R2 p mid 1k
R4 mid q 1k
Is1 mid 0 DC 1u
X2 mid 0 deep
.ends
.subckt deep m n
R3 m deep 1k
R5 deep n 1k
.ends
.end
";

/// The names of the waveforms the nested deck's transient keeps under "Save
/// all" (or "Selected only" when `selected`) narrowed by `choose`, with one
/// output reading `V(b)`; lower case and sorted.
fn kept(selected: bool, choose: impl FnOnce(&mut SimulationSavePolicy)) -> Vec<String> {
    kept_in(selected, None, "V(b)", choose)
}

/// As [`kept`], with `blocks` the level patterns the plan's block rules keep
/// and the one output reading `reads`.
fn kept_in(
    selected: bool,
    blocks: Option<&[String]>,
    reads: &str,
    choose: impl FnOnce(&mut SimulationSavePolicy),
) -> Vec<String> {
    use rspice_simulation_contract::config::{AnalysisConfig, TransientAnalysisConfig};

    let mut policy = policy(if selected {
        OutputSelectionMode::ExplicitOnly
    } else {
        OutputSelectionMode::SaveAll
    });
    choose(&mut policy);
    let deck = match engine_save_list(&policy, blocks, &[output("read", reads)], &[]) {
        Some(list) => {
            crate::netlist_preparation::splice_before_terminal_end_card(NESTED, &list.card())
        }
        None => NESTED.to_owned(),
    };
    let config = AnalysisConfig::Transient(TransientAnalysisConfig {
        stop_time: 1e-6,
        step_time: 1e-8,
        max_timestep: Some(1e-8),
        ..TransientAnalysisConfig::default()
    });
    let waveforms = match crate::engine_bridge::EngineBridge::new().run(&config, &deck) {
        Ok(crate::results::SimulationResult::Transient { waveforms, .. }) => waveforms,
        Ok(_) => panic!("a transient result"),
        Err(error) => panic!(
            "{error} running {}",
            deck.lines().rev().nth(1).unwrap_or("")
        ),
    };
    let mut names = waveforms
        .keys()
        .map(|name| name.to_ascii_lowercase())
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn holds(names: &[String], name: &str) -> bool {
    names.iter().any(|held| held == name)
}

#[test]
fn a_depth_stores_the_signals_of_that_many_levels() {
    let every = kept(false, |_| {});
    for name in ["x1.mid", "x1.x2.deep", "i(x1.r2)", "i(x1.x2.r3)", "i(r1)"] {
        assert!(holds(&every, name), "{name} in {every:?}");
    }
    let top = kept(false, |policy| policy.levels = Some(0));
    assert!(holds(&top, "a") && holds(&top, "i(r1)"), "{top:?}");
    assert!(
        top.iter().all(|name| !name.contains("x1.")),
        "the top level alone: {top:?}"
    );
    let one = kept(false, |policy| policy.levels = Some(1));
    assert!(holds(&one, "x1.mid") && holds(&one, "i(x1.r2)"), "{one:?}");
    assert!(
        one.iter().all(|name| !name.contains("x2.")),
        "one level down: {one:?}"
    );
}

#[test]
fn sources_only_stores_no_other_device_current() {
    let names = kept(false, |policy| policy.currents = SavedCurrents::Sources);
    for name in ["a", "x1.x2.deep", "i(v1)", "i(vdd)", "i(x1.is1)"] {
        assert!(holds(&names, name), "{name} in {names:?}");
    }
    for name in ["i(r1)", "i(c1)", "i(d1)", "i(x1.r2)"] {
        assert!(!holds(&names, name), "{name} in {names:?}");
    }
}

#[test]
fn every_terminal_power_and_device_quantities_store_what_each_device_reports() {
    let terminals = kept(false, |policy| {
        policy.currents = SavedCurrents::AllTerminals
    });
    assert!(holds(&terminals, "@m1[id]"), "{terminals:?}");
    assert!(
        terminals
            .iter()
            .filter(|name| name.starts_with('@'))
            .all(|name| name.contains("[i")),
        "currents alone: {terminals:?}"
    );
    let power = kept(false, |policy| policy.power = true);
    for name in ["p(m1)", "p(r1)", "p(x1.x2.r3)"] {
        assert!(holds(&power, name), "{name} in {power:?}");
    }
    let quantities = kept(false, |policy| {
        policy.device_quantities = true;
        policy.levels = Some(0);
    });
    for name in ["@m1[gm]", "@m1[id]", "@d1[cd]", "a"] {
        assert!(holds(&quantities, name), "{name} in {quantities:?}");
    }
    assert!(
        quantities.iter().all(|name| !name.contains("x1.")),
        "the top level alone: {quantities:?}"
    );
    let selected = kept(true, |_| {});
    assert!(
        selected.iter().all(|name| !name.starts_with('@')),
        "no device quantity unless asked for: {selected:?}"
    );
}

#[test]
fn single_precision_is_a_deck_option_and_double_writes_none() {
    let mut policy = policy(OutputSelectionMode::SaveAll);
    assert_eq!(engine_save_options(&policy), None);
    policy.precision = SavedPrecision::Single;
    assert_eq!(
        engine_save_options(&policy),
        Some(".OPTIONS SAVEPRECISION=SINGLE")
    );
    assert_eq!(
        engine_save_list(&policy, None, &[], &[]),
        None,
        "it narrows nothing"
    );
}

/// The 300-rung ladder kept in single precision: the store holds about half
/// the bytes of the same run kept double, every waveform value is the double
/// run's rounded to single precision, and the time axis is the double run's
/// bit for bit.
#[test]
fn single_precision_halves_a_large_transients_store() {
    use rspice_simulation_contract::config::{AnalysisConfig, TransientAnalysisConfig};

    let deck = ladder_deck(300);
    let single = crate::netlist_preparation::splice_before_terminal_end_card(
        &deck,
        ".OPTIONS SAVEPRECISION=SINGLE",
    );
    let config = AnalysisConfig::Transient(TransientAnalysisConfig {
        stop_time: 8e-6,
        step_time: 2e-9,
        max_timestep: Some(2e-9),
        ..TransientAnalysisConfig::default()
    });
    let run = |deck: &str| {
        crate::engine_bridge::EngineBridge::new()
            .run(&config, deck)
            .expect("the transient runs")
    };
    let (double, single) = (run(&deck), run(&single));
    let bytes = |result: &crate::results::SimulationResult| {
        result
            .transient_store()
            .expect("the transient writes its results store")
            .bytes
    };
    let (double_bytes, single_bytes) = (bytes(&double), bytes(&single));
    assert!(
        single_bytes * 100 <= double_bytes * 55,
        "single precision stores {single_bytes} bytes, double {double_bytes}"
    );
    let crate::results::SimulationResult::Transient {
        time: double_time, ..
    } = &double
    else {
        panic!("a transient result");
    };
    let crate::results::SimulationResult::Transient {
        time: single_time, ..
    } = &single
    else {
        panic!("a transient result");
    };
    let bits = |values: Vec<f64>| {
        values
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        bits(single_time.samples(..).collect()),
        bits(double_time.samples(..).collect()),
        "the time axis stays double"
    );
    for node in ["n1", "n150", "n300"] {
        let rounded = voltage(&double, node)
            .into_iter()
            .map(|value| f64::from(value as f32))
            .collect::<Vec<_>>();
        assert_eq!(
            bits(voltage(&single, node)),
            bits(rounded),
            "{node} is the double run's, rounded to single precision"
        );
    }
}

#[test]
fn a_deck_keeps_single_precision_when_its_options_say_so() {
    for (deck, single) in [
        ("t\nR1 a 0 1\n.OPTIONS SAVEPRECISION=SINGLE\n.end\n", true),
        (
            "t\n.options reltol=1e-4\n+ saveprecision = single\n.end\n",
            true,
        ),
        (
            "t\n.opt saveprecision=single\n.opt saveprecision=double\n.end\n",
            false,
        ),
        ("t\n* .options saveprecision=single\n.end\n", false),
        (
            "t\n.options reltol=1e-4 ; saveprecision=single\n.end\n",
            false,
        ),
        ("t\n.param xsaveprecision=1\n.end\n", false),
        ("t\nR1 a 0 1\n.end\n", false),
    ] {
        assert_eq!(deck_keeps_single_precision(deck), single, "{deck}");
    }
}

/// A results store holding `analysis`, written in memory: the bytes its segments take.
fn stored_bytes(analysis: &mut rspice_results::analysis_result::AnalysisResult) -> u64 {
    use rspice_results::store_reader::{Segment, SegmentBytes, StoreReader};
    use rspice_results_store::{MemoryIo, RunStatus, SegmentIo, SegmentReader, SegmentWriter};

    let mut bytes = 0;
    rspice_results::stored_analysis::store_analysis(analysis, &mut |schema, meta, fill| {
        let failed = |error: rspice_results_store::StoreError| error.to_string();
        let mut writer = SegmentWriter::create(MemoryIo::new(), schema, meta).map_err(failed)?;
        fill(&mut |x, values| writer.push_rows(x, values)).map_err(failed)?;
        let (_, io) = writer.finish(RunStatus::Completed).map_err(failed)?;
        bytes += io.size().map_err(|error| error.to_string())?;
        let reader = SegmentReader::open(Box::new(io) as SegmentBytes).map_err(failed)?;
        Ok(Segment::kept(StoreReader::new(reader), std::path::PathBuf::new()).shared())
    })
    .expect("the analysis is stored");
    bytes
}

/// The 300-rung ladder's AC over 1000 points kept in single precision: each
/// signal's complex parts are the double run's rounded, its magnitude and
/// phase are single-precision values within a rounding of the double run's
/// (a value below single precision's normal range keeps fewer digits),
/// the frequency axis is the double run's bit for bit, and the store holds
/// about half the bytes.
#[test]
fn single_precision_halves_a_large_acs_store() {
    use rspice_results::analysis_type::AnalysisType;
    use rspice_simulation_contract::config::{AcAnalysisConfig, AnalysisConfig, FrequencySweep};

    let deck = ladder_deck(300).replacen("PULSE", "DC 0 AC 1 PULSE", 1);
    let config = AnalysisConfig::Ac(AcAnalysisConfig {
        sweep_type: FrequencySweep::Linear,
        num_points: 1000,
        start_freq: 1e3,
        stop_freq: 1e9,
    });
    let double = crate::engine_bridge::EngineBridge::new()
        .run(&config, &deck)
        .expect("the AC runs");
    let mut single = double.clone();
    single.keep_in_single_precision();
    let convert =
        |result| crate::result_conversion::convert(result, AnalysisType::Ac, "AC", || 0.0);
    let (mut double, mut single) = (convert(double), convert(single));
    let bits = |values: Vec<f64>| {
        values
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>()
    };
    let rounded = |values: Vec<f64>| bits(values.into_iter().map(crate::results::single).collect());
    let wave = |analysis: &rspice_results::analysis_result::AnalysisResult, name: &str| {
        analysis
            .waveforms
            .iter()
            .find(|wave| wave.name.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("{name} in the AC"))
            .clone()
    };
    for node in ["n1", "n150", "n300"] {
        let (kept, solved) = (
            wave(&single, &format!("|V({node})|")),
            wave(&double, &format!("|V({node})|")),
        );
        assert_eq!(
            bits(kept.x.samples(..).collect()),
            bits(solved.x.samples(..).collect())
        );
        let (kept_parts, solved_parts) = (kept.complex.unwrap(), solved.complex.unwrap());
        assert_eq!(
            bits(kept_parts.real.samples(..).collect()),
            rounded(solved_parts.real.samples(..).collect()),
            "{node}'s real part is rounded"
        );
        assert_eq!(
            bits(kept_parts.imag.samples(..).collect()),
            rounded(solved_parts.imag.samples(..).collect()),
            "{node}'s imaginary part is rounded"
        );
        for (kept, solved) in kept.y.samples(..).zip(solved.y.samples(..)) {
            assert!(
                crate::results::holds_single(kept),
                "{node}'s magnitude is single"
            );
            assert!(
                (kept - solved).abs()
                    <= solved.abs() * 4.0 * f64::from(f32::EPSILON)
                        + 4.0 * f64::from(f32::from_bits(1)),
                "{node}'s magnitude {kept} against {solved}"
            );
        }
        for value in wave(&single, &format!("phase(V({node}))")).y.samples(..) {
            assert!(
                crate::results::holds_single(value),
                "{node}'s phase is single"
            );
        }
    }
    let (double_bytes, single_bytes) = (stored_bytes(&mut double), stored_bytes(&mut single));
    eprintln!("AC store: single {single_bytes} bytes, double {double_bytes}");
    assert!(
        single_bytes * 100 <= double_bytes * 55,
        "single precision stores {single_bytes} bytes, double {double_bytes}"
    );
}

/// The 300-rung ladder's AC over 1000 points, solved on one thread so the
/// heap it holds is counted, with or without `saves` before its end card.
fn ladder_ac(saves: Option<&str>) -> (crate::results::SimulationResult, usize) {
    use rspice_simulation_contract::config::{AcAnalysisConfig, AnalysisConfig, FrequencySweep};

    let mut deck = ladder_deck(300).replacen("PULSE", "DC 0 AC 1 PULSE", 1);
    if let Some(saves) = saves {
        deck = crate::netlist_preparation::splice_before_terminal_end_card(&deck, saves);
    }
    let config = AnalysisConfig::Ac(AcAnalysisConfig {
        sweep_type: FrequencySweep::Linear,
        num_points: 1000,
        start_freq: 1e3,
        stop_freq: 1e9,
    });
    let mut limits = rspice_core::ResourceLimits::default();
    limits.max_parallel_workers = 1;
    crate::test_memory::peak_heap(|| {
        crate::engine_bridge::EngineBridge::new()
            .with_resource_limits(limits)
            .run(&config, &deck)
            .expect("the AC runs")
    })
}

/// An AC whose deck saves two of the ladder's signals keeps only those two
/// while it solves, each the same samples as the AC keeping everything, and
/// holds a small part of the heap and the store the whole sweep takes.
#[test]
fn an_ac_keeps_only_its_saved_signals_while_it_solves() {
    use rspice_results::analysis_type::AnalysisType;

    let (all, all_peak) = ladder_ac(None);
    let (saved, saved_peak) = ladder_ac(Some(".SAVE V(n150) V(n300)"));
    let waves = |result: &crate::results::SimulationResult| {
        let crate::results::SimulationResult::Ac { waveforms, .. } = result else {
            panic!("an AC result");
        };
        waveforms.clone()
    };
    let (all_waves, saved_waves) = (waves(&all), waves(&saved));
    let mut names = saved_waves.keys().cloned().collect::<Vec<_>>();
    names.sort();
    assert_eq!(names, ["V(N150)", "V(N300)"]);
    assert!(
        all_waves.len() > 300,
        "{} signals kept whole",
        all_waves.len()
    );
    for name in &names {
        let bits = |wave: &crate::results::SampledWaveform| {
            wave.y_values
                .samples(..)
                .chain(wave.y_imag.iter().flatten().copied())
                .map(f64::to_bits)
                .collect::<Vec<_>>()
        };
        assert_eq!(bits(&saved_waves[name]), bits(&all_waves[name]), "{name}");
    }
    let convert =
        |result| crate::result_conversion::convert(result, AnalysisType::Ac, "AC", || 0.0);
    let (all_bytes, saved_bytes) = (
        stored_bytes(&mut convert(all)),
        stored_bytes(&mut convert(saved)),
    );
    eprintln!(
        "AC peak heap: saved {saved_peak} bytes, all {all_peak}; store: saved {saved_bytes}, all {all_bytes}"
    );
    assert!(
        saved_peak * 4 < all_peak,
        "heap {saved_peak} against {all_peak}"
    );
    assert!(
        saved_bytes * 50 < all_bytes,
        "store {saved_bytes} against {all_bytes}"
    );
}

/// The 300-rung ladder's source swept over 1001 DC points, solved on one
/// thread so the heap it holds is counted, with or without `saves` before its
/// end card.
fn ladder_dc(saves: Option<&str>) -> (crate::results::SimulationResult, usize) {
    use rspice_simulation_contract::config::{AnalysisConfig, DcSweepConfig};

    let mut deck = ladder_deck(300);
    if let Some(saves) = saves {
        deck = crate::netlist_preparation::splice_before_terminal_end_card(&deck, saves);
    }
    let config = AnalysisConfig::DcSweep(DcSweepConfig {
        source: "V1".to_owned(),
        start: 0.0,
        stop: 1.0,
        step: 1e-3,
        ..DcSweepConfig::default()
    });
    let mut limits = rspice_core::ResourceLimits::default();
    limits.max_parallel_workers = 1;
    crate::test_memory::peak_heap(|| {
        crate::engine_bridge::EngineBridge::new()
            .with_resource_limits(limits)
            .run(&config, &deck)
            .expect("the DC sweep runs")
    })
}

/// A DC sweep whose deck saves two of the ladder's signals keeps only those
/// two curves, each the same samples as the sweep keeping everything, and
/// holds a small part of the store the whole sweep takes. Its heap falls by
/// less: each point still holds every node's voltage and name, which every
/// reader of a DC point indexes by node, while the per-device values it no
/// longer holds were most of a point.
#[test]
fn a_dc_sweep_keeps_only_its_saved_signals_while_it_solves() {
    use rspice_results::analysis_type::AnalysisType;

    let (all, all_peak) = ladder_dc(None);
    let (saved, saved_peak) = ladder_dc(Some(".SAVE V(n150) V(n300)"));
    let waves = |result: &crate::results::SimulationResult| {
        let crate::results::SimulationResult::DcSweep { waveforms, .. } = result else {
            panic!("a DC sweep result");
        };
        waveforms.clone()
    };
    let (all_waves, saved_waves) = (waves(&all), waves(&saved));
    let mut names = saved_waves.keys().cloned().collect::<Vec<_>>();
    names.sort();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(
        all_waves.len() > 300,
        "{} signals kept whole",
        all_waves.len()
    );
    for name in &names {
        let bits = |wave: &crate::results::SampledWaveform| {
            wave.y_values
                .samples(..)
                .map(f64::to_bits)
                .collect::<Vec<_>>()
        };
        assert_eq!(bits(&saved_waves[name]), bits(&all_waves[name]), "{name}");
    }
    let convert =
        |result| crate::result_conversion::convert(result, AnalysisType::DcSweep, "DC", || 0.0);
    let (all_bytes, saved_bytes) = (
        stored_bytes(&mut convert(all)),
        stored_bytes(&mut convert(saved)),
    );
    eprintln!(
        "DC peak heap: saved {saved_peak} bytes, all {all_peak}; store: saved {saved_bytes}, all {all_bytes}"
    );
    assert!(
        saved_peak * 3 < all_peak,
        "heap {saved_peak} against {all_peak}"
    );
    assert!(
        saved_bytes * 50 < all_bytes,
        "store {saved_bytes} against {all_bytes}"
    );
}

/// A transient whose deck saves one resistor's power keeps the two voltages
/// and the current that power reads, not every node voltage, and holds a small
/// part of the heap the ladder's whole transient takes. The power is the
/// resistor's own `(V(n149) - V(n150))^2 / R` at every point, and a column of
/// the run's store, summed as each row was written: nothing reads the rows
/// back to sum it.
#[test]
fn saving_a_power_keeps_only_its_devices_leads() {
    use rspice_simulation_contract::config::{AnalysisConfig, TransientAnalysisConfig};

    let deck = ladder_deck(300);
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
    let powered =
        crate::netlist_preparation::splice_before_terminal_end_card(&deck, ".SAVE P(R150)");
    let (power, power_heap) = run(&powered);
    let crate::results::SimulationResult::Transient { waveforms, .. } = &power else {
        panic!("a transient result");
    };
    let wave = waveforms
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("P(R150)"))
        .map(|(_, wave)| wave)
        .unwrap_or_else(|| panic!("P(R150) in {:?}", waveforms.keys().collect::<Vec<_>>()));
    let watts = wave.y_values.samples(..).collect::<Vec<_>>();
    let (near, far) = (voltage(&all, "n149"), voltage(&all, "n150"));
    assert_eq!(
        watts.len(),
        near.len(),
        "the power has a value at every point"
    );
    for (row, &value) in watts.iter().enumerate() {
        let expected = (near[row] - far[row]).powi(2) / 100.0;
        assert!(
            (value - expected).abs() <= 1e-9 * expected.abs() + 1e-24,
            "row {row}: {value} W against {expected} W"
        );
    }
    eprintln!(
        "power peak heap: {power_heap} bytes, every signal {all_heap}; stored {:?}",
        power.transient_store().map(|store| store.bytes)
    );
    assert!(
        power.transient_store().is_some() && wave.y_values.is_stored(),
        "the power is a column of the run's store"
    );
    assert!(
        power_heap * 4 < all_heap,
        "a power holds {power_heap} bytes of heap, every signal {all_heap}"
    );
}

#[test]
fn the_blocks_patterns_take_the_place_of_the_depth() {
    let blocks = ["*".to_owned(), "x1.*".to_owned(), "x2.**".to_owned()];
    let mut save_all = policy(OutputSelectionMode::SaveAll);
    save_all.levels = Some(0);
    assert_eq!(
        engine_save_list(
            &save_all,
            Some(&blocks[..]),
            &[output("swing", "V(out)")],
            &[]
        )
        .map(|list| list.card())
        .as_deref(),
        Some(".SAVE V(*) V(x1.*) V(x2.**) I(*) I(x1.*) I(x2.**) V(out)"),
        "the patterns decide, not the depth"
    );
    let mut selected = policy(OutputSelectionMode::ExplicitOnly);
    selected.currents = SavedCurrents::Sources;
    assert_eq!(
        engine_save_list(
            &selected,
            Some(&blocks[2..]),
            &[output("swing", "V(out)")],
            &[]
        )
        .map(|list| list.card())
        .as_deref(),
        Some(".SAVE V(x2.**) I(x2.v*) I(x2.i*) I(x2.**.v*) I(x2.**.i*) V(out)"),
        "selected only keeps its outputs and the blocks kept at every level"
    );
    assert_eq!(
        engine_save_list(&selected, Some(&[][..]), &[output("swing", "V(out)")], &[])
            .map(|list| list.card())
            .as_deref(),
        Some(".SAVE V(out)")
    );
}

#[test]
fn a_block_left_out_of_the_patterns_stores_none_of_its_signals_but_what_an_output_reads() {
    // X1 kept by its own nets, X1.X2 skipped.
    let blocks = ["*".to_owned(), "x1.*".to_owned()];
    let names = kept_in(false, Some(&blocks[..]), "V(b)", |_| {});
    for name in ["a", "x1.mid", "i(r1)", "i(x1.r2)"] {
        assert!(holds(&names, name), "{name} in {names:?}");
    }
    for name in ["x1.x2.deep", "i(x1.x2.r3)"] {
        assert!(!holds(&names, name), "{name} in {names:?}");
    }
    let read = kept_in(false, Some(&blocks[..]), "V(x1.x2.deep)", |_| {});
    assert!(
        holds(&read, "x1.x2.deep") && !holds(&read, "i(x1.x2.r3)"),
        "an output inside a skipped block keeps what it reads: {read:?}"
    );
    let whole = kept_in(true, Some(&["x1.**".to_owned()][..]), "V(b)", |_| {});
    for name in ["x1.mid", "x1.x2.deep", "i(x1.x2.r3)", "b"] {
        assert!(holds(&whole, name), "{name} in {whole:?}");
    }
    assert!(
        !holds(&whole, "a") && !holds(&whole, "i(r1)"),
        "selected only keeps nothing at the top but its outputs: {whole:?}"
    );
}

/// Two comparators on a pulse train, each driving a digital net of its own.
const EVENTS: &str = "Event saves
V1 in 0 PULSE(0 1 0 1u 1u 5u 10u)
R1 in 0 1k
a1 [in] [dig1] adc
a2 [in] [dig2] adc
.model adc adc_bridge(in_low=0.4 in_high=0.6)
.end
";

/// The digital nets the event deck's transient keeps with digital events
/// `on` or off, for one output reading `reads`; lower case and sorted.
fn events_kept(on: bool, reads: &str) -> Vec<String> {
    use rspice_simulation_contract::config::{AnalysisConfig, TransientAnalysisConfig};

    let mut policy = policy(OutputSelectionMode::SaveAll);
    policy.digital_events = on;
    let deck = match engine_event_saves(&policy, &[output("read", reads)]) {
        Some(card) => crate::netlist_preparation::splice_before_terminal_end_card(EVENTS, &card),
        None => EVENTS.to_owned(),
    };
    let config = AnalysisConfig::Transient(TransientAnalysisConfig {
        stop_time: 30e-6,
        step_time: 1e-7,
        ..TransientAnalysisConfig::default()
    });
    let events = match crate::engine_bridge::EngineBridge::new().run(&config, &deck) {
        Ok(crate::results::SimulationResult::Transient { events, .. }) => events,
        Ok(_) => panic!("a transient result"),
        Err(error) => panic!("{error} running {deck}"),
    };
    let mut names = events
        .digital
        .iter()
        .map(|trace| trace.node_name.to_ascii_lowercase())
        .collect::<Vec<_>>();
    names.sort();
    names
}

#[test]
fn digital_events_off_keeps_only_the_event_nets_the_outputs_read() {
    let on = policy(OutputSelectionMode::SaveAll);
    assert_eq!(
        engine_event_saves(&on, &[output("q", "D(dig1)")]),
        None,
        "on writes no event saves"
    );
    let mut off = on;
    off.digital_events = false;
    assert_eq!(
        engine_event_saves(&off, &[output("q", "D(dig1)"), output("v", "V(in)")]).as_deref(),
        Some(".ESAVE dig1")
    );
    assert_eq!(
        engine_event_saves(&off, &[output("v", "V(in)")]).as_deref(),
        Some(".ESAVE none")
    );
    assert_eq!(events_kept(true, "V(in)"), ["dig1", "dig2"]);
    assert_eq!(events_kept(false, "D(dig1)"), ["dig1"]);
    assert_eq!(events_kept(false, "V(in)"), Vec::<String>::new());
}

/// Every signal inside an HDL design is asked for with OUTe's `.ESAVE all`,
/// to the depth chosen; its ports alone write no card, as before. Digital
/// events off still keeps the event nets the outputs read alone.
#[test]
fn every_hdl_signal_is_asked_for_with_esave_all_to_the_depth_chosen() {
    let mut policy = policy(OutputSelectionMode::SaveAll);
    let reads = [output("v", "V(in)")];
    assert_eq!(engine_event_saves(&policy, &reads), None);
    policy.hdl_signals = HdlSignals::Every { depth: None };
    assert_eq!(
        engine_event_saves(&policy, &reads).as_deref(),
        Some(".ESAVE all")
    );
    policy.hdl_signals = HdlSignals::Every {
        depth: std::num::NonZeroU32::new(2),
    };
    assert_eq!(
        engine_event_saves(&policy, &reads).as_deref(),
        Some(".ESAVE all depth=2")
    );
    policy.digital_events = false;
    assert_eq!(
        engine_event_saves(&policy, &reads).as_deref(),
        Some(".ESAVE none")
    );
}
