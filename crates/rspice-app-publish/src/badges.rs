//! Values written on the schematic, each where the canvas writes it.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use rspice_app_state::workbench::app_state::model::Model;
use rspice_design::schematic::component_display::SchematicParameterLabelVisibility;
use rspice_design::schematic::owned::Schematic;
use rspice_design::symbol_resolver::SymbolResolver;
use rspice_publication::format::{Align, CircuitNote};
use rspice_schematic_editor::view::design_view::{DesignView, object_is_on_active_sheet};
use rspice_schematic_editor::view::scene::{
    BadgeSubject, LabelsInPlace, OperatingPointCanvasAnnotation, standing_badges,
};
use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;

use crate::circuit::{Circuit, Master, drawing_of};
use crate::drawing::{ConnectorReferences, Scale};

/// The sheets that are on the page.
pub(crate) struct Sheets<'a> {
    pub model: &'a Model,
    pub labels: SchematicParameterLabelVisibility,
    pub circuit: &'a Circuit,
    /// For each sheet of the circuit, its place on the page and its scale.
    pub placed: Vec<Option<(u32, Scale)>>,
    /// For each sheet of the circuit, what its off-sheet connectors letter.
    pub references: Arc<[ConnectorReferences]>,
}

/// What is written on the schematic, by the full names of nets and parts.
#[derive(Default)]
pub(crate) struct Notes {
    pub nets: HashMap<String, String>,
    pub parts: HashMap<String, String>,
}

/// A text for each copy of a sheet that has one, and what it is about.
struct Subject {
    annotation: OperatingPointCanvasAnnotation,
    /// The net's name, where its label is on the sheet.
    label: Option<String>,
    by_copy: Vec<Option<String>>,
}

impl Sheets<'_> {
    pub fn write(&self, notes: &Notes) -> Vec<CircuitNote> {
        let mut written = Vec::new();
        for (index, placed) in self.placed.iter().enumerate() {
            if let Some((sheet, scale)) = placed {
                self.write_sheet(index, *sheet, *scale, notes, &mut written);
            }
        }
        written
    }

    fn write_sheet(
        &self,
        index: usize,
        sheet: u32,
        scale: Scale,
        notes: &Notes,
        written: &mut Vec<CircuitNote>,
    ) -> Option<()> {
        let page = &self.circuit.sheets[index];
        let master = &self.circuit.masters[page.master];
        let content = &self.model.workspace.content;
        let authored = drawing_of(self.model, &master.reference)?;
        let schematic = content.stimulus_library.lettered(&authored);
        let document = schematic.document();
        let mut catalog = content
            .design_management
            .sheet_catalog(&master.reference.key())
            .cloned();
        if let (Some(catalog), Some(page)) = (&mut catalog, page.page) {
            catalog.set_active(page).ok()?;
        }
        let catalog = page.page.and(catalog.as_ref());
        let shown = |id: u64| object_is_on_active_sheet(catalog, id);

        let view = DesignView {
            document,
            canvas_cache: None,
            sheet_catalog: catalog,
            parameter_labels: self.labels,
        };
        let labels = LabelsInPlace::new(&view);

        let mut subjects = Vec::new();
        for net in master.nets.iter() {
            let by_copy = texts(master, |copy| {
                let full = match copy.nets.get(&net.name) {
                    Some(full) => full.clone(),
                    None => format!("{}{}", copy.path, net.name),
                };
                notes.nets.get(&full).cloned()
            });
            let Some(by_copy) = by_copy else { continue };
            let wires = net.wire_ids.iter().copied().filter(|id| shown(*id));
            let wires = wires.collect::<BTreeSet<u64>>();
            let wires = wires.into_iter().collect::<Vec<_>>();
            let points = document
                .wires
                .iter()
                .filter(|wire| wires.contains(&wire.id))
                .flat_map(|wire| wire.points.iter().copied())
                .chain(document.components.iter().flat_map(|component| {
                    let meets = |pin: &str| {
                        net.terminals.iter().any(|terminal| {
                            terminal.component_id == component.id && terminal.pin == pin
                        })
                    };
                    component
                        .terminal_positions()
                        .into_iter()
                        .filter(|(pin, _)| shown(component.id) && meets(pin))
                        .map(|(_, at)| at)
                        .collect::<Vec<_>>()
                }))
                .collect::<Vec<_>>();
            let Some(anchor) = points
                .iter()
                .copied()
                .min_by_key(|point| (point.y, point.x))
            else {
                continue;
            };
            let label = labels.naming(&net.name, &points, &wires);
            subjects.push(Subject {
                annotation: OperatingPointCanvasAnnotation {
                    subject: BadgeSubject::Net {
                        anchor,
                        label: label.map(|label| label.id),
                        wires,
                    },
                    lines: vec![String::new()],
                    class: if label.is_some() { 1 } else { 3 },
                    key: net.name.to_ascii_lowercase(),
                    selected_current: false,
                },
                label: label.map(|label| label.name.clone()),
                by_copy,
            });
        }
        for component in document.components.iter().filter(|part| shown(part.id)) {
            let by_copy = texts(master, |copy| {
                notes
                    .parts
                    .get(&format!("{}{}", copy.path, component.name))
                    .cloned()
            });
            let Some(by_copy) = by_copy else { continue };
            subjects.push(Subject {
                annotation: OperatingPointCanvasAnnotation {
                    subject: BadgeSubject::Device {
                        component: component.id,
                    },
                    lines: vec![String::new()],
                    class: 0,
                    key: component.name.to_ascii_lowercase(),
                    selected_current: false,
                },
                label: None,
                by_copy,
            });
        }
        if subjects.is_empty() {
            return None;
        }

        let resolver = SymbolResolver::<Schematic>::new(
            self.model.library_manager.catalog(),
            &content.schematic_buffers,
        );
        let symbols = SchematicSymbolContext::new(document, None, &resolver, 0);
        // Every copy has the same place for a value, so it is made wide
        // enough for the longest.
        let letters: Vec<(usize, Option<usize>)> = subjects
            .iter()
            .map(|subject| {
                let longest = subject
                    .by_copy
                    .iter()
                    .flatten()
                    .map(|text| text.chars().count());
                let longest = longest.max().unwrap_or(0);
                let named = subject.label.as_ref();
                (
                    longest,
                    named.map(|name| name.chars().count() + 1 + longest),
                )
            })
            .collect();
        let annotations: Vec<_> = subjects
            .iter()
            .map(|subject| subject.annotation.clone())
            .collect();
        let references = &self.references[index];
        for badge in standing_badges(&view, &symbols, &annotations, &letters, references) {
            let subject = &subjects[badge.index];
            for (copy, text) in master.copies.iter().zip(&subject.by_copy) {
                let Some(text) = text else { continue };
                written.push(CircuitNote {
                    sheet,
                    path: copy.path.clone(),
                    at: scale.world(f64::from(badge.at.x), f64::from(badge.at.y)),
                    align: Align::Start,
                    text: match subject.label.as_ref().filter(|_| badge.names_net) {
                        Some(name) => format!("{name} {text}"),
                        None => text.clone(),
                    },
                });
            }
        }
        Some(())
    }
}

/// The text of each copy, or `None` when no copy has one.
fn texts(
    master: &Master,
    text: impl Fn(&rspice_publication::format::Copy) -> Option<String>,
) -> Option<Vec<Option<String>>> {
    let texts: Vec<_> = master.copies.iter().map(text).collect();
    texts.iter().any(Option::is_some).then_some(texts)
}
