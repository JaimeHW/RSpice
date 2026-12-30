//! The objects a search finds in the whole design, as the Navigator lists
//! them and Enter steps through them: parts, nets, ports, sheets, and the
//! text drawn on the sheets.
//!
//! An object is one row however many of its texts match. While the Replace
//! row is open each text Replace could change is a row of its own, so that it
//! can be ticked.
//!
//! The parts, labels and notes come from the hits of the search itself. The
//! nets the design names without a label, the sheets, and the sources known
//! by the type of their waveform are found here.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rspice_design::connectivity::summary::{DesignNet, projection_nets};
use rspice_design::connectivity::{deck_bit_name, display_bit_name};
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::find_replace::{FindField, FindMatch, FindQuery};
use rspice_vocabulary::natural_order::natural_cmp;

use super::{DocumentMatches, HitKey, ShownHits, document_for, replaceable};
use crate::state::workspace::DesignProjection;
use crate::state::{CellViewRef, Component, ComponentType, InstancePath, SheetId};
use crate::workbench::app_state::Model;

/// The band a found object stands under, in the order the bands are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FoundGroup {
    Parts,
    Nets,
    Ports,
    Sheets,
    Text,
}

impl FoundGroup {
    pub const ALL: [Self; 5] = [
        Self::Parts,
        Self::Nets,
        Self::Ports,
        Self::Sheets,
        Self::Text,
    ];

    pub const fn title(self) -> &'static str {
        match self {
            Self::Parts => "Parts",
            Self::Nets => "Nets",
            Self::Ports => "Ports",
            Self::Sheets => "Sheets",
            Self::Text => "Text",
        }
    }
}

/// What a row of the results stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// A part or a port, by its place among the drawing's components and its
    /// id, with the text of it that matched, if one did.
    Part {
        place: usize,
        id: u64,
        hit: Option<usize>,
    },
    /// A net of the design, by its place among the drawing's nets.
    Net(usize),
    /// A label, bus or note, or one text of a part to replace, by its place
    /// among the drawing's hits.
    Text(usize),
    Sheet(SheetId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundRow {
    pub group: FoundGroup,
    /// The drawing it is on, by its place in [`FoundObjects::drawings`].
    pub drawing: usize,
    pub found: Found,
}

/// One drawing the search found something in.
#[derive(Debug, Clone)]
pub struct FoundIn {
    pub reference: CellViewRef,
    pub key: String,
    /// Where the design places the cell first, which a row of it opens.
    pub occurrence: InstancePath,
    /// Its hits, by their place among the search's drawings with hits.
    hits: Option<usize>,
    pub nets: Arc<Vec<DesignNet>>,
}

/// One row, across searches of the same text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FoundKey {
    Text(HitKey),
    Part(String, u64),
    Net(String, String),
    Sheet(SheetId),
}

/// Everything a search found, in the order it is listed.
#[derive(Debug, Clone)]
pub struct FoundObjects {
    pub hits: ShownHits,
    pub drawings: Vec<FoundIn>,
    pub rows: Vec<FoundRow>,
}

impl FoundObjects {
    /// The hits of the drawing at `drawing`.
    pub fn texts(&self, drawing: usize) -> Option<&DocumentMatches> {
        let at = self.drawings.get(drawing)?.hits?;
        self.hits.as_ref().as_ref().ok()?.get(at)
    }

    /// The text `row` stands for, with the drawing it is on.
    pub fn text(&self, row: &FoundRow) -> Option<(&DocumentMatches, &FindMatch)> {
        let hit = match row.found {
            Found::Text(hit) => hit,
            Found::Part { hit, .. } => hit?,
            Found::Net(_) | Found::Sheet(_) => return None,
        };
        let texts = self.texts(row.drawing)?;
        Some((texts, texts.matches.get(hit)?))
    }

    pub fn key(&self, index: usize) -> Option<FoundKey> {
        let row = self.rows.get(index)?;
        if let Some((texts, hit)) = self.text(row) {
            return Some(FoundKey::Text(texts.hit_key(hit)));
        }
        let drawing = &self.drawings[row.drawing];
        Some(match &row.found {
            Found::Net(net) => {
                let name = drawing.nets.get(*net)?.name.clone();
                FoundKey::Net(drawing.key.clone(), name)
            }
            Found::Sheet(sheet) => FoundKey::Sheet(*sheet),
            Found::Part { id, .. } => FoundKey::Part(drawing.key.clone(), *id),
            Found::Text(_) => return None,
        })
    }

    /// Where the row `key` names stands now.
    pub fn position(&self, key: &FoundKey) -> Option<usize> {
        (0..self.rows.len()).find(|index| self.key(*index).as_ref() == Some(key))
    }

    /// The rows of `group`, as a range of [`Self::rows`].
    pub fn group(&self, group: FoundGroup) -> std::ops::Range<usize> {
        let start = self.rows.partition_point(|row| row.group < group);
        let end = self.rows.partition_point(|row| row.group <= group);
        start..end
    }
}

/// Group what `query` found in `drawings`, the drawings the search read.
pub(super) fn found_objects(
    model: &Model,
    projection: Option<&DesignProjection>,
    query: Option<&FindQuery>,
    drawings: Vec<(CellViewRef, InstancePath)>,
    found: ShownHits,
    replacing: bool,
) -> FoundObjects {
    let mut listed = FoundObjects {
        hits: found,
        drawings: Vec::new(),
        rows: Vec::new(),
    };
    let Some(query) = query else {
        return listed;
    };
    let matches = Arc::clone(&listed.hits);
    let Ok(matches) = matches.as_ref() else {
        return listed;
    };
    for (reference, occurrence) in drawings {
        let Some(document) = document_for(model, &reference) else {
            continue;
        };
        let key = reference.key();
        let hits = matches.iter().position(|texts| texts.key == key);
        let nets = projection.map_or_else(Arc::default, |projection| {
            projection_nets(model.library_manager.catalog(), projection, &key)
        });
        let mut rows = Rows {
            document,
            texts: hits.map(|at| &matches[at]),
            replacing,
            rows: Vec::new(),
        };
        rows.parts(model, query);
        rows.nets(query, &nets);
        rows.sheets(model, query, &key);
        if rows.rows.is_empty() {
            continue;
        }
        let drawing = listed.drawings.len();
        rows.rows
            .sort_by(|a, b| (a.group.cmp(&b.group)).then_with(|| natural_cmp(&a.name, &b.name)));
        listed
            .rows
            .extend(rows.rows.into_iter().map(|row| FoundRow {
                group: row.group,
                drawing,
                found: row.found,
            }));
        listed.drawings.push(FoundIn {
            reference,
            key,
            occurrence,
            hits,
            nets,
        });
    }
    // Drawing by drawing within a group, as the design places them.
    listed.rows.sort_by_key(|row| (row.group, row.drawing));
    listed
}

/// The rows of one drawing as they are found, each with the name it is
/// ordered by.
struct Rows<'a> {
    document: &'a SchematicDocument,
    texts: Option<&'a DocumentMatches>,
    replacing: bool,
    rows: Vec<NamedRow>,
}

struct NamedRow {
    group: FoundGroup,
    name: String,
    found: Found,
}

fn group_of(component: &Component) -> FoundGroup {
    match component.kind {
        ComponentType::Port | ComponentType::RfPort => FoundGroup::Ports,
        _ => FoundGroup::Parts,
    }
}

impl Rows<'_> {
    fn push(&mut self, group: FoundGroup, name: &str, found: Found) {
        self.rows.push(NamedRow {
            group,
            name: name.to_owned(),
            found,
        });
    }

    /// The parts, ports and notes whose texts match, and the sources whose
    /// type or stimulus does.
    fn parts(&mut self, model: &Model, query: &FindQuery) {
        let mut hit_parts = HashMap::new();
        let matches = self.texts.map_or(&[][..], |texts| &texts.matches);
        for (at, hit) in matches.iter().enumerate() {
            match hit.field {
                FindField::Note => self.push(FoundGroup::Text, &hit.before, Found::Text(at)),
                FindField::NetLabel | FindField::Bus => {}
                _ => {
                    hit_parts
                        .entry(hit.object_id)
                        .or_insert_with(Vec::new)
                        .push(at);
                }
            }
        }
        for (place, component) in self.document.components.iter().enumerate() {
            let (group, id) = (group_of(component), component.id);
            match hit_parts.get(&component.id) {
                Some(hits) if self.replacing => {
                    for at in hits {
                        self.push(group, component.reader_name(), Found::Text(*at));
                    }
                }
                Some(hits) => {
                    let hit = hits.first().copied();
                    self.push(
                        group,
                        component.reader_name(),
                        Found::Part { place, id, hit },
                    );
                }
                None if source_answers(model, component, query) => {
                    let found = Found::Part {
                        place,
                        id,
                        hit: None,
                    };
                    self.push(group, component.reader_name(), found);
                }
                None => {}
            }
        }
    }

    /// The nets whose names match, whether a label gave the name or the
    /// design did, then each label and bus that is none of them. The bits of
    /// a bus are listed only where the bus itself was not found.
    fn nets(&mut self, query: &FindQuery, nets: &[DesignNet]) {
        let matches = self.texts.map_or(&[][..], |texts| &texts.matches);
        let buses = matches
            .iter()
            .filter(|hit| hit.field == FindField::Bus)
            .map(|hit| hit.object_id)
            .collect::<HashSet<_>>();
        let mut listed = HashSet::new();
        let mut notations = HashMap::new();
        for bus in &self.document.buses {
            let Some(declaration) = &bus.declaration else {
                continue;
            };
            for member in declaration.members() {
                let bit = deck_bit_name(&declaration.name, member.index).to_ascii_lowercase();
                if buses.contains(&bus.id) {
                    listed.insert(bit.clone());
                }
                notations.insert(bit, declaration.notation);
            }
        }
        for (at, net) in nets.iter().enumerate() {
            let folded = net.name.to_ascii_lowercase();
            // While replacing, a net is told by the labels that name it.
            if self.replacing || listed.contains(&folded) {
                continue;
            }
            let shown = notations
                .get(&folded)
                .and_then(|notation| display_bit_name(&net.name, *notation));
            let shown = shown.as_deref().unwrap_or(&net.name);
            if query.finds(&net.name) || query.finds(shown) {
                self.push(FoundGroup::Nets, shown, Found::Net(at));
                listed.insert(shown.to_ascii_lowercase());
                listed.insert(folded);
            }
        }
        for (at, hit) in matches.iter().enumerate() {
            let named = hit.before.to_ascii_lowercase();
            let listed = match hit.field {
                // A bus drawn as several lines is one bus.
                FindField::Bus => listed.insert(format!("bus {named}")),
                FindField::NetLabel => self.replacing || listed.insert(named),
                _ => false,
            };
            if listed {
                self.push(FoundGroup::Nets, &hit.before, Found::Text(at));
            }
        }
    }

    /// The sheets of a drawing of several whose names match.
    fn sheets(&mut self, model: &Model, query: &FindQuery, key: &str) {
        let catalog = model
            .workspace
            .content
            .design_management
            .sheet_catalog(key)
            .filter(|catalog| catalog.sheets().len() > 1);
        for sheet in catalog.into_iter().flat_map(|catalog| catalog.sheets()) {
            if query.finds(sheet.name()) {
                self.push(FoundGroup::Sheets, sheet.name(), Found::Sheet(sheet.id()));
            }
        }
    }
}

/// Whether `query` finds a source by the plain name of its type, by the
/// keyword its netlist line spells that with, or by the stimulus it follows.
fn source_answers(model: &Model, component: &Component, query: &FindQuery) -> bool {
    use crate::simulation::placed_sources::source_words;
    source_words(component, &model.workspace.content.stimulus_library)
        .into_iter()
        .any(|word| query.finds(&word))
}

/// Whether Replace can change the text `row` stands for.
pub fn replaceable_row(found: &FoundObjects, row: &FoundRow) -> bool {
    found
        .text(row)
        .is_some_and(|(texts, hit)| replaceable(texts, hit))
}
