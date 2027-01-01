//! Map one extracted design into rule inputs and assemble its complete report.
//!
//! Binds every placed component to the design's one connectivity extraction and
//! reads the canonical property schema for each. The rules receive node names
//! the deck will actually write, so a finding quotes what the engine sees.

use super::checker::{
    DrcChecker, DrcConfig, append_case_collision_violations, append_off_sheet_connector_violations,
    append_refused_directive_violations, append_supply_label_violations,
    append_vector_width_violations, component_identity, diagnostic_location,
};
use super::input::{BrokenReference, ComponentInfo, ParameterRangeIssue, PinInfo, SettingFinding};
use super::source_loops::{self, GROUND_KEY};
use super::types::{
    DrcLocation, DrcRelated, DrcRelation, DrcResult, DrcSeverity, DrcViolation, DrcViolationType,
};
use crate::connectivity::shared_nodes::{PlacedMaster, ViewNodes, split_globals};
use crate::connectivity::{ConnectivityDiagnosticKind, ExtractedConnectivity};
use crate::hierarchy::{ConfigurationExecutionBinding, HierarchySource};
use crate::properties::PropertyCatalog;
use crate::properties::PropertyDefinition;
use crate::properties::PropertyValue;
use crate::schematic::component::{
    Component, LibraryCellInstance, ModelRequirement, UnchosenModel, WrittenCard, written_cards,
};
use crate::schematic::component_references::{InstanceReference, resolve_instance_reference};
use crate::schematic::component_type::ComponentType;
use crate::schematic::document::SchematicDocument;
use crate::schematic::port::{PortDirection, PortSpec};
use rspice_design_model::cell_view::CellViewRef;
use rspice_vocabulary::hierarchy_path::InstancePath;
use rspice_vocabulary::natural_order::natural_cmp;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

mod supply_nets;
mod walk;
use supply_nets::SupplyNets;
use walk::{InstanceGraph, MAX_REPORTED_OCCURRENCE_PATHS, Occurrences, ReachedView, SUBJECT};

/// How much of the instantiated hierarchy one check states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckReach {
    /// The subject and every cellview its instances reach. A finding below
    /// the subject is stated at the occurrences that reach it.
    Hierarchy,
    /// The subject's own findings. The hierarchy below is still walked for
    /// the two questions no single cellview can answer — whether the design
    /// reaches ground, and whether a cycle runs through the subject — but
    /// nothing found inside another cellview is restated. A caller that checks
    /// every cellview of a project asks this of each, so each is checked once.
    Cellview,
}

/// Resolve the design once, and bind every placed component to it.
///
/// The caller hands over a drawing rather than an occurrence, so a cell
/// instance's master is judged from its placed binding — except where a
/// configuration may bind it elsewhere, which this has no occurrence path to
/// ask about and so does not judge.
#[cfg(any(test, feature = "test-support"))]
pub fn extract_checked_design(
    schematic: &impl AsRef<SchematicDocument>,
    hierarchy: &HierarchySource<'_>,
) -> (Vec<ComponentInfo>, ExtractedConnectivity) {
    let globals = global_nodes(hierarchy);
    extract_view(
        schematic.as_ref(),
        hierarchy,
        &ViewContext {
            plan_path: None,
            globals: &globals,
            subcircuit_models: &Default::default(),
        },
    )
}

/// What one cellview's extraction knows about where it stands.
struct ViewContext<'g> {
    /// The cellview's occurrence path in the plan's own terms, when the walk
    /// follows the plan, which then decides what each instance binds.
    plan_path: Option<&'g InstancePath>,
    /// The deck's global node names, folded.
    globals: &'g HashSet<String>,
    /// The transistor models that are subcircuits, folded, as
    /// [`DrcConfig::subcircuit_models`] says.
    subcircuit_models: &'g BTreeSet<String>,
}

impl ViewContext<'_> {
    /// The plan's path of one instance placed in this cellview.
    fn occurrence(&self, component: &Component) -> Option<InstancePath> {
        self.plan_path?.child(&component.name).ok()
    }
}

/// Every global node the deck declares, folded, so a rule can tell a node that
/// continues into other cellviews from one that ends here.
fn global_nodes(hierarchy: &HierarchySource<'_>) -> HashSet<String> {
    hierarchy
        .global_net_names()
        .into_iter()
        .map(|name| name.to_ascii_lowercase())
        .collect()
}

fn extract_view(
    schematic: &SchematicDocument,
    hierarchy: &HierarchySource<'_>,
    context: &ViewContext<'_>,
) -> (Vec<ComponentInfo>, ExtractedConnectivity) {
    let connectivity = crate::connectivity::extract_with_hierarchy(schematic, Some(hierarchy));
    let components = extract_components(schematic, &connectivity, hierarchy, context);
    (components, connectivity)
}

/// Whether a binding carries the text the deck writes for it — a source, a
/// netlist template, or a compiled built-in — rather than naming a schematic
/// whose contents the deck emits.
fn writes_its_own_text(binding: &LibraryCellInstance) -> bool {
    binding.source_path.is_some()
        || binding.netlist_template.is_some()
        || binding.is_executable_builtin()
}

/// Whether a cell instance resolves to something the deck can write.
fn component_known(
    component: &Component,
    hierarchy: &HierarchySource<'_>,
    context: &ViewContext<'_>,
) -> Option<bool> {
    if component.kind != ComponentType::CellInstance {
        return Some(true);
    }
    let Some(binding) = component.library_cell.as_ref() else {
        return Some(false);
    };
    if context.plan_path.is_some() {
        // The plan decides what this occurrence binds, and it is asked: an
        // occurrence it could not materialize is one the deck cannot write.
        // One whose pins only no longer match its cell has its master; the
        // run's hierarchy check says what to update, and no source is
        // missing.
        return context.occurrence(component).map(|path| {
            hierarchy
                .execution_binding(&path)
                .and_then(ConfigurationExecutionBinding::materialized_binding)
                .is_some()
                || hierarchy.occurrence_is_stale(&path)
        });
    }
    if writes_its_own_text(binding) {
        return Some(true);
    }
    if hierarchy.has_execution_plan() {
        // A configuration may bind this instance to another master, and there
        // is no occurrence path here to ask the plan with. Judging the placed
        // binding instead would judge a master the configuration may have
        // replaced.
        return None;
    }
    Some(hierarchy.schematic_master_for_binding(binding).is_some())
}

/// Check the subject cellview and every cellview its instances reach.
///
/// The hierarchy is walked, not merely consulted. Checking the subject alone
/// let a hierarchical design pass with a short, an open input or a missing
/// parameter one level down, which is the one failure a checker must not have:
/// a report that says the circuit is sound when it is not.
///
/// Each distinct cellview is extracted and checked once, however many times it
/// is placed, and its findings are then stated at the occurrence paths that
/// reached it, so `X1/M3` and `X2/M3` read as the two terminals they are.
///
/// The subject's own cellview is recognized when the caller hands over one of
/// the very buffers `hierarchy` indexes; a caller holding a copy should name
/// it with [`run_check_of_cellview`]. Where the hierarchy's execution plan is
/// rooted at the subject, the walk descends where the deck does.
pub fn run_check_with_hierarchy(
    schematic: &impl AsRef<SchematicDocument>,
    hierarchy: &HierarchySource<'_>,
    config: DrcConfig,
) -> DrcResult {
    let subject = schematic.as_ref();
    check_subject(
        subject,
        hierarchy.cellview_of(subject),
        hierarchy,
        config,
        CheckReach::Hierarchy,
    )
}

/// Check one named cellview, stating as much of the hierarchy below it as
/// `reach` asks for.
///
/// Naming the subject is what lets the walk close a cycle at it: an instance
/// that binds the subject's own cellview is reported as the recursion it is,
/// rather than reached as a second copy whose findings repeat the subject's.
pub fn run_check_of_cellview(
    schematic: &impl AsRef<SchematicDocument>,
    reference: &CellViewRef,
    hierarchy: &HierarchySource<'_>,
    config: DrcConfig,
    reach: CheckReach,
) -> DrcResult {
    check_subject(
        schematic.as_ref(),
        Some(reference.clone()),
        hierarchy,
        config,
        reach,
    )
}

/// Everything a check of one cellview reads besides the rule deck and the
/// library catalog.
///
/// A check's findings describe the design for as long as these stand: the
/// cellviews its walk reaches; every cellview an instance in them names,
/// whether the walk descends into it or reads a placed symbol's pins from it;
/// how the plan bound each of those instances, where the walk follows the
/// plan; and the deck's global nodes, which every cellview's nets are named
/// by. An edit to anything else does not change what the check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReads {
    /// Every cellview read, folded, sorted and once each, whether or not the
    /// design holds it: a master that appears is as much a change as one
    /// that is edited.
    pub cellviews: Vec<String>,
    /// How the plan bound each instance at the occurrence the walk asked it
    /// about, sorted.
    pub bindings: Vec<String>,
    /// The deck's global node names, folded and sorted.
    pub globals: Vec<String>,
    /// The cellviews the walk itself descended into, the subject among them,
    /// once each in the order of their folded keys: a subset of
    /// [`Self::cellviews`], which also holds
    /// every cellview an instance names whether or not the walk follows it.
    pub reached: Vec<CellViewRef>,
}

/// What a check of `reference` reads, by the walk the check itself takes.
pub fn check_reads(
    schematic: &impl AsRef<SchematicDocument>,
    reference: &CellViewRef,
    hierarchy: &HierarchySource<'_>,
) -> CheckReads {
    let graph = InstanceGraph::walk(schematic.as_ref(), Some(reference.clone()), hierarchy);
    let mut cellviews = std::collections::BTreeSet::new();
    let mut bindings = std::collections::BTreeSet::new();
    let mut walked = BTreeMap::new();
    for view in &graph.views {
        if let Some(reached) = &view.reference {
            let key = reached.key().to_ascii_lowercase();
            cellviews.insert(key.clone());
            walked.entry(key).or_insert_with(|| reached.clone());
        }
        let instances = view
            .document
            .components
            .iter()
            .filter(|component| component.kind == ComponentType::CellInstance);
        for instance in instances {
            if let Some(binding) = instance.library_cell.as_ref() {
                let named = CellViewRef::new(&binding.library, &binding.cell, &binding.view);
                cellviews.insert(named.key().to_ascii_lowercase());
                cellviews.insert(
                    HierarchySource::placed_master(binding)
                        .key()
                        .to_ascii_lowercase(),
                );
            }
            let Some(path) = view
                .plan_path
                .as_ref()
                .and_then(|parent| parent.child(&instance.name).ok())
            else {
                continue;
            };
            let bound = match hierarchy.execution_binding(&path) {
                None => "unbound".to_owned(),
                Some(execution) => {
                    let resolved = execution.resolved_reference().key().to_ascii_lowercase();
                    let materialized = execution.materialized_binding();
                    let bound = format!(
                        "{resolved}|{:?}|stop={}|materialized={}|own-text={}|{:?}",
                        execution.resolved_view_type(),
                        execution.stop_boundary(),
                        materialized.is_some(),
                        materialized.is_some_and(writes_its_own_text),
                        execution.binding_closure_digest(),
                    );
                    cellviews.insert(resolved);
                    bound
                }
            };
            bindings.insert(format!("{path}={bound}"));
        }
    }
    let mut globals = global_nodes(hierarchy).into_iter().collect::<Vec<_>>();
    globals.sort();
    CheckReads {
        cellviews: cellviews.into_iter().collect(),
        bindings: bindings.into_iter().collect(),
        globals,
        reached: walked.into_values().collect(),
    }
}

/// The rules a drawing is checked against while it is being drawn.
///
/// Each is decided by the one cellview's own extraction — its conductors, its
/// labels and buses, and the interfaces of the masters its instances place —
/// and none needs the hierarchy below walked, the deck written or a model
/// bound: open pins in their three kinds, floating nets, dangling wires,
/// orphan labels, labels named like a supply they are not on, bus and tap
/// structure, duplicate names, and directive notes the netlist cannot take. Whether the design reaches ground, whether
/// a cycle runs through it, parameters, bindings and driver conflicts are left
/// to a check that is asked for.
pub const LIVE_RULES: [DrcViolationType; 15] = [
    DrcViolationType::UnconnectedPin,
    DrcViolationType::UndrivenInput,
    DrcViolationType::UnloadedOutput,
    DrcViolationType::FloatingNode,
    DrcViolationType::DanglingWire,
    DrcViolationType::OrphanNetLabel,
    DrcViolationType::SupplyNamedLabel,
    DrcViolationType::MalformedBus,
    DrcViolationType::UnnamedBus,
    DrcViolationType::BusRangeConflict,
    DrcViolationType::DanglingBusTap,
    DrcViolationType::MixedBusTap,
    DrcViolationType::VectorWidthMismatch,
    DrcViolationType::DuplicateName,
    DrcViolationType::RefusedDirective,
];

/// The rules some of whose findings only the walk from a subject computes.
///
/// A global is one node across the design, so whether ideal sources close a
/// loop through one, whether two declared outputs drive one, whether anything
/// else in the design touches one, whether a cellview ties one to ground that
/// another reaches as a node of its own, and whether a supply has a source,
/// are answered over every cellview the walk reaches and every occurrence of
/// each — and the answer depends on where the walk starts. Such a finding is
/// stated inside the cellview it is drawn in, beside that cellview's own
/// findings of the same rules.
///
/// A check of one cellview's contents computes none of them, and a check that
/// starts from another subject computes them for another design. Neither can
/// say that a finding of these rules stated by the walk from the configured
/// root is gone; only that walk can.
pub const HIERARCHY_RULES: [DrcViolationType; 5] = [
    DrcViolationType::SourceToSource,
    DrcViolationType::ShortedOutputs,
    DrcViolationType::FloatingNode,
    DrcViolationType::SplitGlobalNet,
    DrcViolationType::SupplyWithoutSource,
];

/// Check one cellview's drawing against the [`LIVE_RULES`] alone.
///
/// One extraction of the drawing and nothing below it. Each finding is the
/// one a check of the cellview states for the same rule and object, in the
/// same place and order, so the two name one finding.
pub fn run_live_check(
    schematic: &impl AsRef<SchematicDocument>,
    reference: &CellViewRef,
    hierarchy: &HierarchySource<'_>,
    config: &DrcConfig,
) -> DrcResult {
    let start = web_time::Instant::now();
    let schematic = schematic.as_ref();
    let globals = global_nodes(hierarchy);
    // Placed in the plan's terms where the plan is rooted here, as a check of
    // the cellview places it.
    let root = InstancePath::root();
    let follows_plan = hierarchy
        .execution_plan()
        .is_some_and(|plan| plan.root().key().eq_ignore_ascii_case(&reference.key()));
    let context = ViewContext {
        plan_path: follows_plan.then_some(&root),
        globals: &globals,
        subcircuit_models: &config.subcircuit_models,
    };
    let (components, connectivity) = extract_view(schematic, hierarchy, &context);
    let live = DrcConfig {
        check_missing_ground: false,
        check_component_parameters: false,
        check_unknown_components: false,
        check_shorted_outputs: false,
        ..config.clone()
    };
    let report = check_one_view(schematic, &live, &components, &connectivity);
    if !report.completed {
        return DrcResult::new();
    }
    let mut result = DrcResult::new();
    for finding in report
        .violations()
        .iter()
        .filter(|finding| LIVE_RULES.contains(&finding.violation_type))
    {
        result.add_violation(restated(finding, result.total_count(), None, None));
    }
    config.waivers.apply(&mut result);
    result.completed = true;
    result.duration_ms = start.elapsed().as_millis() as u64;
    result
}

/// The cellviews a live check of `schematic` reads besides the drawing
/// itself: every cellview an instance in it names, whose interface decides
/// what its pins are. Folded, sorted and once each.
pub fn live_check_reads(schematic: &impl AsRef<SchematicDocument>) -> Vec<String> {
    let mut named = std::collections::BTreeSet::new();
    for component in &schematic.as_ref().components {
        if component.kind != ComponentType::CellInstance {
            continue;
        }
        if let Some(binding) = component.library_cell.as_ref() {
            let cellview = CellViewRef::new(&binding.library, &binding.cell, &binding.view);
            named.insert(cellview.key().to_ascii_lowercase());
            named.insert(
                HierarchySource::placed_master(binding)
                    .key()
                    .to_ascii_lowercase(),
            );
        }
    }
    named.into_iter().collect()
}

/// State as unused every one of `candidates` the walk behind `reads` never
/// descended into, at the severity `config` sets for the rule.
///
/// The caller names the candidates — the schematics of the project's own
/// libraries — because which libraries are the project's and which are
/// references is the project's to say, not the check's. `root` is the
/// cellview the walk started from, which the finding names.
pub fn append_unused_cellviews(
    result: &mut DrcResult,
    root: &CellViewRef,
    candidates: impl IntoIterator<Item = CellViewRef>,
    reads: &CheckReads,
    config: &DrcConfig,
) {
    let reached = reads
        .reached
        .iter()
        .map(|reference| reference.key().to_ascii_lowercase())
        .collect::<HashSet<_>>();
    let unused = candidates
        .into_iter()
        .map(|candidate| (candidate.key().to_ascii_lowercase(), candidate))
        .filter(|(key, _)| !reached.contains(key))
        .collect::<BTreeMap<_, _>>();
    // Held to the rule's ceiling whoever built the configuration: an unused
    // cellview never blocks a run.
    let severity = config
        .severity_overrides
        .get(&DrcViolationType::UnusedCellView)
        .map(|severity| DrcViolationType::UnusedCellView.rule().applied(*severity));
    for reference in unused.into_values() {
        let message = format!(
            "{} is not reached from {} under its configuration",
            reference.display_path(),
            root.display_path()
        );
        let mut violation = DrcViolation::new(
            result.total_count(),
            DrcViolationType::UnusedCellView,
            message,
            DrcLocation::CellView { reference },
        );
        if let Some(severity) = severity {
            violation.severity = severity;
        }
        result.add_violation(violation);
    }
}

fn check_subject(
    subject: &SchematicDocument,
    reference: Option<CellViewRef>,
    hierarchy: &HierarchySource<'_>,
    config: DrcConfig,
    reach: CheckReach,
) -> DrcResult {
    let start = web_time::Instant::now();
    let graph = InstanceGraph::walk(subject, reference, hierarchy);
    let globals = global_nodes(hierarchy);
    let occurrences = graph.occurrences();
    // A check told to stop is heard between cellviews and between the
    // steps of each, and returns unfinished.
    if super::stopped() {
        return DrcResult::new();
    }

    // The ground rule is the one question no single cellview can answer, so it
    // is held back until the whole walk has been extracted.
    let mut view_config = config.clone();
    view_config.check_missing_ground = false;
    // What the deck reads by name is in its top scope, which only the
    // subject's own nodes are.
    let below_config = (!view_config.deck_reads.is_empty()).then(|| DrcConfig {
        deck_reads: std::collections::BTreeSet::new(),
        ..view_config.clone()
    });

    // A cellview below the subject is read only where something here asks
    // about it: a hierarchy report states its findings, and the ground rule
    // needs its evidence.
    let read_below = reach == CheckReach::Hierarchy || config.check_missing_ground;
    let mut reports = Vec::with_capacity(graph.views.len());
    let mut drives = GlobalDrives::default();
    let mut touches = GlobalTouches::default();
    let mut supplies = SupplyNets::default();
    let mut shared = SharedNodes::of(&graph);
    let mut design_reaches_ground = false;
    let mut subject_inputs = None;
    for (index, view) in graph.views.iter().enumerate() {
        if index != SUBJECT && !read_below {
            break;
        }
        if occurrences[index].paths.is_empty() {
            // Every occurrence of it is past the hierarchy's limits, which the
            // resolver reports at the parent: the deck writes none of it, and
            // no finding inside it has a place to be stated.
            if reach == CheckReach::Hierarchy {
                reports.push(DrcResult::new());
            }
            continue;
        }
        let context = ViewContext {
            plan_path: view.plan_path.as_ref(),
            globals: &globals,
            subcircuit_models: &config.subcircuit_models,
        };
        let (components, connectivity) = extract_view(view.document, hierarchy, &context);
        if super::stopped() {
            return DrcResult::new();
        }
        design_reaches_ground |= reaches_ground(&components);
        if index == SUBJECT || reach == CheckReach::Hierarchy {
            let config_here = match &below_config {
                Some(below) if index != SUBJECT => below,
                _ => &view_config,
            };
            let mut report = check_one_view(view.document, config_here, &components, &connectivity);
            if !report.completed {
                return DrcResult::new();
            }
            graph.append_recursive_findings(
                index,
                reach,
                &view_config.severity_overrides,
                &mut report,
            );
            reports.push(report);
        }
        if reach == CheckReach::Hierarchy && config.check_shorted_outputs {
            drives.collect(index, &components, &globals);
        }
        if reach == CheckReach::Hierarchy && config.check_floating_nodes {
            touches.collect(index, &components);
            supplies.collect(
                index,
                view.document,
                &connectivity,
                &components,
                &globals,
                hierarchy,
            );
        }
        if reach == CheckReach::Hierarchy && config.check_missing_ground {
            shared.collect(index, view.document, &connectivity, &components, hierarchy);
        }
        if index == SUBJECT {
            subject_inputs = Some((components, connectivity));
        }
    }
    if super::stopped() {
        return DrcResult::new();
    }

    let split = shared.split(&graph);
    // A name on a net that a split global is on is said by that finding.
    let said = |view: usize, finding: &DrcViolation| {
        finding.violation_type == DrcViolationType::JoinedNetNames
            && split
                .iter()
                .any(|(at, whole)| *at == view && whole.location == finding.location)
    };

    let mut result = DrcResult::new();
    let mut next_id = 0;

    // The subject's own findings are stated as they always were: they are in
    // the drawing the caller named, and wrapping them in an empty path would
    // say they are somewhere else.
    for finding in reports[SUBJECT]
        .violations()
        .iter()
        .filter(|finding| !said(SUBJECT, finding))
    {
        result.add_violation(restated(finding, next_id, None, None));
        next_id += 1;
    }

    // Node 0 is global, so a ground symbol anywhere in the walked hierarchy
    // grounds the design above it: the rule is asked once, over the union of
    // what every reached cellview binds, and answered on the subject. Asking
    // it per cellview instead would fail nearly every correct subcircuit,
    // because a reusable cell takes its reference from the parent through a
    // port or a global and owns no node-0 symbol of its own — while a
    // top-level analog design that reaches no reference cannot solve.
    if config.check_missing_ground
        && !design_reaches_ground
        && !logic_only_design(&graph, hierarchy)
    {
        let (components, connectivity) = subject_inputs
            .as_ref()
            .expect("the subject is always the first cellview checked");
        let ground_only = DrcConfig {
            check_floating_nodes: false,
            check_unconnected_pins: false,
            check_missing_ground: true,
            check_duplicate_names: false,
            check_component_parameters: false,
            check_unknown_components: false,
            check_shorted_outputs: false,
            ..config.clone()
        };
        let ground = DrcChecker::with_config(ground_only).check(components, connectivity);
        if !ground.completed {
            return DrcResult::new();
        }
        for finding in ground.violations() {
            result.add_violation(restated(finding, next_id, None, None));
            next_id += 1;
        }
    }

    if reach == CheckReach::Hierarchy {
        for index in (SUBJECT + 1)..graph.views.len() {
            if occurrences[index].paths.is_empty() {
                continue;
            }
            let reference = graph.views[index]
                .reference
                .as_ref()
                .expect("a reached cellview is named by the binding that reached it");
            let (path, note) = statement(&occurrences[index]);
            for finding in reports[index]
                .violations()
                .iter()
                .filter(|finding| !said(index, finding))
            {
                // One choice of model serves every copy of a part.
                let note = note.as_deref().filter(|_| finding.model_required.is_none());
                result.add_violation(restated(finding, next_id, Some((path, reference)), note));
                next_id += 1;
            }
        }
        for mut finding in drives.findings(&occurrences, &graph.views) {
            if let Some(severity) = config.severity_overrides.get(&finding.violation_type) {
                finding.severity = *severity;
            }
            finding.id = next_id;
            result.add_violation(finding);
            next_id += 1;
        }
        // A global touched once has its one terminal in exactly one
        // occurrence, and the finding is stated there; a global wired to
        // another net is stated where it is drawn.
        let without_source = supplies.without_source(&graph);
        for (view, mut finding) in touches
            .floating(&occurrences, config.min_connections, &without_source)
            .into_iter()
            .chain(split.iter().cloned())
            .chain(without_source.into_values())
        {
            if let Some(severity) = config.severity_overrides.get(&finding.violation_type) {
                finding.severity = *severity;
            }
            if finding.severity == DrcSeverity::Off {
                continue;
            }
            let occurrence = graph.views[view].reference.as_ref().and_then(|reference| {
                (view != SUBJECT).then(|| (&occurrences[view].paths[0], reference))
            });
            result.add_violation(restated(&finding, next_id, occurrence, None));
            next_id += 1;
        }
    }

    append_pin_order_changes(&mut result, &graph, &occurrences, reach, &config, next_id);
    fold_missing_models(&mut result);

    // Waivers are stated last, over the findings as the report states them:
    // a finding inside an instance is waived by the cellview it is drawn in,
    // which only its restated location names.
    config.waivers.apply(&mut result);
    result.completed = true;
    result.duration_ms = start.elapsed().as_millis() as u64;
    result
}

/// The occurrence a cellview's findings are stated at, and what the reader is
/// told about the others.
///
/// A finding is about the drawing it is in, and every placed copy of that
/// has it: it is one row, mended once, however often the cell is placed. The
/// copies are counted, and named while they are few.
fn statement(occurrence: &Occurrences) -> (&InstancePath, Option<String>) {
    let first = &occurrence.paths[0];
    if occurrence.count == 1 && !occurrence.saturated {
        return (first, None);
    }
    let count = occurrence.count_label();
    let note = if !occurrence.saturated && occurrence.paths.len() as u64 == occurrence.count {
        let paths = occurrence.paths.iter().map(ToString::to_string);
        let paths = paths.collect::<Vec<_>>().join(", ");
        format!("in {count} placed copies: {paths}")
    } else {
        format!("in {count} placed copies, the first at {first}")
    };
    (first, Some(note))
}

/// Restate one cellview's finding in the merged report.
///
/// `occurrence` is `None` for the subject and names the path and cellview
/// otherwise. `note` is set where the finding stands for further occurrences.
fn restated(
    finding: &DrcViolation,
    id: usize,
    occurrence: Option<(&InstancePath, &CellViewRef)>,
    note: Option<&str>,
) -> DrcViolation {
    let DrcViolation {
        violation_type,
        severity,
        mut message,
        location,
        related,
        waiver,
        model_required,
        copies,
        ..
    } = finding.clone();
    let Some((path, reference)) = occurrence else {
        return DrcViolation {
            id,
            violation_type,
            severity,
            message,
            location,
            related,
            waiver,
            model_required,
            copies,
        };
    };
    if let Some(note) = note {
        message = format!("{message} ({note})");
    }
    // Everything the finding involves is drawn where it is, in the same
    // occurrence.
    let inside = |location: DrcLocation| DrcLocation::InsideInstance {
        path: path.clone(),
        view: reference.clone(),
        inner: Box::new(location),
    };
    DrcViolation {
        id,
        violation_type,
        severity,
        message,
        location: inside(location),
        related: related
            .into_iter()
            .map(|related| DrcRelated::new(inside(related.location), related.relation))
            .collect(),
        waiver,
        model_required,
        copies: note.map(str::to_owned),
    }
}

/// Fold every Missing model finding about one kind of part into the first
/// of them, and number the findings again in their order.
///
/// A check states each cellview's findings beside the subject's own, so a
/// kind of part that needs a model would be a finding in every cellview. It
/// is one
/// condition, and one choice of model mends it, so it is one finding: the
/// subject's own parts first, then each instance's in the order they were
/// stated. A part drawn in a cellview that is placed many times is one part,
/// named at its first occurrence, since the model chosen for it serves every
/// occurrence.
/// One finding for each change of pin order `config` names, at every part
/// the check reaches that was placed with it: the subject's first, in
/// designator order, then those inside the instances below it.
fn append_pin_order_changes(
    result: &mut DrcResult,
    graph: &InstanceGraph<'_>,
    occurrences: &[Occurrences],
    reach: CheckReach,
    config: &DrcConfig,
    mut next_id: usize,
) {
    let rule = DrcViolationType::PinOrderChanged;
    let severity = config
        .severity_overrides
        .get(&rule)
        .map_or(rule.default_severity(), |severity| {
            rule.rule().applied(*severity)
        });
    if severity == DrcSeverity::Off {
        return;
    }
    for change in &config.pin_order_changes {
        let mut parts = Vec::new();
        for (index, view) in graph.views.iter().enumerate() {
            if index != SUBJECT && reach != CheckReach::Hierarchy {
                break;
            }
            let mut placed = view
                .document
                .components
                .iter()
                .filter(|component| {
                    component
                        .library_cell
                        .as_ref()
                        .is_some_and(|binding| change.placed_by(binding))
                })
                .collect::<Vec<_>>();
            placed.sort_by(|left, right| {
                natural_cmp(&left.name, &right.name).then(left.id.cmp(&right.id))
            });
            for component in placed {
                let at = DrcLocation::Component {
                    id: component.id,
                    name: component.name.clone(),
                };
                if index == SUBJECT {
                    parts.push(at);
                    continue;
                }
                let Some(reference) = &view.reference else {
                    continue;
                };
                parts.extend(occurrences[index].paths.iter().map(|path| {
                    DrcLocation::InsideInstance {
                        path: path.clone(),
                        view: reference.clone(),
                        inner: Box::new(at.clone()),
                    }
                }));
            }
        }
        let Some((first, others)) = parts.split_first() else {
            continue;
        };
        let message = change.message(&first.object_name(None), parts.len());
        let related = others
            .iter()
            .map(|location| DrcRelated::new(location.clone(), DrcRelation::SamePinOrder))
            .collect();
        let mut violation =
            DrcViolation::new(next_id, rule, message, first.clone()).with_related(related);
        violation.severity = severity;
        result.add_violation(violation);
        next_id += 1;
    }
}

fn fold_missing_models(result: &mut DrcResult) {
    let violations = result.take_violations();
    let mut folded: Vec<DrcViolation> = Vec::with_capacity(violations.len());
    let mut first_of: HashMap<ModelRequirement, usize> = HashMap::new();
    let mut named: HashSet<(Option<String>, String)> = HashSet::new();
    let mut grown: HashSet<usize> = HashSet::new();
    let part = |location: &DrcLocation| {
        let (drawn_in, object) = super::waiver_site(location);
        (drawn_in.map(CellViewRef::key), object)
    };
    for violation in violations {
        let Some(requirement) = violation.model_required else {
            folded.push(violation);
            continue;
        };
        let parts = std::iter::once(violation.location.clone())
            .chain(
                violation
                    .related
                    .iter()
                    .map(|related| related.location.clone()),
            )
            .collect::<Vec<_>>();
        let Some(&index) = first_of.get(&requirement) else {
            named.extend(parts.iter().map(part));
            first_of.insert(requirement, folded.len());
            folded.push(violation);
            continue;
        };
        for location in parts {
            if named.insert(part(&location)) {
                folded[index]
                    .related
                    .push(DrcRelated::new(location, DrcRelation::NoModel));
                grown.insert(index);
            }
        }
    }
    for index in grown {
        let finding = &mut folded[index];
        if let Some((requirement, parts)) = finding.parts_needing_model() {
            finding.message = super::types::missing_model_message(
                requirement,
                parts,
                &finding.location.object_name(None),
            );
        }
    }
    for (id, mut violation) in folded.into_iter().enumerate() {
        violation.id = id;
        result.add_violation(violation);
    }
}

/// A digital design has no electrical reference to draw. Require a clean
/// compile for every leaf, following the same configuration choices as the
/// hierarchy walk. In particular, a .va extension or logic-looking pins do
/// not establish that a module contains no analog equations.
fn logic_only_design(graph: &InstanceGraph<'_>, hierarchy: &HierarchySource<'_>) -> bool {
    let children: HashSet<_> = graph
        .placements()
        .map(|(parent, _, name)| (parent, name))
        .collect();
    let mut has_logic = false;
    for (index, view) in graph.views.iter().enumerate() {
        for part in &view.document.components {
            if part.kind == ComponentType::Port {
                continue;
            }
            if part.kind != ComponentType::CellInstance {
                return false;
            }
            if children.contains(&(index, part.name.as_str())) {
                continue;
            }
            let Some(binding) = &part.library_cell else {
                return false;
            };
            let placed;
            let reference = if let Some(parent) = &view.plan_path {
                let Some(execution) = parent
                    .child(&part.name)
                    .ok()
                    .and_then(|path| hierarchy.execution_binding(&path))
                else {
                    return false;
                };
                if execution.project_veriloga().is_none() {
                    return false;
                }
                execution.resolved_reference()
            } else {
                if writes_its_own_text(binding) {
                    return false;
                }
                placed = HierarchySource::placed_master(binding);
                &placed
            };
            if !hierarchy
                .cell_declaration(reference)
                .and_then(|(_, view)| view)
                .is_some_and(compiled_logic_view)
            {
                return false;
            }
            has_logic = true;
        }
    }
    has_logic
}

fn compiled_logic_view(view: &crate::library::View) -> bool {
    use crate::library::metadata::VERILOGA_LOGIC_ONLY_KEY;
    view.view_type.is_hdl_source()
        && view
            .metadata
            .get(VERILOGA_LOGIC_ONLY_KEY)
            .is_some_and(|value| value == "true")
}

/// Whether this cellview binds the design's reference node to anything other
/// than a ground symbol's own terminal.
///
/// This is exactly the predicate [`DrcChecker::check`]'s ground rule applies to
/// its own net map: a ground-named node is evidence only once some terminal
/// that is not a drawn ground symbol's stands on it. Node 0 is global, so the
/// evidence is about the whole design wherever in the hierarchy it is found.
fn reaches_ground(components: &[ComponentInfo]) -> bool {
    components
        .iter()
        .filter(|component| !component.is_ground_symbol)
        .any(|component| {
            component
                .pins
                .iter()
                .any(|pin| crate::schematic::ground_names::is_ground_reference(&pin.net_name))
        })
}

fn extract_components(
    schematic: &SchematicDocument,
    connectivity: &ExtractedConnectivity,
    hierarchy: &HierarchySource<'_>,
    context: &ViewContext<'_>,
) -> Vec<ComponentInfo> {
    let mut components = Vec::with_capacity(schematic.components.len());
    let property_registry = PropertyCatalog::new();
    let mut cards = written_cards(&schematic.components);

    // Terminals arrive in placement order and, within a component, in the
    // order the symbol declares its pins. Grouping preserves both.
    let mut bound: HashMap<u64, Vec<&crate::connectivity::ExtractedTerminal>> = HashMap::new();
    for terminal in &connectivity.terminals {
        bound
            .entry(terminal.component_id)
            .or_default()
            .push(terminal);
    }

    for comp in &schematic.components {
        // A stopped check reads no further; its caller sees the stop.
        if super::stopped() {
            break;
        }
        let terminals = bound.get(&comp.id).map(Vec::as_slice).unwrap_or_default();
        let mut pins = Vec::with_capacity(terminals.len());
        let declared_directions =
            declared_port_directions(live_interface(comp, hierarchy, context));
        let logic = logic_terminals(comp, hierarchy);

        for terminal in terminals {
            // A symbol pin matches its interface port whatever the case. A
            // source binds no interface, so both its terminals are plain
            // pins, as KiCad's simulation sources and Virtuoso's analogLib
            // sources declare them: neither is an output.
            let direction = declared_directions
                .get(&terminal.pin.to_ascii_lowercase())
                .copied();

            pins.push(PinInfo {
                name: terminal.pin.clone(),
                net_name: terminal.net_name.clone(),
                direction,
                // Read only for an output: no rule asks an input's discipline.
                logic: direction == Some(PortDirection::Out) && logic.carries(comp, &terminal.pin),
                point: terminal.point,
                attached: terminal.attached,
                optional: false,
                no_connect: comp.is_no_connect(&terminal.pin),
                on_global: context
                    .globals
                    .contains(&terminal.net_name.to_ascii_lowercase()),
                bulk: comp
                    .kind
                    .bulk_terminal()
                    .is_some_and(|bulk| bulk.eq_ignore_ascii_case(&terminal.pin)),
            });
        }
        // A pin marked no-connect and left open is what its mark says.
        for pin in pins
            .iter_mut()
            .filter(|pin| pin.no_connect && !pin.attached)
        {
            pin.optional = true;
        }

        // A pin of the cell is called by the name it declares.
        let port = comp.port_spec();
        let is_voltage_source = is_voltage_source(comp.kind);
        let reference_required = !comp.kind.spice_prefix().is_empty();
        // The reference is validated as written, surrounding blanks and all:
        // the netlister writes it as written.
        let reference_error = (reference_required && !comp.name.trim().is_empty())
            .then(|| comp.validate_reference_designator(&comp.name).err())
            .flatten();

        components.push(ComponentInfo {
            id: comp.id,
            is_interface_port: port.is_some(),
            name: port.map_or_else(|| comp.name.clone(), |port| port.name),
            component_type: comp.kind_name().into_owned(),
            pins,
            is_voltage_source,
            series_resistance: comp
                .source_parasitics()
                .is_some_and(|parasitics| parasitics.series_resistance.is_some()),
            is_ground_symbol: comp.kind == ComponentType::Ground,
            reference_required,
            reference_error,
            written_cards: reference_required
                .then(|| deck_cards(comp, cards.remove(&comp.id).unwrap_or_default()))
                .flatten(),
            component_known: component_known(comp, hierarchy, context),
            missing_parameters: missing_parameters(comp, &property_registry),
            out_of_range_parameters: out_of_range_parameters(comp, &property_registry, context),
            setting_findings: setting_findings(comp, &property_registry),
            broken_references: broken_references(comp, &schematic.components),
            model_required: match comp.unchosen_model() {
                Some(UnchosenModel::MustBeChosen(requirement)) => Some(requirement),
                _ => None,
            },
            expression_reads: expression_reads(comp),
        });
    }

    components
}

/// The references one instance makes to others by name that the deck cannot
/// write as a single element.
///
/// A current-controlled source names its controlling element. The netlister
/// resolves that reference with [`resolve_instance_reference`] and writes the
/// emitted name it finds, so this asks the same question of the same function.
/// The nodes a behavioral source's expression reads, `b7` and `samp_d` for
/// `V = v(b7)*(1.8-v(samp_d))/1.8`: each argument of a `v()` access, a
/// differential `v(a, b)` naming both. Any other instance reads none.
fn expression_reads(component: &Component) -> Vec<String> {
    if component.kind != ComponentType::BehavioralSource {
        return Vec::new();
    }
    let text = component.value.as_str();
    let bytes = text.as_bytes();
    let mut reads = Vec::new();
    let mut index = 0;
    while let Some(offset) = text[index..].find(['v', 'V']) {
        let at = index + offset;
        index = at + 1;
        let starts_word =
            at == 0 || !(bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_');
        let rest = text[at + 1..].trim_start();
        if !starts_word || !rest.starts_with('(') {
            continue;
        }
        let Some(close) = rest.find(')') else {
            break;
        };
        for node in rest[1..close].split(',') {
            let node = node.trim();
            if !node.is_empty()
                && !reads
                    .iter()
                    .any(|read: &String| read.eq_ignore_ascii_case(node))
            {
                reads.push(node.to_owned());
            }
        }
    }
    reads
}

fn broken_references(component: &Component, cellview: &[Component]) -> Vec<BrokenReference> {
    if !matches!(component.kind, ComponentType::Ccvs | ComponentType::Cccs) {
        return Vec::new();
    }
    let params = crate::parameters::parse_params_string(&component.params);
    let Some(reference) = params
        .get("vref")
        .map(|reference| reference.trim())
        .filter(|reference| !reference.is_empty())
    else {
        return Vec::new();
    };
    let (ambiguous, candidates) = match resolve_instance_reference(cellview, reference) {
        InstanceReference::Names { .. } => return Vec::new(),
        InstanceReference::Ambiguous(instances) => (
            true,
            instances
                .into_iter()
                .filter(|instance| instance.id != component.id)
                .map(|instance| (instance.id, instance.name.clone()))
                .collect(),
        ),
        InstanceReference::Unresolved => (false, Vec::new()),
    };
    vec![BrokenReference {
        parameter: "vref".to_owned(),
        reference: reference.to_owned(),
        ambiguous,
        candidates,
    }]
}

/// The cards the deck writes for one instance, `cards` as [`written_cards`]
/// lists them, or `None` when it cannot write the instance at all.
///
/// This is the netlister's own naming, not a second account of it: an unnamed
/// primitive is written `<prefix><id>`, one whose name starts with the wrong
/// letter is written with the prefix in front, a controlled source the deck
/// lowers to a behavioural card is written under that card's name, and the
/// cards written beside or in place of an element are named as the netlister
/// names them, so two cards the engine would refuse as one name are judged as
/// one here. A cell instance is also addressed by its occurrence path, so a
/// reference that is not a path segment — an empty one among them — leaves
/// the deck nothing to write it under. And every written name has to be one
/// the engine's element-head parser reads as a name: a blank, a delimiter such
/// as `(` `,` `=` `{`, a quote or a character outside ASCII would split or
/// break the card it heads. That is judged by the parser's own rule, so the
/// two cannot disagree about which names run. A sense source is named from
/// its source's emitted name, so it reads as a name exactly when the source's
/// own card does; a transformer's and a coupling's cards are named in letters,
/// digits and underscores, and always do.
fn deck_cards(component: &Component, cards: Vec<WrittenCard>) -> Option<Vec<WrittenCard>> {
    if component.kind == ComponentType::CellInstance
        && InstancePath::root().child(&component.name).is_err()
    {
        return None;
    }
    cards
        .iter()
        .all(|card| rspice_core_netlist::netlist::lexer::is_xyce_device_name(&card.name))
        .then_some(cards)
}

/// The interface the deck binds one instance to, read live.
///
/// The placed binding keeps a copy of its master's interface from when it was
/// placed, and the master may have changed since. Where the plan can be asked,
/// the binding it materialized at this occurrence carries the interface the
/// deck uses; otherwise a schematic master's own ports are read. Only a binding
/// that writes its own text — a source, a template, a compiled built-in, each
/// validated against its definition when it is netlisted — answers with what
/// it carries.
fn live_interface(
    component: &Component,
    hierarchy: &HierarchySource<'_>,
    context: &ViewContext<'_>,
) -> Option<Vec<PortSpec>> {
    let binding = component.library_cell.as_ref()?;
    if let Some(path) = context.occurrence(component)
        && let Some(materialized) = hierarchy
            .execution_binding(&path)
            .and_then(ConfigurationExecutionBinding::materialized_binding)
    {
        return materialized.interface();
    }
    if !writes_its_own_text(binding)
        && let Some(master) = hierarchy.schematic_master_for_binding(binding)
    {
        return Some(master.interface_ports());
    }
    binding.interface()
}

/// Which of one component's terminals carry logic levels.
enum LogicTerminals {
    /// A digital module's ports carry logic levels whatever each is called.
    All,
    /// The ports a schematic master types logic, lowercased; any other
    /// terminal is logic when its own discipline says so.
    Named(HashSet<String>),
}

impl LogicTerminals {
    fn carries(&self, component: &Component, terminal: &str) -> bool {
        match self {
            Self::All => true,
            Self::Named(names) => {
                names.contains(&terminal.to_ascii_lowercase())
                    || crate::schematic::hierarchy::terminal_signal(component, terminal).discipline
                        == crate::schematic::port::PortDiscipline::Logic
            }
        }
    }
}

fn logic_terminals(component: &Component, hierarchy: &HierarchySource<'_>) -> LogicTerminals {
    let Some(binding) = component.library_cell.as_ref() else {
        return LogicTerminals::Named(HashSet::new());
    };
    let master = HierarchySource::placed_master(binding);
    if hierarchy
        .cell_declaration(&master)
        .and_then(|(_, view)| view)
        .is_some_and(|view| {
            view.view_type == crate::library::ViewType::Verilog || compiled_logic_view(view)
        })
    {
        return LogicTerminals::All;
    }
    let master = (!writes_its_own_text(binding))
        .then(|| hierarchy.schematic_master_for_binding(binding))
        .flatten();
    LogicTerminals::Named(
        master
            .into_iter()
            .flat_map(|master| &master.components)
            .filter_map(|port| Some((port.port_spec()?.name, port.port_contract()?)))
            .filter(|(_, contract)| {
                contract.signal_type == crate::schematic::port::PortSignalType::Logic
                    || contract.discipline == crate::schematic::port::PortDiscipline::Logic
            })
            .map(|(name, _)| name.to_ascii_lowercase())
            .collect(),
    )
}

/// Every direction an interface declares, keyed by folded pin name.
///
/// A primitive binds no interface and therefore declares nothing: the map is
/// empty, every one of its terminals reads as undeclared, and an open resistor
/// leg is never judged as an input nothing drives.
///
/// A drawn interface port's own `dir=` is deliberately not read here. That
/// declaration is written from the parent's side of the symbol, so inside the
/// master an `out` port is where the cellview's own circuitry arrives — reading
/// it here would make a port a driver within the very cellview that drives it.
fn declared_port_directions(interface: Option<Vec<PortSpec>>) -> HashMap<String, PortDirection> {
    let mut declared = HashMap::new();
    for port in interface.into_iter().flatten() {
        // One name declared twice keeps the `Out` claim rather than whichever
        // declaration was read last, which is the reading the driver rules
        // have always had.
        match declared.entry(port.name.to_ascii_lowercase()) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(port.direction);
            }
            std::collections::hash_map::Entry::Occupied(mut slot)
                if port.direction == PortDirection::Out =>
            {
                slot.insert(port.direction);
            }
            std::collections::hash_map::Entry::Occupied(_) => {}
        }
    }
    declared
}

fn effective_component_properties<'a>(
    component: &Component,
    registry: &'a PropertyCatalog,
) -> Option<(
    &'a crate::properties::PropertySheet,
    std::collections::HashMap<String, PropertyValue>,
)> {
    if component.kind == ComponentType::CellInstance {
        // Cell-instance CDF is transaction-scoped and cannot be reconstructed
        // from the built-in registry. Reporting against a previous or generic
        // master's schema would be a false positive.
        return None;
    }
    let sheet = registry.get(component.kind)?;
    Some((
        sheet,
        crate::properties::component::collect_properties_with_sheet(component, Some(sheet)),
    ))
}

/// The required fields a source leaves empty. A source following a stimulus
/// holds none of what it drives: those fields are its stimulus's, which the
/// netlister checks where it writes the drive, so only the source's own
/// fields can be missing here.
fn missing_parameters(component: &Component, registry: &PropertyCatalog) -> Vec<String> {
    let Some((sheet, values)) = effective_component_properties(component, registry) else {
        return Vec::new();
    };
    let follows = component.follows.is_some();
    let mut missing = sheet
        .iter()
        .filter(|definition| definition.name != "name" && definition.required)
        .filter(|definition| {
            !follows
                || crate::stimulus_library::ownership::owner(&definition.name)
                    == crate::stimulus_library::ownership::Owner::Source
        })
        .filter_map(|definition| {
            let value = values
                .get(&definition.name)
                .unwrap_or(&definition.default_value);
            property_value_is_missing(definition, value).then(|| definition.display_name.clone())
        })
        .chain(crate::properties::component::missing_value(component))
        .collect::<Vec<_>>();
    missing.sort();
    missing.dedup();
    missing
}

fn property_value_is_missing(definition: &PropertyDefinition, value: &PropertyValue) -> bool {
    match value {
        PropertyValue::String(value) => value.trim().is_empty(),
        PropertyValue::Expression(value) => {
            definition.required
                && matches!(
                    definition.prop_type,
                    crate::properties::PropertyType::Number
                        | crate::properties::PropertyType::Expression
                )
                && value.trim().is_empty()
        }
        PropertyValue::Number { value, .. } => value.is_nan(),
        PropertyValue::Enum { .. } | PropertyValue::Boolean(_) => false,
    }
}

fn out_of_range_parameters(
    component: &Component,
    registry: &PropertyCatalog,
    context: &ViewContext<'_>,
) -> Vec<ParameterRangeIssue> {
    let Some((mut sheet, values)) = effective_component_properties(component, registry) else {
        return Vec::new();
    };
    if !context.subcircuit_models.is_empty()
        && component.named_definition().is_some_and(|definition| {
            context
                .subcircuit_models
                .contains(&definition.name.to_ascii_lowercase())
        })
        && let Some(sized) = registry.get_for_subcircuit(component.kind)
    {
        sheet = sized;
    }
    let mut issues = sheet
        .iter()
        .filter(|definition| definition.min_value.is_some() || definition.max_value.is_some())
        .filter_map(|definition| {
            let value = values
                .get(&definition.name)
                .unwrap_or(&definition.default_value);
            let numeric = exact_numeric_constant(definition, value)?;
            let below = definition
                .min_value
                .is_some_and(|minimum| numeric < minimum);
            let above = definition
                .max_value
                .is_some_and(|maximum| numeric > maximum);
            (below || above).then(|| ParameterRangeIssue {
                name: definition.name.clone(),
                display_name: definition.display_name.clone(),
                value: numeric,
                min: definition.min_value,
                max: definition.max_value,
            })
        })
        .collect::<Vec<_>>();
    issues.sort_by(|left, right| left.name.cmp(&right.name));
    issues
}

/// What an electronic load's setting contract refuses or warns of, field by
/// field: the sentences its property sheet shows under the fields.
fn setting_findings(component: &Component, registry: &PropertyCatalog) -> Vec<SettingFinding> {
    use crate::properties::ContractStrength;
    if component
        .library_cell
        .as_ref()
        .is_some_and(|binding| binding.is_builtin_nport())
    {
        return nport_findings(component);
    }
    if component.kind != ComponentType::ElectronicLoad {
        return Vec::new();
    }
    let Some((sheet, values)) = effective_component_properties(component, registry) else {
        return Vec::new();
    };
    crate::properties::component::component_source_contract(component, &values, sheet)
        .into_iter()
        .filter_map(|finding| {
            let refused = match finding.strength {
                ContractStrength::Refusal => true,
                // A turn-on hint speaks to the sheet's reader, not the check.
                ContractStrength::Advisory if finding.field != "von" => false,
                _ => return None,
            };
            Some(SettingFinding {
                field: finding.field.to_owned(),
                message: finding.message,
                refused,
            })
        })
        .collect()
}

/// Why an S-parameter block writes no card, as far as its settings tell: no
/// file, or a number it cannot run with. Whether the file is there is the
/// netlister's to say.
fn nport_findings(component: &Component) -> Vec<SettingFinding> {
    use crate::schematic::nport_catalog::{nport_value, setting, validate_nport_settings};
    let params = crate::parameters::parse_params_string(&component.params);
    let no_file = nport_value(&params, setting::FILE)
        .is_empty()
        .then(|| "No Touchstone file is chosen. Choose one in the part's properties.".to_owned());
    no_file
        .into_iter()
        .chain(validate_nport_settings(&params).err())
        .map(|message| SettingFinding {
            field: setting::FILE.to_owned(),
            message,
            refused: true,
        })
        .collect()
}

fn exact_numeric_constant(definition: &PropertyDefinition, value: &PropertyValue) -> Option<f64> {
    if let PropertyValue::Number { value, .. } = value {
        return value.is_finite().then_some(*value);
    }
    let PropertyValue::Expression(source) = value else {
        return None;
    };

    // Read the text as the simulator does, without the range itself. This
    // reveals a definite numeric constant without relying on validator error
    // strings; symbolic expressions remain unknown.
    let mut unconstrained = definition.clone();
    unconstrained.min_value = None;
    unconstrained.max_value = None;
    crate::properties::value::parse_stored_source(&unconstrained, source)
        .ok()
        .and_then(|value| value.as_number())
        .filter(|value| value.is_finite())
}

/// Render the bus-family diagnostics the extraction raised.
///
/// These are findings about what the drawing declares rather than about what a
/// rule computes, so the checker does not recompute them: the netlister already
/// refused the deck over the same text, and one message keeps the two reports
/// from describing the same defect differently.
fn append_connectivity_diagnostics(
    connectivity: &ExtractedConnectivity,
    result: &mut DrcResult,
    severity_overrides: &BTreeMap<DrcViolationType, DrcSeverity>,
) {
    let mut next_id = result.total_count();
    for diagnostic in &connectivity.diagnostics {
        // The rule, and what each other object the diagnostic names is to
        // its finding.
        let (violation_type, relation) = match diagnostic.kind {
            ConnectivityDiagnosticKind::MalformedBus => (DrcViolationType::MalformedBus, None),
            ConnectivityDiagnosticKind::UnnamedBus => (DrcViolationType::UnnamedBus, None),
            ConnectivityDiagnosticKind::BusRangeConflict => (
                DrcViolationType::BusRangeConflict,
                Some(DrcRelation::ConflictingBus),
            ),
            ConnectivityDiagnosticKind::DanglingBusTap => (DrcViolationType::DanglingBusTap, None),
            ConnectivityDiagnosticKind::MixedBusTap => {
                (DrcViolationType::MixedBusTap, Some(DrcRelation::TapLanding))
            }
            ConnectivityDiagnosticKind::AmbiguousCrossing => (
                DrcViolationType::AmbiguousCrossing,
                Some(DrcRelation::CrossingWire),
            ),
            ConnectivityDiagnosticKind::ShortedPart => (
                DrcViolationType::ShortedPart,
                Some(DrcRelation::ShortingWire),
            ),
            ConnectivityDiagnosticKind::TiedInterfacePin => (
                DrcViolationType::TiedInterfacePin,
                Some(DrcRelation::NetName),
            ),
            // The checker raises the orphan label itself, under the gate that
            // governs attachment findings. A width mismatch is raised by
            // `append_vector_width_violations`.
            ConnectivityDiagnosticKind::OrphanNetLabel
            | ConnectivityDiagnosticKind::VectorWidthMismatch => continue,
            ConnectivityDiagnosticKind::NetNaming => (DrcViolationType::InvalidName, None),
            ConnectivityDiagnosticKind::JoinedNetNames => {
                (DrcViolationType::JoinedNetNames, Some(DrcRelation::NetName))
            }
        };
        let related = relation.map_or_else(Vec::new, |relation| {
            diagnostic
                .related
                .iter()
                .map(|anchor| DrcRelated::new(diagnostic_location(anchor), relation.clone()))
                .collect()
        });
        let mut violation = DrcViolation::new(
            next_id,
            violation_type,
            diagnostic.message.clone(),
            diagnostic_location(&diagnostic.anchor),
        )
        .with_related(related);
        // The deck is refused over a name it cannot carry, whatever the
        // project sets the rule to.
        let written = diagnostic.kind != ConnectivityDiagnosticKind::NetNaming;
        if !written {
            violation = violation.with_instance_severity(written);
        }
        if let Some(severity) = severity_overrides.get(&violation_type) {
            violation.severity = (*severity).max(violation_type.floor_for_instance(written));
        }
        result.add_violation(violation);
        next_id += 1;
    }
}

/// Whether this type is an independent voltage source — one the rules count
/// as driving the net it stands on.
///
/// The families are written out here rather than asked of
/// `ComponentType::is_source` because that one also admits the dependent
/// sources and the behavioural one, which drive a net through an expression
/// and are not what a source-to-source rule is about.
///
/// `VoltageSourcePwlFile` was once missing from this list, so a voltage source
/// driven from a PWL file was invisible to every rule that asks whether a net
/// has a driver. `exactly_the_independent_v_card_sources_are_voltage_sources`
/// in `tests` is what keeps the next family from reopening it.
const fn is_voltage_source(kind: ComponentType) -> bool {
    matches!(
        kind,
        ComponentType::VoltageSource
            | ComponentType::VoltageSourceAc
            | ComponentType::VoltageSourcePulse
            | ComponentType::VoltageSourceSin
            | ComponentType::VoltageSourceExp
            | ComponentType::VoltageSourceSffm
            | ComponentType::VoltageSourceAm
            | ComponentType::VoltageSourcePat
            | ComponentType::VoltageSourceNoise
            | ComponentType::VoltageSourceRandom
            | ComponentType::VoltageSourcePrbs
            | ComponentType::VoltageSourceMultiTone
            | ComponentType::VoltageSourcePwl
            | ComponentType::VoltageSourcePwlFile
    )
}

/// Check one cellview with its authoritative connectivity and component facts.
/// Both inputs come from the same extraction pass and must describe the same
/// document.
fn check_one_view(
    schematic: &SchematicDocument,
    config: &DrcConfig,
    components: &[ComponentInfo],
    connectivity: &ExtractedConnectivity,
) -> DrcResult {
    let severity_overrides = &config.severity_overrides;
    let mut checker = DrcChecker::with_config(config.clone());
    let mut result = checker.check(components, connectivity);
    if !result.completed {
        return result;
    }
    append_connectivity_diagnostics(connectivity, &mut result, severity_overrides);
    append_vector_width_violations(connectivity, &mut result, severity_overrides);
    append_case_collision_violations(schematic, &mut result, severity_overrides);
    append_off_sheet_connector_violations(schematic, &mut result, severity_overrides);
    append_supply_label_violations(schematic, connectivity, &mut result, severity_overrides);
    append_refused_directive_violations(schematic, &mut result, severity_overrides);
    result
}

/// Drivers on the deck's global nodes, gathered across the whole walk.
///
/// A global is one node in the deck however many cellviews name it, and every
/// occurrence of a cellview places its drivers on it again. Ideal sources that
/// close a loop through global nodes, or two declared outputs on one global,
/// conflict wherever they are drawn — and the per-cellview rules cannot see the
/// conflict when its parts sit in different cellviews, or in two occurrences
/// of one.
///
/// Ground is node 0 everywhere, but it is the reference, not a contested net:
/// an output tied to ground in a cell placed twice is not two outputs fighting
/// over one node. For sources it is a node like any other, as it is in the
/// engine's graph: a source from a global to ground in a cell placed twice is
/// a loop through the global and ground.
#[derive(Default)]
struct GlobalDrives {
    /// Every independent voltage source in the walk, in walk order.
    sources: Vec<SourceBranch>,
    /// Declared outputs standing on a global node other than ground, by folded
    /// node name.
    outputs: BTreeMap<String, GlobalDriven>,
}

/// One independent voltage source, as a branch of the deck's source graph.
struct SourceBranch {
    view: usize,
    identity: String,
    /// The source, in the cellview it is drawn in.
    object: DrcLocation,
    /// Its `+` and `-` nodes as the cellview spells them.
    nodes: [String; 2],
    /// For each of the two, the folded name of the node every cellview shares
    /// — a global, or ground — or `None` for a node of the cellview's own.
    shared: [Option<String>; 2],
}

/// A node of the deck's source graph.
#[derive(PartialEq, Eq, Hash)]
enum SourceNode<'a> {
    /// A global or ground: one node across the whole design.
    Shared(&'a str),
    /// A node of one copy of one cellview.
    Own { view: usize, copy: u8, net: &'a str },
}

/// Terminals on each global node, counted across the whole walk.
///
/// A cellview's own floating-node rule takes a terminal on a global as
/// connected, because the global continues into every other cellview that
/// names it. Whether anything else does name it is a question about the whole
/// design, so the walk counts every terminal on each global at every
/// occurrence of the cellview that holds it. A global the design touches fewer
/// times than a node needs is floating, wherever its one terminal is drawn.
#[derive(Default)]
struct GlobalTouches {
    /// By folded node name.
    nodes: BTreeMap<String, GlobalTouched>,
}

#[derive(Default)]
struct GlobalTouched {
    /// How each cellview that touches the node touches it.
    touches: Vec<GlobalTouch>,
    /// An interface port stands on the node somewhere, so it continues into a
    /// parent the walk does not see.
    continues: bool,
}

/// One cellview's terminals on a global node.
struct GlobalTouch {
    view: usize,
    /// The node as that cellview spells it.
    node: String,
    /// Each terminal on it, in that cellview.
    terminals: Vec<DrcLocation>,
}

impl GlobalTouches {
    fn collect(&mut self, view: usize, components: &[ComponentInfo]) {
        let mut in_view = BTreeMap::<String, GlobalTouch>::new();
        for component in components {
            for pin in component.pins.iter().filter(|pin| pin.on_global) {
                let key = pin.net_name.to_ascii_lowercase();
                if component.is_interface_port {
                    self.nodes.entry(key.clone()).or_default().continues = true;
                }
                in_view
                    .entry(key)
                    .or_insert_with(|| GlobalTouch {
                        view,
                        node: pin.net_name.clone(),
                        terminals: Vec::new(),
                    })
                    .terminals
                    .push(DrcLocation::Terminal {
                        component_id: component.id,
                        component_name: component.name.clone(),
                        pin_name: pin.name.clone(),
                        point: pin.point,
                    });
            }
        }
        for (key, touch) in in_view {
            self.nodes.entry(key).or_default().touches.push(touch);
        }
    }

    /// Each global the design touches fewer than `min_connections` times, at
    /// the cellview that touches it first. One of `without_source` is said to
    /// have none already, and the source it asks for is the connection it is
    /// short of.
    fn floating(
        &self,
        occurrences: &[Occurrences],
        min_connections: usize,
        without_source: &BTreeMap<String, (usize, DrcViolation)>,
    ) -> Vec<(usize, DrcViolation)> {
        let mut findings = Vec::new();
        for (key, touched) in &self.nodes {
            if without_source.contains_key(key) {
                continue;
            }
            let Some(first) = touched.touches.first() else {
                continue;
            };
            let node = &first.node;
            if touched.continues || crate::schematic::ground_names::is_ground_reference(node) {
                continue;
            }
            let total = touched
                .touches
                .iter()
                .map(|touch| {
                    (touch.terminals.len() as u64).saturating_mul(occurrences[touch.view].count)
                })
                .fold(0u64, u64::saturating_add);
            if total >= min_connections as u64 {
                continue;
            }
            // Stated in the first cellview that touches it, so the terminals
            // it involves are that cellview's.
            let on_node = first
                .terminals
                .iter()
                .map(|terminal| DrcRelated::new(terminal.clone(), DrcRelation::OnNode))
                .collect();
            findings.push((
                first.view,
                DrcViolation::new(
                    0,
                    DrcViolationType::FloatingNode,
                    format!(
                        "Global node '{node}' has only {total} connection{} in the design",
                        if total == 1 { "" } else { "s" }
                    ),
                    // A global's name is what the node is.
                    DrcLocation::Node {
                        net_name: node.clone(),
                        terminals: Vec::new(),
                    },
                )
                .with_related(on_node),
            ));
        }
        findings
    }
}

/// The nodes each walked cellview shares with the others, gathered across the
/// walk, and where each draws a global on a net of another name.
///
/// The deck is refused where such a global would be more than one node; the
/// question and its answer are the netlister's own, in
/// [`crate::connectivity::shared_nodes`].
struct SharedNodes {
    views: Vec<ViewNodes>,
    /// By cellview and instance: each of its pins and the net it is on.
    pins: HashMap<(usize, String), Vec<(String, String)>>,
    /// By cellview and folded global: the label that writes the global there,
    /// and the ground marks on its net where that is node 0.
    drawn: HashMap<(usize, String), (String, Vec<DrcLocation>)>,
}

impl SharedNodes {
    fn of(graph: &InstanceGraph<'_>) -> Self {
        let views = graph.views.iter().map(|_| ViewNodes::default());
        Self {
            views: views.collect(),
            pins: HashMap::new(),
            drawn: HashMap::new(),
        }
    }

    fn collect(
        &mut self,
        view: usize,
        schematic: &SchematicDocument,
        connectivity: &ExtractedConnectivity,
        components: &[ComponentInfo],
        hierarchy: &HierarchySource<'_>,
    ) {
        let master = (view != SUBJECT).then(|| view.to_string());
        let ports = schematic.interface_ports().into_iter();
        let formals = ports.map(|port| port.name).collect();
        self.views[view] = ViewNodes::of(connectivity, master, formals);
        let instances = schematic
            .components
            .iter()
            .filter(|component| component.kind == ComponentType::CellInstance)
            .map(|component| component.id)
            .collect::<HashSet<_>>();
        for instance in components
            .iter()
            .filter(|component| instances.contains(&component.id))
        {
            let pins = instance
                .pins
                .iter()
                .map(|pin| (pin.name.clone(), pin.net_name.clone()));
            self.pins
                .insert((view, instance.name.clone()), pins.collect());
        }

        let renamed = connectivity
            .renamed_globals()
            .map(|(global, _)| global.to_ascii_lowercase())
            .collect::<HashSet<_>>();
        if renamed.is_empty() {
            return;
        }
        let mut labels = schematic.net_labels.iter().collect::<Vec<_>>();
        labels.sort_by_key(|label| label.id);
        for label in labels {
            let declaration = label.global_declaration();
            let global = hierarchy.canonical_global_label(
                declaration.as_deref().unwrap_or_else(|| label.name.trim()),
            );
            let key = global.unwrap_or_default().to_ascii_lowercase();
            if !renamed.contains(&key) {
                continue;
            }
            let Some(net) = connectivity.net_at(label.pos) else {
                continue;
            };
            self.drawn.entry((view, key)).or_insert_with(|| {
                let grounded = net.spice_name() == "0";
                let marks = if grounded {
                    ground_marks(schematic, connectivity, components, net.id)
                } else {
                    Default::default()
                };
                (label.name.clone(), marks)
            });
        }
        // A global that only a part's own pin writes there is shown nowhere.
        let pins = schematic
            .components
            .iter()
            .flat_map(Component::pin_net_declarations);
        for global in pins.filter(|name| renamed.contains(&name.to_ascii_lowercase())) {
            let entry = self.drawn.entry((view, global.to_ascii_lowercase()));
            entry.or_insert_with(|| (global.trim_end_matches('!').to_owned(), Default::default()));
        }
    }

    /// Each global that would be more than one node of the deck, at the first
    /// cellview that wires it to a net of another name.
    fn split(mut self, graph: &InstanceGraph<'_>) -> Vec<(usize, DrcViolation)> {
        for (parent, child, instance) in graph.placements() {
            let pins = self.pins.get(&(parent, instance.to_owned()));
            let nodes = self.views[child]
                .formals
                .iter()
                .map(|formal| {
                    pins.into_iter()
                        .flatten()
                        .find(|(pin, _)| pin.eq_ignore_ascii_case(formal))
                        .map_or_else(String::new, |(_, net)| net.clone())
                })
                .collect();
            self.views[parent].placements.push(PlacedMaster {
                instance: instance.to_owned(),
                master: child.to_string(),
                nodes,
            });
        }
        let place = |view: usize| {
            graph.views[view].reference.as_ref().map_or_else(
                || "the top drawing".to_owned(),
                |view| format!("{}/{}", view.library, view.cell),
            )
        };
        split_globals(&self.views)
            .into_iter()
            .map(|split| {
                let key = (split.view, split.global.to_ascii_lowercase());
                let (name, marks) = self
                    .drawn
                    .remove(&key)
                    .unwrap_or_else(|| (split.global.clone(), Vec::new()));
                let violation = DrcViolation::new(
                    0,
                    DrcViolationType::SplitGlobalNet,
                    split.fault(place),
                    DrcLocation::NetLabel { name },
                )
                .with_related(
                    marks
                        .into_iter()
                        .map(|mark| DrcRelated::new(mark, DrcRelation::GroundTie))
                        .collect(),
                );
                (split.view, violation)
            })
            .collect()
    }
}

/// The ground marks on the net `net` of one cellview: each ground symbol whose
/// terminal is on it, and each label naming it ground. A label is placed by
/// its name, so a name the net carries twice is one mark.
fn ground_marks(
    schematic: &SchematicDocument,
    connectivity: &ExtractedConnectivity,
    components: &[ComponentInfo],
    net: usize,
) -> Vec<DrcLocation> {
    let on_net = |point| connectivity.net_at(point).is_some_and(|on| on.id == net);
    let symbols = components
        .iter()
        .filter(|component| {
            component.is_ground_symbol && component.pins.iter().any(|pin| on_net(pin.point))
        })
        .map(|component| DrcLocation::Component {
            id: component.id,
            name: component.name.clone(),
        });
    let mut labels = schematic
        .net_labels
        .iter()
        .filter(|label| label.is_ground() && on_net(label.pos))
        .collect::<Vec<_>>();
    labels.sort_by_key(|label| label.id);
    let mut named = HashSet::new();
    labels.retain(|label| named.insert(label.name.as_str()));
    symbols
        .chain(labels.into_iter().map(|label| DrcLocation::NetLabel {
            name: label.name.clone(),
        }))
        .collect()
}

/// What drives one global node, or one pair of them, across the walk.
struct GlobalDriven {
    /// The nodes as the drawing first spelled them, which is what a finding
    /// quotes.
    nodes: Vec<String>,
    drivers: Vec<GlobalDriver>,
}

/// One driver on a global node: the cellview it is drawn in, what it is
/// called there, and the terminals by which it drives — or, for a source,
/// the source itself — where they are there.
struct GlobalDriver {
    view: usize,
    identity: String,
    objects: Vec<DrcLocation>,
}

impl GlobalDrives {
    fn collect(&mut self, view: usize, components: &[ComponentInfo], globals: &HashSet<String>) {
        let global = |net: &str| {
            if source_loops::node_key(net) == GROUND_KEY {
                Some(GROUND_KEY.to_owned())
            } else {
                let folded = net.to_ascii_lowercase();
                globals.contains(&folded).then_some(folded)
            }
        };
        for component in components {
            let identity = component_identity(component);
            if component.is_voltage_source {
                let terminal = |name: &str| {
                    component
                        .pins
                        .iter()
                        .find(|pin| pin.name == name)
                        .map(|pin| pin.net_name.as_str())
                };
                let (Some(plus), Some(minus)) = (terminal("+"), terminal("-")) else {
                    continue;
                };
                // Behind its `rs` the deck writes the source onto a node of
                // its own, so it is no branch between the drawn nets.
                if component.series_resistance {
                    continue;
                }
                self.sources.push(SourceBranch {
                    view,
                    identity,
                    object: DrcLocation::Component {
                        id: component.id,
                        name: component.name.clone(),
                    },
                    nodes: [plus.to_owned(), minus.to_owned()],
                    shared: [global(plus), global(minus)],
                });
                continue;
            }
            // One driver per component and node, as the cellview's own rule
            // counts: two output pins of one instance on one global are that
            // instance's business, not two drivers fighting. Each of them is
            // still an output on the node.
            let mut driven = BTreeMap::<String, (String, Vec<DrcLocation>)>::new();
            for pin in component.pins.iter().filter(|pin| pin.drives()) {
                if let Some(key) = global(&pin.net_name).filter(|key| key != GROUND_KEY) {
                    driven
                        .entry(key)
                        .or_insert_with(|| (pin.net_name.clone(), Vec::new()))
                        .1
                        .push(DrcLocation::Terminal {
                            component_id: component.id,
                            component_name: component.name.clone(),
                            pin_name: pin.name.clone(),
                            point: pin.point,
                        });
                }
            }
            for (key, (node, objects)) in driven {
                self.outputs
                    .entry(key)
                    .or_insert_with(|| GlobalDriven {
                        nodes: vec![node],
                        drivers: Vec::new(),
                    })
                    .drivers
                    .push(GlobalDriver {
                        view,
                        identity: identity.clone(),
                        objects,
                    });
            }
        }
    }

    /// The conflicts that span more than one occurrence.
    ///
    /// Drivers that all sit in one occurrence of one cellview are that
    /// cellview's own rules' business, and are stated there.
    fn findings(
        &self,
        occurrences: &[Occurrences],
        views: &[ReachedView<'_>],
    ) -> Vec<DrcViolation> {
        let mut findings = self.source_loops(occurrences, views);
        for driven in self.outputs.values() {
            let Some((total, listed)) = conflict(&driven.drivers, occurrences) else {
                continue;
            };
            findings.push(
                DrcViolation::new(
                    0,
                    DrcViolationType::ShortedOutputs,
                    format!(
                        "Global node '{}' has {total} declared output drivers across the \
                         hierarchy: {}",
                        driven.nodes[0],
                        listed.join(", ")
                    ),
                    driven.location(occurrences, views),
                )
                .with_related(drivers_related(
                    &driven.drivers,
                    occurrences,
                    views,
                    DrcRelation::Output,
                )),
            );
        }
        findings
    }

    /// The loops the walk's sources close that no one cellview's rule sees.
    ///
    /// A cellview placed more than once puts its sources in the deck once per
    /// occurrence, each copy on nodes of its own except the shared ones. Two
    /// copies show every loop the repetition closes, because every further
    /// copy joins the shared nodes exactly as the second does; `conflict`
    /// then counts and lists all of them. A loop inside one copy of one
    /// cellview is that cellview's own rule's, and is stated there.
    fn source_loops(
        &self,
        occurrences: &[Occurrences],
        views: &[ReachedView<'_>],
    ) -> Vec<DrcViolation> {
        let mut copies = Vec::new();
        let mut branches = Vec::new();
        for (index, source) in self.sources.iter().enumerate() {
            let repeated = occurrences[source.view].count > 1;
            for copy in 0..=u8::from(repeated) {
                copies.push((index, copy));
                branches.push([0, 1].map(|end| match &source.shared[end] {
                    Some(key) => SourceNode::Shared(key),
                    None => SourceNode::Own {
                        view: source.view,
                        copy,
                        net: &source.nodes[end],
                    },
                }));
            }
        }

        let mut findings = Vec::new();
        let mut stated = HashSet::new();
        for members in source_loops::closed_loops(&branches) {
            let (first, first_copy) = copies[members[0]];
            let first_view = self.sources[first].view;
            if members.iter().all(|&member| {
                let (source, copy) = copies[member];
                self.sources[source].view == first_view && copy == first_copy
            }) {
                continue;
            }
            // Further copies close the same loop again through the same
            // sources, and `conflict` already lists every occurrence of each.
            let mut sources = members
                .iter()
                .map(|&member| copies[member].0)
                .collect::<Vec<_>>();
            sources.sort_by_key(|&source| (self.sources[source].view, source));
            sources.dedup();
            if !stated.insert(sources.clone()) {
                continue;
            }
            let drivers = sources
                .iter()
                .map(|&source| GlobalDriver {
                    view: self.sources[source].view,
                    identity: self.sources[source].identity.clone(),
                    objects: vec![self.sources[source].object.clone()],
                })
                .collect::<Vec<_>>();
            let Some((total, listed)) = conflict(&drivers, occurrences) else {
                continue;
            };
            // The loop is stated at a global the stated cellview's sources
            // stand on: it is a node that cellview draws, and the one the loop
            // leaves the cellview through.
            let global = sources
                .iter()
                .map(|&source| &self.sources[source])
                .filter(|source| source.view == drivers[0].view)
                .flat_map(|source| source.nodes.iter().zip(&source.shared))
                .find_map(|(node, shared)| {
                    shared
                        .as_deref()
                        .is_some_and(|key| key != GROUND_KEY)
                        .then_some(node)
                });
            let (through, node) = match global {
                Some(node) => ("global node", node.clone()),
                None => ("node", self.sources[sources[0]].nodes[0].clone()),
            };
            let driven = GlobalDriven {
                nodes: vec![node],
                drivers,
            };
            findings.push(
                DrcViolation::new(
                    0,
                    DrcViolationType::SourceToSource,
                    format!(
                        "{total} voltage sources form a closed loop through {through} '{}' \
                         across the hierarchy: {}",
                        driven.nodes[0],
                        listed.join(", ")
                    ),
                    driven.location(occurrences, views),
                )
                .with_related(drivers_related(
                    &driven.drivers,
                    occurrences,
                    views,
                    DrcRelation::LoopSource,
                )),
            );
        }
        findings
    }
}

impl GlobalDriven {
    /// Where a conflict on this node is stated.
    ///
    /// Where the subject draws one of the drivers, the node is the subject's
    /// own, and that driver is something the subject can change. Where every
    /// driver is drawn below it, there is nothing in the subject's drawing to
    /// rewire: the conflict is stated inside the first driver's occurrence,
    /// which is where a reader goes to resolve it.
    fn location(&self, occurrences: &[Occurrences], views: &[ReachedView<'_>]) -> DrcLocation {
        // Stated by name: a global's name is what the node is, and a loop no
        // global carries is a source loop, which is repaired, never waived.
        let node = DrcLocation::Node {
            net_name: self.nodes[0].clone(),
            terminals: Vec::new(),
        };
        let first = &self.drivers[0];
        if self.drivers.iter().any(|driver| driver.view == SUBJECT) {
            return node;
        }
        let Some(reference) = views[first.view].reference.clone() else {
            return node;
        };
        DrcLocation::InsideInstance {
            path: occurrences[first.view].paths[0].clone(),
            view: reference,
            inner: Box::new(node),
        }
    }
}

/// How many drivers one global conflict has in the deck, and the occurrences a
/// reader is shown, or `None` where there is no conflict this rule owns.
fn conflict(
    drivers: &[GlobalDriver],
    occurrences: &[Occurrences],
) -> Option<(String, Vec<String>)> {
    let mut total = 0u64;
    let mut saturated = false;
    for driver in drivers {
        let occurrence = &occurrences[driver.view];
        let (sum, overflowed) = total.overflowing_add(occurrence.count);
        total = if overflowed { u64::MAX } else { sum };
        saturated |= overflowed || occurrence.saturated;
    }
    if total <= 1 {
        return None;
    }
    let one_occurrence = drivers
        .iter()
        .all(|driver| driver.view == drivers[0].view && occurrences[driver.view].count == 1);
    if one_occurrence {
        return None;
    }

    let mut listed = Vec::new();
    for driver in drivers {
        for path in &occurrences[driver.view].paths {
            if listed.len() == MAX_REPORTED_OCCURRENCE_PATHS {
                break;
            }
            listed.push(if path.segments().is_empty() {
                driver.identity.clone()
            } else {
                format!("{path}/{}", driver.identity)
            });
        }
    }
    let shown = listed.len() as u64;
    if saturated || shown < total {
        listed.push(if saturated {
            "and more".to_owned()
        } else {
            format!("and {} more", total - shown)
        });
    }
    let total = if saturated {
        format!("at least {total}")
    } else {
        total.to_string()
    };
    Some((total, listed))
}

/// Where each driver of a conflict is, at each occurrence [`conflict`] lists
/// it at, in the order the finding names them: the source, or every output
/// by which an instance drives the node.
fn drivers_related(
    drivers: &[GlobalDriver],
    occurrences: &[Occurrences],
    views: &[ReachedView<'_>],
    relation: DrcRelation,
) -> Vec<DrcRelated> {
    let mut listed = 0;
    let mut related = Vec::new();
    for driver in drivers {
        for path in &occurrences[driver.view].paths {
            if listed == MAX_REPORTED_OCCURRENCE_PATHS {
                return related;
            }
            listed += 1;
            let place = |object: &DrcLocation| {
                if path.segments().is_empty() {
                    return Some(object.clone());
                }
                let view = views[driver.view].reference.clone()?;
                Some(DrcLocation::InsideInstance {
                    path: path.clone(),
                    view,
                    inner: Box::new(object.clone()),
                })
            };
            related.extend(
                driver
                    .objects
                    .iter()
                    .filter_map(place)
                    .map(|location| DrcRelated::new(location, relation.clone())),
            );
        }
    }
    related
}

#[cfg(test)]
mod tests;
