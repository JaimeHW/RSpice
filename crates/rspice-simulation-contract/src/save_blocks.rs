//! Which blocks of the design a run keeps every signal inside, and which it
//! skips.
//!
//! A rule names one instance, and so everything inside it, or a cell, and so
//! every instance of that cell wherever it is placed, including one placed
//! after the rule was written. The rule nearest an instance decides for it:
//! its own, else its parent's, and so on up to the top. At one level an
//! instance's own rule comes before its cell's, since it names that
//! instance alone. So a block skipped inside a block kept at every level is
//! skipped, and a block kept at every level inside a skipped one is kept.
//! Where no rule reaches, the test's Keep and Depth choices decide. The
//! signals an output ticked Save reads are kept wherever they are.
//!
//! A rule whose instance or cell the design no longer has stays in the list,
//! so a block removed and drawn again keeps what was chosen for it.

use rspice_vocabulary::hierarchy_path::InstancePath;
use serde::{Deserialize, Serialize};

use crate::output_policy::{OutputSelectionMode, SimulationSavePolicy};

/// What a rule does to the block it names and everything inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveBlockKeep {
    /// Every signal at every level inside the block, with the currents, power
    /// and operating points the test chooses.
    EveryLevel,
    /// No signal inside the block.
    Skip,
}

/// What a rule names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveBlockTarget {
    /// One instance, by its path from the top: `/X1/XOUT`.
    Instance(InstancePath),
    /// Every instance of one cell, by the cell's name.
    Cell(String),
}

impl SaveBlockTarget {
    /// Whether this names `cell`, in any case.
    fn names_cell(&self, cell: &str) -> bool {
        matches!(self, Self::Cell(named) if named.eq_ignore_ascii_case(cell))
    }

    /// Whether this names the instance at `path`.
    fn names_instance(&self, path: &InstancePath) -> bool {
        matches!(self, Self::Instance(named) if named.same_engine_scope(path))
    }
}

/// One rule of a test's block list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveBlockRule {
    pub target: SaveBlockTarget,
    pub keep: SaveBlockKeep,
}

/// One instance as the rules see it: its path, and the cell of the instance
/// at each level of that path, the first level first.
#[derive(Debug, Clone, Copy)]
pub struct BlockAt<'a> {
    pub path: &'a InstancePath,
    pub cells: &'a [&'a str],
}

/// The rule that decides for the instance `at`: the nearest one at or above
/// it, an instance's own before its cell's at each level. `None` where no
/// rule reaches.
#[must_use]
pub fn rule_in_force(rules: &[SaveBlockRule], at: BlockAt<'_>) -> Option<SaveBlockKeep> {
    if rules.is_empty() {
        return None;
    }
    let mut level = Some(at.path.clone());
    let mut depth = at.path.depth();
    while let Some(path) = level {
        if path.is_root() {
            return None;
        }
        if let Some(rule) = rules.iter().find(|rule| rule.target.names_instance(&path)) {
            return Some(rule.keep);
        }
        if let Some(cell) = depth.checked_sub(1).and_then(|index| at.cells.get(index))
            && let Some(rule) = rules.iter().find(|rule| rule.target.names_cell(cell))
        {
            return Some(rule.keep);
        }
        level = path.parent();
        depth = depth.saturating_sub(1);
    }
    None
}

/// Whether a run under `policy` keeps the signals of the instance at
/// `depth` levels below the top (the top itself at 0), whose nearest rule is
/// `rule`.
#[must_use]
pub fn keeps_block(
    policy: &SimulationSavePolicy,
    rule: Option<SaveBlockKeep>,
    depth: usize,
) -> bool {
    match rule {
        Some(SaveBlockKeep::EveryLevel) => true,
        Some(SaveBlockKeep::Skip) => false,
        None => match policy.output_selection_mode {
            OutputSelectionMode::ExplicitOnly => false,
            OutputSelectionMode::SaveAll => {
                policy.levels.is_none_or(|below| depth <= below as usize)
            }
        },
    }
}

/// The rule `rules` hold for exactly `target`, when one does.
#[must_use]
pub fn rule_for<'a>(
    rules: &'a [SaveBlockRule],
    target: &SaveBlockTarget,
) -> Option<&'a SaveBlockRule> {
    rules.iter().find(|rule| match (&rule.target, target) {
        (SaveBlockTarget::Instance(held), SaveBlockTarget::Instance(asked)) => {
            held.same_engine_scope(asked)
        }
        (SaveBlockTarget::Cell(held), SaveBlockTarget::Cell(asked)) => {
            held.eq_ignore_ascii_case(asked)
        }
        _ => false,
    })
}

/// `rules` with `target`'s rule set to `keep`, or taken away when `keep` is
/// `None`. A target holds one rule at most.
#[must_use]
pub fn with_rule(
    rules: &[SaveBlockRule],
    target: &SaveBlockTarget,
    keep: Option<SaveBlockKeep>,
) -> Vec<SaveBlockRule> {
    let mut changed = rules
        .iter()
        .filter(|rule| rule_for(std::slice::from_ref(rule), target).is_none())
        .cloned()
        .collect::<Vec<_>>();
    if let Some(keep) = keep {
        changed.push(SaveBlockRule {
            target: target.clone(),
            keep,
        });
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(text: &str) -> InstancePath {
        InstancePath::parse(text).expect("a path")
    }

    fn instance(text: &str, keep: SaveBlockKeep) -> SaveBlockRule {
        SaveBlockRule {
            target: SaveBlockTarget::Instance(path(text)),
            keep,
        }
    }

    fn cell(name: &str, keep: SaveBlockKeep) -> SaveBlockRule {
        SaveBlockRule {
            target: SaveBlockTarget::Cell(name.to_owned()),
            keep,
        }
    }

    fn kept(
        policy: &SimulationSavePolicy,
        rules: &[SaveBlockRule],
        at: &str,
        cells: &[&str],
    ) -> bool {
        let at_path = path(at);
        let rule = rule_in_force(
            rules,
            BlockAt {
                path: &at_path,
                cells,
            },
        );
        keeps_block(policy, rule, at_path.depth())
    }

    /// Depth alone: the top and one level below it.
    #[test]
    fn a_depth_keeps_the_levels_it_names() {
        let policy = SimulationSavePolicy {
            levels: Some(1),
            ..SimulationSavePolicy::default()
        };
        assert!(kept(&policy, &[], "/X1", &["opamp"]));
        assert!(!kept(&policy, &[], "/X1/XOUT", &["opamp", "class_ab"]));
    }

    /// A block kept at every level keeps what the depth leaves out, and a
    /// block skipped inside it is skipped: the nearest rule decides.
    #[test]
    fn the_nearest_rule_decides() {
        let policy = SimulationSavePolicy {
            levels: Some(0),
            ..SimulationSavePolicy::default()
        };
        let rules = [
            instance("/X3", SaveBlockKeep::EveryLevel),
            instance("/X3/X1", SaveBlockKeep::Skip),
        ];
        assert!(kept(&policy, &rules, "/X3/X2", &["bandgap", "ref"]));
        assert!(!kept(&policy, &rules, "/X3/X1", &["bandgap", "trim"]));
        assert!(!kept(
            &policy,
            &rules,
            "/X3/X1/XA",
            &["bandgap", "trim", "amp"]
        ));
        assert!(!kept(&policy, &rules, "/X2/XA", &["opamp", "amp"]));
        // Kept at every level inside a skipped block.
        let rules = [
            instance("/X3", SaveBlockKeep::Skip),
            instance("/X3/X1", SaveBlockKeep::EveryLevel),
        ];
        let all = SimulationSavePolicy::default();
        assert!(!kept(&all, &rules, "/X3/X2", &["bandgap", "ref"]));
        assert!(kept(&all, &rules, "/X3/X1/XA", &["bandgap", "trim", "amp"]));
    }

    /// A cell rule covers every instance of the cell, one added later too;
    /// at one level an instance's own rule comes first.
    #[test]
    fn a_cell_rule_covers_every_instance_of_its_cell() {
        let policy = SimulationSavePolicy::default();
        let rules = [
            cell("slice", SaveBlockKeep::Skip),
            instance("/XBIT7", SaveBlockKeep::EveryLevel),
        ];
        for bit in 0..64 {
            let at = format!("/XBIT{bit}");
            assert_eq!(kept(&policy, &rules, &at, &["slice"]), bit == 7, "{at}");
        }
        assert!(!kept(&policy, &rules, "/XNEW/XS", &["top2", "SLICE"]));
    }

    /// Under "Selected only" a block is kept only where a rule keeps it.
    #[test]
    fn selected_only_keeps_the_blocks_kept_at_every_level() {
        let policy = SimulationSavePolicy {
            output_selection_mode: OutputSelectionMode::ExplicitOnly,
            ..SimulationSavePolicy::default()
        };
        let rules = [instance("/X1", SaveBlockKeep::EveryLevel)];
        assert!(kept(&policy, &rules, "/X1/XOUT", &["opamp", "class_ab"]));
        assert!(!kept(&policy, &rules, "/X2", &["opamp"]));
    }

    /// Setting a target's rule replaces the one it held; clearing it keeps
    /// every other rule, one for a block the design no longer has too.
    #[test]
    fn a_target_holds_one_rule() {
        let rules = vec![
            instance("/XGONE", SaveBlockKeep::Skip),
            instance("/X1", SaveBlockKeep::Skip),
        ];
        let target = SaveBlockTarget::Instance(path("/x1"));
        let set = with_rule(&rules, &target, Some(SaveBlockKeep::EveryLevel));
        assert_eq!(set.len(), 2);
        assert_eq!(
            rule_for(&set, &target).map(|rule| rule.keep),
            Some(SaveBlockKeep::EveryLevel)
        );
        let cleared = with_rule(&set, &target, None);
        assert_eq!(cleared, vec![instance("/XGONE", SaveBlockKeep::Skip)]);
    }
}
