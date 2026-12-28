//! Edits that redraw parts where they stand, over the whole model: a changed
//! setting, and a cell whose symbol changed under its placed instances.

use super::Model;
use crate::state::{
    Component, SchematicState, SheetDocuments, SheetId, SheetMembership, UnfollowedWiring,
};
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::find_replace::Replacement;
use rspice_design::schematic::history::SchematicSnapshot;
use rspice_design::schematic::kept_nets::NetChange;
use rspice_design::schematic::moved_pins::MovedPins;
use rspice_design::schematic::owned::{SheetRoom, moved_to_keep_nets};
use rspice_design::schematic::redrawn_pins::redrawn_parts;
use rspice_design::symbol_resolver::SymbolResolver;
use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;
use std::collections::{BTreeMap, BTreeSet};

/// New parts for a drawing, with what is needed to carry the wiring of the
/// ones they redraw.
pub(crate) struct ComponentReplacement {
    components: Vec<Component>,
    redraw: Option<Redraw>,
}

struct Redraw {
    stood: SchematicSnapshot,
    moved: MovedPins,
    sheets: SheetMembership,
    rooms: BTreeMap<Option<SheetId>, SheetRoom>,
    symbols: SchematicSymbolContext,
}

impl ComponentReplacement {
    /// Make these the parts of `drawing`, the wiring following each pin
    /// they move. A part whose pins would join two nets or part one where it
    /// stands is set down near there; returns the names of those. Refused
    /// when no place keeps the nets.
    pub(crate) fn apply(self, drawing: &mut SchematicState) -> Result<Vec<String>, NetChange> {
        drawing.put_components(self.components);
        let Some(redraw) = self.redraw else {
            return Ok(Vec::new());
        };
        let gave_way = drawing.follow_redrawn_parts(
            &redraw.stood,
            &redraw.moved,
            &redraw.sheets,
            |sheet| redraw.rooms[&sheet],
            &redraw.symbols,
        )?;
        let parts = drawing.document().components.iter();
        Ok(parts
            .filter(|part| gave_way.contains(&part.id))
            .map(|part| part.name.clone())
            .collect())
    }
}

impl Model {
    /// `components` in place of the parts of `document`, the drawing of the
    /// cell view `key` names.
    pub(crate) fn component_replacement(
        &self,
        key: &str,
        document: &SchematicDocument,
        components: Vec<Component>,
    ) -> ComponentReplacement {
        let moved = redrawn_parts(&document.components, &components);
        let redraw = (!moved.is_empty()).then(|| {
            let sheets = self.sheet_membership(key);
            let rooms = moved.parts().map(|part| {
                let sheet = sheets.sheet(part);
                (sheet, self.sheet_room(key, sheet))
            });
            Redraw {
                stood: SchematicSnapshot::capture(document),
                rooms: rooms.collect(),
                moved,
                sheets,
                symbols: self.symbol_context_of(document),
            }
        });
        ComponentReplacement { components, redraw }
    }

    /// Make `components` the parts of the open drawing, as one undo step
    /// called `description`. Refused, with nothing changed, where a part it
    /// redraws has no place that keeps the nets.
    pub(crate) fn commit_components(
        &mut self,
        components: Vec<Component>,
        description: &str,
    ) -> Result<(), String> {
        let key = self.workspace.content.active_schematic_reference().key();
        let replacement = self.component_replacement(&key, self.schematic.document(), components);
        self.schematic.begin_operation(description);
        let moved = match replacement.apply(&mut self.schematic) {
            Ok(moved) => moved,
            Err(change) => {
                self.schematic.cancel_operation();
                return Err(self.redraw_refusal(change));
            }
        };
        self.schematic.end_operation();
        self.schematic.session.is_dirty = true;
        self.remark_moved_parts(&moved);
        Ok(())
    }

    /// Say which `parts` an edit moved to keep their nets, if any.
    pub(crate) fn remark_moved_parts(&mut self, parts: &[String]) {
        if let Some(remark) = moved_to_keep_nets(parts) {
            self.notices.remark(remark);
        }
    }

    /// Replace each expected instance of the open drawing by its edited
    /// candidate, as one undo step. Returns how many changed.
    pub fn replace_components(
        &mut self,
        edits: Vec<(Component, Component)>,
        description: &str,
    ) -> Result<usize, String> {
        if self.schematic.session.read_only {
            return Err("The active schematic is read-only.".to_owned());
        }
        let (components, changed) = self.schematic.replaced_components(edits)?;
        if changed > 0 {
            self.commit_components(components, description)?;
        }
        Ok(changed)
    }

    /// Make a prepared replacement of values and net names in the drawing
    /// `key` names, as that drawing's own undo step. One that renames
    /// instances goes through [`Self::replace_text_across_cell_views`].
    /// Returns how many texts changed.
    pub fn replace_text(&mut self, key: &str, replacement: &Replacement) -> Result<usize, String> {
        let in_front = self.workspace.content.active_schematic_reference().key() == key;
        let document = if in_front {
            self.schematic.document()
        } else {
            let stored = self.workspace.content.schematic_buffers.get(key);
            stored.ok_or("The drawing is no longer open.")?.document()
        };
        let (components, values) = replacement.with_values(&document.components);
        let replaced = self.component_replacement(key, document, components);
        let applied = {
            let mut stored;
            let drawing = if in_front {
                &mut self.schematic
            } else {
                stored = self.workspace.schematic_editor_mut(key);
                let stored = stored.as_mut().ok_or("The drawing is no longer open.")?;
                &mut stored.editor
            };
            if drawing.session.read_only {
                return Err("The schematic is read-only.".to_owned());
            }
            drawing.begin_operation("replace");
            match replaced.apply(drawing) {
                Ok(moved) => {
                    let nets = drawing.replace_net_names(replacement);
                    drawing.end_operation();
                    drawing.session.is_dirty = true;
                    Ok((values + nets, moved))
                }
                Err(change) => {
                    drawing.cancel_operation();
                    Err(change)
                }
            }
        };
        match applied {
            Ok((changed, moved)) => {
                self.remark_moved_parts(&moved);
                Ok(changed)
            }
            Err(change) if in_front => Err(self.redraw_refusal(change)),
            Err(change) => Err(Self::redraw_refusal_in(key, change)),
        }
    }

    /// The sheet each object of the drawing `key` names stands on.
    pub fn sheet_membership(&self, key: &str) -> SheetMembership {
        SheetMembership::of(self.workspace.content.design_management.sheet_catalog(key))
    }

    /// The sheet each object of the open drawing stands on.
    pub fn open_sheet_membership(&self) -> SheetMembership {
        self.sheet_membership(&self.workspace.content.active_schematic_reference().key())
    }

    /// The open drawing as each of its sheets shows it.
    pub fn sheet_documents(&self) -> SheetDocuments<'_> {
        SheetDocuments::of(self.schematic.document(), self.open_sheet_membership())
    }

    /// The symbols the instances of `document` draw, from the libraries as
    /// they are now.
    pub fn symbol_context_of(&self, document: &SchematicDocument) -> SchematicSymbolContext {
        let resolver = SymbolResolver::new(
            self.library_manager.catalog(),
            &self.workspace.content.schematic_buffers,
        );
        SchematicSymbolContext::new(document, None, &resolver, 0)
    }

    /// Say which instances' wires could not follow a change of `cell`'s
    /// symbol, by the drawing that places them.
    pub fn report_unfollowed_wiring(&mut self, cell: &str, drawings: &[UnfollowedParts]) {
        for UnfollowedParts {
            drawing,
            left,
            touching,
        } in drawings
        {
            let mut said = Vec::new();
            if !left.is_empty() {
                said.push(format!(
                    "The wires on {} stayed where they were, because following the pins of \
                     {cell} would have changed what is connected to what.",
                    left.join(", "),
                ));
            }
            if !touching.is_empty() {
                said.push(format!(
                    "A pin of {} now stands on a wire or pin it was not connected to.",
                    touching.join(", "),
                ));
            }
            if !said.is_empty() {
                self.report_warning(format!("Check the wires in {drawing}"), said.join(" "));
            }
        }
    }
}

/// The instances of one drawing whose wiring could not follow a change of
/// their symbol, by name.
#[derive(Debug, Clone)]
pub struct UnfollowedParts {
    pub drawing: String,
    pub left: Vec<String>,
    pub touching: Vec<String>,
}

impl UnfollowedParts {
    pub fn of(drawing: &str, document: &SchematicDocument, wiring: &UnfollowedWiring) -> Self {
        let named = |parts: &BTreeSet<u64>| {
            let parts = document
                .components
                .iter()
                .filter(|part| parts.contains(&part.id));
            parts.map(|part| part.name.clone()).collect()
        };
        Self {
            drawing: drawing.to_owned(),
            left: named(&wiring.left),
            touching: named(&wiring.touching),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{ComponentType, NetLabel, Point, SheetDefinition, Wire};
    use rspice_design::connectivity::extract;
    use rspice_design::schematic::converter_catalog::{
        conform_converter, converter_library_binding, converter_part,
    };

    fn converter(bits: u32) -> Component {
        let descriptor = converter_part("rspice.converter.adc").expect("it ships");
        let mut part = Component::new(1, ComponentType::CellInstance, Point::origin())
            .with_library_cell(converter_library_binding(descriptor))
            .with_name_value("X1", "adc");
        part.params = format!("bits={bits}");
        conform_converter(&mut part).expect("bits it takes");
        part
    }

    /// The pins on the right of `part`: its data outputs.
    fn outputs(part: &Component) -> Vec<(String, Point)> {
        let mut pins = part.terminal_positions_resolved(None);
        pins.retain(|(_, pin)| pin.x > part.pos.x);
        pins
    }

    /// `part` with a wire outward from each output to a label that carries
    /// the pin's name.
    fn wired(part: &Component) -> SchematicDocument {
        let mut document = SchematicDocument {
            components: vec![part.clone()],
            ..Default::default()
        };
        for (index, (name, pin)) in outputs(part).into_iter().enumerate() {
            let end = Point::new(pin.x + 40, pin.y);
            let id = 100 + 2 * index as u64;
            document.wires.push(Wire::segment(id, pin, end));
            document.net_labels.push(NetLabel::new(id + 1, end, name));
        }
        document
    }

    fn model_of(document: SchematicDocument) -> Model {
        let mut model = Model::session_start();
        *model.schematic.document_mut_for_test() = document;
        model.schematic.init_undo_history();
        model
    }

    /// The outputs with fewer bits stand closer together, on the lines of
    /// one another's wires. Each keeps its own net, a wire of another sheet
    /// under them stays as it was, and one Undo takes all of it back.
    #[test]
    fn a_converter_given_fewer_bits_keeps_every_net_by_sheet() {
        let (stood, now) = (converter(8), converter(4));
        let mut document = wired(&stood);
        let first = outputs(&stood)[0].1;
        let below = Wire::segment(900, Point::new(first.x, -500), Point::new(first.x, 500));
        document.wires.push(below.clone());
        let mut model = model_of(document);
        let key = model.workspace.content.active_schematic_reference().key();
        let ids = (model.schematic.document().wires.iter().map(|wire| wire.id))
            .chain(
                model
                    .schematic
                    .document()
                    .net_labels
                    .iter()
                    .map(|label| label.id),
            )
            .chain([1])
            .collect::<Vec<_>>();
        let sheets = &mut model.workspace.content.design_management;
        let front = sheets
            .bootstrap_for_cell_view(&key, "Sheet 1", ids)
            .expect("a sheet");
        let catalog = sheets.sheet_catalog_mut(&key).expect("the sheets");
        let name = "Sheet 2".to_owned();
        let second = catalog
            .create_sheet(SheetDefinition { name }, Some(front))
            .expect("a second sheet");
        catalog
            .assign_objects(catalog.revision(), second, [900])
            .expect("the wire on it");
        catalog.set_active(front).expect("the first in front");
        let before = model.schematic.document().clone();

        let changed = model.replace_components(vec![(stood, now.clone())], "edit");
        assert_eq!(changed, Ok(1));
        let mut document = model.schematic.document().clone();
        assert!(document.wires.contains(&below));
        document.wires.retain(|wire| wire.id != 900);
        let found = extract(&document, |_| None, |_| None);
        for (pin, _) in outputs(&now) {
            let terminal = (found.terminals.iter())
                .find(|terminal| terminal.component_id == 1 && terminal.pin == pin)
                .expect("the pin");
            assert_eq!(terminal.net_name, pin, "{:?}", document.wires);
        }

        assert!(model.schematic.undo());
        assert_eq!(model.schematic.document().wires, before.wires);
        assert_eq!(model.schematic.document().net_labels, before.net_labels);
        assert_eq!(model.schematic.document().components, before.components);
    }

    /// Find and replace carries the wires too, whether it changes the drawing
    /// in front alone or several at once.
    #[test]
    fn a_replaced_setting_takes_the_wires_along() {
        use rspice_design::schematic::find_replace::{FindField, FindMatch};
        let (stood, now) = (converter(8), converter(4));
        let mut document = wired(&stood);
        document
            .net_labels
            .push(NetLabel::new(900, Point::new(-300, 0), "OLD"));
        let found = |object_id: u64, field: FindField, before: &str, after: &str| FindMatch {
            object_id,
            field,
            owner: String::new(),
            before: before.to_owned(),
            after: after.to_owned(),
        };
        let bits = FindField::Parameter("bits".to_owned());
        let matches = [
            found(1, bits, "8", "4"),
            found(900, FindField::NetLabel, "OLD", "NEW"),
        ];
        let replacement = Replacement::prepare(&document, &matches, &|_, _| Ok(now.clone()))
            .expect("it is legal");
        let wired_to = |document: &SchematicDocument| {
            let found = extract(document, |_| None, |_| None);
            let mut nets = found.terminals.iter().map(|pin| {
                let name = pin.net_name.to_string();
                (pin.pin.to_string(), name)
            });
            outputs(&now)
                .iter()
                .all(|(pin, _)| nets.any(|(name, net)| name == *pin && net == *pin))
        };

        let mut model = model_of(document.clone());
        let front = model.workspace.content.active_schematic_reference();
        assert_eq!(model.replace_text(&front.key(), &replacement), Ok(2));
        assert!(wired_to(model.schematic.document()));
        assert_eq!(
            model.schematic.document().components,
            std::slice::from_ref(&now)
        );
        let names = |model: &Model| {
            let labels = &model.schematic.document().net_labels;
            labels.iter().filter(|label| label.name == "NEW").count()
        };
        assert_eq!(names(&model), 1);
        assert!(model.schematic.undo());
        assert_eq!(model.schematic.document().components, document.components);
        assert_eq!(model.schematic.document().net_labels, document.net_labels);

        let mut model = model_of(document);
        let edits = [(front, replacement)];
        assert_eq!(model.replace_text_across_cell_views(&edits), Ok(2));
        assert!(wired_to(model.schematic.document()));
        assert_eq!(names(&model), 1);
    }

    /// With more bits the converter draws an output across a net's name that
    /// stood clear below it: the name goes to another side in the same step.
    #[test]
    fn a_name_a_redrawn_part_comes_to_stand_on_goes_to_a_clear_side() {
        use rspice_design::schematic::net_label::NetLabelSide;
        let (stood, now) = (converter(4), converter(8));
        let mut document = wired(&stood);
        let lowest = |part: &Component| {
            let pins = outputs(part).into_iter().map(|(_, at)| at);
            pins.max_by_key(|at| at.y).expect("an output")
        };
        let (was, at) = (lowest(&stood), lowest(&now));
        assert!(at.y > was.y + 20, "{was:?} {at:?}");
        // The wire ends beside the new pin, a step below it, and its name
        // reads back over the pin's lead.
        let end = Point::new(at.x + 10, at.y + 10);
        let far = Point::new(end.x + 60, end.y);
        document.wires.push(Wire::segment(900, end, far));
        let mut name = NetLabel::new(901, end, "CLOCK");
        name.side = NetLabelSide::Left;
        document.net_labels.push(name);
        let mut model = model_of(document.clone());
        let side = |model: &Model| {
            let labels = &model.schematic.document().net_labels;
            let label = labels.iter().find(|label| label.id == 901);
            label.expect("the name").side
        };

        let changed = model.replace_components(vec![(stood, now.clone())], "edit");
        assert_eq!(changed, Ok(1));
        assert_eq!(model.schematic.document().components, [now]);
        assert_ne!(side(&model), NetLabelSide::Left);
        assert!(model.schematic.undo());
        assert_eq!(side(&model), NetLabelSide::Left);
        assert!(!model.schematic.can_undo());
    }

    /// A wire of another net runs where an output would stand with more bits:
    /// the setting is taken and the converter steps aside, and one Undo takes
    /// back both.
    #[test]
    fn a_setting_that_would_join_two_nets_moves_the_part_instead() {
        let (stood, now) = (converter(4), converter(8));
        let mut document = wired(&stood);
        let before = outputs(&stood);
        let (pin, at) = outputs(&now)
            .into_iter()
            .find(|(name, at)| {
                before.iter().any(|(kept, _)| kept == name)
                    && before.iter().all(|(_, taken)| taken != at)
            })
            .expect("an output that moves to where none stood");
        document
            .wires
            .push(Wire::segment(900, at, Point::new(at.x, at.y - 1)));
        document.net_labels.push(NetLabel::new(901, at, "CLOCK"));
        let mut model = model_of(document.clone());

        let changed = model.replace_components(vec![(stood.clone(), now.clone())], "edit");
        assert_eq!(changed, Ok(1), "{pin} would stand on CLOCK");
        let after = &model.schematic.document().clone();
        let part = &after.components[0];
        assert_eq!(part.params, now.params);
        assert_ne!(part.pos, now.pos);
        assert_eq!(
            model.notices.take_remark().as_deref(),
            Some("X1 was moved to keep its nets as they were.")
        );
        let found = extract(after, |_| None, |_| None);
        for terminal in &found.terminals {
            let wired = before.iter().any(|(kept, _)| *kept == terminal.pin);
            assert_eq!(terminal.net_name == terminal.pin, wired, "{terminal:?}");
            assert_ne!(terminal.net_name, "CLOCK", "{terminal:?}");
        }

        assert!(model.schematic.undo());
        assert_eq!(model.schematic.document().components, document.components);
        assert_eq!(model.schematic.document().wires, document.wires);
        assert!(!model.schematic.can_undo());
    }
}
