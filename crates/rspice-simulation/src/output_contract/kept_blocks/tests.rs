use super::*;
use rspice_simulation_contract::output_policy::OutputSelectionMode;
use rspice_simulation_contract::save_blocks::SaveBlockTarget;
use rspice_vocabulary::hierarchy_path::InstancePath;

/// The occurrences of a design, the root first, then each `(path, cell)`
/// ordered as the projection orders them.
fn design(blocks: &[(&str, &str)]) -> Vec<OccurrenceNets> {
    let mut below: Vec<OccurrenceNets> = blocks
        .iter()
        .map(|(path, cell)| {
            OccurrenceNets::new(
                InstancePath::parse(path).expect("a path"),
                *cell,
                std::sync::Arc::default(),
                std::sync::Arc::default(),
            )
        })
        .collect();
    below.sort_by(|left, right| {
        (left.occurrence().depth(), left.scope()).cmp(&(right.occurrence().depth(), right.scope()))
    });
    let mut occurrences = vec![OccurrenceNets::new(
        InstancePath::root(),
        "top",
        std::sync::Arc::default(),
        std::sync::Arc::default(),
    )];
    occurrences.extend(below);
    occurrences
}

fn rule(target: SaveBlockTarget, keep: SaveBlockKeep) -> SaveBlockRule {
    SaveBlockRule { target, keep }
}

fn instance(path: &str) -> SaveBlockTarget {
    SaveBlockTarget::Instance(InstancePath::parse(path).expect("a path"))
}

const DESIGN: &[(&str, &str)] = &[
    ("/X1", "opamp"),
    ("/X1/XOUT", "class_ab"),
    ("/X2", "opamp"),
    ("/X3", "bandgap"),
    ("/X3/X1", "trim"),
];

#[test]
fn no_rule_leaves_the_depth_choice_to_decide() {
    let occurrences = design(DESIGN);
    let policy = SimulationSavePolicy::default();
    assert_eq!(kept_level_patterns(&policy, &[], &occurrences), None);
    let stale = [rule(instance("/X9"), SaveBlockKeep::Skip)];
    assert_eq!(
        kept_level_patterns(&policy, &stale, &occurrences),
        None,
        "a rule whose block is gone changes nothing"
    );
}

#[test]
fn a_skipped_block_keeps_everything_beside_it_whole() {
    let occurrences = design(DESIGN);
    let policy = SimulationSavePolicy::default();
    let rules = [rule(instance("/X3"), SaveBlockKeep::Skip)];
    assert_eq!(
        kept_level_patterns(&policy, &rules, &occurrences),
        Some(vec!["*".to_owned(), "x1.**".to_owned(), "x2.**".to_owned()])
    );
}

#[test]
fn a_skip_inside_a_block_kept_at_every_level_skips_that_block_alone() {
    let occurrences = design(DESIGN);
    let policy = SimulationSavePolicy {
        levels: Some(0),
        ..SimulationSavePolicy::default()
    };
    let rules = [
        rule(instance("/X1"), SaveBlockKeep::EveryLevel),
        rule(instance("/X1/XOUT"), SaveBlockKeep::Skip),
    ];
    assert_eq!(
        kept_level_patterns(&policy, &rules, &occurrences),
        Some(vec!["*".to_owned(), "x1.*".to_owned()]),
        "the top level by its depth, X1's own nets, not XOUT's, and nothing of X2 or X3"
    );
}

#[test]
fn a_cell_rule_reaches_every_instance_of_its_cell() {
    let occurrences = design(DESIGN);
    let policy = SimulationSavePolicy {
        output_selection_mode: OutputSelectionMode::ExplicitOnly,
        ..SimulationSavePolicy::default()
    };
    let rules = [rule(
        SaveBlockTarget::Cell("OPAMP".to_owned()),
        SaveBlockKeep::EveryLevel,
    )];
    assert_eq!(
        kept_level_patterns(&policy, &rules, &occurrences),
        Some(vec!["x1.**".to_owned(), "x2.**".to_owned()]),
        "selected only keeps the outputs and the blocks kept at every level"
    );
    let decided = kept_occurrences(&policy, &rules, &occurrences);
    assert_eq!(
        decided.iter().filter(|(kept, _)| *kept).count(),
        3,
        "X1, its XOUT and X2"
    );
}
