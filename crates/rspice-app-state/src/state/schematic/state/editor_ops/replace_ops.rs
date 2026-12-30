//! Replacing an instance in place.
//!
//! Swapping the master behind a placed instance while preserving what the
//! designer set: parameter overrides that the new master also accepts, and
//! wiring to pins that survive the swap. Refuses the replacement outright
//! when the new master cannot carry the existing connections.

use super::super::*;
use rspice_design::resolved_symbol::ResolvedCellSymbol;
use rspice_design::schematic::component::LibraryCellInstance;
use rspice_design::schematic::replacement::*;
use rspice_design::schematic::replacement_edit::{self, ReplacementContext, ReplacementTrials};

impl SchematicState {
    /// Capture immutable authority for the exact selected component using its
    /// built-in or generated symbol contract.
    pub fn replacement_authority(
        &self,
        sheets: &SheetDocuments<'_>,
    ) -> Result<SchematicReplacementAuthority, SchematicReplacementError> {
        let component_id = self
            .session
            .editor
            .selection
            .single_component()
            .ok_or(SchematicReplacementError::SelectExactlyOneInstance)?;
        let component = self
            .design
            .document()
            .components
            .iter()
            .find(|component| component.id == component_id)
            .ok_or(SchematicReplacementError::SourceInstanceMissing { component_id })?;
        let source_spec = SchematicReplacementSourceSpec::from_component(component)?;
        self.replacement_authority_for(component_id, source_spec, sheets)
    }

    /// Capture validated source evidence without retaining a library manager.
    pub fn replacement_authority_with_spec(
        &self,
        source_spec: SchematicReplacementSourceSpec,
        sheets: &SheetDocuments<'_>,
    ) -> Result<SchematicReplacementAuthority, SchematicReplacementError> {
        let selected = self.session.editor.selection.single_component();
        let selected = selected.ok_or(SchematicReplacementError::SelectExactlyOneInstance)?;
        self.replacement_authority_for(selected, source_spec, sheets)
    }

    /// [`Self::replacement_authority_with_spec`] for `component_id` whether or
    /// not it is the one selected: the authority each other instance of a
    /// master needs when every instance of it is replaced together.
    pub fn replacement_authority_for(
        &self,
        component_id: u64,
        source_spec: SchematicReplacementSourceSpec,
        sheets: &SheetDocuments<'_>,
    ) -> Result<SchematicReplacementAuthority, SchematicReplacementError> {
        if self.session.read_only {
            return Err(SchematicReplacementError::ReadOnly);
        }
        replacement_edit::replacement_authority_with_spec(
            sheets.with_part(component_id),
            ReplacementContext {
                selected_component: Some(component_id),
                topology_version: self.own_topology_version(),
                names_elsewhere: sheets.names_elsewhere(component_id),
            },
            source_spec,
        )
    }

    /// Replace each instance of `parts` with the part given beside it as one
    /// undo step, or none of them. `resolve` gives the symbol a cell is drawn
    /// with, whose pins its wires end on. Each part is replaced on its own
    /// sheet of `sheets`.
    pub fn replace_instances(
        &mut self,
        parts: &[(
            SchematicReplacementAuthority,
            SchematicReplacementTargetSpec,
        )],
        sheets: &SheetMembership,
        resolve: &dyn Fn(&LibraryCellInstance) -> Option<ResolvedCellSymbol>,
    ) -> Result<Vec<SchematicReplacementImpact>, SchematicReplacementError> {
        if self.session.read_only {
            return Err(SchematicReplacementError::ReadOnly);
        }
        let edit = self
            .design
            .replace_instances(parts, &|id| sheets.sheet(id), resolve)?;
        self.finish_document_edit(edit.committed);
        if !edit.committed {
            return Err(SchematicReplacementError::CommitFailed);
        }
        Ok(edit.value)
    }

    /// What replacing every part `authorities` names with `target` makes of
    /// their pins and parameters, before any wire is moved.
    pub fn review_replacement(
        &self,
        authorities: &[SchematicReplacementAuthority],
        target: &SchematicReplacementTargetSpec,
        sheets: &SheetDocuments<'_>,
    ) -> Result<SchematicReplacementReview, SchematicReplacementError> {
        if self.session.read_only {
            return Err(SchematicReplacementError::ReadOnly);
        }
        replacement_edit::review_replacement(
            |part| sheets.with_part(part),
            self.own_topology_version(),
            authorities,
            target,
        )
    }

    /// Analyze the exact candidate against current selection and topology.
    pub fn preview_instance_replacement(
        &self,
        authority: &SchematicReplacementAuthority,
        target: &SchematicReplacementTargetSpec,
        sheets: &SheetDocuments<'_>,
    ) -> Result<SchematicReplacementPreview, SchematicReplacementError> {
        self.replacement_trials(authority, sheets)?.preview(target)
    }

    /// Previews of many parts in the place of one, for less than each on its
    /// own.
    pub fn replacement_trials<'a>(
        &self,
        authority: &'a SchematicReplacementAuthority,
        sheets: &'a SheetDocuments<'_>,
    ) -> Result<ReplacementTrials<'a>, SchematicReplacementError> {
        if self.session.read_only {
            return Err(SchematicReplacementError::ReadOnly);
        }
        let part = authority.component_id();
        let context = ReplacementContext {
            selected_component: self.session.editor.selection.single_component(),
            topology_version: self.own_topology_version(),
            names_elsewhere: sheets.names_elsewhere(part),
        };
        ReplacementTrials::new(sheets.with_part(part), context, authority)
    }

    /// The parts a swap to RSpice's symbols reaches: the selected ones, or
    /// with nothing selected every part `on_sheet` places on the sheet in
    /// front, never the cell view's other sheets, which the reader cannot see.
    fn in_symbol_swap_scope(&self, component: u64, on_sheet: impl Fn(u64) -> bool) -> bool {
        let selection = &self.session.editor.selection;
        if selection.is_empty() {
            on_sheet(component)
        } else {
            selection.has_component(component)
        }
    }

    /// Whether any part in scope still draws artwork its drawing brought.
    pub fn can_swap_to_rspice_symbols(&self, on_sheet: impl Fn(u64) -> bool) -> bool {
        !self.session.read_only
            && self.design.document().components.iter().any(|component| {
                self.in_symbol_swap_scope(component.id, &on_sheet)
                    && component.can_swap_to_rspice_symbol()
            })
    }

    /// Draws the parts in scope with RSpice's own symbols at the pins they
    /// stand on, as one undo step, and counts them.
    pub fn swap_to_rspice_symbols(&mut self, on_sheet: impl Fn(u64) -> bool) -> usize {
        if self.session.read_only {
            return 0;
        }
        let in_scope = self
            .design
            .document()
            .components
            .iter()
            .map(|component| component.id)
            .filter(|component| self.in_symbol_swap_scope(*component, &on_sheet))
            .collect::<std::collections::HashSet<_>>();
        let edit = self.design.swap_part_symbols(
            |component| in_scope.contains(&component),
            rspice_design::foreign_schematic::with_rspice_symbol,
        );
        if edit.value > 0 {
            self.finish_document_edit(edit.committed);
        }
        edit.value
    }

    /// [`Self::replace_instances`] for the selected part.
    pub fn replace_selected_instance(
        &mut self,
        authority: &SchematicReplacementAuthority,
        target: &SchematicReplacementTargetSpec,
        sheets: &SheetMembership,
        resolve: &dyn Fn(&LibraryCellInstance) -> Option<ResolvedCellSymbol>,
    ) -> Result<SchematicReplacementImpact, SchematicReplacementError> {
        if self.session.read_only {
            return Err(SchematicReplacementError::ReadOnly);
        }
        let edit = self.design.replace_instance(
            self.session.editor.selection.single_component(),
            authority,
            target,
            &|id| sheets.sheet(id),
            resolve,
        )?;
        self.session
            .editor
            .selection
            .select_only_component(edit.value.component_id);
        self.finish_document_edit(edit.committed);
        if !edit.committed {
            return Err(SchematicReplacementError::CommitFailed);
        }
        Ok(edit.value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The drawing, all of it on one sheet.
    fn one_sheet(state: &SchematicState) -> SheetDocuments<'_> {
        SheetDocuments::of(state.document(), SheetMembership::default())
    }
    use crate::state::PortDirection;
    use crate::state::{
        LibraryCellInstance, PortSpec, SchematicReplacementParameter, SchematicSnapshot, Wire,
    };

    /// Two resistors, each carrying its drawing's artwork.
    fn sheet_with_carried_artwork() -> (SchematicState, u64, u64) {
        use rspice_design::schematic::component_type::ComponentType;
        use rspice_design::symbol::{SymbolDocument, SymbolPin, SymbolShape};

        let pin = |name: &str, y: i32| {
            SymbolPin::new(name, PortDirection::InOut, Some(Point::new(0, y)))
                .with_name_hidden(true)
        };
        let mut state = SchematicState::default();
        let carried = state.add_component(ComponentType::Resistor, Point::new(100, 100));
        let other = state.add_component(ComponentType::Resistor, Point::new(300, 100));
        for id in [carried, other] {
            state
                .document_mut_for_test()
                .components
                .iter_mut()
                .find(|component| component.id == id)
                .expect("the part")
                .set_source_symbol(SymbolDocument {
                    pins: vec![pin("+", 0), pin("-", 60)],
                    body: vec![SymbolShape::Polyline {
                        points: vec![Point::new(0, 0), Point::new(9, 30), Point::new(0, 60)],
                        closed: false,
                        style: Default::default(),
                    }],
                    ..SymbolDocument::default()
                });
        }
        (state, carried, other)
    }

    /// A part drawn with its drawing's artwork is replaced from the pins the
    /// artwork stands on, and draws the new part midway between them, on the
    /// new part's pins.
    #[test]
    fn a_part_with_its_drawings_artwork_is_replaced_from_the_pins_it_stands_on() {
        let (mut state, part, _) = sheet_with_carried_artwork();
        state.session.editor.selection.select_only_component(part);
        let document = state.design.document_mut_for_test();
        for (wire, (pin, from, to)) in (900..).zip([("+", 100, 40), ("-", 160, 260)]) {
            let (from, to) = (Point::new(100, from), Point::new(100, to));
            document.wires.push(Wire::segment(wire, from, to));
            document
                .connections
                .push(WireConnection::new(wire, 0, part, pin));
        }
        state.recalculate_runtime_state();

        let authority = state
            .replacement_authority(&one_sheet(&state))
            .expect("a replaceable part");
        state
            .replace_selected_instance(
                &authority,
                &SchematicReplacementTargetSpec::primitive(ComponentType::VoltageSource),
                &SheetMembership::default(),
                &|_| None,
            )
            .expect("the source takes the resistor's wires");
        let document = state.design.document();
        let part = (document.components.iter())
            .find(|component| component.id == part)
            .expect("the part stays");
        assert!(part.source_symbol().is_none());
        assert_eq!(
            part.terminal_positions(),
            [("+", Point::new(100, 110)), ("-", Point::new(100, 150))]
        );
        assert_eq!(document.wires[0].points[0], Point::new(100, 110));
        assert_eq!(document.wires[1].points[0], Point::new(100, 150));
    }

    #[test]
    fn swapping_to_rspice_symbols_reaches_the_selection_or_the_sheet_and_undoes_in_one_step() {
        let artwork = |state: &SchematicState, id: u64| {
            state
                .design
                .document()
                .components
                .iter()
                .find(|component| component.id == id)
                .and_then(|component| component.source_symbol())
                .map(|symbol| symbol.document().clone())
        };
        let (mut state, first, second) = sheet_with_carried_artwork();
        let (before_first, before_second) = (artwork(&state, first), artwork(&state, second));
        state.session.editor.selection.select_only_component(first);
        assert!(state.can_swap_to_rspice_symbols(|_| true));
        assert_eq!(
            state.swap_to_rspice_symbols(|_| true),
            1,
            "the selection alone"
        );
        assert_ne!(artwork(&state, first), before_first);
        assert_eq!(artwork(&state, second), before_second);
        assert!(state.undo());
        assert_eq!(artwork(&state, first), before_first, "one undo step");

        state.session.editor.selection.clear();
        assert_eq!(
            state.swap_to_rspice_symbols(|id| id == second),
            1,
            "only the sheet in front"
        );
        assert_ne!(artwork(&state, second), before_second);
        assert_eq!(artwork(&state, first), before_first, "another sheet's part");
        assert!(state.undo());
        assert_eq!(state.swap_to_rspice_symbols(|_| true), 2, "the whole sheet");
        assert_ne!(artwork(&state, first), before_first);
        assert_ne!(artwork(&state, second), before_second);
        assert!(state.undo());
        assert_eq!(artwork(&state, first), before_first, "one undo step");
        assert_eq!(artwork(&state, second), before_second, "one undo step");
    }

    fn five_pin_binding(cell: &str) -> LibraryCellInstance {
        let mut binding = LibraryCellInstance::new("analog", cell, "symbol");
        binding.terminal_order = ["IN+", "IN-", "V+", "V-", "OUT"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        binding.terminal_dirs = vec![
            PortDirection::In,
            PortDirection::In,
            PortDirection::Supply,
            PortDirection::Supply,
            PortDirection::Out,
        ];
        binding.module_name = Some(cell.to_owned());
        binding
    }

    fn selected_opamp() -> SchematicState {
        let binding = five_pin_binding("OPA189");
        let mut state = SchematicState::default();
        let id = state.add_library_cell_component(Point::new(100, 100), binding);
        let component = state
            .design
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|item| item.id == id)
            .unwrap();
        component.name = "U1".to_owned();
        component.value = "OPA189".to_owned();
        component.params = "gain=100 ibias=2n vos=1u slew=20Meg en=5n temp=27".to_owned();
        state.session.editor.selection.select_only_component(id);
        state.recalculate_runtime_state();
        state.clear_undo_history();
        state
    }

    fn opa188_target() -> SchematicReplacementTargetSpec {
        SchematicReplacementTargetSpec::library_cell(five_pin_binding("OPA188"))
            .with_value("OPA188")
            .with_parameters(vec![
                SchematicReplacementParameter::new("gain"),
                SchematicReplacementParameter::new("ibias"),
                SchematicReplacementParameter::new("vos"),
                SchematicReplacementParameter::new("slew"),
                SchematicReplacementParameter::new("en"),
                SchematicReplacementParameter::new("temperature").with_aliases(["temp"]),
                SchematicReplacementParameter::new("gbw").with_default("18Meg"),
                SchematicReplacementParameter::new("vnoise").with_default("5.2n"),
            ])
    }

    #[test]
    fn mockup_opamp_contract_reports_five_pins_and_six_of_eight_parameters() {
        let state = selected_opamp();
        let source = state.design.document().components[0].clone();
        let source_spec = SchematicReplacementSourceSpec::from_component(&source)
            .unwrap()
            .with_parameter_keys(["gain", "ibias", "vos", "slew", "en", "temp"]);
        let authority = state
            .replacement_authority_with_spec(source_spec, &one_sheet(&state))
            .unwrap();
        let preview = state
            .preview_instance_replacement(&authority, &opa188_target(), &one_sheet(&state))
            .unwrap();

        assert_eq!(preview.compatibility.mapped_terminal_count, 5);
        assert_eq!(preview.compatibility.target_terminal_count, 5);
        assert_eq!(preview.compatibility.mapped_parameter_count, 6);
        assert_eq!(preview.compatibility.target_parameter_count, 8);
        assert_eq!(preview.component.id, source.id);
        assert_eq!(preview.component.name, "U1");
        assert_eq!(preview.component.pos, source.pos);
        assert_eq!(preview.component.rotation, source.rotation);
        assert_eq!(preview.component.mirror_h, source.mirror_h);
        assert_eq!(preview.component.mirror_v, source.mirror_v);
        assert!(preview.component.params.contains("temperature=27"));
        assert!(preview.component.params.contains("gbw=18Meg"));
    }

    #[test]
    fn commit_is_one_undo_step_and_preserves_identity_and_placement() {
        // The clipboard belongs to the app, out of this state's reach
        // (audit E-8), so there is no clipboard here to preserve.
        let mut state = selected_opamp();
        let authority = state.replacement_authority(&one_sheet(&state)).unwrap();
        let before = state.design.document().components[0].clone();
        let topology = state.topology_version();

        let impact = state
            .replace_selected_instance(
                &authority,
                &opa188_target(),
                &SheetMembership::default(),
                &|_| None,
            )
            .unwrap();

        let after = &state.design.document().components[0];
        assert_eq!(after.id, before.id);
        assert_eq!(after.name, before.name);
        assert_eq!(after.pos, before.pos);
        assert_eq!(impact.component_id, before.id);
        assert_eq!(state.topology_version(), topology.wrapping_add(1));
        assert_eq!(state.undo_description(), Some("replace instance"));
        assert!(state.undo());
        assert_eq!(state.design.document().components[0], before);
        assert!(
            !state.can_undo(),
            "replacement must create exactly one undo record"
        );
    }

    #[test]
    fn cross_prefix_replacement_preserves_id_and_assigns_a_unique_reference() {
        let mut state = SchematicState::default();
        let resistor_id = state.add_component(ComponentType::Resistor, Point::origin());
        state.add_component(ComponentType::Capacitor, Point::new(100, 0));
        state
            .session
            .editor
            .selection
            .select_only_component(resistor_id);
        state.clear_undo_history();
        let authority = state.replacement_authority(&one_sheet(&state)).unwrap();

        let preview = state
            .preview_instance_replacement(
                &authority,
                &SchematicReplacementTargetSpec::primitive(ComponentType::Capacitor),
                &one_sheet(&state),
            )
            .unwrap();
        assert_eq!(preview.component.id, resistor_id);
        assert_eq!(preview.component.name, "C2");
        state
            .replace_selected_instance(
                &authority,
                &SchematicReplacementTargetSpec::primitive(ComponentType::Capacitor),
                &SheetMembership::default(),
                &|_| None,
            )
            .unwrap();
        assert_eq!(state.design.document().components[0].id, resistor_id);
        assert_eq!(state.design.document().components[0].name, "C2");
        let next = state.add_component(ComponentType::Capacitor, Point::new(200, 0));
        assert_eq!(
            state
                .design
                .document()
                .components
                .iter()
                .find(|component| component.id == next)
                .unwrap()
                .name,
            "C3"
        );
        assert!(state.undo());
        assert_eq!(state.design.document().components[0].name, "R1");
    }

    /// A selected resistor with a wire on each pin, the first on its `+`.
    fn wired_resistor() -> SchematicState {
        let mut state = SchematicState::default();
        let id = state.add_component(ComponentType::Resistor, Point::new(100, 100));
        state.session.editor.selection.select_only_component(id);
        let pins = state.design.document().components[0].terminal_positions();
        for ((name, at), end) in pins.into_iter().zip([20, 180]) {
            let wire = state.next_id();
            let document = state.design.document_mut_for_test();
            (document.wires).push(Wire::segment(wire, at, Point::new(end, 100)));
            (document.connections).push(WireConnection::new(wire, 0, id, name));
        }
        state.recalculate_runtime_state();
        state.clear_undo_history();
        state
    }

    /// The sheets are drawn over the same place. A part on the sheet out of
    /// view is replaced on that sheet: a wire of the sheet in view that ends
    /// where its pin stands is not taken along, and its new name is one no
    /// sheet has.
    #[test]
    fn a_part_on_another_sheet_is_replaced_on_that_sheet() {
        use rspice_design_model::design_management::{SheetCatalog, SheetDefinition};

        let mut state = wired_resistor();
        let resistor = state.design.document().components[0].id;
        let own = state.design.document().wires.iter().map(|wire| wire.id);
        let behind: Vec<u64> = own.chain([resistor]).collect();
        let source = state.add_component(ComponentType::VoltageSource, Point::new(400, 100));
        let pin = state.design.document().wires[0].points[0];
        let above = Wire::segment(800, pin, Point::new(pin.x, pin.y + 100));
        state
            .design
            .document_mut_for_test()
            .wires
            .push(above.clone());
        state
            .session
            .editor
            .selection
            .select_only_component(resistor);
        let mut catalog = SheetCatalog::default();
        let mut sheet = |name: &str, after| {
            let name = name.to_owned();
            let created = catalog.create_sheet(SheetDefinition { name }, after);
            created.expect("a sheet")
        };
        let front = sheet("Sheet 1", None);
        let second = sheet("Sheet 2", Some(front));
        for (sheet, objects) in [(front, vec![source, 800]), (second, behind)] {
            let revision = catalog.revision();
            let assigned = catalog.assign_objects(revision, sheet, objects);
            assigned.expect("the objects stand on it");
        }
        catalog.set_active(front).expect("the first in front");
        let sheets = SheetMembership::of(Some(&catalog));

        let documents = SheetDocuments::of(state.document(), sheets.clone());
        let authority = state.replacement_authority(&documents);
        let authority = authority.expect("a replaceable part");
        let target = SchematicReplacementTargetSpec::primitive(ComponentType::VoltageSource);
        state
            .replace_selected_instance(&authority, &target, &sheets, &|_| None)
            .expect("the source takes the resistor's wires");

        let document = state.design.document();
        assert!(document.wires.contains(&above), "{:?}", document.wires);
        let part = (document.components.iter()).find(|part| part.id == resistor);
        let part = part.expect("the part stays");
        assert_eq!(part.name, "V2");
        let pins = part.terminal_positions();
        for (wire, (_, pin)) in document.wires.iter().zip(pins) {
            assert_eq!(wire.points[0], pin);
        }
    }

    #[test]
    fn connected_terminal_alias_retargets_connection_and_wire_endpoint() {
        let mut state = wired_resistor();
        let authority = state.replacement_authority(&one_sheet(&state)).unwrap();
        let mut binding = LibraryCellInstance::new("analog", "R_ALIAS", "symbol");
        binding.terminal_order = vec!["P".to_owned(), "N".to_owned()];
        binding.terminal_dirs = vec![PortDirection::InOut, PortDirection::InOut];
        let target = SchematicReplacementTargetSpec::library_cell(binding)
            .with_terminals(vec![
                SchematicReplacementTerminal::new("P", Point::new(-30, 0)).with_aliases(["+"]),
                SchematicReplacementTerminal::new("N", Point::new(30, 0)).with_aliases(["-"]),
            ])
            .with_value("R_ALIAS");

        let preview = state
            .preview_instance_replacement(&authority, &target, &one_sheet(&state))
            .unwrap();
        assert_eq!(
            preview.wire_edits[0].original_points,
            [Point::new(80, 100), Point::new(20, 100)]
        );
        assert_eq!(
            preview.wire_edits[0].replacement_points,
            [Point::new(70, 100), Point::new(20, 100)]
        );
        assert_eq!(preview.connections[0].terminal_name, "P");
        state
            .replace_selected_instance(&authority, &target, &SheetMembership::default(), &|_| None)
            .unwrap();
        assert_eq!(
            state.design.document().wires[0].points[0],
            Point::new(70, 100)
        );
        assert_eq!(state.design.document().connections[0].terminal_name, "P");
    }

    #[test]
    fn diagonal_pin_displacement_inserts_an_orthogonal_bend_and_remaps_connections() {
        let mut state = wired_resistor();
        let authority = state.replacement_authority(&one_sheet(&state)).unwrap();
        let mut binding = LibraryCellInstance::new("analog", "R_OFFSET", "symbol");
        binding.terminal_order = vec!["P".to_owned(), "N".to_owned()];
        binding.terminal_dirs = vec![PortDirection::InOut, PortDirection::InOut];
        let target = SchematicReplacementTargetSpec::library_cell(binding)
            .with_terminals(vec![
                SchematicReplacementTerminal::new("P", Point::new(-30, -10)).with_aliases(["+"]),
                SchematicReplacementTerminal::new("N", Point::new(30, 0)).with_aliases(["-"]),
            ])
            .with_value("R_OFFSET");

        let preview = state
            .preview_instance_replacement(&authority, &target, &one_sheet(&state))
            .unwrap();
        assert_eq!(preview.impact.relocated_wire_points, 2);
        assert!(preview.wire_edits[0].replacement_points.len() >= 3);
        state
            .replace_selected_instance(&authority, &target, &SheetMembership::default(), &|_| None)
            .unwrap();
        assert!(state.design.document().wires[0].is_orthogonal());
        assert_eq!(
            state.design.document().wires[0].points
                [state.design.document().connections[0].point_index],
            Point::new(70, 90)
        );
        assert!(state.undo());
        assert_eq!(
            state.design.document().wires[0].points,
            [Point::new(80, 100), Point::new(20, 100)]
        );
        assert_eq!(state.design.document().connections[0].point_index, 0);
    }

    #[test]
    fn stale_authority_and_unmapped_connected_pin_are_non_mutating() {
        let mut state = SchematicState::default();
        let id = state.add_component(ComponentType::Resistor, Point::new(100, 100));
        state.session.editor.selection.select_only_component(id);
        let authority = state.replacement_authority(&one_sheet(&state)).unwrap();
        let before = SchematicSnapshot::capture(state.design.document());
        state.design.document_mut_for_test().components[0].value = "2k".to_owned();
        assert_eq!(
            state.preview_instance_replacement(
                &authority,
                &SchematicReplacementTargetSpec::primitive(ComponentType::Capacitor),
                &one_sheet(&state)
            ),
            Err(SchematicReplacementError::StaleAuthority)
        );
        state.design.document_mut_for_test().components[0] = authority.source_component().clone();
        assert!(before.is_equal_document(state.design.document()));

        let terminal = state.design.document().components[0].terminal_positions()[0].1;
        let wire_id = state.next_id();
        state
            .design
            .document_mut_for_test()
            .wires
            .push(Wire::segment(wire_id, terminal, Point::new(0, 100)));
        state
            .design
            .document_mut_for_test()
            .connections
            .push(WireConnection::new(wire_id, 0, id, "+"));
        state.bump_topology_version();
        let authority = state.replacement_authority(&one_sheet(&state)).unwrap();
        let mut binding = LibraryCellInstance::new("work", "one_pin", "schematic");
        binding.bind_interface(&[PortSpec {
            name: "only".to_owned(),
            direction: PortDirection::InOut,
        }]);
        let target = SchematicReplacementTargetSpec::library_cell(binding).with_terminals(vec![
            SchematicReplacementTerminal::new("only", Point::new(20, 0)),
        ]);
        let snapshot = SchematicSnapshot::capture(state.design.document());
        assert_eq!(
            state.preview_instance_replacement(&authority, &target, &one_sheet(&state)),
            Err(SchematicReplacementError::UnmappedConnectedTerminal {
                terminal: "+".to_owned()
            })
        );
        assert!(snapshot.is_equal_document(state.design.document()));
        assert!(!state.can_undo());
    }

    #[test]
    fn invalid_parameter_and_coordinate_contracts_fail_without_panicking() {
        let mut state = SchematicState::default();
        let id = state.add_component(ComponentType::Resistor, Point::new(i32::MAX, 0));
        state.session.editor.selection.select_only_component(id);
        assert_eq!(
            state.replacement_authority(&one_sheet(&state)),
            Err(SchematicReplacementError::CoordinateOverflow)
        );

        state.design.document_mut_for_test().components[0].pos = Point::origin();
        state.design.document_mut_for_test().components[0].params = "gain".to_owned();
        assert!(matches!(
            state.replacement_authority(&one_sheet(&state)),
            Err(SchematicReplacementError::MalformedParameterString { .. })
        ));
    }

    #[test]
    fn required_target_parameters_need_a_mapping_or_lossless_default() {
        let state = selected_opamp();
        let authority = state.replacement_authority(&one_sheet(&state)).unwrap();
        let missing =
            SchematicReplacementTargetSpec::library_cell(five_pin_binding("OPA_REQUIRED"))
                .with_value("OPA_REQUIRED")
                .with_parameters(vec![
                    SchematicReplacementParameter::new("corner").required(),
                ]);
        assert_eq!(
            state.preview_instance_replacement(&authority, &missing, &one_sheet(&state)),
            Err(SchematicReplacementError::MissingRequiredParameter {
                parameter: "corner".to_owned()
            })
        );

        let defaulted =
            SchematicReplacementTargetSpec::library_cell(five_pin_binding("OPA_DEFAULT"))
                .with_value("OPA_DEFAULT")
                .with_parameters(vec![
                    SchematicReplacementParameter::new("corner")
                        .required()
                        .with_default(r#""tt slow""#),
                ]);
        let preview = state
            .preview_instance_replacement(&authority, &defaulted, &one_sheet(&state))
            .unwrap();
        assert!(preview.component.params.contains(r#"corner="tt slow""#));
    }
}
