//! The sheets of a design, each with the places it is used, and what every
//! net and part is called in full.

use std::collections::{BTreeMap, HashMap, HashSet};

use rspice_app_state::workbench::app_state::model::Model;
use rspice_design::connectivity::summary::{DesignNet, NetClass, projection_nets};
use rspice_design::hierarchy::HierarchySource;
use rspice_design::library::ViewType;
use rspice_design::projection::DesignProjection;
use rspice_design::schematic::owned::Schematic;
use rspice_design::schematic::value_label::component_value_label;
use rspice_design_model::cell_view::CellViewRef;
use rspice_design_model::design_management::SheetId;
use rspice_vocabulary::hierarchy_path::{InstancePath, written_instance_name};
use std::borrow::Cow;
use std::sync::Arc;

/// The name of the reference node.
const GROUND: &str = "0";

/// One drawing of the design and every place it is used.
pub(crate) struct Master {
    pub reference: CellViewRef,
    pub depth: usize,
    pub copies: Vec<rspice_publication::format::Copy>,
    pub nets: Arc<Vec<DesignNet>>,
    /// The drawing each block of this one opens, by the block's id.
    pub opens: HashMap<u64, String>,
}

/// One page of a drawing. Most drawings have one.
pub(crate) struct SheetPage {
    /// The [`Master`] it is a page of.
    pub master: usize,
    pub page: Option<SheetId>,
    pub name: String,
}

/// The design as a page shows it: its sheets, top first and depth first.
#[derive(Default)]
pub(crate) struct Circuit {
    pub masters: Vec<Master>,
    pub sheets: Vec<SheetPage>,
    /// What a net is called on the page, by what the simulator calls it.
    nets: HashMap<String, String>,
    /// The parts in the order of the sheets.
    parts: Vec<Part>,
    /// A place in `parts`, by what the simulator calls it.
    by_engine: HashMap<String, usize>,
}

/// One part of the circuit where it is used.
pub(crate) struct Part {
    /// Its full name.
    pub name: String,
    /// Its value or model.
    pub value: String,
    /// The full names of the nets it connects to, by its pins' order.
    pub nets: Vec<String>,
}

impl Circuit {
    /// Reads the design that the open simulation plan runs.
    pub fn read(model: &Model) -> Self {
        let mut circuit = Self::default();
        let Ok(projection) = model.plan_inspect_design_projection() else {
            return circuit;
        };
        let libraries = model.library_manager.catalog();
        let globals = HierarchySource::from_design_projection(libraries, &projection)
            .global_net_names()
            .into_iter()
            .map(|name| name.to_ascii_lowercase())
            .collect();
        Walk {
            model,
            projection: &projection,
            globals,
            seen: HashMap::new(),
            circuit: &mut circuit,
        }
        .visit(projection.root(), Place::top(projection.root()));
        for (index, master) in circuit.masters.iter().enumerate() {
            let design = &model.workspace.content.design_management;
            let pages = design
                .sheet_catalog(&master.reference.key())
                .map(|catalog| catalog.sheets())
                .unwrap_or_default();
            let cell = &master.reference.cell;
            if pages.is_empty() {
                circuit.sheets.push(SheetPage {
                    master: index,
                    page: None,
                    name: cell.clone(),
                });
            }
            for page in pages {
                circuit.sheets.push(SheetPage {
                    master: index,
                    page: Some(page.id()),
                    name: match pages.len() {
                        1 => cell.clone(),
                        _ => page.name().to_owned(),
                    },
                });
            }
        }
        circuit.tell_sheets_apart();
        circuit
    }

    /// Sheets of one name are different drawings, so each says the block that
    /// opens it: "filter (XF1)".
    fn tell_sheets_apart(&mut self) {
        let mut seen = HashMap::<String, usize>::new();
        for sheet in &self.sheets {
            *seen.entry(sheet.name.to_ascii_lowercase()).or_default() += 1;
        }
        for sheet in &mut self.sheets {
            let path = self.masters[sheet.master]
                .copies
                .first()
                .map_or("", |copy| copy.path.trim_end_matches('.'));
            if seen[&sheet.name.to_ascii_lowercase()] > 1 && !path.is_empty() {
                sheet.name = format!("{} ({path})", sheet.name);
            }
        }
    }

    /// What the page calls the net that the simulator calls `engine`.
    pub fn net(&self, engine: &str) -> Option<&str> {
        self.nets
            .get(&engine.to_ascii_lowercase())
            .map(String::as_str)
    }

    /// The place in [`Self::parts`] of what the simulator calls `engine`.
    pub fn part_index(&self, engine: &str) -> Option<usize> {
        self.by_engine.get(&engine.to_ascii_lowercase()).copied()
    }

    /// The part that the simulator calls `engine`.
    pub fn part(&self, engine: &str) -> Option<&Part> {
        self.part_index(engine).map(|index| &self.parts[index])
    }

    pub fn parts(&self) -> &[Part] {
        &self.parts
    }

    /// The first page of the drawing `key` names.
    pub fn first_page(&self, key: &str) -> Option<usize> {
        self.sheets.iter().position(|sheet| {
            self.masters[sheet.master]
                .reference
                .key()
                .eq_ignore_ascii_case(key)
        })
    }
}

/// The drawing of `reference` as the author sees it: the open editor's, the
/// project's, or the library's.
pub(crate) fn drawing_of<'a>(
    model: &'a Model,
    reference: &CellViewRef,
) -> Option<Cow<'a, Schematic>> {
    let content = &model.workspace.content;
    let key = reference.key();
    if key.eq_ignore_ascii_case(&content.active_view.key()) {
        return Some(Cow::Borrowed(model.schematic.editor_ref().design));
    }
    if let Some(schematic) = content.schematic_buffers.get(&key) {
        return Some(Cow::Borrowed(schematic));
    }
    let projection = model.plan_inspect_design_projection().ok()?;
    let (_, projected) = projection
        .schematic_buffers()
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(&key))?;
    Some(Cow::Owned(Schematic::from_document(
        projected.document().clone(),
    )))
}

/// Where the walk stands.
struct Place {
    path: InstancePath,
    /// The name of the block, or of the drawing at the top.
    name: String,
    /// `X2.X1.`
    prefix: String,
    /// The full names of the nets its ports connect to, by port.
    ports: HashMap<String, String>,
}

impl Place {
    fn top(root: &CellViewRef) -> Self {
        Self {
            path: InstancePath::root(),
            name: root.cell.clone(),
            prefix: String::new(),
            ports: HashMap::new(),
        }
    }
}

struct Walk<'a> {
    model: &'a Model,
    projection: &'a DesignProjection,
    globals: HashSet<String>,
    seen: HashMap<String, usize>,
    circuit: &'a mut Circuit,
}

impl Walk<'_> {
    fn visit(&mut self, reference: &CellViewRef, place: Place) {
        let key = reference.key();
        let folded = key.to_ascii_lowercase();
        let Some((_, drawing)) = self
            .projection
            .schematic_buffers()
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(&key))
        else {
            return;
        };
        let index = match self.seen.get(&folded) {
            Some(index) => *index,
            None => {
                self.circuit.masters.push(Master {
                    reference: reference.clone(),
                    depth: place.path.depth(),
                    copies: Vec::new(),
                    nets: projection_nets(
                        self.model.library_manager.catalog(),
                        self.projection,
                        &key,
                    ),
                    opens: HashMap::new(),
                });
                let index = self.circuit.masters.len() - 1;
                self.seen.insert(folded, index);
                index
            }
        };
        let nets = Arc::clone(&self.circuit.masters[index].nets);
        let mut elsewhere = BTreeMap::new();
        // The full name of each net, by the terminal of a part it meets.
        let mut at_pin = HashMap::<u64, Vec<(&str, String)>>::new();
        for net in nets.iter() {
            let folded = net.name.to_ascii_lowercase();
            let full = if net.class == NetClass::Ground {
                GROUND.to_owned()
            } else if self.globals.contains(&folded) {
                net.name.clone()
            } else if let Some(outside) = place.ports.get(&folded).filter(|_| net.port.is_some()) {
                outside.clone()
            } else {
                format!("{}{}", place.prefix, net.name)
            };
            if full != format!("{}{}", place.prefix, net.name) {
                elsewhere.insert(net.name.clone(), full.clone());
            }
            if let Ok(engine) = place.path.engine_name_for(&net.name) {
                self.circuit
                    .nets
                    .insert(engine.to_ascii_lowercase(), full.clone());
            }
            self.circuit
                .nets
                .entry(full.to_ascii_lowercase())
                .or_insert_with(|| full.clone());
            for terminal in &net.terminals {
                at_pin
                    .entry(terminal.component_id)
                    .or_default()
                    .push((&terminal.pin, full.clone()));
            }
        }
        self.circuit.masters[index]
            .copies
            .push(rspice_publication::format::Copy {
                name: place.name,
                path: place.prefix.clone(),
                nets: elsewhere,
            });

        for component in &drawing.document().components {
            let part = self.circuit.parts.len();
            // They were found net by net, and a voltage across a part has its
            // sign from the order of the pins.
            if let Some(met) = at_pin.get_mut(&component.id) {
                let pins = component.named_terminal_positions(None);
                met.sort_by_key(|(met, _)| {
                    let mut pins = pins.iter();
                    pins.position(|(pin, _)| pin.eq_ignore_ascii_case(met))
                        .unwrap_or(usize::MAX)
                });
            }
            self.circuit.parts.push(Part {
                name: format!("{}{}", place.prefix, component.name),
                value: component_value_label(component).trim().to_owned(),
                nets: at_pin
                    .get(&component.id)
                    .into_iter()
                    .flatten()
                    .map(|(_, net)| net.clone())
                    .collect(),
            });
            for spelling in [&component.name, &component.engine_element_name()] {
                if let Ok(engine) = place.path.engine_name_for(spelling) {
                    self.circuit
                        .by_engine
                        .insert(engine.to_ascii_lowercase(), part);
                }
            }
            let Ok(path) = place.path.child(&component.name) else {
                continue;
            };
            let Some(below) = self
                .projection
                .plan()
                .binding(&path)
                .filter(|binding| {
                    matches!(
                        binding.resolved_view_type(),
                        ViewType::Schematic | ViewType::Testbench
                    )
                })
                .map(|binding| binding.resolved_reference().clone())
            else {
                continue;
            };
            self.circuit.masters[index]
                .opens
                .insert(component.id, below.key());
            let ports = at_pin
                .get(&component.id)
                .into_iter()
                .flatten()
                .map(|(pin, full)| (pin.to_ascii_lowercase(), full.clone()))
                .collect();
            self.visit(
                &below,
                Place {
                    path,
                    name: component.name.clone(),
                    prefix: format!(
                        "{}{}.",
                        place.prefix,
                        written_instance_name("X", &component.name)
                    ),
                    ports,
                },
            );
        }
    }
}
