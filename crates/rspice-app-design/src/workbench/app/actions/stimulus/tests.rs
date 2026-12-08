//! What the library says uses a stimulus: the sources that follow it, and
//! each test's choice of it for a source on its testbench.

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
