//! Which quantities a plan effectively saves, occurrence by occurrence.
//!
//! A run's outputs are decided before its deck exists, from the plan's own
//! rows, the markers on the drawing, and — for what a run that saves
//! everything plots — the design itself. That last case is the reason this
//! module knows about hierarchy: the design is not one sheet. Two instances of
//! one master carry two sets of nodes, the engine names them apart, and a
//! selection that enumerated the master once would ask for one of them and
//! silently answer for whichever the flattened deck resolved first.
//!
//! Each occurrence therefore contributes its own rows, named by its own engine
//! scope, and no occurrence contributes twice. The design root keeps today's
//! spelling exactly: it owns no scope, so `V(OUT)` there is still `V(OUT)`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::preparation::{PreparationError, PreparationStage};
use rspice_design::connectivity::summary::{DesignNet, projection_nets};
use rspice_design::library::{LibraryCatalog, ViewType};
use rspice_design::projection::DesignProjection;
use rspice_design::schematic::probe::SchematicProbe;
use rspice_design_model::port::PortDirection;
use rspice_results::saved_output::SavedOutputDisplayIntent;
use rspice_simulation_contract::output_policy::OutputSelectionMode;
use rspice_simulation_contract::saved_output::{
    SavedOutput, SavedOutputCompatibility, SavedOutputOrigin,
};
use rspice_vocabulary::hierarchy_path::InstancePath;
use rspice_vocabulary::product::{SavedOutputId, SimulationPlanId};

/// One occurrence of the executed design and the nets its master owns.
pub struct OccurrenceNets {
    occurrence: InstancePath,
    /// The engine's name for the occurrence, `x1.x2`, empty at the root: the
    /// key [`occurrence_at`] finds it by.
    scope: String,
    /// The cell its master is a view of: what a cell rule names.
    cell: String,
    nets: Arc<Vec<DesignNet>>,
    /// The parts its master draws that carry one current each, as the
    /// drawing names them and as the deck writes them.
    devices: Arc<Vec<OccurrenceDevice>>,
    /// The parts its master draws that the author left out of simulation,
    /// named as `devices` are: the deck writes nothing for them.
    left_out: Arc<Vec<OccurrenceDevice>>,
}

/// A part that carries one current, `I(R1)`: the name the drawing gives it
/// and the element the deck writes it as, which can differ (a resistor drawn
/// `C4` is the card `RC4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OccurrenceDevice {
    pub drawn: String,
    pub written: String,
}

/// The parts of the cell view `cell_view_key` that carry one current, read
/// off the projected drawing the deck is written from.
fn current_carrying_devices(
    projection: &DesignProjection,
    cell_view_key: &str,
) -> Arc<Vec<OccurrenceDevice>> {
    Arc::new(
        projection
            .schematic_buffers()
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(cell_view_key))
            .map(|(_, schematic)| {
                schematic
                    .document()
                    .components
                    .iter()
                    .filter(|component| component.carries_one_current())
                    .map(|component| OccurrenceDevice {
                        drawn: component.spice_instance_name(),
                        written: component.engine_element_name(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    )
}

/// The parts of the cell view `cell_view_key` the author left out of
/// simulation, which the projected drawing no longer holds.
fn parts_left_out(
    projection: &DesignProjection,
    cell_view_key: &str,
) -> Arc<Vec<OccurrenceDevice>> {
    Arc::new(
        projection
            .schematic_buffers()
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(cell_view_key))
            .map(|(_, schematic)| {
                schematic
                    .parts_left_out_of_simulation()
                    .iter()
                    .map(|component| OccurrenceDevice {
                        drawn: component.spice_instance_name(),
                        written: component.engine_element_name(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    )
}

impl OccurrenceNets {
    /// The occurrence at `occurrence`, of a view of `cell`, owning `nets` and
    /// the current-carrying `devices`.
    #[must_use]
    pub fn new(
        occurrence: InstancePath,
        cell: impl Into<String>,
        nets: Arc<Vec<DesignNet>>,
        devices: Arc<Vec<OccurrenceDevice>>,
    ) -> Self {
        let scope = if occurrence.is_root() {
            String::new()
        } else {
            occurrence.to_engine_name().unwrap_or_default()
        };
        Self {
            occurrence,
            scope,
            cell: cell.into(),
            nets,
            devices,
            left_out: Arc::default(),
        }
    }

    /// The occurrence, as drawn: the root, or `/X1/X2`.
    #[must_use]
    pub const fn occurrence(&self) -> &InstancePath {
        &self.occurrence
    }

    /// The engine's name for it, `x1.x2`; empty at the root.
    #[must_use]
    pub fn scope(&self) -> &str {
        &self.scope
    }

    /// The cell its master is a view of.
    #[must_use]
    pub fn cell(&self) -> &str {
        &self.cell
    }

    /// The nets its master owns, as the master names them.
    #[must_use]
    pub fn nets(&self) -> &[DesignNet] {
        &self.nets
    }

    /// The parts its master draws that carry one current each.
    #[must_use]
    pub fn devices(&self) -> &[OccurrenceDevice] {
        &self.devices
    }
}

/// Every occurrence the configured design emits, paired with its master's nets.
///
/// The design root comes first and carries the caller's own summary, because
/// the root is netlisted from the live editor buffer rather than from the
/// projection's copy of it. Below it, each instantiation is its own row: two
/// instances of one master share a drawing and not one node. An occurrence the
/// engine grammar cannot spell is left out, for the same reason a probe on it
/// cannot be requested — there is no name to ask for.
///
/// The rows below the root are ordered shallowest first and then by engine
/// name, which is the order [`occurrence_at`] and [`occurrences_inside`]
/// search. Each context's nets are looked up once, however many occurrences
/// share it.
pub fn projection_occurrence_nets(
    libraries: &LibraryCatalog,
    projection: &DesignProjection,
    root_nets: Arc<Vec<DesignNet>>,
) -> Vec<OccurrenceNets> {
    let mut occurrences = vec![OccurrenceNets {
        occurrence: InstancePath::root(),
        scope: String::new(),
        cell: projection.root().cell.clone(),
        nets: root_nets,
        devices: current_carrying_devices(projection, &projection.root().key()),
        left_out: parts_left_out(projection, &projection.root().key()),
    }];
    // Every occurrence of one context shares its binding, so the binding's
    // address names the context.
    #[allow(clippy::type_complexity)]
    let mut context_nets = HashMap::<
        *const _,
        (
            Arc<Vec<DesignNet>>,
            Arc<Vec<OccurrenceDevice>>,
            Arc<Vec<OccurrenceDevice>>,
        ),
    >::new();
    let mut below = projection
        .plan()
        .bindings_where(|binding| {
            matches!(
                binding.resolved_view_type(),
                ViewType::Schematic | ViewType::Testbench
            )
        })
        .filter(|binding| !binding.instance_path().is_root())
        .filter_map(|binding| {
            let scope = binding.instance_path().to_engine_name().ok()?;
            let (nets, devices, left_out) = context_nets
                .entry(std::ptr::from_ref(binding.binding()))
                .or_insert_with(|| {
                    let key = binding.resolved_reference().key();
                    (
                        projection_nets(libraries, projection, &key),
                        current_carrying_devices(projection, &key),
                        parts_left_out(projection, &key),
                    )
                });
            Some(OccurrenceNets {
                occurrence: binding.instance_path().clone(),
                scope,
                cell: binding.resolved_reference().cell.clone(),
                nets: Arc::clone(nets),
                devices: Arc::clone(devices),
                left_out: Arc::clone(left_out),
            })
        })
        .collect::<Vec<_>>();
    below.sort_by(|left, right| left.order().cmp(&right.order()));
    occurrences.append(&mut below);
    occurrences
}

impl OccurrenceNets {
    /// Where [`projection_occurrence_nets`] orders it below the root.
    fn order(&self) -> (usize, &str) {
        (self.occurrence.depth(), &self.scope)
    }
}

/// Where among `occurrences`, ordered as [`projection_occurrence_nets`]
/// orders them, the occurrence the engine knows by `scope` is, `/X1/amp` or
/// `x1.xamp` alike. Found by halving, so a design of a million instances
/// answers in twenty comparisons.
pub fn occurrence_at(occurrences: &[OccurrenceNets], scope: &InstancePath) -> Option<usize> {
    let root = occurrences.first()?;
    if scope.is_root() {
        return root.occurrence.is_root().then_some(0);
    }
    let key = scope.to_engine_name().ok()?;
    let wanted = (scope.depth(), key.as_str());
    let below = &occurrences[1..];
    let at = below.partition_point(|entry| entry.order() < wanted);
    below
        .get(at)
        .filter(|entry| entry.order() == wanted)
        .map(|_| at + 1)
}

/// The occurrences directly inside the one at `index` of `occurrences`,
/// ordered as [`projection_occurrence_nets`] orders them: one run of them,
/// found by halving.
pub fn occurrences_inside(occurrences: &[OccurrenceNets], index: usize) -> &[OccurrenceNets] {
    &occurrences[occurrences_inside_range(occurrences, index)]
}

/// Where in `occurrences` the ones directly inside the one at `index` are.
pub fn occurrences_inside_range(
    occurrences: &[OccurrenceNets],
    index: usize,
) -> std::ops::Range<usize> {
    let (Some(parent), Some(below)) = (occurrences.get(index), occurrences.get(1..)) else {
        return 0..0;
    };
    let depth = parent.occurrence.depth() + 1;
    let prefix = if parent.occurrence.is_root() {
        String::new()
    } else {
        format!("{}.", parent.scope)
    };
    let start = below.partition_point(|entry| entry.order() < (depth, prefix.as_str()));
    let length = below[start..].partition_point(|entry| {
        entry.occurrence.depth() == depth && entry.scope.starts_with(&prefix)
    });
    start + 1..start + 1 + length
}

fn prepared_output_expression_key(expression: &str) -> String {
    expression
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

/// One root net a run that saves everything may plot, ranked.
struct PlottedCandidate {
    priority: u8,
    /// The node's name in one case: the tie-break and the stable identity.
    canonical: String,
    /// The node's name as the sheet spells it.
    name: String,
}

/// The probes of every drawing the simulated design binds: the root's, then
/// each block master's in the order of its cell view's key. A probe placed
/// inside a block keeps its flag in the block's own drawing, so it saves
/// what it names only when that drawing is read with the root's.
pub fn design_probes(projection: &DesignProjection) -> Vec<SchematicProbe> {
    let root = projection.root().key().to_ascii_lowercase();
    let mut bound = projection
        .plan()
        .bindings()
        .map(|binding| binding.resolved_reference().key().to_ascii_lowercase())
        .collect::<HashSet<_>>();
    bound.insert(root.clone());
    let mut drawings = projection
        .schematic_buffers()
        .iter()
        .map(|(key, drawing)| (key.to_ascii_lowercase(), drawing))
        .filter(|(key, _)| bound.contains(key))
        .collect::<Vec<_>>();
    drawings.sort_by(|(a, _), (b, _)| (*a != root, a).cmp(&(*b != root, b)));
    drawings
        .into_iter()
        .flat_map(|(_, drawing)| drawing.document().probes.iter().cloned())
        .collect()
}

/// The distinct expressions the enabled schematic probes would have a run save.
///
/// Keyed by [`prepared_output_expression_key`], so two probes on one net are
/// one output and the ground probe is none. The value is the authored spelling
/// and whether any probe on that expression asked to be plotted.
///
/// Read by [`effective_plan_saved_outputs`], which mints the outputs, and by
/// [`enabled_probe_output_count`], which is how the studio's Outputs surfaces
/// learn that a plan with an empty registry still saves something.
fn enabled_probe_expressions(
    probes: &[SchematicProbe],
) -> std::collections::BTreeMap<String, (String, bool)> {
    let mut expressions = std::collections::BTreeMap::new();
    for probe in probes.iter().filter(|probe| probe.enabled) {
        let Some(expression) = probe.source_expression.as_deref().map(str::trim) else {
            continue;
        };
        let expression_key = prepared_output_expression_key(expression);
        if expression_key == "v(0)" {
            continue;
        }
        expressions
            .entry(expression_key)
            .and_modify(|(_, plot): &mut (String, bool)| *plot |= probe.plot_on_materialization)
            .or_insert_with(|| (expression.to_owned(), probe.plot_on_materialization));
    }
    expressions
}

/// How many outputs the enabled schematic probes alone would have a run save.
///
/// A plan whose own registry is empty is not therefore a plan that saves
/// nothing: an enabled probe mints an output here, and once the set is
/// non-empty [`effective_plan_saved_outputs`] returns it in every selection
/// mode — under Save all beside everything the engine computes, under
/// Selected only in place of the whole dataset.
#[must_use]
pub fn enabled_probe_output_count(probes: &[SchematicProbe]) -> usize {
    enabled_probe_expressions(probes).len()
}

/// Resolve the plan's effective saved-output set without mutating project
/// data. Every route that forecasts or executes this plan's outputs comes
/// through here. The nets Save all plots belong to the prepared snapshot, use
/// stable IDs, and therefore remain deterministic for an unchanged plan and
/// topology.
pub fn effective_plan_saved_outputs(
    selection_mode: OutputSelectionMode,
    explicit: &[SavedOutput],
    probes: &[SchematicProbe],
    occurrences: &[OccurrenceNets],
    plan_id: SimulationPlanId,
) -> Result<Vec<SavedOutput>, PreparationError> {
    let mut enabled_probe_outputs =
        std::collections::HashMap::<SavedOutputId, HashSet<String>>::new();
    let enabled_probe_expressions = enabled_probe_expressions(probes);
    for probe in probes.iter().filter(|probe| probe.enabled) {
        let Some(expression) = probe.source_expression.as_deref().map(str::trim) else {
            continue;
        };
        let expression_key = prepared_output_expression_key(expression);
        if expression_key == "v(0)" {
            continue;
        }
        if probe.plan_id == Some(plan_id)
            && let Some(output_id) = probe.saved_output_id
        {
            enabled_probe_outputs
                .entry(output_id)
                .or_default()
                .insert(expression_key);
        }
    }
    let mut explicit = explicit
        .iter()
        .filter(|output| {
            output.origin != SavedOutputOrigin::SchematicProbe
                || enabled_probe_outputs
                    .get(&output.id)
                    .is_some_and(|expressions| {
                        expressions
                            .contains(&prepared_output_expression_key(&output.source_expression))
                    })
        })
        .cloned()
        .map(|mut output| {
            let expression_plot = enabled_probe_expressions
                .get(&prepared_output_expression_key(&output.source_expression))
                .map(|(_, plot)| *plot);
            if let Some(plot) = expression_plot {
                output.display_intent = if plot {
                    SavedOutputDisplayIntent::Plot
                } else {
                    SavedOutputDisplayIntent::DataBrowserOnly
                };
            }
            output
        })
        .collect::<Vec<_>>();
    for output in &mut explicit {
        read_by_carried_names(output, occurrences);
    }
    let mut present_expressions = explicit
        .iter()
        .map(|output| prepared_output_expression_key(&output.source_expression))
        .collect::<HashSet<_>>();
    for (expression_key, (expression, plot)) in enabled_probe_expressions {
        if !present_expressions.insert(expression_key.clone()) {
            continue;
        }
        let mut output_name = expression.clone();
        if explicit
            .iter()
            .any(|output| output.name.eq_ignore_ascii_case(&output_name))
        {
            let mut ordinal = explicit.len().saturating_add(1);
            loop {
                let candidate = format!("Schematic probe {ordinal}");
                if !explicit
                    .iter()
                    .any(|output| output.name.eq_ignore_ascii_case(&candidate))
                {
                    output_name = candidate;
                    break;
                }
                ordinal = ordinal.saturating_add(1);
            }
        }
        let mut output = SavedOutput::new(
            output_name,
            expression,
            SavedOutputCompatibility::AllCompatibleAnalyses,
        )
        .map_err(|error| {
            PreparationError::new(
                PreparationStage::AnalysisPlan,
                format!("Schematic probe output is invalid: {error}"),
            )
        })?
        .with_origin(SavedOutputOrigin::SchematicProbe)
        .with_display_intent(if plot {
            SavedOutputDisplayIntent::Plot
        } else {
            SavedOutputDisplayIntent::DataBrowserOnly
        });
        read_by_carried_names(&mut output, occurrences);
        let identity = format!("rspice.schematic-probe/v1/{expression_key}");
        output.id = SavedOutputId::from_namespace(plan_id.as_uuid(), identity.as_bytes());
        explicit.push(output);
    }
    if selection_mode != OutputSelectionMode::SaveAll {
        return Ok(explicit);
    }
    // Save all keeps every quantity the engine computes; what joins the plan's
    // outputs and probes here is only what a run plots, so a first run ends on
    // a curve. A net asked for both ways is the plan's.
    for output in plotted_design_nets(occurrences, plan_id)? {
        let name_taken = explicit
            .iter()
            .any(|asked| asked.name.eq_ignore_ascii_case(&output.name));
        if !name_taken
            && present_expressions.insert(prepared_output_expression_key(&output.source_expression))
        {
            explicit.push(output);
        }
    }
    Ok(explicit)
}

/// The nets a run that saves everything plots: the design root's output
/// ports, with no port the nets its sheet names, with nothing named every
/// node, as ADE plots its outputs on completion. The root's interface is what
/// a reader looks at first; every other node voltage and current the engine
/// computes, at every level, is kept beside them in the data browser. Ground
/// and the supply rails are never plotted: a flat line says nothing, and a
/// supply symbol names its rail without making it a signal to look at.
///
/// Each keeps every point the engine accepted, as Spectre and LTspice keep a
/// saved signal: a transient resampled to its print step reads an edge up to
/// a step late. Each streams while the run goes, so the plot grows as a
/// transient runs unless the plan turns live delivery off.
fn plotted_design_nets(
    occurrences: &[OccurrenceNets],
    plan_id: SimulationPlanId,
) -> Result<Vec<SavedOutput>, PreparationError> {
    let Some(root) = occurrences
        .first()
        .filter(|entry| entry.occurrence.is_root())
    else {
        return Ok(Vec::new());
    };
    let mut candidates = root
        .nets
        .iter()
        .filter(|net| {
            !matches!(
                net.class,
                rspice_design::connectivity::summary::NetClass::Ground
                    | rspice_design::connectivity::summary::NetClass::Supply
            )
        })
        .map(|net| PlottedCandidate {
            priority: match net.port {
                Some(PortDirection::Out) => 0,
                Some(PortDirection::InOut) => 1,
                _ if net.authored_name => 2,
                _ => 3,
            },
            canonical: net.name.to_ascii_lowercase(),
            name: net.name.clone(),
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| {
        (left.priority, left.canonical.as_str()).cmp(&(right.priority, right.canonical.as_str()))
    });
    candidates.dedup_by(|left, right| left.canonical == right.canonical);
    // Output and bidirectional ports plot together; below them each rank
    // plots only when nothing outranks it.
    let plotted_rank = candidates
        .iter()
        .map(|candidate| candidate.priority)
        .min()
        .map_or(1, |rank| rank.max(1));
    let mut outputs = Vec::new();
    for candidate in candidates
        .into_iter()
        .filter(|candidate| candidate.priority <= plotted_rank)
    {
        let probe = format!("V({})", candidate.name);
        let mut output = SavedOutput::new(
            probe.clone(),
            probe.clone(),
            SavedOutputCompatibility::AllCompatibleAnalyses,
        )
        .map_err(|error| {
            PreparationError::new(
                PreparationStage::AnalysisPlan,
                format!("Plotted output {probe} is invalid: {error}"),
            )
        })?
        .with_origin(SavedOutputOrigin::Automatic)
        .with_display_intent(SavedOutputDisplayIntent::Plot);
        let identity = format!("rspice.automatic-node-voltage/v1/{}", candidate.canonical);
        output.id = SavedOutputId::from_namespace(plan_id.as_uuid(), identity.as_bytes());
        outputs.push(output);
    }
    Ok(outputs)
}

/// What `output` names that the design does not hold, said the way its row
/// says it: "No net outt in ota2s". `None` when the design holds every node
/// and part it names, and when it names none a design holds: an expression
/// over other outputs, or a device quantity such as `@M1[ig]`.
///
/// A node is looked for among the nets of the occurrence its path names,
/// `V(x1.n1)` inside `x1`, and a current's part among the parts there that
/// carry one, by the name the drawing gives it or the card the deck writes.
/// Ground is every design's. A part, or an instance on the path, that the
/// author left out of simulation is said to be. A name the grammar cannot
/// read is the expression's own finding and not this one, and with no design
/// listed there is nothing to look a name up in.
#[must_use]
pub fn unknown_signal(
    output: &SavedOutput,
    occurrences: &[OccurrenceNets],
    design: &str,
) -> Option<String> {
    if occurrences.is_empty() {
        return None;
    }
    let arguments = rspice_results::calculator::parser::Parser::new(
        &output.source_expression,
        rspice_results::spice_value::parse_spice_literal,
    )
    .try_parse_probe_arguments()
    .ok()?;
    arguments.into_iter().find_map(|argument| {
        let name = argument.name.trim();
        let target = rspice_vocabulary::hierarchy_path::ProbeTarget::parse(name).ok()?;
        let Some(index) = occurrence_at(occurrences, &target.scope) else {
            return Some(left_out_instance(occurrences, &target.scope).map_or_else(
                || format!("No instance {} in {design}", target.scope),
                |instance| format!("Instance {instance} is excluded from simulation"),
            ));
        };
        let place = &occurrences[index];
        let held = if argument.voltage {
            target.leaf == "0"
                || place.nets.iter().any(|net| {
                    net.name.eq_ignore_ascii_case(&target.leaf) || goes_by(net, &target.leaf)
                })
        } else {
            place.devices.iter().any(|device| {
                device.drawn.eq_ignore_ascii_case(&target.leaf)
                    || device.written.eq_ignore_ascii_case(&target.leaf)
            })
        };
        (!held).then(|| {
            if !argument.voltage && names_one_of(&place.left_out, &target.leaf) {
                return format!("Part {name} is excluded from simulation");
            }
            let kind = if argument.voltage { "net" } else { "part" };
            format!("No {kind} {name} in {design}")
        })
    })
}

/// Whether `name` is written on `net`, which carries another name.
fn goes_by(net: &DesignNet, name: &str) -> bool {
    net.other_names
        .iter()
        .any(|other| other.eq_ignore_ascii_case(name))
}

/// Spell each net `output` reads by the name the deck writes it under. A net
/// two labels name carries one of them, and an output that asks for it by the
/// other reads the same net. The output's own name is left as given.
fn read_by_carried_names(output: &mut SavedOutput, occurrences: &[OccurrenceNets]) {
    let Ok(arguments) = rspice_results::calculator::parser::Parser::new(
        &output.source_expression,
        rspice_results::spice_value::parse_spice_literal,
    )
    .try_parse_probe_arguments() else {
        return;
    };
    // From the last to the first, so each span still says where its name is.
    for argument in arguments
        .into_iter()
        .rev()
        .filter(|argument| argument.voltage)
    {
        let Ok(target) =
            rspice_vocabulary::hierarchy_path::ProbeTarget::parse(argument.name.trim())
        else {
            continue;
        };
        let Some(place) =
            occurrence_at(occurrences, &target.scope).map(|index| &occurrences[index])
        else {
            continue;
        };
        if place
            .nets
            .iter()
            .any(|net| net.name.eq_ignore_ascii_case(&target.leaf))
        {
            continue;
        }
        let Some(net) = place.nets.iter().find(|net| goes_by(net, &target.leaf)) else {
            continue;
        };
        let spelled = &output.source_expression[argument.span.clone()];
        if let Some(leaf) = spelled.rfind(&target.leaf) {
            let start = argument.span.start + leaf;
            output
                .source_expression
                .replace_range(start..start + target.leaf.len(), &net.name);
        }
    }
}

/// Whether `name` is one of `parts`, by the name the drawing gives it or the
/// card the deck would write.
fn names_one_of(parts: &[OccurrenceDevice], name: &str) -> bool {
    parts.iter().any(|part| {
        part.drawn.eq_ignore_ascii_case(name) || part.written.eq_ignore_ascii_case(name)
    })
}

/// The instance on the way to `scope` that the author left out of
/// simulation, so no occurrence stands there: `/X1` for `/X1/X2` when X1 is
/// out. `None` when nothing on the way was left out.
fn left_out_instance(occurrences: &[OccurrenceNets], scope: &InstancePath) -> Option<InstancePath> {
    let mut below = scope.clone();
    while let Some(parent) = below.parent() {
        if let Some(index) = occurrence_at(occurrences, &parent) {
            let step = below.segments().last()?;
            return names_one_of(&occurrences[index].left_out, step).then_some(below);
        }
        below = parent;
    }
    None
}

#[cfg(test)]
mod tests;
