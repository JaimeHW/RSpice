//! The generated deck's provenance speaks only when it needs attention.

use super::*;
use crate::workbench::code::tests::harness;

/// A deck that can be built says nothing at all, whether it is shown, being
/// built or being updated: the two states left are the ones a designer has
/// to act on.
#[test]
fn generated_provenance_speaks_only_when_the_deck_cannot_be_built() {
    let mut harness = harness();
    harness.model.netlist_artifacts.generated_source = "generated\n.end\n".to_owned();
    let input = crate::product::ContentDigest::from_bytes([0x31; 32]);
    harness.model.netlist_artifacts.generated_input_digest = Some(input);
    harness
        .model
        .netlist_artifacts
        .current_generation_input_digest =
        Some(crate::product::ContentDigest::from_bytes([0x32; 32]));
    assert_eq!(generated_state(&harness.model), None);

    harness.model.netlist_artifacts.generation_refusal =
        Some(crate::state::GenerationRefusal::NothingToNetlist {
            cell: "top".to_owned(),
        });
    assert_eq!(
        generated_state(&harness.model),
        Some((MessageId::NetlistStateNoParts, Problem::Warning))
    );

    harness.model.netlist_artifacts.generation_refusal =
        Some(crate::state::GenerationRefusal::Refused {
            input: Some(input),
            observed: "The model nmos is not in the project.".to_owned(),
            required: None,
            remedy: None,
        });
    assert_eq!(
        generated_state(&harness.model),
        Some((MessageId::NetlistStateCannotBeBuilt, Problem::Failure))
    );
}
