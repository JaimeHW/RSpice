//! What a test uses of the things its run set's rows vary.

use std::collections::HashMap;

use rspice_design::schematic::component_type::ComponentType;
use rspice_design::schematic::owned::Schematic;
use rspice_design::stimulus_library::library::StimulusLibrary;
use rspice_design_model::Point;
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;
use rspice_simulation_contract::run_set::PRINCIPAL_VALUE;
use rspice_vocabulary::hierarchy_path::InstancePath;

use super::*;

/// A row `id` that varies `target` over two values.
fn row(id: &str, kind: RunSetDimensionKind, target: AxisTarget) -> RunSetDimension {
    let mut row = RunSetDimension::new(id, kind, &["1", "2"]);
    row.target = target;
    row
}

/// The values a test with the variable `vdd` = 5 uses on a drawing of `parts`
/// (a kind, a name, a value and parameters each), for `rows`.
fn read(
    parts: &[(ComponentType, &str, &str, &str)],
    rows: Vec<RunSetDimension>,
    reference: ReferencePoint,
) -> OwnValues {
    let mut drawing = Schematic::default();
    for (index, (kind, name, value, params)) in parts.iter().enumerate() {
        let id = index as u64 + 1;
        let mut part = Component::new(id, *kind, Point::new(400 * id as i32, 0))
            .with_name_value(*name, *value);
        part.params = (*params).to_owned();
        drawing.document_mut_for_test().components.push(part);
    }
    let vdd = DesignVariable::new("vdd", "5", DesignVariableQuantity::Voltage, "", None, true)
        .expect("a well-formed variable");
    let buffers = HashMap::<String, Schematic>::new();
    let run_set = RunSetState {
        dimensions: rows,
        ..RunSetState::default()
    };
    own_values(
        &run_set,
        reference,
        &EffectiveDesignVariables::own(&[vdd]),
        &ModelCatalog::default(),
        &[],
        Some(TestDrawing {
            root: drawing.document(),
            root_view: &CellViewRef::new("work", "top", "schematic"),
            hierarchy: &HierarchySource::from_buffers(&buffers),
            stimuli: &TestStimuli::of_test(
                &StimulusLibrary::default(),
                std::borrow::Cow::Owned(CellViewRef::new("work", "top", "schematic")),
                &[],
            ),
        }),
    )
}

#[test]
fn each_row_reads_the_value_its_test_uses() {
    let source = |name: &str| AxisTarget::Source {
        name: Some(name.to_owned()),
    };
    let own = read(
        &[
            (ComponentType::VoltageSource, "V1", "{vdd/2}", ""),
            (ComponentType::VoltageSourcePulse, "V2", "0", "dc=1.5 v2=3"),
            // An AC source's own value is its AC magnitude; its level is `dc`.
            (ComponentType::VoltageSourceAc, "VSS", "1", "dc=-1.8"),
            (ComponentType::Resistor, "R1", "2.2k", ""),
        ],
        vec![
            row(
                "variable",
                RunSetDimensionKind::Parameter,
                AxisTarget::Variable {
                    name: Some("VDD".to_owned()),
                },
            ),
            row("level", RunSetDimensionKind::Source, source("V1")),
            row("waveform", RunSetDimensionKind::Source, source("V2")),
            row(
                "supply",
                RunSetDimensionKind::Supply,
                AxisTarget::Supply {
                    sources: vec!["VSS".to_owned()],
                },
            ),
            row(
                "part",
                RunSetDimensionKind::InstanceParameter,
                AxisTarget::InstanceParameter {
                    part: Some(InstancePath::root().child("R1").expect("a path")),
                    parameter: PRINCIPAL_VALUE.to_owned(),
                },
            ),
            row(
                "temperature",
                RunSetDimensionKind::Temperature,
                AxisTarget::Temperature,
            ),
        ],
        ReferencePoint::at(85.0).expect("a temperature"),
    );
    let expected = [
        ("variable", 5.0),
        ("level", 2.5),
        ("waveform", 1.5),
        // A listed voltage is what the source is set to, without its sign.
        ("supply", 1.8),
        ("part", 2200.0),
        ("temperature", 85.0),
    ];
    assert_eq!(
        own,
        expected
            .into_iter()
            .map(|(row, value)| (row.to_owned(), OwnValue::Number(value)))
            .collect::<OwnValues>()
    );
}

#[test]
fn a_row_with_nothing_of_the_tests_own_has_no_value() {
    let own = read(
        &[(ComponentType::VoltageSourcePulse, "V2", "0", "v2=3")],
        vec![
            // No DC level stands on this source's card, and the design has no
            // source V9 and no part R9.
            row(
                "waveform",
                RunSetDimensionKind::Source,
                AxisTarget::Source {
                    name: Some("V2".to_owned()),
                },
            ),
            row(
                "gone",
                RunSetDimensionKind::Source,
                AxisTarget::Source {
                    name: Some("V9".to_owned()),
                },
            ),
            row(
                "part",
                RunSetDimensionKind::InstanceParameter,
                AxisTarget::InstanceParameter {
                    part: Some(InstancePath::root().child("R9").expect("a path")),
                    parameter: PRINCIPAL_VALUE.to_owned(),
                },
            ),
        ],
        ReferencePoint::default(),
    );
    assert_eq!(own, OwnValues::default());
}

#[test]
fn a_model_files_row_is_nominal_at_the_section_the_test_chooses() {
    let (models, choices) = crate::model_sources::tests::process_file(Some("ff"));
    let file = choices[0].file.clone();
    let mut sections =
        RunSetDimension::new("sections", RunSetDimensionKind::ModelSection, &["ss", "ff"]);
    sections.target = AxisTarget::ModelFile {
        file: Some(file.clone()),
    };
    let run_set = RunSetState {
        dimensions: vec![sections],
        ..RunSetState::default()
    };
    let own = own_values(
        &run_set,
        ReferencePoint::default(),
        &EffectiveDesignVariables::default(),
        &models,
        &choices,
        None,
    );
    assert_eq!(
        run_set.nominal_sections(&own).of(&file),
        Some(["ff".to_owned()].as_slice())
    );
}
