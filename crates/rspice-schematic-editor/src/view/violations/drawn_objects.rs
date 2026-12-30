//! A drawing's objects by id and by the points they meet at, for placing its
//! findings and telling whether an edit reached one: a sheet with hundreds of
//! findings asks once for each, and each answer is a look-up rather than a
//! walk of the sheet.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use rspice_design::drc::DrcLocation;
use rspice_design::schematic::bus::{Bus, BusTap};
use rspice_design::schematic::component::Component;
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::net_label::NetLabel;
use rspice_design::schematic::wire::Wire;
use rspice_design_model::Point;
use rspice_design_model::design_management::{SheetCatalog, SheetId};

use super::{live_terminal_point, projected_point};

/// How an object of a drawing is found: by a walk of the drawing for one
/// question, in its [`DrawnObjects`] for many.
pub(super) trait Objects<'a> {
    fn part(&self, id: u64) -> Option<&'a Component>;
    fn wire(&self, id: u64) -> Option<&'a Wire>;
    fn bus(&self, id: u64) -> Option<&'a Bus>;
    fn tap(&self, id: u64) -> Option<&'a BusTap>;
    /// Every label of `name`, whatever its case, in the drawing's order.
    fn labels(&self, name: &str) -> Vec<&'a NetLabel>;
}

impl<'a> Objects<'a> for &'a SchematicDocument {
    fn part(&self, id: u64) -> Option<&'a Component> {
        self.components.iter().find(|part| part.id == id)
    }

    fn wire(&self, id: u64) -> Option<&'a Wire> {
        self.wires.iter().find(|wire| wire.id == id)
    }

    fn bus(&self, id: u64) -> Option<&'a Bus> {
        self.buses.iter().find(|bus| bus.id == id)
    }

    fn tap(&self, id: u64) -> Option<&'a BusTap> {
        self.bus_taps.iter().find(|tap| tap.id == id)
    }

    fn labels(&self, name: &str) -> Vec<&'a NetLabel> {
        let labels = self.net_labels.iter();
        labels
            .filter(|label| label.name.eq_ignore_ascii_case(name))
            .collect()
    }
}

/// What stands at one point of a drawing beside the wires through it.
#[derive(Default)]
struct Met<'a> {
    parts: Vec<u64>,
    junctions: Vec<u64>,
    taps: Vec<u64>,
    labels: Vec<&'a NetLabel>,
}

/// The objects of a drawing, gathered in one walk of it.
pub struct DrawnObjects<'a> {
    /// Tells the sheets of the drawing apart: a check lays them out side by
    /// side and the drawing draws each at its own place.
    sheets: Option<&'a SheetCatalog>,
    wires: &'a [Wire],
    parts_by_id: HashMap<u64, &'a Component>,
    wires_by_id: HashMap<u64, &'a Wire>,
    buses_by_id: HashMap<u64, &'a Bus>,
    taps_by_id: HashMap<u64, &'a BusTap>,
    taps_of_bus: HashMap<u64, Vec<&'a BusTap>>,
    labels_by_name: HashMap<String, Vec<&'a NetLabel>>,
    met: HashMap<Point, Met<'a>>,
    /// The places in `wires` of those with a level run, by its height, with
    /// an upright one, by its distance along, and of every other.
    level: HashMap<i32, Vec<usize>>,
    upright: HashMap<i32, Vec<usize>>,
    slanted: Vec<usize>,
}

impl<'a> Objects<'a> for DrawnObjects<'a> {
    fn part(&self, id: u64) -> Option<&'a Component> {
        self.parts_by_id.get(&id).copied()
    }

    fn wire(&self, id: u64) -> Option<&'a Wire> {
        self.wires_by_id.get(&id).copied()
    }

    fn bus(&self, id: u64) -> Option<&'a Bus> {
        self.buses_by_id.get(&id).copied()
    }

    fn tap(&self, id: u64) -> Option<&'a BusTap> {
        self.taps_by_id.get(&id).copied()
    }

    fn labels(&self, name: &str) -> Vec<&'a NetLabel> {
        self.labels_by_name
            .get(&name.to_ascii_lowercase())
            .cloned()
            .unwrap_or_default()
    }
}

impl<'a> DrawnObjects<'a> {
    #[must_use]
    pub fn new(document: &'a SchematicDocument, sheets: Option<&'a SheetCatalog>) -> Self {
        let mut met = HashMap::<Point, Met<'a>>::new();
        for part in &document.components {
            for (_, pin) in part.terminal_positions() {
                let parts = &mut met.entry(pin).or_default().parts;
                if parts.last() != Some(&part.id) {
                    parts.push(part.id);
                }
            }
        }
        for junction in &document.junctions {
            met.entry(junction.pos)
                .or_default()
                .junctions
                .push(junction.id);
        }
        let mut taps_of_bus = HashMap::<u64, Vec<&BusTap>>::new();
        for tap in &document.bus_taps {
            met.entry(tap.connection_point)
                .or_default()
                .taps
                .push(tap.id);
            taps_of_bus.entry(tap.bus_id).or_default().push(tap);
        }
        let mut labels_by_name = HashMap::<String, Vec<&NetLabel>>::new();
        for label in &document.net_labels {
            met.entry(label.pos).or_default().labels.push(label);
            let named = labels_by_name.entry(label.name.to_ascii_lowercase());
            named.or_default().push(label);
        }
        let (mut level, mut upright) = (HashMap::new(), HashMap::new());
        let mut slanted = Vec::new();
        for (at, wire) in document.wires.iter().enumerate() {
            let file = |held: &mut Vec<usize>| {
                if held.last() != Some(&at) {
                    held.push(at);
                }
            };
            if wire.points.len() < 2 {
                file(&mut slanted);
            }
            for run in wire.points.windows(2) {
                if run[0].y == run[1].y {
                    file(level.entry(run[0].y).or_default());
                } else if run[0].x == run[1].x {
                    file(upright.entry(run[0].x).or_default());
                } else {
                    file(&mut slanted);
                }
            }
        }
        Self {
            sheets,
            wires: &document.wires,
            parts_by_id: by_id(&document.components, |part| part.id),
            wires_by_id: by_id(&document.wires, |wire| wire.id),
            buses_by_id: by_id(&document.buses, |bus| bus.id),
            taps_by_id: by_id(&document.bus_taps, |tap| tap.id),
            taps_of_bus,
            labels_by_name,
            met,
            level,
            upright,
            slanted,
        }
    }

    /// The sheet the object is on; one no sheet claims is on the active
    /// one, as it is when a check lays the sheets out.
    fn sheet_of(&self, id: u64) -> Option<SheetId> {
        let sheets = self.sheets?;
        sheets
            .sheet_for_object(id)
            .or(sheets.active_sheet_id())
            .or_else(|| sheets.sheets().first().map(|sheet| sheet.id()))
    }

    /// The wires through `point`, in the drawing's order.
    pub(super) fn wires_through(&self, point: Point) -> Vec<&'a Wire> {
        let runs = [self.level.get(&point.y), self.upright.get(&point.x)];
        let mut places = runs
            .into_iter()
            .flatten()
            .chain([&self.slanted])
            .flatten()
            .copied()
            .filter(|place| self.wires[*place].contains_point(point))
            .collect::<Vec<_>>();
        places.sort_unstable();
        places.dedup();
        places.into_iter().map(|place| &self.wires[place]).collect()
    }

    /// A digest of the drawing where a finding sits: the parts, wires, labels,
    /// buses and pins its location names and whatever is joined to them there.
    ///
    /// Taken while a check is current and taken again after an edit, it tells a
    /// finding the edit did not touch, which keeps its marker as KiCad and
    /// Virtuoso keep markers until the next check, from one whose objects the
    /// edit moved, rewired, set, renamed or removed, which the edit may have
    /// fixed.
    #[must_use]
    pub fn site_fingerprint(&self, location: &DrcLocation) -> u64 {
        let mut site = Site {
            drawn: self,
            digest: Default::default(),
        };
        match location {
            DrcLocation::Component { id, .. } => site.part(*id),
            DrcLocation::Terminal {
                component_id,
                point,
                ..
            } => {
                site.part(*component_id);
                let point = live_terminal_point(self.sheets, *component_id, *point);
                site.joined_at(point, self.sheet_of(*component_id));
            }
            DrcLocation::Wire { id } => {
                let wire = self.wire(*id);
                wire.map(|wire| &wire.points).hash(&mut site.digest);
                for point in wire
                    .iter()
                    .flat_map(|wire| [wire.points.first(), wire.points.last()])
                    .flatten()
                {
                    site.joined_at(*point, self.sheet_of(*id));
                }
            }
            DrcLocation::Bus { id } => site.bus(*id),
            DrcLocation::BusTap { id } => site.tap(*id),
            // Every label of the name: a partner on another sheet, or a second
            // supply of the name, answers a finding on this one.
            DrcLocation::NetLabel { name } => {
                for label in self.labels(name) {
                    (label.id, &label.name, label.pos).hash(&mut site.digest);
                    site.words(format_args!("{:?}", label.kind));
                    site.joined_at(label.pos, self.sheet_of(label.id));
                }
            }
            DrcLocation::Point { x, y } => {
                if let Some(placed) = projected_point(self.sheets, Point::new(*x as i32, *y as i32))
                {
                    site.joined_at(placed.point, placed.sheet);
                }
            }
            // Nothing of this drawing marks the rest on the canvas.
            DrcLocation::InsideInstance { .. }
            | DrcLocation::Node { .. }
            | DrcLocation::Global
            | DrcLocation::CellView { .. }
            | DrcLocation::SymbolPin { .. } => {}
        }
        site.digest.finish()
    }
}

/// `objects` by the id `id` reads, the first of each.
fn by_id<T>(objects: &[T], id: impl Fn(&T) -> u64) -> HashMap<u64, &T> {
    let mut found = HashMap::with_capacity(objects.len());
    for object in objects {
        found.entry(id(object)).or_insert(object);
    }
    found
}

/// The digest of one finding's site, as it is taken.
struct Site<'d, 'a> {
    drawn: &'d DrawnObjects<'a>,
    digest: std::collections::hash_map::DefaultHasher,
}

impl Site<'_, '_> {
    /// Digest what a value reads as, for one that has no digest of its own.
    fn words(&mut self, words: std::fmt::Arguments<'_>) {
        words.to_string().hash(&mut self.digest);
    }

    /// Everything a part is set to and where its pins stand; not where its
    /// name and value are lettered, which settles no finding.
    fn part(&mut self, id: u64) {
        let Some(part) = self.drawn.part(id) else {
            return;
        };
        let pins = part.terminal_positions();
        (&part.name, &part.value, &part.params).hash(&mut self.digest);
        (&part.symbol_variant, &pins).hash(&mut self.digest);
        part.is_excluded_from_simulation().hash(&mut self.digest);
        self.words(format_args!(
            "{:?} {:?} {:?} {:?}",
            part.kind, part.multiplicity, part.follows, part.library_cell
        ));
        for (pin, _) in &pins {
            (part.is_no_connect(pin), part.pin_net(pin)).hash(&mut self.digest);
        }
    }

    /// A bus: its run, the signals it declares, and its taps.
    fn bus(&mut self, id: u64) {
        let bus = self.drawn.bus(id);
        bus.map(|bus| (&bus.points, &bus.declaration))
            .hash(&mut self.digest);
        for tap in self.drawn.taps_of_bus.get(&id).into_iter().flatten() {
            (tap.id, &tap.slice, tap.bus_point).hash(&mut self.digest);
        }
    }

    /// A bus tap: what it takes off which bus, and what its end meets.
    fn tap(&mut self, id: u64) {
        let Some(tap) = self.drawn.tap(id) else {
            return;
        };
        (tap.id, &tap.slice, tap.bus_point).hash(&mut self.digest);
        let bus = self.drawn.bus(tap.bus_id);
        bus.map(|bus| (bus.id, &bus.points, &bus.declaration))
            .hash(&mut self.digest);
        self.joined_at(tap.connection_point, self.drawn.sheet_of(id));
    }

    /// What meets at `point` of `sheet`: the wires through it, the pins on
    /// it, its junctions, labels and bus taps.
    fn joined_at(&mut self, point: Point, sheet: Option<SheetId>) {
        point.hash(&mut self.digest);
        let wires = self.drawn.wires_through(point);
        let met = self.drawn.met.get(&point);
        let met_ids = met.map(|met| [&met.parts, &met.junctions, &met.taps]);
        let ids = wires.iter().map(|wire| wire.id);
        for id in ids.chain(met_ids.into_iter().flatten().flatten().copied()) {
            if self.drawn.sheet_of(id) == sheet {
                id.hash(&mut self.digest);
            }
        }
        for label in met.into_iter().flat_map(|met| &met.labels) {
            if self.drawn.sheet_of(label.id) == sheet {
                (label.id, &label.name).hash(&mut self.digest);
            }
        }
    }
}
