//! The generated deck's provenance speaks only when it needs attention.

use super::*;
use crate::workbench::code::tests::harness;

/// A deck that matches the schematic says nothing at all: the three states
/// left are the ones a designer has to act on.
#[test]
fn generated_provenance_speaks_only_when_the_deck_is_not_the_schematic() {
    let mut harness = harness();
    harness.model.netlist_artifacts.generated_source = "generated\n.end\n".to_owned();
    let input = crate::product::ContentDigest::from_bytes([0x31; 32]);
    harness.model.netlist_artifacts.generated_input_digest = Some(input);
    harness
        .model
        .netlist_artifacts
        .current_generation_input_digest = Some(input);
    assert_eq!(generated_state(&harness.model), None);

    harness
        .model
        .netlist_artifacts
        .current_generation_input_digest =
        Some(crate::product::ContentDigest::from_bytes([0x32; 32]));
    assert_eq!(
        generated_state(&harness.model),
        Some((MessageId::NetlistOlderThanSchematic, Problem::Warning))
    );

    harness.model.netlist_artifacts.generated_source.clear();
    assert_eq!(
        generated_state(&harness.model),
        Some((MessageId::NetlistNotGeneratedYet, Problem::Warning))
    );
}
