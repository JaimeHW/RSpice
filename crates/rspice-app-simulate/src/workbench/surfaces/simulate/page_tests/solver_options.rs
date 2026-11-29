//! Effective solver-policy precision and transaction validation.

use super::super::page_solver;
use super::{OptionsDialogState, SimulationOptions};
use crate::workbench::simulate::test_host::SimulateTestHost;

/// A preset is one of the engine's four and decides the tolerances,
/// iteration limits and convergence aids: Accurate's tight tolerances reach
/// the deck, while the plan's temperature, TNOM and seed are the engineer's
/// own and reach it unchanged. The plan then is Accurate; a field edited
/// away from it is no preset at all.
#[test]
fn a_preset_sets_what_it_decides_and_leaves_the_temperature_alone() {
    let mut harness = SimulateTestHost::harness();
    crate::workbench::simulate::chrome::commit_reference_pvt(
        &mut harness.cx(),
        crate::product::ProcessCorner::TT,
        85.0,
    )
    .expect("the run set takes 85 degrees");
    page_solver::commit_field(&mut harness.cx(), page_solver::Field::Tnom, "25")
        .expect("TNOM takes 25");
    page_solver::commit_field(&mut harness.cx(), page_solver::Field::Seed, "42")
        .expect("the seed takes 42");

    let offered: Vec<&str> = SimulationOptions::PRESETS
        .iter()
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(offered, ["Fast", "Balanced", "Accurate", "Robust"]);
    assert!(page_solver::apply_preset(&mut harness.cx(), 2));

    let options = &harness.model.sim_setup.options;
    assert_eq!(options.preset_name(), Some("Accurate"));
    let accurate = SimulationOptions::accurate();
    assert_eq!(
        (options.reltol, options.vntol, options.iabstol, options.itl1),
        (
            accurate.reltol,
            accurate.vntol,
            accurate.iabstol,
            accurate.itl1
        )
    );
    let deck = rspice_simulation::analysis_preparation::apply_simulation_options_to_netlist(
        "accuracy\nV1 in 0 1\nR1 in 0 1k\n.op\n.end\n",
        &harness.model.sim_setup.options_block(),
    );
    let lines: Vec<&str> = deck.lines().map(str::trim).collect();
    for line in [
        "+ TEMP=85",
        "+ TNOM=25",
        "+ SEED=42",
        "+ RELTOL=1e-4",
        "+ VNTOL=1e-7",
        "+ IABSTOL=1e-14",
        "+ ITL1=100",
    ] {
        assert!(lines.contains(&line), "the deck lacks {line}:\n{deck}");
    }

    page_solver::commit_field(&mut harness.cx(), page_solver::Field::Reltol, "2e-4")
        .expect("RELTOL takes 2e-4");
    assert_eq!(harness.model.sim_setup.options.preset_name(), None);
    assert!(page_solver::apply_preset(&mut harness.cx(), 3));
    assert_eq!(
        harness.model.sim_setup.options.preset_name(),
        Some("Robust"),
        "Robust is offered too"
    );
}

/// The plan holds one current tolerance: the number the page shows, the deck
/// states and the engine's convergence test reads, whichever preset came first.
#[test]
fn the_current_tolerance_is_one_stored_number_the_engine_reads() {
    let mut harness = SimulateTestHost::harness();
    assert!(page_solver::apply_preset(&mut harness.cx(), 0));
    harness.model.sim_setup.session.options_draft.iabstol = "1e-10".to_owned();
    page_solver::commit_draft(&mut harness.cx());

    let options = &harness.model.sim_setup.options;
    let stored = serde_json::to_value(options).unwrap();
    assert!(stored.get("abstol").is_none(), "{stored}");
    assert_eq!(options.iabstol, 1e-10);
    let deck = rspice_simulation::analysis_preparation::apply_simulation_options_to_netlist(
        "current tolerance\nV1 in 0 1\nR1 in 0 1k\n.op\n.end\n",
        &harness.model.sim_setup.options_block(),
    );
    let stated: Vec<&str> = deck
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("+ ABSTOL") || line.starts_with("+ IABSTOL"))
        .collect();
    assert_eq!(stated, ["+ IABSTOL=1e-10"], "{deck}");
    let parsed = rspice_core::Netlist::parse(&deck).expect("the deck parses");
    assert_eq!(
        rspice_simulation::netlist_preparation::build_engine_config(&parsed)
            .convergence_config
            .current_abstol,
        1e-10
    );
}

/// A plan states no step ceiling until one is typed: a 100 s transient with a
/// 10 ms step steps at up to 10 ms, not at a hidden 1 ms. A typed value is a
/// real ceiling.
#[test]
fn a_plan_states_no_step_ceiling_until_one_is_typed() {
    const DECK: &str = "start-up\nV1 in 0 PULSE(0 1 0 1 1 100 200)\nR1 in out 1k\nC1 out 0 1m\n.tran 10m 100\n.end\n";
    let mut harness = SimulateTestHost::harness();
    assert_eq!(
        harness.model.sim_setup.session.options_draft.max_timestep,
        ""
    );

    let deck = rspice_simulation::analysis_preparation::apply_simulation_options_to_netlist(
        DECK,
        &harness.model.sim_setup.options_block(),
    );
    assert!(!deck.contains("MAXTIMESTEP"), "{deck}");
    let parsed = rspice_core::Netlist::parse(&deck).expect("the deck parses");
    let config = rspice_simulation::netlist_preparation::build_engine_config(&parsed);
    assert!(
        config.max_timestep.is_infinite(),
        "the engine's ceiling is the transient's own step, got {}",
        config.max_timestep
    );

    harness.model.sim_setup.session.options_draft.max_timestep = "2m".to_owned();
    page_solver::commit_draft(&mut harness.cx());
    let deck = rspice_simulation::analysis_preparation::apply_simulation_options_to_netlist(
        DECK,
        &harness.model.sim_setup.options_block(),
    );
    assert!(
        deck.lines().any(|line| line.trim() == "+ MAXTIMESTEP=2e-3"),
        "{deck}"
    );
    let parsed = rspice_core::Netlist::parse(&deck).expect("the deck parses");
    assert_eq!(
        rspice_simulation::netlist_preparation::build_engine_config(&parsed).max_timestep,
        2e-3
    );
}

/// A plan's temperature is one stored value, the run set's reference point:
/// the options record keeps no copy for an edit to drift, and the deck states
/// the reference.
#[test]
fn the_plan_temperature_is_the_run_sets_reference_alone() {
    let mut harness = SimulateTestHost::harness();
    crate::workbench::simulate::chrome::commit_reference_pvt(
        &mut harness.cx(),
        crate::product::ProcessCorner::TT,
        85.0,
    )
    .expect("the run set takes 85 degrees");
    harness.model.sim_setup.session.options_draft.itl1 = "73".to_owned();
    page_solver::commit_draft(&mut harness.cx());

    let stored = serde_json::to_value(&harness.model.sim_setup.options).unwrap();
    assert!(stored.get("temp").is_none(), "{stored}");
    assert_eq!(
        harness.model.sim_setup.reference_pvt.temperature_celsius,
        85.0
    );
    let deck = rspice_simulation::analysis_preparation::apply_simulation_options_to_netlist(
        "temperature\nV1 in 0 1\nR1 in 0 1k\n.op\n.end\n",
        &harness.model.sim_setup.options_block(),
    );
    assert!(
        deck.lines().any(|line| line.trim() == "+ TEMP=85"),
        "{deck}"
    );
    let parsed = rspice_core::Netlist::parse(&deck).expect("the deck parses");
    assert_eq!(
        rspice_simulation::netlist_preparation::build_engine_config(&parsed).temperature,
        85.0 + 273.15
    );
}

#[test]
fn solver_options_iteration_edit_preserves_precise_temperatures() {
    const REFERENCE: f64 = 27.123_456_789;
    let mut harness = SimulateTestHost::harness();
    crate::workbench::simulate::chrome::commit_reference_pvt(
        &mut harness.cx(),
        crate::product::ProcessCorner::TT,
        REFERENCE,
    )
    .expect("the run set takes a precise reference");
    let options = SimulationOptions {
        tnom: -40.123_456_789,
        ..harness.model.sim_setup.options.clone()
    };
    page_solver::commit_options_transaction(&mut harness.cx(), &options)
        .expect("valid temperatures commit through the plan transaction");
    harness.model.sim_setup.session.options_draft.itl1 = "73".to_owned();
    page_solver::commit_draft(&mut harness.cx());

    let mut expected = options;
    expected.itl1 = 73;
    assert_eq!(
        serde_json::to_value(&harness.model.sim_setup.options).unwrap(),
        serde_json::to_value(&expected).unwrap(),
        "editing the iteration budget changed an unrelated authored option"
    );
    assert!(!harness.model.analysis_lifecycle_status.is_refusal());
    assert_eq!(
        harness
            .model
            .sim_setup
            .reference_pvt
            .temperature_celsius
            .to_bits(),
        REFERENCE.to_bits()
    );
}

#[test]
fn solver_options_invalid_drafts_cannot_replace_effective_policy() {
    type Edit = fn(&mut OptionsDialogState, &str);
    let fields: [(&str, Edit, &[&str]); 7] = [
        (
            "tnom",
            |draft, value| draft.tnom = value.to_owned(),
            &["NaN", "inf", "-273.15"],
        ),
        (
            "trtol",
            |draft, value| draft.trtol = value.to_owned(),
            &["0", "-1"],
        ),
        (
            "transient_lte_reltol",
            |draft, value| draft.transient_lte_reltol = value.to_owned(),
            &["0", "-1"],
        ),
        (
            "transient_lte_abstol",
            |draft, value| draft.transient_lte_abstol = value.to_owned(),
            &["0", "-1"],
        ),
        (
            "gmin",
            |draft, value| draft.gmin = value.to_owned(),
            &["-1"],
        ),
        (
            "bypass_reltol",
            |draft, value| draft.bypass_reltol = value.to_owned(),
            &["-1"],
        ),
        (
            "bypass_abstol",
            |draft, value| draft.bypass_abstol = value.to_owned(),
            &["-1"],
        ),
    ];
    for (name, edit, values) in fields {
        for value in values {
            let mut harness = SimulateTestHost::harness();
            let before = serde_json::to_value(&harness.model.sim_setup.options).unwrap();
            edit(&mut harness.model.sim_setup.session.options_draft, value);
            page_solver::commit_draft(&mut harness.cx());
            assert!(
                harness.model.analysis_lifecycle_status.is_refusal(),
                "{name}={value} was accepted"
            );
            assert!(
                harness
                    .model
                    .analysis_lifecycle_status
                    .message()
                    .contains(name),
                "the refusal must identify {name}"
            );
            assert_eq!(
                serde_json::to_value(&harness.model.sim_setup.options).unwrap(),
                before,
                "invalid {name} changed effective options"
            );
        }
    }
}

#[test]
fn solver_options_transaction_rejects_invalid_policy_before_mutation() {
    let mut harness = SimulateTestHost::harness();
    let before = serde_json::to_value(&harness.model.sim_setup.options).unwrap();
    let invalid = SimulationOptions {
        tnom: f64::NAN,
        ..harness.model.sim_setup.options.clone()
    };
    let error = page_solver::commit_options_transaction(&mut harness.cx(), &invalid)
        .expect_err("the effective-options transaction must validate its own input");
    assert!(
        error.contains("tnom"),
        "the refusal must identify the invalid field: {error}"
    );
    assert_eq!(
        serde_json::to_value(&harness.model.sim_setup.options).unwrap(),
        before
    );
}

#[test]
fn simulation_compatibility_commits_through_the_solver_transaction() {
    use crate::simulation::dialog::SimulationCompatibility;
    let mut harness = SimulateTestHost::harness();
    harness.model.sim_setup.session.options_draft.compatibility = SimulationCompatibility::Xyce;
    page_solver::commit_draft(&mut harness.cx());
    assert!(!harness.model.analysis_lifecycle_status.is_refusal());
    assert_eq!(
        harness.model.sim_setup.options.compatibility,
        SimulationCompatibility::Xyce
    );
    let deck = rspice_simulation::analysis_preparation::apply_simulation_options_to_netlist(
        "solver choice\nV1 in 0 1\nR1 in 0 1k\n.end\n",
        &harness.model.sim_setup.options_block(),
    );
    let parsed = rspice_core::Netlist::parse(&deck).unwrap();
    assert_eq!(
        rspice_simulation::netlist_preparation::build_engine_config(&parsed).spice_dialect,
        rspice_core::SpiceDialect::Xyce
    );
    harness.model.sim_setup.session.options_draft.itl1 = "81".into();
    page_solver::commit_draft(&mut harness.cx());
    assert_eq!(
        harness.model.sim_setup.options.compatibility,
        SimulationCompatibility::Xyce
    );
    assert_eq!(harness.model.sim_setup.options.itl1, 81);
}

/// The deck the plan's options write over a one-resistor circuit, a line at
/// a time.
fn option_lines(model: &crate::workbench::app_state::Model) -> Vec<String> {
    rspice_simulation::analysis_preparation::apply_simulation_options_to_netlist(
        "options\nV1 in 0 1\nR1 in 0 1k\n.op\n.end\n",
        &model.sim_setup.options_block(),
    )
    .lines()
    .map(|line| line.trim().to_owned())
    .collect()
}

/// A value that is not a number, or that its option does not take, is
/// refused on its field with what to type instead: the plan keeps what it
/// held and the field keeps what was typed, until a value it takes commits.
#[test]
fn a_refused_field_keeps_its_text_and_says_what_to_change() {
    use page_solver::Field;
    let mut harness = SimulateTestHost::harness();
    let before = harness.model.sim_setup.options.clone();

    for (field, typed, reason) in [
        (Field::Reltol, "abc", "Type a number above 0, such as 1e-3."),
        (
            Field::Reltol,
            "-1e-3",
            "Type a number above 0, such as 1e-3.",
        ),
        (
            Field::Itl1,
            "2.5",
            "Type a whole number above 0, such as 50.",
        ),
        (
            Field::Pivrel,
            "2",
            "Type a number above 0 and at most 1, such as 1e-3.",
        ),
        (
            Field::Tnom,
            "-300",
            "Type a temperature above -273.15 \u{b0}C, such as 27.",
        ),
        (
            Field::MaxTimestep,
            "1e-16",
            "Type a number above the minimum timestep, 1e-15, or leave the field empty.",
        ),
    ] {
        assert_eq!(
            page_solver::commit_field(&mut harness.cx(), field, typed),
            Err(reason.to_owned()),
            "{field:?} took {typed:?}"
        );
        let refused = harness
            .state
            .options
            .refused
            .as_ref()
            .expect("the field is refused");
        assert_eq!((refused.field, refused.text.as_str()), (field, typed));
    }
    assert_eq!(
        serde_json::to_value(&harness.model.sim_setup.options).unwrap(),
        serde_json::to_value(&before).unwrap(),
        "a refused value leaves the plan as it was"
    );

    assert_eq!(
        page_solver::commit_field(&mut harness.cx(), Field::MaxTimestep, "1n"),
        Ok(true)
    );
    assert!(harness.state.options.refused.is_none());
    assert_eq!(harness.model.sim_setup.options.max_timestep, Some(1e-9));
    assert!(option_lines(&harness.model).contains(&"+ MAXTIMESTEP=1e-9".to_owned()));
}

/// A field's Reset to default puts back the value an untouched plan holds,
/// and the deck stops stating it.
#[test]
fn a_fields_reset_puts_back_its_default() {
    use page_solver::Field;
    let mut harness = SimulateTestHost::harness();
    page_solver::commit_field(&mut harness.cx(), Field::Gmin, "1e-9").expect("GMIN takes 1e-9");
    page_solver::commit_field(&mut harness.cx(), Field::Seed, "7").expect("the seed takes 7");
    let lines = option_lines(&harness.model);
    assert!(lines.contains(&"+ GMIN=1e-9".to_owned()), "{lines:?}");
    assert!(lines.contains(&"+ SEED=7".to_owned()), "{lines:?}");

    page_solver::reset_field(&mut harness.cx(), Field::Gmin);
    page_solver::reset_field(&mut harness.cx(), Field::Seed);

    let options = &harness.model.sim_setup.options;
    assert_eq!(options.gmin, SimulationOptions::default().gmin);
    assert_eq!(options.statistical_seed, None);
    let lines = option_lines(&harness.model);
    assert!(
        !lines
            .iter()
            .any(|line| line.starts_with("+ GMIN") || line.starts_with("+ SEED")),
        "{lines:?}"
    );
}

/// Reset to defaults puts every field of the form back as one step of Undo,
/// and keeps the initial conditions and node sets, which are the design's
/// and have no default.
#[test]
fn reset_to_defaults_puts_every_field_back_in_one_step() {
    use page_solver::Field;
    let mut harness = SimulateTestHost::harness();
    let mut options = harness.model.sim_setup.options.clone();
    options.initial_conditions = vec![rspice_simulation_contract::options::NodeVoltage {
        net: "in".to_owned(),
        value: "0.5".to_owned(),
    }];
    options.method = crate::simulation::dialog::IntegrationMethod::Gear2;
    options.bypass_enabled = true;
    page_solver::commit_options_transaction(&mut harness.cx(), &options)
        .expect("the plan takes the options");
    page_solver::commit_field(&mut harness.cx(), Field::Reltol, "1e-2").expect("RELTOL takes 1e-2");
    page_solver::commit_field(&mut harness.cx(), Field::Tnom, "30").expect("TNOM takes 30");
    let edited = serde_json::to_value(&harness.model.sim_setup.options).unwrap();
    assert!(page_solver::resets_anything(&harness.model));

    page_solver::reset_to_defaults(&mut harness.cx());
    assert!(
        !page_solver::resets_anything(&harness.model),
        "with every field at its default there is nothing left to reset"
    );

    let reset = &harness.model.sim_setup.options;
    let expected = SimulationOptions {
        initial_conditions: options.initial_conditions.clone(),
        ..SimulationOptions::default()
    };
    assert_eq!(
        serde_json::to_value(reset).unwrap(),
        serde_json::to_value(&expected).unwrap()
    );
    let lines = option_lines(&harness.model);
    assert!(
        !lines
            .iter()
            .any(|line| ["+ RELTOL", "+ TNOM", "+ METHOD", "+ BYPASS"]
                .iter()
                .any(|key| line.starts_with(key))),
        "{lines:?}"
    );

    harness
        .model
        .undo_simulation_setup()
        .expect("a setup step to undo")
        .expect("the step undoes");
    assert_eq!(
        serde_json::to_value(&harness.model.sim_setup.options).unwrap(),
        edited,
        "one Undo takes the whole reset back"
    );
}
