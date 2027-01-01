use super::*;
use crate::analysis_kind::AnalysisKind;
use crate::design_variable::DesignVariableRange;
use crate::options::NodeVoltage;
use crate::run_set::{RunSetDimension, RunSetDimensionKind};
use crate::small_signal_sweep::VariableSweep;
use rspice_results::specification::{SpecEntry, SpecPointScope};

fn variable(name: &str, expression: &str) -> DesignVariable {
    DesignVariable::new(
        name,
        expression,
        DesignVariableQuantity::Dimensionless,
        "",
        None,
        false,
    )
    .expect("a valid variable")
}

/// A test that reads `vdd` in every kind of place.
fn read_everywhere() -> (
    Vec<DesignVariable>,
    SimulationPlan,
    RunSetState,
    SimulationOptions,
    Vec<SpecificationDefinition>,
) {
    let mut half = variable("half", "vdd/2");
    half.allowed_range = Some(DesignVariableRange {
        minimum: "0".to_owned(),
        maximum: "VDD".to_owned(),
    });
    let mut plan = SimulationPlan::new();
    let transient = plan.instances()[0].id();
    plan.edit(transient, |draft| {
        let AnalysisDraft::Transient(draft) = draft else {
            unreachable!("a fresh plan is one transient")
        };
        draft.stop = "{2*vdd*vdd2}".to_owned();
    })
    .expect("its settings");
    let (ac, _) = plan.insert(AnalysisKind::Ac).expect("an AC");
    plan.edit(ac, |draft| {
        let AnalysisDraft::Ac(draft) = draft else {
            unreachable!("an AC's draft is an AC's")
        };
        draft.over = Some(VariableSweep {
            variable: "vdd".to_owned(),
            start: "1".to_owned(),
            stop: "{vdd}".to_owned(),
            points: "5".to_owned(),
            spacing: 2,
            frequency: "1k".to_owned(),
        });
    })
    .expect("its settings");
    let mut row = RunSetDimension::new("row", RunSetDimensionKind::Parameter, &["3", "3.6"]);
    row.name = "vdd".to_owned();
    row.target = AxisTarget::Variable {
        name: Some("vdd".to_owned()),
    };
    let run_set = RunSetState {
        dimensions: vec![row],
        ..RunSetState::default()
    };
    let mut options = SimulationOptions::default();
    options.initial_conditions.push(NodeVoltage {
        net: "out".to_owned(),
        value: "vdd/2".to_owned(),
    });
    let mut measured = SpecificationDefinition::new_from_projection(&SpecEntry {
        measurement: "rise".to_owned(),
        expression: String::new(),
        min: None,
        max: Some(1.0),
        unit: "s".to_owned(),
        scope: SpecPointScope::AllPoints,
    });
    measured.define_measurement = true;
    measured.expression = ".MEAS TRAN rise WHEN V(vdd)=vdd/2 RISE=1".to_owned();
    (
        vec![variable("vdd", "3.3"), half],
        plan,
        run_set,
        options,
        vec![measured],
    )
}

/// Every place that reads a variable counts as a use of it and follows its
/// rename, so that after one the new name has the places of the old.
#[test]
fn every_place_that_reads_a_variable_is_listed_and_follows_its_rename() {
    let (variables, analyses, run_set, options, specifications) = read_everywhere();
    let readers = VariableReaders {
        variables: &variables,
        analyses: &analyses,
        run_set: &run_set,
        options: &options,
        specifications: &specifications,
    };
    let uses = VariableUses::of(readers);
    let places = uses.places("VDD").to_vec();
    assert_eq!(
        places,
        [
            "variable half",
            "variable half maximum",
            "Transient Stop time",
            "AC Stop",
            "swept by AC",
            "row vdd of Corners & sweeps",
            "initial condition of out",
            "measurement rise",
        ]
    );
    assert_eq!(uses.places("vdd2"), ["Transient Stop time"]);

    let renamed = renamed_readers(readers, "vdd", "vsup").expect("every place takes it");
    assert_eq!(renamed.places, places.len());
    let after = VariableReaders {
        variables: renamed.variables.as_deref().expect("half reads it"),
        analyses: renamed.analyses.as_ref().expect("the analyses read it"),
        run_set: renamed.run_set.as_ref().expect("a row sweeps it"),
        options: renamed.options.as_ref().expect("a net starts from it"),
        specifications: renamed.specifications.as_deref().expect("a card reads it"),
    };
    let moved = VariableUses::of(after);
    assert!(moved.places("vdd").is_empty());
    assert_eq!(
        moved.places("vsup"),
        places
            .iter()
            .map(|place| place.replace("row vdd", "row vsup"))
            .collect::<Vec<_>>()
    );
    assert_eq!(moved.places("vdd2"), ["Transient Stop time"]);
    assert_eq!(
        after.specifications[0].expression,
        ".MEAS TRAN rise WHEN V(vdd)=vsup/2 RISE=1"
    );
    assert_eq!(after.variables[0].name, "vdd", "its own name is not a use");
}

/// The way back gives each part what it read before the rename, capitals and
/// places that read the new name already included, and turns the name back in
/// a part edited since.
#[test]
fn the_way_back_of_a_rename_gives_back_what_stood_there() {
    let (variables, mut analyses, run_set, options, specifications) = read_everywhere();
    let (other, _) = analyses.insert(AnalysisKind::Transient).expect("a second");
    let stop = |plan: &mut SimulationPlan, at: usize, text: &str| {
        let id = plan.instances()[at].id();
        plan.edit(id, |draft| {
            if let AnalysisDraft::Transient(draft) = draft {
                draft.stop = text.to_owned();
            }
        })
        .expect("its settings");
    };
    let second = analyses
        .instances()
        .iter()
        .position(|instance| instance.id() == other)
        .expect("it is listed");
    stop(&mut analyses, second, "{VSUP*VDD}");
    let before = VariableReaders {
        variables: &variables,
        analyses: &analyses,
        run_set: &run_set,
        options: &options,
        specifications: &specifications,
    };
    let renamed = renamed_readers(before, "vdd", "vsup").expect("every place takes it");
    let mut left = renamed.analyses.expect("the analyses read it");
    // The first one is edited after the rename.
    stop(&mut left, 0, "{3*vsup}");
    let after = VariableReaders {
        variables: renamed.variables.as_deref().expect("half reads it"),
        analyses: &left,
        run_set: renamed.run_set.as_ref().expect("a row sweeps it"),
        options: renamed.options.as_ref().expect("a net starts from it"),
        specifications: renamed.specifications.as_deref().expect("a card reads it"),
    };
    let back = readers_before_rename(after, before, "vdd", "vsup").expect("every place");
    assert_eq!(back.variables.as_deref(), Some(variables.as_slice()));
    assert_eq!(
        back.run_set.expect("the row").dimensions,
        run_set.dimensions
    );
    assert_eq!(
        back.options.expect("the net").initial_conditions,
        options.initial_conditions
    );
    assert_eq!(
        back.specifications.as_deref(),
        Some(specifications.as_slice())
    );
    let analyses = back.analyses.expect("the analyses");
    let stop = |at: usize| match analyses.instances()[at].draft() {
        AnalysisDraft::Transient(draft) => draft.stop.clone(),
        _ => String::new(),
    };
    assert_eq!(stop(second), "{VSUP*VDD}");
    assert_eq!(stop(0), "{3*vdd}");
}

/// A rename changes whole names and nothing that only looks like one.
#[test]
fn a_rename_changes_whole_names_alone() {
    let renamed = |text: &str| renamed_in_expression(text, "u", "gain");
    for (text, after) in [
        ("u", Some("gain")),
        ("2*(U + u2)*10u/u", Some("2*(gain + u2)*10u/gain")),
        ("max(u, 1e-3)", Some("max(gain, 1e-3)")),
        ("u2*10u", None),
        ("3.3", None),
        ("", None),
    ] {
        assert_eq!(renamed(text).as_deref(), after, "{text}");
    }
}

/// In a measurement the words of the card, its name and its nets stay.
#[test]
fn a_rename_leaves_the_words_of_a_measurement() {
    for (card, from, after) in [
        (
            ".MEAS TRAN td TRIG V(td) VAL=td TD=5n TARG V(out) VAL='td/2' RISE=LAST",
            "td",
            Some(".MEAS TRAN td TRIG V(td) VAL=vx TD=5n TARG V(out) VAL='vx/2' RISE=LAST"),
        ),
        (
            ".MEAS TRAN m  FIND I(R1) AT={at*2}",
            "at",
            Some(".MEAS TRAN m  FIND I(R1) AT={vx*2}"),
        ),
        (".MEAS TRAN m MAX V(out) FROM=1n TO=5n", "m", None),
    ] {
        assert_eq!(
            Written::Card.renamed(card, from, "vx").as_deref(),
            after,
            "{card}"
        );
    }
}
