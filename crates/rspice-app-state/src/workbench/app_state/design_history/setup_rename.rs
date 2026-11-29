//! The names a test's setup gives that a schematic rename carries along.
//!
//! An analysis names nets, parts, sources and loop probes; the run set steps
//! sources; the initial conditions and node sets name nets. When a rename
//! moves an instance, every such name that reaches through it follows in the
//! same step as the rename, `x1.out` becoming `x2.out` when X1 becomes X2,
//! in the spelling it was written in: the design's address (`/X1/out`) or
//! the deck's (`x1.out`). Undo moves them back and Redo forward again, each
//! through a plan transaction of its own, so the plan's revision only moves
//! forward. The active test is the one carried; another test's setup is not
//! loaded and keeps its names.

use rspice_design::references::{PathMappings, remap_instance_probes_many};
use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::design_names::DesignNameKind;
use rspice_simulation_contract::run_set::AxisTarget;
use rspice_vocabulary::hierarchy_path::ProbeTarget;
use rspice_vocabulary::raw_probe::{device_current_probe, validate_raw_probe};

use super::*;
use crate::product::SimulationPlanId;
use crate::simulation::plan::OptionsDialogState;
use crate::workbench::app_state::sim_setup::SimSetupState;

/// The instance paths a rename moves under the active test's design, and the
/// test whose names they carry.
#[derive(Debug, Clone)]
pub(super) struct SetupRename {
    plan: SimulationPlanId,
    paths: PathMappings,
}

/// The test's setup with the rename's names moved, ready to adopt.
pub(super) struct RenamedSetup {
    setup: SimSetupState,
    receipt: String,
}

impl SetupRename {
    /// The rename of `paths` for the active test, when there is one and the
    /// rename moves an instance under its design.
    pub(super) fn new(state: &Model, paths: PathMappings) -> Option<Self> {
        let (plan, _) = state.active_plan_revision()?;
        (!paths.is_empty()).then_some(Self { plan, paths })
    }

    /// The active test's setup with every name the rename reaches moved,
    /// `forward` from the old names to the new or back, committed as one
    /// plan change named `detail`. `None` when another test is active or no
    /// name moves.
    pub(super) fn prepare(
        &self,
        state: &Model,
        forward: bool,
        detail: &str,
    ) -> Result<Option<RenamedSetup>, String> {
        if state.active_plan_revision().map(|(plan, _)| plan) != Some(self.plan) {
            return Ok(None);
        }
        let paths: PathMappings = if forward {
            self.paths.clone()
        } else {
            self.paths
                .iter()
                .map(|(from, to)| (to.clone(), from.clone()))
                .collect()
        };
        let refused = |error: String| format!("The test's names cannot follow the rename: {error}");
        let mut setup = state.sim_setup.clone();

        let plan = setup.stable_analysis_plan().map_err(refused)?;
        let mut analyses = plan.clone();
        let mut analyses_moved = false;
        for instance in plan.instances() {
            let mut draft = instance.draft().clone();
            if moved_draft(&mut draft, &paths).map_err(refused)? {
                analyses
                    .edit(instance.id(), |held| *held = draft)
                    .map_err(|error| refused(error.to_string()))?;
                analyses_moved = true;
            }
        }

        let mut targets_moved = false;
        for dimension in &mut setup.run_set.dimensions {
            targets_moved |= moved_target(&mut dimension.target, &paths).map_err(refused)?;
        }

        let mut options = setup.options.clone();
        let mut options_moved = false;
        for row in options
            .initial_conditions
            .iter_mut()
            .chain(options.nodesets.iter_mut())
        {
            if let Some(net) = moved_name(&row.net, false, &paths).map_err(refused)? {
                row.net = net;
                options_moved = true;
            }
        }
        if options_moved {
            setup.commit_options(&options);
            setup.session.options_draft = OptionsDialogState::from_options(&options);
        }

        if !(analyses_moved || targets_moved || options_moved) {
            return Ok(None);
        }
        // The analyses commit with the plan's revision, which stamps them, so
        // they are the transaction itself when the rename moves one.
        let receipt = if analyses_moved {
            setup
                .validate_plan_catalog()
                .map_err(|error| refused(error.to_string()))?;
            setup
                .stable_analysis_plan_mut()
                .map_err(refused)?
                .restore_analyses(&analyses, detail)
                .map_err(|error| refused(error.to_string()))?
        } else {
            setup
                .commit_active_plan_configuration_change(detail)
                .map_err(|error| refused(error.to_string()))?
        };
        Ok(Some(RenamedSetup {
            setup,
            receipt: receipt.status_line(),
        }))
    }
}

impl RenamedSetup {
    /// Make the moved setup the test's.
    pub(super) fn adopt(self, state: &mut Model) {
        state.sim_setup = self.setup;
        state.record_plan_receipt(self.receipt);
    }
}

/// Move every name field of `draft` the rename reaches. Whether one moved.
fn moved_draft(draft: &mut AnalysisDraft, paths: &PathMappings) -> Result<bool, String> {
    let mut moved = false;
    for field in draft.design_name_fields_mut() {
        if let Some(value) = moved_field(field.kind, field.list, field.value, paths)? {
            *field.value = value;
            moved = true;
        }
    }
    Ok(moved)
}

/// A field's value with each name it holds moved, or `None` when the rename
/// reaches none of them.
fn moved_field(
    kind: DesignNameKind,
    list: bool,
    value: &str,
    paths: &PathMappings,
) -> Result<Option<String>, String> {
    if !list {
        return moved_one(kind, value, paths);
    }
    let mut moved = false;
    let names = value
        .split(',')
        .map(|name| {
            Ok(match moved_one(kind, name, paths)? {
                Some(renamed) => {
                    moved = true;
                    spaced_like(name, &renamed)
                }
                None => name.to_owned(),
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(moved.then(|| names.join(",")))
}

/// One name of `kind`, moved.
fn moved_one(
    kind: DesignNameKind,
    name: &str,
    paths: &PathMappings,
) -> Result<Option<String>, String> {
    match kind {
        DesignNameKind::Net => moved_name(name, false, paths),
        DesignNameKind::Source | DesignNameKind::Instance | DesignNameKind::Probe => {
            moved_name(name, true, paths)
        }
        // A device parameter is stepped as `R1:R`, a source by its name.
        DesignNameKind::Swept => match name.trim().split_once(':') {
            Some((part, parameter)) => {
                Ok(moved_name(part, true, paths)?.map(|part| format!("{part}:{parameter}")))
            }
            None => moved_name(name, true, paths),
        },
        DesignNameKind::Signal => moved_signal(name.trim(), paths),
    }
}

/// A net, or a part when `current`, moved, in the spelling it was written
/// in: the design's address when it starts at the root's `/`, else the
/// deck's (`x2.out`), a root name as the rename spells it (`R7`).
fn moved_name(name: &str, current: bool, paths: &PathMappings) -> Result<Option<String>, String> {
    let name = name.trim();
    if name.is_empty() || name.contains(['(', ')', ',', '"']) {
        return Ok(None);
    }
    let call = if current { "I(" } else { "V(" };
    let Some(moved) = remap_instance_probes_many(&format!("{call}{name})"), paths)? else {
        return Ok(None);
    };
    let address = moved
        .strip_prefix(call)
        .and_then(|rest| rest.strip_suffix(')'))
        .unwrap_or(&moved)
        .trim();
    if name.starts_with('/') {
        return Ok(Some(address.to_owned()));
    }
    // At the root the two spellings are the same name, as it was drawn.
    let target = ProbeTarget::parse(address).map_err(|error| error.to_string())?;
    if target.scope.is_root() {
        return Ok(Some(address.to_owned()));
    }
    target
        .engine_name()
        .map(Some)
        .map_err(|error| error.to_string())
}

/// A probe moved: each argument of a raw probe in the spelling it was
/// written in, and any other expression's probes as the outputs' own rename
/// writes them.
fn moved_signal(expression: &str, paths: &PathMappings) -> Result<Option<String>, String> {
    if let Some((device, quantity)) = device_current_probe(expression) {
        return Ok(moved_name(device, true, paths)?.map(|device| format!("@{device}[{quantity}]")));
    }
    if validate_raw_probe(expression).is_ok()
        && let Some(open) = expression.find('(')
    {
        let current = expression[..open].trim().eq_ignore_ascii_case("I");
        let mut moved = false;
        let arguments = expression[open + 1..expression.len() - 1]
            .split(',')
            .map(|argument| {
                Ok(match moved_name(argument, current, paths)? {
                    Some(renamed) => {
                        moved = true;
                        spaced_like(argument, &renamed)
                    }
                    None => argument.to_owned(),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        return Ok(moved.then(|| format!("{}({})", &expression[..open], arguments.join(","))));
    }
    remap_instance_probes_many(expression, paths)
}

/// The source names a run-set axis steps, moved. Whether one moved.
fn moved_target(target: &mut AxisTarget, paths: &PathMappings) -> Result<bool, String> {
    let names: Vec<&mut String> = match target {
        AxisTarget::Source { name: Some(name) } => vec![name],
        AxisTarget::Supply { sources } => sources.iter_mut().collect(),
        _ => Vec::new(),
    };
    let mut moved = false;
    for name in names {
        if let Some(renamed) = moved_name(name, true, paths)? {
            *name = renamed;
            moved = true;
        }
    }
    Ok(moved)
}

/// `renamed` with the spaces `written` had around its name.
fn spaced_like(written: &str, renamed: &str) -> String {
    let leading = written.len() - written.trim_start().len();
    let trailing = written.len() - written.trim_end().len();
    format!(
        "{}{renamed}{}",
        &written[..leading],
        &written[written.len() - trailing..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_vocabulary::hierarchy_path::InstancePath;

    fn paths(pairs: &[(&str, &str)]) -> PathMappings {
        pairs
            .iter()
            .map(|(from, to)| {
                (
                    InstancePath::parse(from).unwrap(),
                    InstancePath::parse(to).unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn a_name_through_a_renamed_instance_follows_in_its_own_spelling() {
        let block = paths(&[("/X1", "/X2")]);
        assert_eq!(
            moved_name("x1.out", false, &block).unwrap().as_deref(),
            Some("x2.out")
        );
        assert_eq!(
            moved_name("/X1/out", false, &block).unwrap().as_deref(),
            Some("/X2/out")
        );
        assert_eq!(moved_name("out", false, &block).unwrap(), None);
        assert_eq!(
            moved_signal("V(x1.out, out)", &block).unwrap().as_deref(),
            Some("V(x2.out, out)")
        );
        let part = paths(&[("/R1", "/R7")]);
        assert_eq!(
            moved_one(DesignNameKind::Swept, "R1:R", &part)
                .unwrap()
                .as_deref(),
            Some("R7:R")
        );
        assert_eq!(
            moved_field(DesignNameKind::Source, true, "V1, R1", &part)
                .unwrap()
                .as_deref(),
            Some("V1, R7")
        );
    }
}
