//! Validated component replacement and shared terminal routing.

use super::document::SchematicDocument;
use super::replacement::*;
use super::replacement::{
    default_component_terminals, format_replacement_parameters,
    parse_replacement_parameters_strict, valid_replacement_parameter_name,
};
use super::replacement_pins::{OpenPins, PartPins, match_pins};
use super::replacement_turn::ways_round;
use super::replacement_wires::{MovedPin, lay_wires};
use super::{
    component::Component, component_type::ComponentType, rotation::Rotation, wire::WireConnection,
};
use rspice_design_model::{Point, port::PortDirection};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Current editor selection and topology counter used to check retained review authority.
#[derive(Debug, Clone, Copy)]
pub struct ReplacementContext {
    pub selected_component: Option<u64>,
    pub topology_version: u64,
}

#[derive(Debug)]
pub(super) struct TerminalPlacement<'a> {
    pub(super) terminal: &'a SchematicReplacementTerminal,
    pub(super) world: Point,
}

/// Capture immutable authority with caller-resolved authored terminals and
/// source parameter schema. No library-manager reference escapes into the
/// transaction.
pub fn replacement_authority_with_spec(
    document: &SchematicDocument,
    context: ReplacementContext,
    source_spec: SchematicReplacementSourceSpec,
) -> Result<SchematicReplacementAuthority, SchematicReplacementError> {
    let component_id = context
        .selected_component
        .ok_or(SchematicReplacementError::SelectExactlyOneInstance)?;
    let source_component = document
        .components
        .iter()
        .find(|component| component.id == component_id)
        .cloned()
        .ok_or(SchematicReplacementError::SourceInstanceMissing { component_id })?;
    validate_source_spec(&source_spec)?;
    if source_component.kind != ComponentType::CellInstance {
        // A part that came with its drawing's artwork stands on that
        // artwork's pins, not where RSpice's own symbol has them.
        validate_primitive_terminals(
            source_component.kind,
            &default_component_terminals(&source_component),
            source_spec.terminals(),
            true,
        )?;
    }
    let pins = terminal_placements(&source_component, source_spec.terminals())?;
    let others = other_parts(document, component_id)?;
    let touching = pins
        .iter()
        .filter_map(|pin| {
            let other = (others.iter()).find(|other| other.pins.contains(&pin.world))?;
            Some((pin.terminal.name().to_owned(), part_name(other.component)))
        })
        .collect();
    Ok(SchematicReplacementAuthority {
        touching,
        component_id,
        topology_version: context.topology_version,
        drives_as: source_component.kind,
        source_component,
        source_spec,
    })
}

/// What replacing every part `authorities` names with `target` makes of
/// their pins and parameters, before any wire is moved. A wired pin `target`
/// has no pin of that name for goes to the one `target` chooses for it, or
/// without a choice to the likeliest free one; the same for every part.
pub fn review_replacement(
    document: &SchematicDocument,
    topology_version: u64,
    authorities: &[SchematicReplacementAuthority],
    target: &SchematicReplacementTargetSpec,
) -> Result<SchematicReplacementReview, SchematicReplacementError> {
    let parts = authorities
        .iter()
        .map(|authority| {
            let context = ReplacementContext {
                selected_component: Some(authority.component_id),
                topology_version,
            };
            ReplacedPart::read(document, context, authority, target)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let open = parts
        .iter()
        .map(ReplacedPart::open_pins)
        .reduce(OpenPins::and)
        .ok_or(SchematicReplacementError::NoChanges)?;
    let choices = open.place(target.pin_choices())?;
    Ok(SchematicReplacementReview {
        parts: parts
            .iter()
            .map(|part| part.compatibility(&part.matches(&choices)))
            .collect(),
        free_pins: open.free(),
        target: target.clone().with_pin_choices(choices),
    })
}

/// Parts tried in the place of the one `authority` names. What stands around
/// it is read once, however many are tried.
pub struct ReplacementTrials<'a> {
    document: &'a SchematicDocument,
    context: ReplacementContext,
    authority: &'a SchematicReplacementAuthority,
    others: Vec<OtherPart<'a>>,
}

impl<'a> ReplacementTrials<'a> {
    pub fn new(
        document: &'a SchematicDocument,
        context: ReplacementContext,
        authority: &'a SchematicReplacementAuthority,
    ) -> Result<Self, SchematicReplacementError> {
        Ok(Self {
            document,
            context,
            authority,
            others: other_parts(document, authority.component_id)?,
        })
    }

    /// The drawing's part, wires and labels with `target` in the place.
    pub fn preview(
        &self,
        target: &SchematicReplacementTargetSpec,
    ) -> Result<SchematicReplacementPreview, SchematicReplacementError> {
        build_instance_replacement(self, target).map(|(preview, _)| preview)
    }
}

/// A part that stays where it is while another is replaced.
pub(super) struct OtherPart<'a> {
    pub(super) component: &'a Component,
    pub(super) pins: Vec<Point>,
    /// The box its artwork takes, and the one its symbol's size does.
    pub(super) body: (i32, i32, i32, i32),
    symbol: (i32, i32, i32, i32),
}

/// Every part of `document` but the one with the id `replaced`.
pub(super) fn other_parts(
    document: &SchematicDocument,
    replaced: u64,
) -> Result<Vec<OtherPart<'_>>, SchematicReplacementError> {
    (document.components.iter())
        .filter(|component| component.id != replaced)
        .map(|component| {
            Ok(OtherPart {
                symbol: checked_component_bounds(component)?,
                body: component.bounding_box(),
                pins: (component.terminal_positions().into_iter())
                    .map(|(_, place)| place)
                    .collect(),
                component,
            })
        })
        .collect()
}

/// A validated replacement bound to the exclusively borrowed target document.
#[derive(Debug)]
pub struct InstanceReplacement<'a> {
    document: &'a mut SchematicDocument,
    impact: SchematicReplacementImpact,
    replacement: Component,
    replacement_counter: Option<(&'static str, u32)>,
    wire_edits: Vec<SchematicReplacementWireEdit>,
    label_moves: Vec<(u64, Point)>,
    affected_connections: Vec<WireConnection>,
    pins: Vec<MovedPin>,
}

impl<'a> InstanceReplacement<'a> {
    pub fn prepare(
        document: &'a mut SchematicDocument,
        context: ReplacementContext,
        authority: &SchematicReplacementAuthority,
        target: &SchematicReplacementTargetSpec,
    ) -> Result<Self, SchematicReplacementError> {
        let trials = ReplacementTrials::new(document, context, authority)?;
        let (preview, pins) = build_instance_replacement(&trials, target)?;
        let impact = preview.impact;
        if !impact.topology_changed {
            return Err(SchematicReplacementError::NoChanges);
        }
        let replacement = preview.component;
        let replacement_counter = replacement
            .name
            .strip_prefix(replacement.kind.spice_prefix())
            .and_then(|suffix| suffix.parse::<u32>().ok())
            .map(|number| (replacement.kind.spice_prefix(), number));
        let wire_edits = preview.wire_edits;
        let label_moves = preview.label_moves;
        let affected_connections = preview.connections;

        Ok(Self {
            document,
            impact,
            replacement,
            replacement_counter,
            wire_edits,
            label_moves,
            affected_connections,
            pins,
        })
    }

    /// The part, with where each of the new one's pins takes over from.
    pub(super) fn moved_pins(&self) -> (u64, Vec<MovedPin>) {
        (self.impact.component_id, self.pins.clone())
    }

    pub fn impact(&self) -> SchematicReplacementImpact {
        self.impact
    }
    pub fn reference_counter(&self) -> Option<(&'static str, u32)> {
        self.replacement_counter
    }

    pub fn commit(self) {
        let Self {
            document: state,
            impact,
            replacement,
            wire_edits,
            label_moves,
            affected_connections,
            ..
        } = self;
        let component_id = impact.component_id;
        if let Some(component) = state
            .components
            .iter_mut()
            .find(|component| component.id == component_id)
        {
            *component = replacement;
        }
        for replacement_connection in affected_connections {
            if let Some(connection) = state.connections.iter_mut().find(|connection| {
                connection.component_id == component_id
                    && connection.wire_id == replacement_connection.wire_id
                    && connection.point_index == replacement_connection.point_index
            }) {
                connection.terminal_name = replacement_connection.terminal_name;
            }
        }
        for (label_id, to) in label_moves {
            if let Some(label) = state
                .net_labels
                .iter_mut()
                .find(|label| label.id == label_id)
            {
                label.pos = to;
            }
        }
        for edit in wire_edits {
            if let Some(wire) = state.wires.iter_mut().find(|wire| wire.id == edit.wire_id) {
                wire.points = edit.replacement_points;
            }
            for connection in state
                .connections
                .iter_mut()
                .filter(|connection| connection.wire_id == edit.wire_id)
            {
                if let Some(replacement_index) = edit.point_indices.get(connection.point_index) {
                    connection.point_index = *replacement_index;
                }
            }
        }
    }
}

/// One part to replace, read against what replaces it.
struct ReplacedPart<'a> {
    source: &'a Component,
    source_terminals: Vec<TerminalPlacement<'a>>,
    connected: HashSet<String>,
    source_pins: PartPins<'a>,
    target: Cow<'a, SchematicReplacementTargetSpec>,
    parameters: ParameterMapResult,
}

type PinMatches = Vec<Option<(usize, SchematicReplacementMappingStatus)>>;

impl<'a> ReplacedPart<'a> {
    fn read(
        document: &SchematicDocument,
        context: ReplacementContext,
        authority: &'a SchematicReplacementAuthority,
        target: &'a SchematicReplacementTargetSpec,
    ) -> Result<Self, SchematicReplacementError> {
        validate_authority(document, context, authority)?;
        validate_target_spec(target)?;

        let source = &authority.source_component;
        // A follower's type is its stimulus's: another type here would be a
        // drawing the line it writes does not match. The authority says which
        // type that is, since the drawn one can lag a retyped stimulus.
        if source.follows.is_some() && target.kind() != authority.drives_as {
            return Err(SchematicReplacementError::FollowsStimulus {
                reference: source.name.clone(),
            });
        }
        let parameters = map_parameters(
            &authority.source_spec,
            &parse_replacement_parameters_strict(&source.params)?,
            target.parameters(),
            parse_replacement_parameters_strict(target.default_params())?,
        )?;
        let target = match shaped_converter_target(target, &parameters.values)? {
            Some(shaped) => Cow::Owned(shaped),
            None => Cow::Borrowed(target),
        };
        let terminals = authority.source_spec.terminals();
        let source_terminals = terminal_placements(source, terminals)?;
        let mut connected = connected_source_terminals(document, source, &source_terminals)?;
        connected.extend(authority.touching.iter().map(|(pin, _)| normalized(pin)));
        Ok(Self {
            connected,
            source,
            source_terminals,
            source_pins: PartPins::new(source.kind, source.library_cell.as_ref(), terminals),
            target,
            parameters,
        })
    }

    fn target_pins(&self) -> PartPins<'_> {
        PartPins::new(
            self.target.kind(),
            self.target.library_binding(),
            self.target.terminals(),
        )
    }

    fn matches(&self, choices: &[(String, String)]) -> PinMatches {
        match_pins(&self.source_pins, &self.target_pins(), choices)
    }

    fn is_connected(&self, pin: &SchematicReplacementTerminal) -> bool {
        self.connected.contains(&normalized(pin.name()))
    }

    fn open_pins(&self) -> OpenPins {
        OpenPins::of(&self.source_pins, &self.target_pins(), |pin| {
            self.is_connected(pin)
        })
    }

    fn compatibility(&self, matches: &PinMatches) -> SchematicReplacementCompatibility {
        let targets = self.target.terminals();
        let terminal_mappings = self
            .source_terminals
            .iter()
            .zip(matches)
            .map(|(source, mapped)| {
                let target = mapped.map(|(index, _)| &targets[index]);
                SchematicReplacementTerminalMapping {
                    source: source.terminal.name().to_owned(),
                    target: target.map(|target| target.name().to_owned()),
                    status: mapped
                        .map_or(SchematicReplacementMappingStatus::Unmapped, |(_, how)| how),
                    connected: self.is_connected(source.terminal),
                    direction_compatible: target.is_none_or(|target| {
                        directions_compatible(source.terminal.direction(), target.direction())
                    }),
                }
            })
            .collect::<Vec<_>>();
        SchematicReplacementCompatibility {
            component_id: self.source.id,
            source_terminal_count: self.source_terminals.len(),
            target_terminal_count: targets.len(),
            mapped_terminal_count: matches.iter().flatten().count(),
            connected_terminal_count: terminal_mappings
                .iter()
                .filter(|mapping| mapping.connected)
                .count(),
            new_terminals: targets
                .iter()
                .enumerate()
                .filter(|(index, _)| !matches.iter().flatten().any(|(taken, _)| taken == index))
                .map(|(_, terminal)| terminal.name().to_owned())
                .collect(),
            terminal_mappings,
            source_parameter_count: self.parameters.source_count,
            target_parameter_count: self.target.parameters().len(),
            mapped_parameter_count: self.parameters.mapped_count,
            parameter_mappings: self.parameters.mappings.clone(),
        }
    }
}

/// The drawing with `target` in the place, turned the way round that leaves
/// its wires nearest to where they are, of those the wires can be laid for.
fn build_instance_replacement(
    trials: &ReplacementTrials<'_>,
    target: &SchematicReplacementTargetSpec,
) -> Result<(SchematicReplacementPreview, Vec<MovedPin>), SchematicReplacementError> {
    let document = trials.document;
    let part = ReplacedPart::read(document, trials.context, trials.authority, target)?;
    let source = part.source;
    let target = part.target.as_ref();
    let compatibility = part.compatibility(&part.matches(target.pin_choices()));
    let mappings = &compatibility.terminal_mappings;

    // Each wired pin of the new part, with where its wire ends.
    let mut wired = Vec::new();
    for (mapping, placed) in mappings.iter().zip(&part.source_terminals) {
        let pin = (mapping.target.as_ref())
            .and_then(|name| target.terminals().iter().find(|pin| pin.name() == name));
        match pin {
            Some(pin) if mapping.connected => wired.push((pin, placed.world)),
            None if mapping.connected => {
                return Err(SchematicReplacementError::UnmappedConnectedTerminal {
                    terminal: mapping.source.clone(),
                });
            }
            _ => {}
        }
    }

    let mut replacement = source.clone();
    replacement.kind = target.kind();
    replacement.name = replacement_reference_name(document, source, target.kind())?;
    replacement.value = target.value().to_owned();
    replacement.symbol_variant = target.symbol_variant().map(str::to_owned);
    replacement.library_cell = target.library_binding().cloned();
    // A no-connect mark stays on its pin under the name the new master gives
    // it, and goes with a pin the new master does not have.
    let dropped_no_connects = replacement
        .carry_no_connects(|pin| {
            let pin = normalized(pin);
            mappings
                .iter()
                .find(|mapping| normalized(&mapping.source) == pin)
                .and_then(|mapping| mapping.target.clone())
        })
        .len();
    replacement.params = format_replacement_parameters(&part.parameters.values);
    // Artwork the old part drew, brought by its drawing or made for a
    // converter's settings, stands on the old part's pins.
    replacement.clear_source_symbol();
    if replacement
        .library_cell
        .as_ref()
        .is_some_and(|binding| binding.is_builtin_converter())
    {
        super::converter_catalog::conform_converter(&mut replacement)
            .map_err(|reason| SchematicReplacementError::InvalidTargetContract { reason })?;
        super::redrawn_pins::draw(&mut replacement);
    }

    let records = part_connections(document, source, &part.source_terminals);
    let grid = document.grid_size.max(1);
    let mut refusal = None;
    for way in ways_round(&replacement, &wired, grid) {
        let placed = place_replacement(
            trials,
            &part,
            target,
            &compatibility,
            &records,
            dropped_no_connects,
            way,
        );
        match placed {
            Ok(placed) => return Ok(placed),
            Err(why) => {
                refusal.get_or_insert(why);
            }
        }
    }
    Err(refusal.unwrap_or(SchematicReplacementError::NoChanges))
}

/// The drawing with `replacement` where and as it stands, each wire, label
/// and dot on `part`'s pins taken along to the pins it maps to.
fn place_replacement(
    trials: &ReplacementTrials<'_>,
    part: &ReplacedPart<'_>,
    target: &SchematicReplacementTargetSpec,
    compatibility: &SchematicReplacementCompatibility,
    records: &[WireConnection],
    dropped_no_connects: usize,
    replacement: Component,
) -> Result<(SchematicReplacementPreview, Vec<MovedPin>), SchematicReplacementError> {
    let ReplacementTrials {
        document,
        authority,
        others,
        ..
    } = trials;
    let source = part.source;
    let source_terminals = &part.source_terminals;
    let target_terminals = terminal_placements(&replacement, target.terminals())?;
    let terminal_map = (compatibility.terminal_mappings.iter())
        .filter_map(|mapping| {
            let name = mapping.target.as_ref()?;
            let placed = (target_terminals.iter()).find(|pin| pin.terminal.name() == name)?;
            Some((normalized(&mapping.source), placed))
        })
        .collect::<HashMap<_, _>>();
    let pins = target_terminals
        .iter()
        .map(|target| MovedPin {
            name: target.terminal.name().to_owned(),
            from: source_terminals
                .iter()
                .find(|source| {
                    terminal_map
                        .get(&normalized(source.terminal.name()))
                        .is_some_and(|mapped| mapped.terminal.name() == target.terminal.name())
                })
                .map(|source| source.world),
            to: target.world,
        })
        .collect::<Vec<_>>();
    for (terminal, other) in &authority.touching {
        let pin = normalized(terminal);
        let stood = (source_terminals.iter())
            .find(|placed| normalized(placed.terminal.name()) == pin)
            .map(|placed| placed.world);
        if terminal_map.get(&pin).map(|placed| placed.world) != stood {
            return Err(SchematicReplacementError::PinOnAnotherPin {
                terminal: terminal.clone(),
                reference: source.name.clone(),
                other: other.clone(),
            });
        }
    }
    validate_pins_apart(others, &pins)?;
    let mut wire_result =
        build_wire_edits(document, records, source, source_terminals, &terminal_map)?;
    validate_replacement_geometry(others, source, &replacement)?;

    let label_moves = label_moves(document, source_terminals, &terminal_map);
    lay_wires(
        document,
        others,
        records,
        &replacement,
        &pins,
        &label_moves,
        &mut wire_result.edits,
    )?;
    let connections_changed = wire_result.connections.iter().any(|candidate| {
        records.iter().any(|record| {
            record.component_id == source.id
                && record.wire_id == candidate.wire_id
                && record.point_index == candidate.point_index
                && record != candidate
        })
    });
    let impact = SchematicReplacementImpact {
        component_id: source.id,
        preserved_connections: wire_result.connections.len(),
        relocated_wire_points: wire_result.relocated_points,
        preserved_parameters: part.parameters.preserved_value_count,
        dropped_parameters: part.parameters.dropped_value_count,
        dropped_no_connects,
        topology_changed: replacement != *source
            || !wire_result.edits.is_empty()
            || !label_moves.is_empty()
            || connections_changed,
    };
    let preview = SchematicReplacementPreview {
        component: replacement,
        connections: wire_result.connections,
        wire_edits: wire_result.edits,
        label_moves,
        compatibility: compatibility.clone(),
        impact,
    };
    Ok((preview, pins))
}

/// A converter target with the pins that `settings`, those it takes over from
/// the source, ask for: a 12-bit ADC becomes a 12-bit DAC, not one of the
/// default width. None for any other target.
fn shaped_converter_target(
    target: &SchematicReplacementTargetSpec,
    settings: &HashMap<String, String>,
) -> Result<Option<SchematicReplacementTargetSpec>, SchematicReplacementError> {
    use super::converter_catalog::{
        converter_binding, converter_shape, validate_converter_binding,
    };
    let Some(binding) = target
        .library_binding()
        .filter(|binding| binding.is_builtin_converter())
    else {
        return Ok(None);
    };
    let refused = |reason| SchematicReplacementError::InvalidTargetContract { reason };
    let (descriptor, _) = validate_converter_binding(binding).map_err(refused)?;
    let settings = crate::parameters::parse_params_string(&format_replacement_parameters(settings));
    let shape = converter_shape(descriptor.kind, &settings).map_err(refused)?;
    let binding = converter_binding(descriptor, shape);
    let directions = binding.terminal_dirs.clone();
    let mut drawn = Component::new(0, ComponentType::CellInstance, Point::origin())
        .with_library_cell(binding.clone());
    super::redrawn_pins::draw(&mut drawn);
    let terminals = drawn
        .terminal_positions_resolved(None)
        .into_iter()
        .zip(directions)
        .map(|((name, offset), direction)| {
            SchematicReplacementTerminal::new(name, offset).with_direction(direction)
        })
        .collect();
    Ok(Some(
        SchematicReplacementTargetSpec::library_cell(binding)
            .with_value(target.value())
            .with_default_params(target.default_params())
            .with_symbol_variant(target.symbol_variant().map(str::to_owned))
            .with_terminals(terminals)
            .with_parameters(target.parameters().to_vec())
            .with_pin_choices(target.pin_choices().to_vec()),
    ))
}

fn replacement_reference_name(
    state: &SchematicDocument,
    source: &Component,
    target_kind: ComponentType,
) -> Result<String, SchematicReplacementError> {
    let source_prefix = source.kind.spice_prefix();
    let target_prefix = target_kind.spice_prefix();
    if target_prefix.is_empty() {
        return Err(SchematicReplacementError::InvalidTargetContract {
            reason: "the target does not own a SPICE reference-designator prefix".to_owned(),
        });
    }
    if source_prefix.eq_ignore_ascii_case(target_prefix) {
        return Ok(source.name.clone());
    }
    (1..=u32::MAX)
        .map(|index| format!("{target_prefix}{index}"))
        .find(|candidate| {
            state.components.iter().all(|component| {
                component.id == source.id || !component.name.eq_ignore_ascii_case(candidate)
            })
        })
        .ok_or_else(|| SchematicReplacementError::InvalidTargetContract {
            reason: format!("no unique `{target_prefix}` reference designator remains"),
        })
}

struct ParameterMapResult {
    values: HashMap<String, String>,
    mappings: Vec<SchematicReplacementParameterMapping>,
    source_count: usize,
    mapped_count: usize,
    preserved_value_count: usize,
    dropped_value_count: usize,
}

fn map_parameters(
    source_spec: &SchematicReplacementSourceSpec,
    source_values: &HashMap<String, String>,
    target_parameters: &[SchematicReplacementParameter],
    target_values: HashMap<String, String>,
) -> Result<ParameterMapResult, SchematicReplacementError> {
    let target_lookup = parameter_lookup(target_parameters)?;
    let mut canonical_target_values = HashMap::with_capacity(target_values.len());
    for (key, value) in target_values {
        let Some((target_index, _)) = target_lookup.get(&normalized(&key)).copied() else {
            return Err(SchematicReplacementError::InvalidTargetContract {
                reason: format!("default parameter '{key}' is not declared by the target"),
            });
        };
        let target_parameter = target_parameters.get(target_index).ok_or_else(|| {
            SchematicReplacementError::InvalidTargetContract {
                reason: "parameter lookup index is inconsistent".to_owned(),
            }
        })?;
        let canonical = normalized(target_parameter.name());
        if canonical_target_values.insert(canonical, value).is_some() {
            return Err(SchematicReplacementError::InvalidTargetContract {
                reason: format!(
                    "more than one default resolves to parameter '{}'",
                    target_parameter.name()
                ),
            });
        }
    }
    let mut target_values = canonical_target_values;
    for parameter in target_parameters {
        if let Some(default) = parameter.default_value() {
            target_values
                .entry(normalized(parameter.name()))
                .or_insert_with(|| default.to_owned());
        }
    }

    let mut source_keys: HashSet<String> = source_spec
        .parameter_keys()
        .iter()
        .map(|key| normalized(key))
        .collect();
    source_keys.extend(source_values.keys().map(|key| normalized(key)));
    let mut source_keys: Vec<_> = source_keys.into_iter().collect();
    source_keys.sort();

    let mut mappings = Vec::with_capacity(source_keys.len());
    let mut used_targets = HashMap::<usize, bool>::new();
    let mut mapped_count = 0;
    let mut preserved_value_count = 0;
    let mut dropped_value_count = 0;
    for source_key in &source_keys {
        let authored_value = source_values.get(source_key);
        match target_lookup.get(source_key).copied() {
            Some((target_index, status)) => {
                let target_parameter = target_parameters.get(target_index).ok_or_else(|| {
                    SchematicReplacementError::InvalidTargetContract {
                        reason: "parameter mapping index is inconsistent".to_owned(),
                    }
                })?;
                let already_has_authored_value = used_targets.get(&target_index).copied();
                if already_has_authored_value == Some(true) && authored_value.is_some() {
                    return Err(SchematicReplacementError::AmbiguousParameterAlias {
                        name: target_parameter.name().to_owned(),
                    });
                }
                if already_has_authored_value.is_none() {
                    mapped_count += 1;
                }
                used_targets
                    .entry(target_index)
                    .and_modify(|has_value| *has_value |= authored_value.is_some())
                    .or_insert_with(|| authored_value.is_some());
                let target_name = normalized(target_parameter.name());
                if let Some(value) = authored_value {
                    target_values.insert(target_name.clone(), value.clone());
                    preserved_value_count += 1;
                }
                mappings.push(SchematicReplacementParameterMapping {
                    source: source_key.clone(),
                    target: Some(target_parameter.name().to_owned()),
                    status,
                    value: authored_value.cloned(),
                });
            }
            None => {
                dropped_value_count += usize::from(authored_value.is_some());
                mappings.push(SchematicReplacementParameterMapping {
                    source: source_key.clone(),
                    target: None,
                    status: SchematicReplacementMappingStatus::Unmapped,
                    value: authored_value.cloned(),
                });
            }
        }
    }

    for parameter in target_parameters {
        let key = normalized(parameter.name());
        if parameter.is_required() && target_values.get(&key).is_none_or(|value| value.is_empty()) {
            return Err(SchematicReplacementError::MissingRequiredParameter {
                parameter: parameter.name().to_owned(),
            });
        }
    }
    Ok(ParameterMapResult {
        values: target_values,
        mappings,
        source_count: source_keys.len(),
        mapped_count,
        preserved_value_count,
        dropped_value_count,
    })
}

/// Each net label standing on a source pin that moves, by its id, and the
/// place the pin goes, where the label goes with it: the label is the pin's
/// connection, as a wire end on it is.
fn label_moves(
    state: &SchematicDocument,
    source_terminals: &[TerminalPlacement<'_>],
    terminal_map: &HashMap<String, &TerminalPlacement<'_>>,
) -> Vec<(u64, Point)> {
    let mut moves = Vec::new();
    for source_terminal in source_terminals {
        let Some(target) = terminal_map.get(&normalized(source_terminal.terminal.name())) else {
            continue;
        };
        if source_terminal.world == target.world {
            continue;
        }
        moves.extend(
            (state.net_labels.iter())
                .filter(|label| label.pos == source_terminal.world)
                .map(|label| (label.id, target.world)),
        );
    }
    moves
}

pub(super) struct WireBuildResult {
    pub(super) edits: Vec<SchematicReplacementWireEdit>,
    pub(super) connections: Vec<WireConnection>,
    relocated_points: usize,
}

/// The connection records of the wires on `source`, with one more for each
/// wire end that stands on a pin and has none. The wire tool records no
/// connection, yet a wire drawn to a pin is that pin's; the drawing itself is
/// left without a record it never had.
pub(super) fn part_connections(
    document: &SchematicDocument,
    source: &Component,
    terminals: &[TerminalPlacement<'_>],
) -> Vec<WireConnection> {
    let mut wires = (document.connections.iter())
        .filter(|record| record.component_id == source.id)
        .map(|record| record.wire_id)
        .collect::<HashSet<_>>();
    let mut unrecorded = Vec::new();
    for wire in &document.wires {
        for (index, end) in [
            (0, wire.start()),
            (wire.points.len().saturating_sub(1), wire.end()),
        ] {
            let Some(pin) = terminals.iter().find(|pin| Some(pin.world) == end) else {
                continue;
            };
            wires.insert(wire.id);
            let recorded = (document.connections.iter())
                .any(|record| record.wire_id == wire.id && record.point_index == index);
            if !recorded {
                let name = pin.terminal.name();
                unrecorded.push(WireConnection::new(wire.id, index, source.id, name));
            }
        }
    }
    (document.connections.iter())
        .filter(|record| wires.contains(&record.wire_id))
        .cloned()
        .chain(unrecorded)
        .collect()
}

/// Where the wires of `source` go with its pins, which `records` says
/// ([`part_connections`]).
pub(super) fn build_wire_edits(
    state: &SchematicDocument,
    records: &[WireConnection],
    source: &Component,
    source_terminals: &[TerminalPlacement<'_>],
    terminal_map: &HashMap<String, &TerminalPlacement<'_>>,
) -> Result<WireBuildResult, SchematicReplacementError> {
    let source_positions: HashMap<_, _> = source_terminals
        .iter()
        .map(|terminal| (normalized(terminal.terminal.name()), terminal.world))
        .collect();
    // Each wire end that moves, where to, and the pin it follows.
    let mut endpoint_moves = BTreeMap::<u64, BTreeMap<usize, (Point, &str)>>::new();
    let mut connections = Vec::new();
    for source_terminal in source_terminals {
        let source_key = normalized(source_terminal.terminal.name());
        let Some(target) = terminal_map.get(&source_key) else {
            continue;
        };
        if source_terminal.world == target.world {
            continue;
        }
        for wire in state
            .wires
            .iter()
            .filter(|wire| wire.contains_point(source_terminal.world))
        {
            let explicitly_owned = records.iter().any(|connection| {
                connection.component_id == source.id
                    && connection.wire_id == wire.id
                    && normalized(&connection.terminal_name) == source_key
                    && wire
                        .points
                        .get(connection.point_index)
                        .is_some_and(|point| *point == source_terminal.world)
            });
            if !explicitly_owned {
                return Err(SchematicReplacementError::FixedElectricalAnchor {
                    terminal: source_terminal.terminal.name().to_owned(),
                });
            }
        }
    }
    for connection in records
        .iter()
        .filter(|connection| connection.component_id == source.id)
    {
        let source_key = normalized(&connection.terminal_name);
        let old = source_positions.get(&source_key).copied().ok_or_else(|| {
            SchematicReplacementError::InvalidSourceContract {
                reason: format!(
                    "connection names undeclared terminal '{}'",
                    connection.terminal_name
                ),
            }
        })?;
        let target = terminal_map.get(&source_key).ok_or_else(|| {
            SchematicReplacementError::UnmappedConnectedTerminal {
                terminal: connection.terminal_name.clone(),
            }
        })?;
        let terminal = || connection.terminal_name.clone();
        let stale = || SchematicReplacementError::StaleConnection {
            terminal: terminal(),
        };
        let wire = state
            .wires
            .iter()
            .find(|wire| wire.id == connection.wire_id)
            .ok_or_else(stale)?;
        let current = wire
            .points
            .get(connection.point_index)
            .copied()
            .ok_or_else(stale)?;
        if current != old {
            return Err(stale());
        }
        if old != target.world {
            if !connection.is_endpoint(wire.points.len()) {
                return Err(SchematicReplacementError::UnsupportedInteriorConnection {
                    terminal: terminal(),
                });
            }
            if records.iter().any(|other| {
                other.wire_id == connection.wire_id
                    && other.point_index == connection.point_index
                    && other.component_id != source.id
            }) {
                return Err(SchematicReplacementError::SharedWireAnchor {
                    terminal: terminal(),
                });
            }
            validate_movable_terminal_anchor(
                state,
                records,
                source.id,
                wire.id,
                old,
                &connection.terminal_name,
            )?;
            let adjacent_index = if connection.point_index == 0 {
                1
            } else {
                wire.points.len().saturating_sub(2)
            };
            if wire
                .points
                .get(adjacent_index)
                .is_some_and(|point| *point == target.world)
            {
                return Err(SchematicReplacementError::DegenerateWire {
                    terminal: terminal(),
                });
            }
            if endpoint_moves
                .entry(wire.id)
                .or_default()
                .insert(
                    connection.point_index,
                    (target.world, &connection.terminal_name),
                )
                .is_some_and(|(existing, _)| existing != target.world)
            {
                return Err(SchematicReplacementError::SharedWireAnchor {
                    terminal: terminal(),
                });
            }
        }
        let mut updated = connection.clone();
        updated.terminal_name = target.terminal.name().to_owned();
        connections.push(updated);
    }
    let relocated_points = endpoint_moves.values().map(BTreeMap::len).sum();
    let mut edits = Vec::with_capacity(endpoint_moves.len());
    for (wire_id, moves) in endpoint_moves {
        // The pin a refusal of this wire names: the first whose end it moves.
        let terminal = moves
            .values()
            .next()
            .map(|(_, terminal)| (*terminal).to_owned())
            .unwrap_or_default();
        let stale = || SchematicReplacementError::StaleConnection {
            terminal: terminal.clone(),
        };
        let wire = state
            .wires
            .iter()
            .find(|wire| wire.id == wire_id)
            .ok_or_else(stale)?;
        let mut moved_points = wire.points.clone();
        for (point_index, (target, _)) in moves {
            *moved_points.get_mut(point_index).ok_or_else(stale)? = target;
        }
        let (replacement_points, point_indices) =
            super::movement::orthogonal_route_for_corresponding_points(
                state,
                wire_id,
                &wire.points,
                &moved_points,
            )
            .map_err(|_| SchematicReplacementError::OrthogonalRouteUnavailable {
                terminal: terminal.clone(),
            })?;
        if replacement_points.len() < 2
            || replacement_points
                .windows(2)
                .any(|points| points[0] == points[1])
        {
            return Err(SchematicReplacementError::DegenerateWire { terminal });
        }
        let replacement_wire = super::wire::Wire::new(wire_id, replacement_points.clone());
        for tap in state.bus_taps.iter().filter(|tap| {
            tap.target_kind() == super::bus::BusTargetKind::Wire
                && wire.contains_point(tap.connection_point)
        }) {
            if !replacement_wire.contains_point(tap.connection_point) {
                return Err(SchematicReplacementError::FixedElectricalAnchor { terminal });
            }
        }
        edits.push(SchematicReplacementWireEdit {
            wire_id,
            original_points: wire.points.clone(),
            replacement_points,
            point_indices,
        });
    }
    connections.sort_by_key(|connection| (connection.wire_id, connection.point_index));
    Ok(WireBuildResult {
        edits,
        connections,
        relocated_points,
    })
}

/// No pin of the new part may stand on another part's pin, which would join
/// the two without a wire.
fn validate_pins_apart(
    others: &[OtherPart<'_>],
    pins: &[MovedPin],
) -> Result<(), SchematicReplacementError> {
    let joined = |place: &Point| {
        (pins.iter()).any(|pin| pin.to == *place && pin.from.as_ref() != Some(place))
    };
    match (others.iter()).find(|other| other.pins.iter().any(joined)) {
        Some(other) => Err(SchematicReplacementError::GeometryCollision {
            other: part_name(other.component),
        }),
        None => Ok(()),
    }
}

pub(super) fn connected_source_terminals(
    state: &SchematicDocument,
    source: &Component,
    terminals: &[TerminalPlacement<'_>],
) -> Result<HashSet<String>, SchematicReplacementError> {
    let by_name: HashMap<_, _> = terminals
        .iter()
        .map(|terminal| (normalized(terminal.terminal.name()), terminal.world))
        .collect();
    let mut connected = HashSet::new();
    for connection in state
        .connections
        .iter()
        .filter(|connection| connection.component_id == source.id)
    {
        let key = normalized(&connection.terminal_name);
        if !by_name.contains_key(&key) {
            return Err(SchematicReplacementError::InvalidSourceContract {
                reason: format!(
                    "connection names undeclared terminal '{}'",
                    connection.terminal_name
                ),
            });
        }
        connected.insert(key);
    }
    for terminal in terminals {
        if state
            .wires
            .iter()
            .any(|wire| wire.contains_point(terminal.world))
            || (state.net_labels.iter()).any(|label| label.pos == terminal.world)
        {
            connected.insert(normalized(terminal.terminal.name()));
        }
    }
    Ok(connected)
}

fn validate_movable_terminal_anchor(
    state: &SchematicDocument,
    records: &[WireConnection],
    source_component_id: u64,
    owning_wire_id: u64,
    point: Point,
    terminal: &str,
) -> Result<(), SchematicReplacementError> {
    let fixed = || SchematicReplacementError::FixedElectricalAnchor {
        terminal: terminal.to_owned(),
    };
    // A net label on the pin goes with it (`label_moves`), so it holds
    // nothing in place.
    if state.junctions.iter().any(|junction| junction.pos == point)
        || state
            .bus_taps
            .iter()
            .any(|tap| tap.connection_point == point)
    {
        return Err(fixed());
    }
    for wire in state.wires.iter().filter(|wire| wire.id != owning_wire_id) {
        if !wire.contains_point(point) {
            continue;
        }
        let explicitly_owned = records.iter().any(|connection| {
            connection.component_id == source_component_id
                && connection.wire_id == wire.id
                && wire
                    .points
                    .get(connection.point_index)
                    .is_some_and(|p| *p == point)
        });
        if !explicitly_owned {
            return Err(fixed());
        }
    }
    Ok(())
}

fn validate_authority(
    state: &SchematicDocument,
    context: ReplacementContext,
    authority: &SchematicReplacementAuthority,
) -> Result<(), SchematicReplacementError> {
    if context.selected_component != Some(authority.component_id)
        || context.topology_version != authority.topology_version
    {
        return Err(SchematicReplacementError::StaleAuthority);
    }
    let source = state
        .components
        .iter()
        .find(|component| component.id == authority.component_id)
        .ok_or(SchematicReplacementError::SourceInstanceMissing {
            component_id: authority.component_id,
        })?;
    if source != &authority.source_component {
        return Err(SchematicReplacementError::StaleAuthority);
    }
    Ok(())
}

fn validate_source_spec(
    source: &SchematicReplacementSourceSpec,
) -> Result<(), SchematicReplacementError> {
    validate_terminal_contract(source.terminals(), true)?;
    validate_parameter_keys(source.parameter_keys(), true)
}

fn validate_target_spec(
    target: &SchematicReplacementTargetSpec,
) -> Result<(), SchematicReplacementError> {
    match (target.kind(), target.library_binding()) {
        (ComponentType::CellInstance, None) => {
            return Err(SchematicReplacementError::InvalidTargetContract {
                reason: "a cell instance requires library/cell/view binding metadata".to_owned(),
            });
        }
        (ComponentType::CellInstance, Some(binding)) => {
            if binding.library.trim().is_empty()
                || binding.cell.trim().is_empty()
                || binding.view.trim().is_empty()
            {
                return Err(SchematicReplacementError::InvalidTargetContract {
                    reason: "library, cell, and view names must be non-empty".to_owned(),
                });
            }
            if target.terminals().is_empty() {
                return Err(SchematicReplacementError::InvalidTargetContract {
                    reason: "a cell instance must declare at least one terminal".to_owned(),
                });
            }
            if !binding.terminal_order.is_empty()
                && (binding.terminal_order.len() != target.terminals().len()
                    || binding
                        .terminal_order
                        .iter()
                        .zip(target.terminals())
                        .any(|(bound, terminal)| !bound.eq_ignore_ascii_case(terminal.name())))
            {
                return Err(SchematicReplacementError::InvalidTargetContract {
                    reason: "terminal contract does not match the binding's netlist order"
                        .to_owned(),
                });
            }
        }
        (_, Some(_)) => {
            return Err(SchematicReplacementError::InvalidTargetContract {
                reason: "primitive targets cannot carry library-cell binding metadata".to_owned(),
            });
        }
        (kind, None) => validate_primitive_terminals(
            kind,
            SchematicReplacementTargetSpec::primitive(kind).terminals(),
            target.terminals(),
            false,
        )?,
    }
    validate_terminal_contract(target.terminals(), false)?;
    validate_target_parameters(target.parameters())?;
    parse_replacement_parameters_strict(target.default_params())?;
    Ok(())
}

fn validate_primitive_terminals(
    kind: ComponentType,
    expected: &[SchematicReplacementTerminal],
    terminals: &[SchematicReplacementTerminal],
    source: bool,
) -> Result<(), SchematicReplacementError> {
    let valid = expected.len() == terminals.len()
        && expected.iter().zip(terminals).all(|(expected, terminal)| {
            expected.name().eq_ignore_ascii_case(terminal.name())
                && expected.offset() == terminal.offset()
        });
    if valid {
        return Ok(());
    }
    Err(if source {
        SchematicReplacementError::InvalidSourceContract {
            reason: format!(
                "{} terminals do not match its built-in netlist symbol",
                crate::schematic::component_palette::primitive_name(kind)
            ),
        }
    } else {
        SchematicReplacementError::InvalidTargetContract {
            reason: format!(
                "{} terminals do not match its built-in netlist symbol",
                crate::schematic::component_palette::primitive_name(kind)
            ),
        }
    })
}

fn validate_terminal_contract(
    terminals: &[SchematicReplacementTerminal],
    source: bool,
) -> Result<(), SchematicReplacementError> {
    let mut names = HashSet::new();
    for terminal in terminals {
        if terminal.name().trim().is_empty() {
            return Err(if source {
                SchematicReplacementError::InvalidSourceContract {
                    reason: "terminal names must be non-empty".to_owned(),
                }
            } else {
                SchematicReplacementError::InvalidTargetContract {
                    reason: "terminal names must be non-empty".to_owned(),
                }
            });
        }
        let key = normalized(terminal.name());
        if !names.insert(key.clone()) {
            return Err(SchematicReplacementError::DuplicateTerminalName { name: key });
        }
        for alias in terminal.aliases() {
            if alias.trim().is_empty() {
                return Err(SchematicReplacementError::InvalidTargetContract {
                    reason: "terminal aliases must be non-empty".to_owned(),
                });
            }
        }
    }
    Ok(())
}

fn validate_parameter_keys(keys: &[String], source: bool) -> Result<(), SchematicReplacementError> {
    let mut names = HashSet::new();
    for name in keys {
        if !valid_replacement_parameter_name(name) {
            return Err(if source {
                SchematicReplacementError::InvalidSourceContract {
                    reason: format!("'{name}' is not a valid parameter name"),
                }
            } else {
                SchematicReplacementError::InvalidTargetContract {
                    reason: format!("'{name}' is not a valid parameter name"),
                }
            });
        }
        let key = normalized(name);
        if !names.insert(key.clone()) {
            return Err(SchematicReplacementError::DuplicateParameterName { name: key });
        }
    }
    Ok(())
}

fn validate_target_parameters(
    parameters: &[SchematicReplacementParameter],
) -> Result<(), SchematicReplacementError> {
    let keys: Vec<_> = parameters
        .iter()
        .map(|parameter| parameter.name().to_owned())
        .collect();
    validate_parameter_keys(&keys, false)?;
    for parameter in parameters {
        if let Some(default) = parameter.default_value() {
            let authored = format!("{}={default}", parameter.name());
            let parsed = parse_replacement_parameters_strict(&authored).map_err(|error| {
                SchematicReplacementError::InvalidTargetContract {
                    reason: format!(
                        "default for parameter '{}' is not a lossless SPICE value: {error}",
                        parameter.name()
                    ),
                }
            })?;
            if parsed
                .get(&normalized(parameter.name()))
                .map(String::as_str)
                != Some(default)
            {
                return Err(SchematicReplacementError::InvalidTargetContract {
                    reason: format!(
                        "default for parameter '{}' is not represented losslessly",
                        parameter.name()
                    ),
                });
            }
        }
    }
    parameter_lookup(parameters).map(|_| ())
}

pub(super) fn terminal_lookup(
    terminals: &[SchematicReplacementTerminal],
) -> Result<HashMap<String, (usize, SchematicReplacementMappingStatus)>, SchematicReplacementError>
{
    let mut lookup = HashMap::new();
    for (index, terminal) in terminals.iter().enumerate() {
        insert_terminal_lookup(
            &mut lookup,
            terminal.name(),
            index,
            SchematicReplacementMappingStatus::Exact,
        )?;
        for alias in terminal.aliases() {
            insert_terminal_lookup(
                &mut lookup,
                alias,
                index,
                SchematicReplacementMappingStatus::Alias,
            )?;
        }
    }
    Ok(lookup)
}

fn insert_terminal_lookup(
    lookup: &mut HashMap<String, (usize, SchematicReplacementMappingStatus)>,
    name: &str,
    index: usize,
    status: SchematicReplacementMappingStatus,
) -> Result<(), SchematicReplacementError> {
    let key = normalized(name);
    if lookup.insert(key.clone(), (index, status)).is_some() {
        return Err(SchematicReplacementError::AmbiguousTerminalAlias { name: key });
    }
    Ok(())
}

fn parameter_lookup(
    parameters: &[SchematicReplacementParameter],
) -> Result<HashMap<String, (usize, SchematicReplacementMappingStatus)>, SchematicReplacementError>
{
    let mut lookup = HashMap::new();
    for (index, parameter) in parameters.iter().enumerate() {
        insert_parameter_lookup(
            &mut lookup,
            parameter.name(),
            index,
            SchematicReplacementMappingStatus::Exact,
        )?;
        for alias in parameter.aliases() {
            if !valid_replacement_parameter_name(alias) {
                return Err(SchematicReplacementError::InvalidTargetContract {
                    reason: format!("'{alias}' is not a valid parameter alias"),
                });
            }
            insert_parameter_lookup(
                &mut lookup,
                alias,
                index,
                SchematicReplacementMappingStatus::Alias,
            )?;
        }
    }
    Ok(lookup)
}

fn insert_parameter_lookup(
    lookup: &mut HashMap<String, (usize, SchematicReplacementMappingStatus)>,
    name: &str,
    index: usize,
    status: SchematicReplacementMappingStatus,
) -> Result<(), SchematicReplacementError> {
    let key = normalized(name);
    if lookup.insert(key.clone(), (index, status)).is_some() {
        return Err(SchematicReplacementError::AmbiguousParameterAlias { name: key });
    }
    Ok(())
}

pub(super) fn terminal_placements<'a>(
    component: &Component,
    terminals: &'a [SchematicReplacementTerminal],
) -> Result<Vec<TerminalPlacement<'a>>, SchematicReplacementError> {
    terminals
        .iter()
        .map(|terminal| {
            let offset = checked_transform(component, terminal.offset())?;
            let x = component
                .pos
                .x
                .checked_add(offset.x)
                .ok_or(SchematicReplacementError::CoordinateOverflow)?;
            let y = component
                .pos
                .y
                .checked_add(offset.y)
                .ok_or(SchematicReplacementError::CoordinateOverflow)?;
            Ok(TerminalPlacement {
                terminal,
                world: Point::new(x, y),
            })
        })
        .collect()
}

fn checked_transform(
    component: &Component,
    point: Point,
) -> Result<Point, SchematicReplacementError> {
    let x = if component.mirror_h {
        point
            .x
            .checked_neg()
            .ok_or(SchematicReplacementError::CoordinateOverflow)?
    } else {
        point.x
    };
    let y = if component.mirror_v {
        point
            .y
            .checked_neg()
            .ok_or(SchematicReplacementError::CoordinateOverflow)?
    } else {
        point.y
    };
    match component.rotation {
        Rotation::R0 => Ok(Point::new(x, y)),
        Rotation::R90 => Ok(Point::new(
            y.checked_neg()
                .ok_or(SchematicReplacementError::CoordinateOverflow)?,
            x,
        )),
        Rotation::R180 => Ok(Point::new(
            x.checked_neg()
                .ok_or(SchematicReplacementError::CoordinateOverflow)?,
            y.checked_neg()
                .ok_or(SchematicReplacementError::CoordinateOverflow)?,
        )),
        Rotation::R270 => Ok(Point::new(
            y,
            x.checked_neg()
                .ok_or(SchematicReplacementError::CoordinateOverflow)?,
        )),
    }
}

/// A part as a refusal names it: by the name the canvas shows.
fn part_name(component: &Component) -> String {
    if component.name.is_empty() {
        "another part".to_owned()
    } else {
        component.name.clone()
    }
}

pub(super) fn validate_replacement_geometry(
    others: &[OtherPart<'_>],
    source: &Component,
    replacement: &Component,
) -> Result<(), SchematicReplacementError> {
    let source_bounds = checked_component_bounds(source)?;
    let replacement_bounds = checked_component_bounds(replacement)?;
    let covered = (others.iter()).find(|other| {
        bounds_overlap(replacement_bounds, other.symbol)
            && !bounds_overlap(source_bounds, other.symbol)
    });
    match covered {
        Some(other) => Err(SchematicReplacementError::GeometryCollision {
            other: part_name(other.component),
        }),
        None => Ok(()),
    }
}

fn checked_component_bounds(
    component: &Component,
) -> Result<(i32, i32, i32, i32), SchematicReplacementError> {
    let (width, height) = component.symbol_dimensions();
    let (half_width, half_height) = if component.rotation.is_vertical() {
        (height / 2, width / 2)
    } else {
        (width / 2, height / 2)
    };
    Ok((
        component
            .pos
            .x
            .checked_sub(half_width)
            .ok_or(SchematicReplacementError::CoordinateOverflow)?,
        component
            .pos
            .y
            .checked_sub(half_height)
            .ok_or(SchematicReplacementError::CoordinateOverflow)?,
        component
            .pos
            .x
            .checked_add(half_width)
            .ok_or(SchematicReplacementError::CoordinateOverflow)?,
        component
            .pos
            .y
            .checked_add(half_height)
            .ok_or(SchematicReplacementError::CoordinateOverflow)?,
    ))
}

fn bounds_overlap(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> bool {
    a.0 < b.2 && a.2 > b.0 && a.1 < b.3 && a.3 > b.1
}

fn directions_compatible(source: Option<PortDirection>, target: Option<PortDirection>) -> bool {
    match (source, target) {
        (Some(source), Some(target)) => {
            source == target || source == PortDirection::InOut || target == PortDirection::InOut
        }
        _ => true,
    }
}

pub(super) fn normalized(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::super::component::LibraryCellInstance;
    use super::super::history::SchematicSnapshot;
    use super::super::interface_repair::InstanceInterfaceRepair;
    use super::*;
    use rspice_design_model::port::PortSpec;

    #[test]
    fn discarded_replacement_and_repair_preserve_the_document() {
        let mut document = SchematicDocument::default();
        let mut component = Component::new(1, ComponentType::Resistor, Point::origin());
        component.name = "R1".to_owned();
        document.components.push(component);
        let context = ReplacementContext {
            selected_component: Some(1),
            topology_version: 7,
        };
        let source =
            SchematicReplacementSourceSpec::from_component(&document.components[0]).unwrap();
        let authority = replacement_authority_with_spec(&document, context, source).unwrap();
        let target = SchematicReplacementTargetSpec::primitive(ComponentType::Capacitor);
        let before = SchematicSnapshot::capture(&document);
        let replacement =
            InstanceReplacement::prepare(&mut document, context, &authority, &target).unwrap();
        assert!(replacement.impact().topology_changed);
        drop(replacement);
        assert!(before.is_equal_document(&document));

        let old_ports = [PortSpec {
            name: "IN".to_owned(),
            direction: PortDirection::In,
        }];
        assert_eq!(
            InstanceInterfaceRepair::prepare(&mut document, 1, &old_ports, |_| panic!(
                "ineligible source must not resolve symbols"
            ))
            .unwrap_err(),
            SchematicReplacementError::SelectExactlyOneInstance,
        );
        assert!(before.is_equal_document(&document));
        let mut binding = LibraryCellInstance::new("work", "amp", "schematic");
        binding.bind_interface(&old_ports);
        document.components[0] = Component::new(1, ComponentType::CellInstance, Point::origin())
            .with_library_cell(binding);
        let new_ports = [PortSpec {
            name: "OUT".to_owned(),
            direction: PortDirection::Out,
        }];
        let before = SchematicSnapshot::capture(&document);
        assert_eq!(
            InstanceInterfaceRepair::prepare(&mut document, 1, &[], |_| panic!(
                "empty interface must not resolve symbols"
            ))
            .unwrap_err(),
            SchematicReplacementError::SelectExactlyOneInstance,
        );
        assert!(before.is_equal_document(&document));

        drop(InstanceInterfaceRepair::prepare(&mut document, 1, &new_ports, |_| None).unwrap());
        assert!(before.is_equal_document(&document));
    }

    /// The part that results from a replacement, with how many marks went.
    fn replaced(
        source: Component,
        target: ComponentType,
    ) -> (Component, SchematicReplacementImpact) {
        let mut document = SchematicDocument::default();
        document.components.push(source);
        let context = ReplacementContext {
            selected_component: Some(1),
            topology_version: 0,
        };
        let spec = SchematicReplacementSourceSpec::from_component(&document.components[0]).unwrap();
        let authority = replacement_authority_with_spec(&document, context, spec).unwrap();
        let target = SchematicReplacementTargetSpec::primitive(target);
        let replacement =
            InstanceReplacement::prepare(&mut document, context, &authority, &target).unwrap();
        let impact = replacement.impact();
        replacement.commit();
        (document.components.remove(0), impact)
    }

    #[test]
    fn a_no_connect_mark_stays_on_a_pin_the_new_master_has_and_goes_with_one_it_lacks() {
        let mut resistor = Component::new(1, ComponentType::Resistor, Point::origin());
        resistor.name = "R1".to_owned();
        resistor.set_no_connect("-", true);
        let (capacitor, impact) = replaced(resistor, ComponentType::Capacitor);
        assert!(capacitor.is_no_connect("-"));
        assert_eq!(impact.dropped_no_connects, 0);

        let mut mosfet = Component::new(1, ComponentType::Nmos, Point::origin());
        mosfet.name = "M1".to_owned();
        mosfet.set_no_connect("G", true);
        mosfet.set_no_connect("B", true);
        let (jfet, impact) = replaced(mosfet, ComponentType::Njfet);
        assert_eq!(jfet.no_connect_pins().collect::<Vec<_>>(), ["G"]);
        assert_eq!(impact.dropped_no_connects, 1, "a JFET has no bulk");
    }

    /// Replacing one converter with the other keeps the width it was set to
    /// and draws the new block; a part that is not a converter takes its own
    /// drawing back.
    #[test]
    fn a_converter_replacement_draws_the_pins_its_settings_ask_for() {
        use super::super::converter_catalog::{
            conform_converter, converter_library_binding, converter_part, converter_settings,
        };
        let replace = |source: Component, target: SchematicReplacementTargetSpec| {
            let mut document = SchematicDocument::default();
            document.components.push(source);
            let context = ReplacementContext {
                selected_component: Some(1),
                topology_version: 0,
            };
            let part = &document.components[0];
            let spec = SchematicReplacementSourceSpec::from_component(part)
                .unwrap()
                .with_terminals(
                    part.terminal_positions_resolved(None)
                        .into_iter()
                        .map(|(name, offset)| SchematicReplacementTerminal::new(name, offset))
                        .collect(),
                );
            let authority = replacement_authority_with_spec(&document, context, spec).unwrap();
            InstanceReplacement::prepare(&mut document, context, &authority, &target)
                .unwrap()
                .commit();
            document.components.remove(0)
        };
        let adc = converter_part("rspice.converter.adc").unwrap();
        let dac = converter_part("rspice.converter.dac").unwrap();
        let mut source = Component::new(1, ComponentType::CellInstance, Point::origin())
            .with_library_cell(converter_library_binding(adc));
        source.name = "A1".to_owned();
        source.params = "bits=12".to_owned();
        conform_converter(&mut source).unwrap();

        let binding = converter_library_binding(dac);
        let mut template = Component::new(0, ComponentType::CellInstance, Point::origin())
            .with_library_cell(binding.clone());
        super::super::redrawn_pins::draw(&mut template);
        let target = SchematicReplacementTargetSpec::library_cell(binding)
            .with_terminals(
                template
                    .terminal_positions_resolved(None)
                    .into_iter()
                    .map(|(name, offset)| SchematicReplacementTerminal::new(name, offset))
                    .collect(),
            )
            .with_parameters(
                converter_settings(dac.kind)
                    .iter()
                    .map(|setting| SchematicReplacementParameter::new(setting.name))
                    .collect(),
            );
        let drawn = replace(source, target);
        let word = (0..12).rev().map(|bit| format!("D{bit}"));
        let expected = word.chain(["OUT".to_owned()]).collect::<Vec<_>>();
        let binding = drawn.library_cell.as_ref().unwrap();
        assert_eq!(binding.terminal_order, expected);
        let mut pins = drawn
            .source_symbol()
            .unwrap()
            .connectable_pins()
            .map(|pin| pin.name.clone())
            .collect::<Vec<_>>();
        let mut wanted = expected;
        pins.sort();
        wanted.sort();
        assert_eq!(pins, wanted);

        let resistor = replace(
            drawn,
            SchematicReplacementTargetSpec::primitive(ComponentType::Resistor),
        );
        assert!(resistor.source_symbol().is_none());
    }
}
