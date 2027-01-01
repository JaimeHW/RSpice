//! The names a test's setup gives that a schematic rename carries along.
//!
//! An analysis names nets, parts, sources and loop probes; the run set steps
//! sources; the initial conditions and node sets name nets; the safe
//! operating area limits name devices. When an instance or a net gets
//! another name, every such name that is it, or reaches through it, follows
//! in the same step, `x1.out` becoming `x2.out` when X1 becomes X2, in the
//! spelling it was written in: the design's address (`/X1/out`) or the
//! deck's (`x1.out`). Every test carries its own names, the open one and
//! each one put away, as every test's saved outputs follow the rename, so no
//! test is left naming what is gone. Undo moves them back and
//! Redo forward again, whichever test is open then, each test through a
//! plan transaction of its own, so a plan's revision only moves forward.
//!
//! A test's own setup steps hold its names as they were, so they stand only
//! while those names do. The rename keeps what it moved in each test, and
//! moving back puts exactly that back: the steps made before the rename wait
//! while it stands and are the test's again once it is undone, and those made
//! after it wait until it is redone.

use rspice_design::references::{PathMappings, remap_instance_probes_many};
use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::design_names::{DesignNameKind, listed_names};
use rspice_simulation_contract::options::SimulationOptions;
use rspice_simulation_contract::plan_model::SimulationPlan;
use rspice_simulation_contract::run_set::{AxisTarget, RunSetState};
use rspice_simulation_contract::setup_state::SimulationSetup;
use rspice_simulation_contract::soa_draft::SoaDialogState;
use rspice_vocabulary::hierarchy_path::ProbeTarget;
use rspice_vocabulary::raw_probe::{device_trace_probe, validate_raw_probe};

use super::simulation_setup::{SetupCrossing, SetupHistories};
use super::*;
use crate::product::SimulationPlanId;
use crate::simulation::plan::OptionsDialogState;
use crate::workbench::app_state::sim_setup::SimSetupState;

/// What an edit renames under the simulated design.
#[derive(Debug, Clone)]
pub(super) struct SetupRename {
    paths: PathMappings,
    /// Where the rename, or the last Undo or Redo of it, took each test
    /// whose names it moves.
    crossed: Vec<Crossing>,
}

/// One test taken from one side of a rename to the other. A setup that
/// Undo and Redo brought back is told by the revision that first held it.
#[derive(Debug, Clone)]
struct Crossing {
    test: SimulationPlanId,
    /// The setup the test left, and the parts that moved as it held them.
    left: ObjectRevision,
    names: MovedNames,
    /// The revision the crossing committed, and the setup it brought: an
    /// older one when it took back the crossing before it.
    reached: ObjectRevision,
    brought: ObjectRevision,
}

/// The tests' setup with the rename's names moved, ready to adopt.
pub(super) struct RenamedSetup {
    setup: SimSetupState,
    /// The open test's plan receipt, when its own names moved.
    receipt: Option<String>,
    /// Where each test whose names moved went.
    crossings: Vec<SetupCrossing>,
    /// How many of the tests' fields the rename changes.
    pub(super) fields: usize,
}

/// What a rename moves in one test's setup, each part `None` when no name
/// in it moves.
#[derive(Debug, Clone)]
pub(super) struct MovedNames {
    pub(super) analyses: Option<SimulationPlan>,
    pub(super) run_set: Option<RunSetState>,
    pub(super) options: Option<SimulationOptions>,
    pub(super) soa_checks: Option<SoaDialogState>,
    /// How many of the test's fields hold a name that moves.
    pub(super) fields: usize,
}

impl SetupRename {
    /// The rename of `paths`, when a test is open and the edit renames
    /// something under the simulated design.
    pub(super) fn new(state: &Model, paths: PathMappings) -> Option<Self> {
        state.active_plan_revision()?;
        (!paths.is_empty()).then_some(Self {
            paths,
            crossed: Vec::new(),
        })
    }

    /// Every test's setup with each name the rename reaches moved, `forward`
    /// from the old names to the new or back, each test whose names move
    /// committed as one plan change named `detail`. `None` when no name
    /// moves in any test.
    pub(super) fn prepare(
        &mut self,
        state: &Model,
        forward: bool,
        detail: &str,
    ) -> Result<Option<RenamedSetup>, String> {
        let paths: PathMappings = if forward {
            self.paths.clone()
        } else {
            self.paths.reversed()
        };
        let refused = |error: String| format!("The test's names cannot follow the rename: {error}");
        let mut setup = state.sim_setup.clone();
        let open = setup.stable_analysis_plan().map_err(refused)?;
        let open_id = open.id();
        let mut receipt = None;
        let mut fields = 0;
        let mut crossings = Vec::new();
        let histories = &state.project_design_history.setup;
        let held = HeldNames {
            plan: open,
            run_set: &setup.run_set,
            options: &setup.options,
            soa_checks: setup.soa_checks.as_ref(),
        };
        let from = open.revision();
        if let Some((names, crossing)) = self.crossing(held, &paths, histories).map_err(refused)? {
            fields += names.fields;
            if let Some(options) = &names.options {
                setup.session.options_draft = OptionsDialogState::from_options(options);
            }
            receipt = Some(adopt_names(&mut setup.setup, names, detail).map_err(refused)?);
            let reached = setup.stable_analysis_plan().map_err(refused)?.revision();
            crossings.push(self.crossed(crossing, from, reached));
        }

        for stored in state.sim_setup.inactive_plans() {
            let document = stored.to_document();
            let held = HeldNames {
                plan: &document.analysis_plan,
                run_set: &document.run_set,
                options: &document.options,
                soa_checks: document.soa_checks.as_ref(),
            };
            let from = document.analysis_plan.revision();
            let Some((names, crossing)) =
                self.crossing(held, &paths, histories).map_err(refused)?
            else {
                continue;
            };
            fields += names.fields;
            // A test put away takes its names open in a copy of the setup,
            // then goes back to its place, the open test opening again.
            let mut candidate = setup.setup.clone();
            candidate
                .activate_plan(stored.id())
                .map_err(|error| refused(error.to_string()))?;
            adopt_names(&mut candidate, names, detail).map_err(refused)?;
            let reached = candidate
                .stable_analysis_plan()
                .map_err(refused)?
                .revision();
            candidate
                .activate_plan(open_id)
                .map_err(|error| refused(error.to_string()))?;
            setup.setup = candidate;
            crossings.push(self.crossed(crossing, from, reached));
        }

        if fields == 0 {
            return Ok(None);
        }
        Ok(Some(RenamedSetup {
            setup,
            receipt,
            crossings,
            fields,
        }))
    }

    /// The names the test holding `held` takes by `paths`, and the crossing
    /// that gives them, not yet made; `None` when no name of it moves. A test
    /// that holds what the last crossing brought takes back what it left
    /// then, letter for letter.
    fn crossing(
        &self,
        held: HeldNames<'_>,
        paths: &PathMappings,
        histories: &SetupHistories,
    ) -> Result<Option<(MovedNames, Crossing)>, String> {
        let test = held.plan.id();
        let standing = histories.standing(test, held.plan.revision());
        let last = self.crossed.iter().find(|last| last.test == test);
        let left = match last {
            Some(last) if last.reached == standing => last.brought,
            _ => standing,
        };
        let names = match last.filter(|last| last.brought == left) {
            Some(last) => {
                let mut names = last.names.clone();
                // The run set counts its own changes, so only the axes that
                // hold the names go back.
                if let Some(run_set) = &mut names.run_set {
                    let dimensions = std::mem::take(&mut run_set.dimensions);
                    *run_set = held.run_set.clone();
                    run_set.dimensions = dimensions;
                }
                names
            }
            None => match moved_names(held, paths)? {
                Some(names) => names,
                None => return Ok(None),
            },
        };
        let crossing = Crossing {
            test,
            left,
            names: held.like(&names),
            reached: left,
            brought: left,
        };
        Ok(Some((names, crossing)))
    }

    /// Keep `crossing`, which took its test from revision `from` to `reached`,
    /// as the test's last, and say where it took the test.
    fn crossed(
        &mut self,
        mut crossing: Crossing,
        from: ObjectRevision,
        reached: ObjectRevision,
    ) -> SetupCrossing {
        let last = self
            .crossed
            .iter()
            .position(|last| last.test == crossing.test)
            .map(|last| self.crossed.swap_remove(last));
        let back_to = last
            .filter(|last| last.brought == crossing.left)
            .map(|last| last.left);
        crossing.reached = reached;
        crossing.brought = back_to.unwrap_or(reached);
        let taken = SetupCrossing {
            test: crossing.test,
            from,
            left: crossing.left,
            reached,
            back_to,
        };
        self.crossed.push(crossing);
        taken
    }

    /// Whether undoing or redoing the rename takes `test` back to the setup
    /// that `revision` first held.
    pub(super) fn leads_back_to(&self, test: SimulationPlanId, revision: ObjectRevision) -> bool {
        self.crossed
            .iter()
            .any(|last| last.test == test && last.left == revision)
    }
}

impl RenamedSetup {
    /// Make the moved setup the tests'.
    pub(super) fn adopt(self, state: &mut Model) {
        state.sim_setup = self.setup;
        if let Some(receipt) = self.receipt {
            state.record_plan_receipt(receipt);
        }
        state.project_design_history.setup.cross(self.crossings);
    }
}

/// The parts of one test's setup that name parts of the design.
#[derive(Clone, Copy)]
struct HeldNames<'a> {
    plan: &'a SimulationPlan,
    run_set: &'a RunSetState,
    options: &'a SimulationOptions,
    soa_checks: Option<&'a SoaDialogState>,
}

impl HeldNames<'_> {
    /// The parts `names` moves, as the test holds them now.
    fn like(self, names: &MovedNames) -> MovedNames {
        MovedNames {
            analyses: names.analyses.is_some().then(|| self.plan.clone()),
            run_set: names.run_set.is_some().then(|| self.run_set.clone()),
            options: names.options.is_some().then(|| self.options.clone()),
            soa_checks: (names.soa_checks.is_some())
                .then(|| self.soa_checks.cloned())
                .flatten(),
            fields: names.fields,
        }
    }
}

/// What the rename moves in one test's setup; `None` when it moves no name
/// there.
fn moved_names(held: HeldNames<'_>, paths: &PathMappings) -> Result<Option<MovedNames>, String> {
    let HeldNames {
        plan,
        run_set,
        options,
        soa_checks,
    } = held;
    let mut analyses = plan.clone();
    let mut in_analyses = 0;
    for instance in plan.instances() {
        let mut draft = instance.draft().clone();
        let moved = moved_draft(&mut draft, paths)?;
        if moved > 0 {
            analyses
                .edit(instance.id(), |held| *held = draft)
                .map_err(|error| error.to_string())?;
            in_analyses += moved;
        }
    }

    let mut run_set = run_set.clone();
    let mut in_targets = 0;
    for dimension in &mut run_set.dimensions {
        in_targets += usize::from(moved_target(&mut dimension.target, paths)?);
    }

    let mut options = options.clone();
    let mut in_options = 0;
    for row in options
        .initial_conditions
        .iter_mut()
        .chain(options.nodesets.iter_mut())
    {
        if let Some(net) = moved_name(&row.net, false, paths)? {
            row.net = net;
            in_options += 1;
        }
    }

    let mut soa_checks = soa_checks.cloned();
    let mut in_limits = 0;
    for names in soa_checks
        .iter_mut()
        .flat_map(SoaDialogState::device_lists_mut)
    {
        if let Some(moved) = moved_devices(names, paths)? {
            *names = moved;
            in_limits += 1;
        }
    }

    let fields = in_analyses + in_targets + in_options + in_limits;
    if fields == 0 {
        return Ok(None);
    }
    Ok(Some(MovedNames {
        analyses: (in_analyses > 0).then_some(analyses),
        run_set: (in_targets > 0).then_some(run_set),
        options: (in_options > 0).then_some(options),
        soa_checks: soa_checks.filter(|_| in_limits > 0),
        fields,
    }))
}

/// A list of devices separated by spaces with each name moved, or `None`
/// when the rename reaches none of them. A limit may write a path with
/// colons, `X1:M1`, and keeps them.
fn moved_devices(names: &str, paths: &PathMappings) -> Result<Option<String>, String> {
    let mut moved = false;
    let names = names
        .split(' ')
        .map(|name| {
            Ok(match moved_name(&name.replace(':', "."), true, paths)? {
                Some(renamed) => {
                    moved = true;
                    if name.contains(':') {
                        renamed.replace('.', ":")
                    } else {
                        renamed
                    }
                }
                None => name.to_owned(),
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(moved.then(|| names.join(" ")))
}

/// Make `names` the open test's in `setup`, as one plan change named
/// `detail`; the change's receipt.
pub(super) fn adopt_names(
    setup: &mut SimulationSetup,
    names: MovedNames,
    detail: &str,
) -> Result<String, String> {
    if let Some(run_set) = names.run_set {
        setup.run_set = run_set;
    }
    if let Some(options) = &names.options {
        setup.commit_options(options);
    }
    if names.soa_checks.is_some() {
        setup.soa_checks = names.soa_checks;
    }
    // The analyses commit with the plan's revision, which stamps them, so
    // they are the transaction itself when the rename moves one.
    let receipt = if let Some(analyses) = names.analyses {
        setup
            .validate_plan_catalog()
            .map_err(|error| error.to_string())?;
        setup
            .stable_analysis_plan_mut()?
            .restore_analyses(&analyses, detail)
            .map_err(|error| error.to_string())?
    } else {
        setup
            .commit_active_plan_configuration_change(detail)
            .map_err(|error| error.to_string())?
    };
    Ok(receipt.status_line())
}

/// Move every name field of `draft` the rename reaches; how many moved.
fn moved_draft(draft: &mut AnalysisDraft, paths: &PathMappings) -> Result<usize, String> {
    let mut moved = 0;
    for field in draft.design_name_fields_mut() {
        if let Some(value) = moved_field(field.kind, field.list, field.value, paths)? {
            *field.value = value;
            moved += 1;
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
    let mut renamed = None;
    // From the last name on, so that the places of the ones before it hold.
    for name in listed_names(value).into_iter().rev() {
        if let Some(moved) = moved_one(kind, &value[name.clone()], paths)? {
            renamed
                .get_or_insert_with(|| value.to_owned())
                .replace_range(name, &moved);
        }
    }
    Ok(renamed)
}

/// One name of `kind`, moved.
fn moved_one(
    kind: DesignNameKind,
    name: &str,
    paths: &PathMappings,
) -> Result<Option<String>, String> {
    match kind {
        DesignNameKind::Net => moved_name(name, false, paths),
        DesignNameKind::Source
        | DesignNameKind::Instance
        | DesignNameKind::Resistor
        | DesignNameKind::Probe => moved_name(name, true, paths),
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
/// deck's (`x2.out`), a root name as the rename spells it (`R7`). What did
/// not move keeps its letters' case, so moving back restores the name.
fn moved_name(name: &str, current: bool, paths: &PathMappings) -> Result<Option<String>, String> {
    let name = name.trim();
    if name.is_empty() || name.contains(['(', ')', ',', '"']) {
        return Ok(None);
    }
    let renamed_net = paths.renamed_net(name).filter(|_| !current);
    let target = if let Some(net) = renamed_net {
        net.clone()
    } else {
        let call = if current { "I(" } else { "V(" };
        let Some(moved) = remap_instance_probes_many(&format!("{call}{name})"), paths)? else {
            return Ok(None);
        };
        let address = moved
            .strip_prefix(call)
            .and_then(|rest| rest.strip_suffix(')'))
            .unwrap_or(&moved)
            .trim();
        ProbeTarget::parse(address).map_err(|error| error.to_string())?
    };
    // At the root the two spellings are the same name, as it was drawn.
    if name.starts_with('/') || target.scope.is_root() {
        return Ok(Some(target.to_string()));
    }
    let deck = target.engine_name().map_err(|error| error.to_string())?;
    let written = ProbeTarget::parse(name).map_err(|error| error.to_string())?;
    if written.scope.depth() != target.scope.depth() {
        return Ok(Some(deck));
    }
    let follow = |(written, drawn): (&String, &String)| {
        if written.eq_ignore_ascii_case(drawn) {
            written.clone()
        } else if written.chars().any(|c| c.is_ascii_uppercase()) {
            drawn.clone()
        } else {
            drawn.to_ascii_lowercase()
        }
    };
    let moved = written
        .scope
        .segments()
        .iter()
        .zip(target.scope.segments())
        .chain(std::iter::once((&written.leaf, &target.leaf)))
        .map(follow)
        .collect::<Vec<_>>();
    Ok(Some(moved.join(".")))
}

/// A probe moved: each argument of a raw probe in the spelling it was
/// written in, and any other expression's probes as the outputs' own rename
/// writes them.
fn moved_signal(expression: &str, paths: &PathMappings) -> Result<Option<String>, String> {
    if let Some((device, quantity)) = device_trace_probe(expression) {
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
    // A swept part follows its rename, wherever in the design it is.
    if let AxisTarget::InstanceParameter {
        part: Some(part), ..
    } = target
    {
        let Some(moved) = moved_name(&part.to_string(), true, paths)? else {
            return Ok(false);
        };
        *part = rspice_vocabulary::hierarchy_path::InstancePath::parse(&moved)
            .map_err(|error| error.to_string())?;
        return Ok(true);
    }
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
            .collect::<Vec<_>>()
            .into()
    }

    /// A net a test names follows in the spelling it was written in, inside a
    /// renamed instance too, and a part of the same name stays.
    #[test]
    fn a_renamed_net_follows_in_the_spelling_a_test_wrote() {
        let net = |path: &str| ProbeTarget::parse(path).unwrap();
        let renamed = PathMappings {
            nets: vec![(net("out"), net("vout")), (net("/X1/mid"), net("/X2/tap"))],
            ..paths(&[("/X1", "/X2")])
        };
        let name = |name: &str| moved_name(name, false, &renamed).unwrap();
        assert_eq!(name("Out").as_deref(), Some("vout"));
        assert_eq!(name("x1.mid").as_deref(), Some("x2.tap"));
        assert_eq!(name("/X1/mid").as_deref(), Some("/X2/tap"));
        assert_eq!(name("x1.out").as_deref(), Some("x2.out"));
        assert_eq!(name("mid"), None);
        assert_eq!(moved_name("out", true, &renamed).unwrap(), None);
        assert_eq!(
            moved_signal("V(out, x1.mid)", &renamed).unwrap().as_deref(),
            Some("V(vout, x2.tap)")
        );
    }

    /// A name inside a list or a voltage follows, and what is written around
    /// it stays.
    #[test]
    fn each_name_of_a_list_follows_a_rename_where_it_stands() {
        let block = paths(&[("/X1", "/X2")]);
        let moved = |kind, value: &str| moved_field(kind, true, value, &block).unwrap();
        for (value, expected) in [
            ("V(x1.out)", "V(x2.out)"),
            ("v( x1.out, ref )", "v( x2.out, ref )"),
            ("x1.out, x1.ref", "x2.out, x2.ref"),
        ] {
            assert_eq!(moved(DesignNameKind::Net, value).as_deref(), Some(expected));
        }
        assert_eq!(
            moved(DesignNameKind::Source, "V1 x1.V2; x1.V3 = 2").as_deref(),
            Some("V1 x2.V2; x2.V3 = 2")
        );
        assert_eq!(moved(DesignNameKind::Net, "V(out)"), None);
    }

    #[test]
    fn a_name_through_a_renamed_instance_follows_in_its_own_spelling() {
        let block = paths(&[("/X1", "/X2")]);
        assert_eq!(
            moved_name("x1.out", false, &block).unwrap().as_deref(),
            Some("x2.out")
        );
        assert_eq!(
            moved_name("X1.Out", false, &block).unwrap().as_deref(),
            Some("X2.Out")
        );
        assert_eq!(
            moved_name("/X1/out", false, &block).unwrap().as_deref(),
            Some("/X2/out")
        );
        assert_eq!(
            moved_name("x1.Xstage.Out", false, &block)
                .unwrap()
                .as_deref(),
            Some("x2.Xstage.Out")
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
        assert_eq!(
            moved_field(DesignNameKind::Source, true, "R1 = 2; V1=1,R1=3", &part)
                .unwrap()
                .as_deref(),
            Some("R7 = 2; V1=1,R7=3"),
            "a source keeps the tone it is given"
        );
    }
}
