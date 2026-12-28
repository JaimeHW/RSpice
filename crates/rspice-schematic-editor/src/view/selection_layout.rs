//! Checked align/distribute edits over the current design and selection.
//!
//! The host validates the returned source and applies the complete edit list
//! through its connected-movement and undo owner.

use super::{
    design_notes, design_view::DesignView, documentation_shapes,
    symbol_context::SchematicSymbolContext,
};
use crate::requests::EditorRequestSource;
use rspice_design::schematic::kept_nets::NetChange;
use rspice_design::schematic::selection::Selection;
use rspice_design_model::Point;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionLayoutCommand {
    AlignMatchingPins,
    AlignLeft,
    AlignCenter,
    AlignRight,
    AlignTop,
    AlignMiddle,
    AlignBottom,
    DistributeHorizontal,
    DistributeVertical,
}

impl SelectionLayoutCommand {
    pub const fn label(self) -> &'static str {
        match self {
            Self::AlignMatchingPins => "Align matching pins",
            Self::AlignLeft => "Align left",
            Self::AlignCenter => "Align horizontal centers",
            Self::AlignRight => "Align right",
            Self::AlignTop => "Align top",
            Self::AlignMiddle => "Align vertical centers",
            Self::AlignBottom => "Align bottom",
            Self::DistributeHorizontal => "Distribute horizontally",
            Self::DistributeVertical => "Distribute vertically",
        }
    }

    /// The fewest objects the command lines up or spaces out.
    pub const fn minimum_objects(self) -> usize {
        match self {
            Self::DistributeHorizontal | Self::DistributeVertical => 3,
            _ => 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionLayoutError {
    ReadOnly,
    IncompatibleSelection,
    TooFewObjects {
        required: usize,
        selected: usize,
    },
    StaleSelection,
    OffActiveSheet,
    PinPair,
    NoMatchingPins,
    AttachedBus,
    CoordinateOverflow,
    /// The layout would join two nets or part one.
    NetsChanged(NetChange),
}

impl SelectionLayoutError {
    pub const fn message(&self) -> &'static str {
        match self {
            Self::ReadOnly => "The active schematic is locked or read-only",
            Self::IncompatibleSelection => {
                "Select only instances and non-electrical annotations; conductors and net-label anchors cannot be aligned safely"
            }
            Self::TooFewObjects { required: 3, .. } => {
                "Select at least three compatible objects to distribute"
            }
            Self::TooFewObjects { .. } => "Select at least two compatible objects to align",
            Self::StaleSelection => "The selection contains an object that no longer exists",
            Self::PinPair => "Select two blocks without wires or annotations",
            Self::NoMatchingPins => "No matching pin names on facing edges share a grid step",
            Self::AttachedBus => "A bus would detach from or land on a pin",
            Self::OffActiveSheet => "Every selected object must belong to the active sheet",
            Self::CoordinateOverflow => "The requested layout would exceed schematic coordinates",
            Self::NetsChanged(_) => "The layout would change what is connected to what",
        }
    }
}

impl fmt::Display for SelectionLayoutError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for SelectionLayoutError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SelectionLayoutObject {
    Component(u64),
    DesignNote(u64),
    DocumentationShape(u64),
    Probe(u64),
}

/// One object a layout moves: what it is, its bounds, and the step its
/// move is a whole number of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutTarget<K> {
    pub object: K,
    pub min: Point,
    pub max: Point,
    pub grid: i64,
}

impl<K> LayoutTarget<K> {
    fn center_x(self) -> i64 {
        (i64::from(self.min.x) + i64::from(self.max.x)) / 2
    }

    fn center_y(self) -> i64 {
        (i64::from(self.min.y) + i64::from(self.max.y)) / 2
    }

    fn width(self) -> i64 {
        i64::from(self.max.x) - i64::from(self.min.x)
    }

    fn height(self) -> i64 {
        i64::from(self.max.y) - i64::from(self.min.y)
    }
}

pub struct SelectionLayoutView<'a> {
    pub design: DesignView<'a>,
    pub selection: &'a Selection,
    pub symbols: &'a SchematicSymbolContext,
    pub can_edit: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionLayoutMove {
    pub object: SelectionLayoutObject,
    pub delta: Point,
}

#[derive(Debug, Clone)]
pub struct SelectionLayoutRequest {
    pub source: EditorRequestSource,
    pub selection: Selection,
    pub command: SelectionLayoutCommand,
    pub moves: Vec<SelectionLayoutMove>,
}

pub fn availability(
    view: &SelectionLayoutView<'_>,
    command: SelectionLayoutCommand,
) -> Result<(), SelectionLayoutError> {
    selection_layout_targets(view, command).map(|_| ())
}

pub fn prepare(
    view: &SelectionLayoutView<'_>,
    source: EditorRequestSource,
    command: SelectionLayoutCommand,
) -> Result<SelectionLayoutRequest, SelectionLayoutError> {
    let targets = selection_layout_targets(view, command)?;
    let deltas = if command == SelectionLayoutCommand::AlignMatchingPins {
        matching_pins(view, &targets)?
    } else {
        layout_deltas(&targets, command)?
    };
    let moves = deltas
        .into_iter()
        .map(|(object, delta)| SelectionLayoutMove { object, delta })
        .collect();
    Ok(SelectionLayoutRequest {
        source,
        selection: view.selection.clone(),
        command,
        moves,
    })
}

fn selection_layout_targets(
    view: &SelectionLayoutView<'_>,
    command: SelectionLayoutCommand,
) -> Result<Vec<LayoutTarget<SelectionLayoutObject>>, SelectionLayoutError> {
    if !view.can_edit {
        return Err(SelectionLayoutError::ReadOnly);
    }

    let selection = view.selection;
    if command == SelectionLayoutCommand::AlignMatchingPins
        && (selection.components.len() != 2 || selection.count() != 2)
    {
        return Err(SelectionLayoutError::PinPair);
    }
    if has_incompatible_selection(selection) {
        return Err(SelectionLayoutError::IncompatibleSelection);
    }

    let grid = i64::from(view.design.document.grid_size.max(1));
    let mut targets = Vec::with_capacity(selection.count());
    for id in &selection.components {
        let component = view
            .design
            .document
            .components
            .iter()
            .find(|component| component.id == *id)
            .ok_or(SelectionLayoutError::StaleSelection)?;
        require_active_sheet(&view.design, component.id)?;
        let (min, max) = view.symbols.component_bounds(component);
        targets.push(LayoutTarget {
            object: SelectionLayoutObject::Component(*id),
            min,
            max,
            grid,
        });
    }
    for id in &selection.design_notes {
        let note = view
            .design
            .document
            .design_notes
            .iter()
            .find(|note| note.id == *id)
            .ok_or(SelectionLayoutError::StaleSelection)?;
        require_active_sheet(&view.design, note.id)?;
        let (min, max) = design_notes::conservative_world_bounds(note);
        targets.push(LayoutTarget {
            object: SelectionLayoutObject::DesignNote(*id),
            min,
            max,
            grid,
        });
    }
    for id in &selection.documentation_shapes {
        let shape = view
            .design
            .document
            .documentation_shapes
            .iter()
            .find(|shape| shape.id == *id)
            .ok_or(SelectionLayoutError::StaleSelection)?;
        require_active_sheet(&view.design, shape.id)?;
        let (min, max) = documentation_shapes::world_bounds(shape);
        targets.push(LayoutTarget {
            object: SelectionLayoutObject::DocumentationShape(*id),
            min,
            max,
            grid,
        });
    }
    for id in &selection.probes {
        let probe = view
            .design
            .document
            .probes
            .iter()
            .find(|probe| probe.id == *id)
            .ok_or(SelectionLayoutError::StaleSelection)?;
        require_active_sheet(&view.design, probe.id)?;
        let (min, max) = probe.layout_bounds();
        targets.push(LayoutTarget {
            object: SelectionLayoutObject::Probe(*id),
            min,
            max,
            grid,
        });
    }

    require_enough(&targets, command)?;
    Ok(targets)
}

/// Hold the left (or upper) block still. Each facing, identically named
/// pair votes for a displacement. Prefer the smallest move on a tie.
fn matching_pins(
    view: &SelectionLayoutView<'_>,
    targets: &[LayoutTarget<SelectionLayoutObject>],
) -> Result<Vec<(SelectionLayoutObject, Point)>, SelectionLayoutError> {
    use rspice_design::symbol_generation::inward_step;
    use std::collections::BTreeMap;
    let [a, b] = targets else {
        return Err(SelectionLayoutError::PinPair);
    };
    let horizontal = a.center_x().abs_diff(b.center_x()) >= a.center_y().abs_diff(b.center_y());
    let order = |t: &LayoutTarget<SelectionLayoutObject>| {
        if horizontal {
            t.center_x()
        } else {
            t.center_y()
        }
    };
    let (fixed, moving) = if order(a) < order(b) { (a, b) } else { (b, a) };
    let row = |at: Point| if horizontal { at.y } else { at.x };
    let part = |target: &LayoutTarget<SelectionLayoutObject>| {
        view.design
            .document
            .components
            .iter()
            .find(|c| target.object == SelectionLayoutObject::Component(c.id))
            .ok_or(SelectionLayoutError::StaleSelection)
    };
    let mut rows = BTreeMap::new();
    let mut votes = BTreeMap::new();
    for (target, dir) in [(fixed, -1), (moving, 1)] {
        let component = part(target)?;
        let symbol = view
            .symbols
            .resolved_symbol(component)
            .ok_or(SelectionLayoutError::NoMatchingPins)?;
        for pin in symbol.connectable_pins() {
            let inward = component.transform_point(inward_step(pin.side));
            if (if horizontal { inward.x } else { inward.y }) != dir {
                continue;
            }
            let at = component.pos + component.transform_point(symbol.effective_pin_offset(pin));
            if dir == -1 {
                rows.insert(pin.name.as_str(), i64::from(row(at)));
            } else if let Some(from) = rows.get(pin.name.as_str()) {
                let delta = *from - i64::from(row(at));
                if delta % moving.grid == 0 {
                    *votes.entry(delta).or_insert(0usize) += 1;
                }
            }
        }
    }
    let (shift, _) = votes
        .into_iter()
        .max_by_key(|(shift, n)| (*n, std::cmp::Reverse(shift.abs())))
        .ok_or(SelectionLayoutError::NoMatchingPins)?;
    let delta = if horizontal {
        checked_delta(*moving, 0, shift)?
    } else {
        checked_delta(*moving, shift, 0)?
    };
    if shift != 0 && !view.design.document.buses.is_empty() {
        let pins = view.symbols.terminal_points(part(moving)?);
        for bus in &view.design.document.buses {
            if require_active_sheet(&view.design, bus.id).is_ok()
                && pins
                    .iter()
                    .any(|at| bus.contains_point(*at) != bus.contains_point(*at + delta))
            {
                return Err(SelectionLayoutError::AttachedBus);
            }
        }
    }
    Ok(vec![(moving.object, delta)])
}

/// Whether `targets` are enough for `command`: two to align, three to
/// distribute.
fn require_enough<K>(
    targets: &[LayoutTarget<K>],
    command: SelectionLayoutCommand,
) -> Result<(), SelectionLayoutError> {
    let required = command.minimum_objects();
    if targets.len() < required {
        return Err(SelectionLayoutError::TooFewObjects {
            required,
            selected: targets.len(),
        });
    }
    Ok(())
}

fn has_incompatible_selection(selection: &Selection) -> bool {
    !selection.wires.is_empty()
        || !selection.wire_segments.is_empty()
        || !selection.wire_vertices.is_empty()
        || !selection.junctions.is_empty()
        || !selection.buses.is_empty()
        || !selection.bus_taps.is_empty()
        || !selection.net_labels.is_empty()
}

fn require_active_sheet(view: &DesignView<'_>, object_id: u64) -> Result<(), SelectionLayoutError> {
    if view.object_is_visible(object_id) {
        Ok(())
    } else {
        Err(SelectionLayoutError::OffActiveSheet)
    }
}

/// The move each of `targets` takes for `command`, for any canvas whose
/// objects have bounds: a schematic's parts and notes, or a symbol's pins,
/// shapes and labels.
///
/// Every move is a whole number of its target's `grid` steps, as a drag is,
/// so a part on the grid stays on it with its pins. A body need not be a
/// whole number of steps wide around its origin, so edges, centres and gaps
/// then line up to within one step rather than exactly. A part already on
/// the line, such as the outermost one an edge is aligned to, never moves.
pub fn layout_deltas<K: Copy + Ord>(
    targets: &[LayoutTarget<K>],
    command: SelectionLayoutCommand,
) -> Result<Vec<(K, Point)>, SelectionLayoutError> {
    require_enough(targets, command)?;
    match command {
        SelectionLayoutCommand::AlignMatchingPins => Err(SelectionLayoutError::PinPair),
        SelectionLayoutCommand::DistributeHorizontal => distribute(targets, true),
        SelectionLayoutCommand::DistributeVertical => distribute(targets, false),
        _ => align(targets, command),
    }
}

fn align<K: Copy>(
    targets: &[LayoutTarget<K>],
    command: SelectionLayoutCommand,
) -> Result<Vec<(K, Point)>, SelectionLayoutError> {
    let min_x = targets
        .iter()
        .map(|target| i64::from(target.min.x))
        .min()
        .expect("minimum selection cardinality validated");
    let max_x = targets
        .iter()
        .map(|target| i64::from(target.max.x))
        .max()
        .expect("minimum selection cardinality validated");
    let min_y = targets
        .iter()
        .map(|target| i64::from(target.min.y))
        .min()
        .expect("minimum selection cardinality validated");
    let max_y = targets
        .iter()
        .map(|target| i64::from(target.max.y))
        .max()
        .expect("minimum selection cardinality validated");
    let center_x = (min_x + max_x) / 2;
    let center_y = (min_y + max_y) / 2;

    targets
        .iter()
        .copied()
        .map(|target| {
            let (delta_x, delta_y) = match command {
                SelectionLayoutCommand::AlignLeft => (min_x - i64::from(target.min.x), 0),
                SelectionLayoutCommand::AlignCenter => (center_x - target.center_x(), 0),
                SelectionLayoutCommand::AlignRight => (max_x - i64::from(target.max.x), 0),
                SelectionLayoutCommand::AlignTop => (0, min_y - i64::from(target.min.y)),
                SelectionLayoutCommand::AlignMiddle => (0, center_y - target.center_y()),
                SelectionLayoutCommand::AlignBottom => (0, max_y - i64::from(target.max.y)),
                SelectionLayoutCommand::AlignMatchingPins
                | SelectionLayoutCommand::DistributeHorizontal
                | SelectionLayoutCommand::DistributeVertical => unreachable!(),
            };
            let grid = target.grid.max(1);
            Ok((
                target.object,
                checked_delta(target, on_grid(delta_x, grid), on_grid(delta_y, grid))?,
            ))
        })
        .collect()
}

fn distribute<K: Copy + Ord>(
    targets: &[LayoutTarget<K>],
    horizontal: bool,
) -> Result<Vec<(K, Point)>, SelectionLayoutError> {
    let mut sorted = targets.to_vec();
    sorted.sort_by_key(|target| {
        let primary = if horizontal {
            target.min.x
        } else {
            target.min.y
        };
        let secondary = if horizontal {
            target.min.y
        } else {
            target.min.x
        };
        (primary, secondary, target.object)
    });

    let first = sorted[0];
    let last = sorted[sorted.len() - 1];
    let total_size: i64 = sorted
        .iter()
        .map(|target| {
            if horizontal {
                target.width()
            } else {
                target.height()
            }
        })
        .sum();
    let span = if horizontal {
        i64::from(last.max.x) - i64::from(first.min.x)
    } else {
        i64::from(last.max.y) - i64::from(first.min.y)
    };
    let gap_numerator = span - total_size;
    let gap_count = i64::try_from(sorted.len() - 1).expect("selection length fits i64");
    let origin = if horizontal {
        i64::from(first.min.x)
    } else {
        i64::from(first.min.y)
    };
    let mut preceding_size = 0_i64;
    let mut result = Vec::with_capacity(sorted.len());

    for (index, target) in sorted.into_iter().enumerate() {
        let index = i64::try_from(index).expect("selection index fits i64");
        let desired_min = origin + preceding_size + rounded_ratio(gap_numerator * index, gap_count);
        let current_min = if horizontal {
            i64::from(target.min.x)
        } else {
            i64::from(target.min.y)
        };
        let (delta_x, delta_y) = if horizontal {
            (desired_min - current_min, 0)
        } else {
            (0, desired_min - current_min)
        };
        let grid = target.grid.max(1);
        result.push((
            target.object,
            checked_delta(target, on_grid(delta_x, grid), on_grid(delta_y, grid))?,
        ));
        preceding_size += if horizontal {
            target.width()
        } else {
            target.height()
        };
    }
    Ok(result)
}

fn rounded_ratio(numerator: i64, denominator: i64) -> i64 {
    debug_assert!(denominator > 0);
    if numerator >= 0 {
        (numerator + denominator / 2) / denominator
    } else {
        -((-numerator + denominator / 2) / denominator)
    }
}

/// `delta` to the nearest whole number of `grid` steps; a tie takes the
/// shorter move.
fn on_grid(delta: i64, grid: i64) -> i64 {
    let below = delta.div_euclid(grid) * grid;
    let above = below + grid;
    match (delta - below).cmp(&(above - delta)) {
        std::cmp::Ordering::Less => below,
        std::cmp::Ordering::Greater => above,
        std::cmp::Ordering::Equal if below.abs() <= above.abs() => below,
        std::cmp::Ordering::Equal => above,
    }
}

fn checked_delta<K>(
    target: LayoutTarget<K>,
    delta_x: i64,
    delta_y: i64,
) -> Result<Point, SelectionLayoutError> {
    let delta_x = i32::try_from(delta_x).map_err(|_| SelectionLayoutError::CoordinateOverflow)?;
    let delta_y = i32::try_from(delta_y).map_err(|_| SelectionLayoutError::CoordinateOverflow)?;
    for (value, delta) in [
        (target.min.x, delta_x),
        (target.max.x, delta_x),
        (target.min.y, delta_y),
        (target.max.y, delta_y),
    ] {
        value
            .checked_add(delta)
            .ok_or(SelectionLayoutError::CoordinateOverflow)?;
    }
    Ok(Point::new(delta_x, delta_y))
}
