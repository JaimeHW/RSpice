//! What the library says uses a stimulus: the sources that follow it, and
//! each test's choice of it for a source on its testbench.

use super::{edit_family, library};
use crate::state::stimulus_library::definition::StimulusDefinition;
use crate::state::{Component, ComponentType};
use crate::workbench::design::test_host::DesignTestHost;

/// A stimulus no source follows, but the open test chooses for VIN, is in
/// use once, by VIN: the browser's In use scope, its row's count and its
/// search by instance all read it.
#[test]
fn a_stimulus_a_test_chooses_is_in_use() {
    let mut host = DesignTestHost::default();
    let model = &mut host.model;
    let mut vin = Component::new(
        41,
        ComponentType::VoltageSourcePulse,
        rspice_design_model::Point::new(0, 0),
    );
    vin.name = "VIN".to_owned();
    model.schematic.document_mut_for_test().components.push(vin);
    let tone =
        StimulusDefinition::new("vin_tone", ComponentType::VoltageSourceSin).expect("a stimulus");
    let id = tone.id();
    model
        .workspace
        .content
        .stimulus_library
        .insert(tone)
        .expect("the library takes it");
    model
        .choose_test_stimulus(41, id)
        .expect("the test chooses the tone");

    let uses = model.stimulus_use_index();
    assert_eq!(uses.count(id), 1, "a chosen stimulus is in use");
    assert_eq!(uses.references(id).collect::<Vec<_>>(), ["VIN"]);
}

/// A sine switched to Pulse keeps its delay, its DC level and its AC, and
/// the status line names the sine's values Pulse has no field for. Switched
/// back, a sine has a field for everything the pulse holds, and nothing is
/// said.
#[test]
fn a_type_change_names_the_values_it_could_not_keep() {
    use crate::state::stimulus_library::definition::StimulusFamily;

    let mut host = DesignTestHost::default();
    let mut tone =
        StimulusDefinition::new("vin_tone", ComponentType::VoltageSourceSin).expect("a stimulus");
    for (field, value) in [
        ("vo", "1"),
        ("va", "2"),
        ("freq", "1k"),
        ("td", "1u"),
        ("dc", "0.5"),
        ("ac", "1"),
    ] {
        crate::workbench::state::write_field(&mut tone, field, value);
    }
    host.model
        .workspace
        .content
        .stimulus_library
        .insert(tone)
        .expect("the library takes it");

    edit_family(
        Some("vin_tone"),
        &mut host.model,
        &mut host.workbench,
        StimulusFamily::Pulse,
    );
    assert_eq!(
        host.prompt_text(),
        Some("Pulse kept TD, the DC level and AC, but not VO, VA or FREQ.")
    );

    host.workbench.prompt = None;
    edit_family(
        Some("vin_tone"),
        &mut host.model,
        &mut host.workbench,
        StimulusFamily::Sin,
    );
    assert_eq!(host.prompt_text(), None);
}

/// A stimulus the test chooses for a voltage source keeps its quantity, as
/// one a source follows does: a current cannot drive VIN. The refusal counts
/// the followers and the tests.
#[test]
fn a_test_that_chooses_a_stimulus_holds_its_quantity() {
    let mut host = DesignTestHost::default();
    let model = &mut host.model;
    let mut vin = Component::new(
        41,
        ComponentType::VoltageSourcePulse,
        rspice_design_model::Point::new(0, 0),
    );
    vin.name = "VIN".to_owned();
    model.schematic.document_mut_for_test().components.push(vin);
    let tone =
        StimulusDefinition::new("vin_tone", ComponentType::VoltageSourceSin).expect("a stimulus");
    let id = tone.id();
    model
        .workspace
        .content
        .stimulus_library
        .insert(tone)
        .expect("the library takes it");
    model
        .choose_test_stimulus(41, id)
        .expect("the test chooses the tone");

    library::edit_kind(
        Some("vin_tone"),
        &mut host.model,
        &mut host.workbench,
        crate::state::stimulus_library::definition::StimulusKind::Current,
    );

    let held = host
        .model
        .workspace
        .content
        .stimulus_library
        .get(id)
        .expect("the tone is kept");
    assert_eq!(
        held.kind(),
        crate::state::stimulus_library::definition::StimulusKind::Voltage
    );
    assert_eq!(
        host.prompt_text(),
        Some(
            "1 test chooses 'vin_tone' for a source, so its quantity cannot change. Duplicate it \
             and change the copy's quantity instead."
        )
    );
}
