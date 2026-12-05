//! The sheet inspector edits the sheet in place and repeats nothing.

use std::collections::HashMap;

use super::apply_drawing_sheet_edit;
use crate::workbench::RSpiceApp;
use crate::workbench::app_state::AppState;
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_design::workbench::design::inspector::tests::{accesskit_nodes, painted_panel};
use rspice_app_sheets::workbench::app::drawing_sheet_edit::DrawingSheetEdit;
use rspice_app_sheets::workbench::docks::inspector::design::sheet::*;
use rspice_app_state::state::{
    DrawingSheetReleaseStatus, DrawingSheetStandard, DrawingSheetTitleBlockTemplate,
    DrawingSheetTitleFieldId, SchematicPageOrientation, SchematicSheetFormat, SheetDefinition,
};

/// The sheet's section over `state`'s parts, as the sheets feature hands
/// them to it.
fn sheet_panel(ui: &mut egui::Ui, state: &mut AppState) {
    rspice_app_sheets::workbench::docks::inspector::design::sheet::sheet_panel(
        ui,
        SheetInspector {
            model: &mut state.model,
            workbench: &mut state.workbench,
            reveal_sheet_section: &mut state.sheets.reveal_sheet_section,
        },
    );
}

/// The sheet panel rendered at the dock's width, driven by real input.
struct SheetPanel {
    ctx: egui::Context,
    app: RSpiceApp,
    controls: HashMap<String, egui::Rect>,
    /// Every text the last pass painted, in paint order: its words and where
    /// it stands.
    painted: Vec<(String, egui::Rect)>,
    /// What the last pass named for assistive technology, scrolled out of
    /// sight or not: an open menu's every entry.
    named: Vec<String>,
}

impl SheetPanel {
    fn new() -> Self {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        Self {
            ctx,
            app: RSpiceApp::test_instance(),
            controls: HashMap::new(),
            painted: Vec::new(),
            named: Vec::new(),
        }
    }

    /// A panel on a sheet carrying ISO 7200's form, whose optional boxes a
    /// sheet shows and hides; a new schematic starts on the compact block,
    /// which has none.
    fn on_iso_7200() -> Self {
        let mut panel = Self::new();
        apply_drawing_sheet_edit(
            &mut panel.app.state,
            DrawingSheetEdit::TitleBlock(DrawingSheetTitleBlockTemplate::Standard),
        )
        .unwrap();
        panel
    }

    /// A panel on an ANSI B sheet carrying ASME Y14.1's form.
    fn on_asme_y14_1() -> Self {
        let mut panel = Self::new();
        for edit in [
            DrawingSheetEdit::Size(DrawingSheetStandard::AnsiB),
            DrawingSheetEdit::TitleBlock(DrawingSheetTitleBlockTemplate::AsmeY141),
        ] {
            apply_drawing_sheet_edit(&mut panel.app.state, edit).unwrap();
        }
        panel
    }

    fn pass(&mut self, events: Vec<egui::Event>) {
        let output = self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(320.0, 1_400.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| sheet_panel(ui, &mut self.app.state));
            },
        );
        self.painted.clear();
        for clipped in &output.shapes {
            collect_painted(&clipped.shape, &mut self.painted);
        }
        if let Some(update) = output.platform_output.accesskit_update {
            self.named = update
                .nodes
                .iter()
                .filter_map(|(_, node)| node.label().map(str::to_owned))
                .collect();
            for (_, node) in update.nodes {
                if matches!(
                    node.role(),
                    egui::accesskit::Role::TextInput | egui::accesskit::Role::ComboBox
                ) && let (Some(label), Some(bounds)) = (node.label(), node.bounds())
                {
                    self.controls.insert(
                        label.to_owned(),
                        egui::Rect::from_min_max(
                            egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                            egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                        ),
                    );
                }
            }
        }
    }

    fn click(&mut self, label: &str) {
        self.click_at(self.controls[label].center());
    }

    /// Click the text painted last with these words: in an open menu, the
    /// menu's entry rather than a row's label under it.
    fn click_text(&mut self, text: &str) {
        let pos = self
            .painted
            .iter()
            .rev()
            .find(|(painted, ..)| painted == text)
            .unwrap_or_else(|| panic!("{text:?} is not painted"))
            .1
            .center();
        self.click_at(pos);
    }

    /// Open the dropdown labelled `label` and return the words painted with
    /// it open, one per line.
    fn open(&mut self, label: &str) -> String {
        self.pass(Vec::new());
        self.click(label);
        self.pass(Vec::new());
        self.words()
    }

    /// The words the last pass painted, one per line.
    fn words(&self) -> String {
        self.painted
            .iter()
            .map(|(words, ..)| format!("{words}\n"))
            .collect()
    }

    fn click_at(&mut self, pos: egui::Pos2) {
        self.pass(vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        self.pass(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }]);
    }

    /// Click into the field and type over its value, without leaving it.
    fn type_into(&mut self, label: &str, text: &str) {
        self.pass(Vec::new());
        self.click(label);
        self.pass(vec![
            key(egui::Key::A, egui::Modifiers::COMMAND),
            egui::Event::Text(text.to_owned()),
        ]);
    }

    fn title_value(&self, field: DrawingSheetTitleFieldId) -> String {
        self.app
            .state
            .model
            .active_drawing_sheet()
            .format
            .title_block
            .fields[&field]
            .value
            .clone()
    }

    /// Type a value into the field and press Enter.
    fn enter(&mut self, label: &str, text: &str) {
        self.type_into(label, text);
        self.pass(vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
        self.pass(Vec::new());
    }

    fn document_value(&self, field: DrawingSheetTitleFieldId) -> String {
        let format = self.app.state.model.active_drawing_sheet().format;
        stored_title_value(&self.app.state.model, &format, field)
    }
}

/// Every text `shape` paints: its words and where it stands.
fn collect_painted(shape: &egui::epaint::Shape, into: &mut Vec<(String, egui::Rect)>) {
    match shape {
        egui::epaint::Shape::Text(text) => {
            into.push((
                text.galley.job.text.clone(),
                egui::Rect::from_min_size(text.pos, text.galley.size()),
            ));
        }
        egui::epaint::Shape::Vec(shapes) => {
            for shape in shapes {
                collect_painted(shape, into);
            }
        }
        _ => {}
    }
}

fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    }
}

/// With nothing selected the panel is the sheet's property editor: its size,
/// orientation, where its format comes from, its frame and units, its title
/// block, and every value its title block shows that someone types,
/// editable where they stand — this sheet's own, then the document's, each
/// in the order the block is read. A new schematic's block is the compact
/// one, which has no optional boxes. An empty value shows what the block letters
/// instead. The toolbar's Check cellview is not repeated as a button, and a
/// check never run adds no section.
#[test]
fn with_nothing_selected_the_panel_edits_the_sheet_and_repeats_no_command() {
    let mut app = RSpiceApp::test_instance();
    let painted = painted_panel(|ui| sheet_panel(ui, &mut app.state));
    // Each editable value paints its hint and then its (empty) text.
    assert_eq!(
        painted,
        "Sheet\nSize\nISO A4\nOrientation\nLandscape\n\
         Format from\nProject default\nFrame\nISO 5457 frame\nZones\n6 × 4\n\
         Centring marks\nDrawn\nUnits\nMillimetres\n\
         Title block\nTemplate\nCompact\nTitle\ntop\n\nCreated by\n\n\
         Logo\nNone\nImport…\n\
         Document\nAll sheets\nLegal owner\n\nIdentification number\n\n\
         Revision\n\nDate of issue\nYYYY-MM-DD\n\n\
         Document status\nIn preparation\nChange reference\nECO or ticket\n\n\
         Schematic\nGrid\n2.5 mm\nNet names\nStrict\n"
    );
}

/// A sheet chooses the compact block, ISO 7200's form, ASME Y14.1's on an
/// ANSI or ARCH sheet or one already on it, or no block.
#[test]
fn a_sheet_is_offered_its_standards_blocks_or_none() {
    use DrawingSheetTitleBlockTemplate as Template;
    let on = |standard, template| {
        SchematicSheetFormat::from_standard(standard, SchematicPageOrientation::Landscape)
            .try_update(|draft| draft.title_block.template = template)
            .unwrap()
    };
    let a4 = DrawingSheetStandard::IsoA4;
    for template in [Template::Compact, Template::Standard, Template::None] {
        assert_eq!(
            template_choices(&on(a4, template)),
            [Template::Compact, Template::Standard, Template::None]
        );
    }
    assert_eq!(
        template_choices(&on(a4, Template::AsmeY141)),
        [
            Template::Compact,
            Template::Standard,
            Template::AsmeY141,
            Template::None
        ]
    );
    for standard in [DrawingSheetStandard::AnsiB, DrawingSheetStandard::ArchD] {
        for template in [Template::Compact, Template::Standard, Template::AsmeY141] {
            assert_eq!(
                template_choices(&on(standard, template)),
                [
                    Template::Compact,
                    Template::Standard,
                    Template::AsmeY141,
                    Template::None
                ]
            );
        }
    }
    // The ASME form is named for the standard, whatever size of block the
    // sheet carries.
    assert_eq!(
        template_name(
            &on(DrawingSheetStandard::AnsiD, Template::AsmeY141),
            Template::AsmeY141
        ),
        "ASME Y14.1"
    );
}

/// A revision index ISO 7200 advises against is flagged where it is typed,
/// and kept.
#[test]
fn a_revision_index_with_an_o_is_flagged_and_kept() {
    let mut panel = SheetPanel::new();
    panel.enter("Revision", "O");
    assert_eq!(
        panel.document_value(DrawingSheetTitleFieldId::Revision),
        "O"
    );
    let painted = painted_panel(|ui| sheet_panel(ui, &mut panel.app.state));
    assert!(
        painted.contains(
            "Revision\nO\nISO 7200 advises against I and O in a revision index: they read as \
             1 and 0.\n"
        ),
        "{painted}"
    );
}

/// On the ASME form a revision is held to ASME Y14.35's sequence instead,
/// and flagged, not refused, outside it.
#[test]
fn a_revision_outside_y14_35_is_flagged_and_kept_on_an_asme_sheet() {
    let mut panel = SheetPanel::on_asme_y14_1();
    panel.enter("Revision", "S");
    assert_eq!(
        panel.document_value(DrawingSheetTitleFieldId::Revision),
        "S"
    );
    let painted = painted_panel(|ui| sheet_panel(ui, &mut panel.app.state));
    assert!(
        painted.contains(
            "Revision\nS\nASME Y14.35 letters a revision in capitals from A, without I, O, Q, \
             S, X or Z.\n"
        ),
        "{painted}"
    );
    panel.enter("Revision", "B");
    let painted = painted_panel(|ui| sheet_panel(ui, &mut panel.app.state));
    assert!(!painted.contains("Y14.35"), "{painted}");
}

/// The document's values every sheet letters — owner, number, revision —
/// are typed here too, and each lands on the project as its own undo step
/// without disturbing the others.
#[test]
fn document_values_typed_in_the_panel_land_on_the_project() {
    let mut panel = SheetPanel::new();
    panel.enter("Legal owner", "Whitfield Analog Devices");
    panel.enter("Identification number", "RS-0001-SCH-0042");
    panel.enter("Revision", "B");

    let settings = panel
        .app
        .state
        .model
        .workspace
        .content
        .design_management
        .drawing_sheet_settings()
        .clone();
    assert_eq!(
        settings.title_block_field_values[&DrawingSheetTitleFieldId::Organization],
        "Whitfield Analog Devices"
    );
    assert_eq!(
        settings.title_block_field_values[&DrawingSheetTitleFieldId::DocumentId],
        "RS-0001-SCH-0042"
    );
    assert_eq!(settings.document_control.revision, "B");

    assert!(panel.app.state.undo_project_design().unwrap().is_some());
    assert_eq!(panel.document_value(DrawingSheetTitleFieldId::Revision), "");
    assert!(panel.app.state.undo_project_design().unwrap().is_some());
    assert_eq!(
        panel.document_value(DrawingSheetTitleFieldId::DocumentId),
        ""
    );
    assert_eq!(
        panel.document_value(DrawingSheetTitleFieldId::Organization),
        "Whitfield Analog Devices"
    );
}

/// A date the document control cannot read is refused in its words and
/// changes nothing; the release status is chosen from its list.
#[test]
fn the_document_date_and_status_are_held_to_the_document_controls_rules() {
    let mut panel = SheetPanel::new();
    panel.enter("Date of issue", "18/10/2026");
    assert_eq!(panel.document_value(DrawingSheetTitleFieldId::Date), "");
    assert_eq!(
        panel.app.state.prompt_text(),
        Some("The date must be a calendar date written YYYY-MM-DD.")
    );
    assert!(!panel.app.state.model.can_undo_project_design());

    let refused = apply_drawing_sheet_edit(
        &mut panel.app.state,
        DrawingSheetEdit::Status(DrawingSheetReleaseStatus::Released),
    )
    .unwrap_err();
    assert_eq!(
        refused,
        "A released or withdrawn document needs a revision."
    );

    panel.enter("Revision", "A");
    panel.enter("Date of issue", "2026-10-18");
    apply_drawing_sheet_edit(
        &mut panel.app.state,
        DrawingSheetEdit::Status(DrawingSheetReleaseStatus::Released),
    )
    .unwrap();
    let painted = painted_panel(|ui| sheet_panel(ui, &mut panel.app.state));
    assert!(painted.contains("Document status\nReleased\n"), "{painted}");
    assert!(
        painted.contains("Revision\nA\nDate of issue\n2026-10-18\n"),
        "{painted}"
    );
}

/// On an ANSI sheet on ASME Y14.1's form the panel offers every value its
/// approvals block letters: the engineer and
/// each signature's date on the sheet, the CAGE code and contract number on
/// the project. A signature date is held to the document date's form.
#[test]
fn the_asme_forms_approvals_are_typed_in_the_panel() {
    let mut panel = SheetPanel::on_asme_y14_1();
    let format = panel.app.state.model.active_drawing_sheet().format;
    assert_eq!(
        format.title_block.template,
        DrawingSheetTitleBlockTemplate::AsmeY141
    );
    let painted = painted_panel(|ui| sheet_panel(ui, &mut panel.app.state));
    assert!(painted.contains("Template\nASME Y14.1\n"), "{painted}");
    for label in [
        "Created by",
        "Created date",
        "Checked by",
        "Checked date",
        "Engineer",
        "Engineer date",
        "Approved by",
        "Approved date",
        "Contract number",
        "CAGE code",
    ] {
        assert!(
            painted.contains(&format!("{label}\n")),
            "{label}: {painted}"
        );
    }
    // The ASME form has no document type.
    assert!(!painted.contains("Document type"), "{painted}");

    panel.enter("Engineer", "R. Okafor");
    panel.enter("Engineer date", "2026-10-18");
    panel.enter("Created date", "18/10/2026");
    assert_eq!(
        panel.app.state.prompt_text(),
        Some("The date must be a calendar date written YYYY-MM-DD.")
    );
    panel.enter("CAGE code", "1ABC2");
    panel.enter("Contract number", "N00024-26-C-0001");
    assert_eq!(
        panel.title_value(DrawingSheetTitleFieldId::Engineer),
        "R. Okafor"
    );
    assert_eq!(
        panel.title_value(DrawingSheetTitleFieldId::EngineerDate),
        "2026-10-18"
    );
    assert_eq!(panel.title_value(DrawingSheetTitleFieldId::DrawnDate), "");
    assert_eq!(
        panel.document_value(DrawingSheetTitleFieldId::CageCode),
        "1ABC2"
    );
    assert_eq!(
        panel.document_value(DrawingSheetTitleFieldId::ContractNumber),
        "N00024-26-C-0001"
    );
}

/// The ASME form letters no date of issue, yet a release is refused without
/// one, so the document's revision, date and status are offered on every
/// block that has a document section and an ASME sheet can be released.
#[test]
fn an_asme_sheet_offers_the_release_record_its_block_does_not_letter() {
    let mut panel = SheetPanel::on_asme_y14_1();
    let format = panel.app.state.model.active_drawing_sheet().format;
    assert!(!format.title_field_shown(DrawingSheetTitleFieldId::Date));
    let painted = painted_panel(|ui| sheet_panel(ui, &mut panel.app.state));
    for label in ["Document status\n", "Revision\n", "Date of issue\n"] {
        assert!(painted.contains(label), "{label}: {painted}");
    }

    panel.enter("Revision", "A");
    panel.enter("Date of issue", "2026-10-18");
    apply_drawing_sheet_edit(
        &mut panel.app.state,
        DrawingSheetEdit::Status(DrawingSheetReleaseStatus::Released),
    )
    .unwrap();
    assert_eq!(
        panel.document_value(DrawingSheetTitleFieldId::Date),
        "2026-10-18"
    );
}

/// Fields the sheet does not show offer nothing to type, and a block with no
/// fields at all has no document section.
#[test]
fn only_the_fields_this_block_shows_are_offered() {
    let mut app = RSpiceApp::test_instance();
    let painted = painted_panel(|ui| sheet_panel(ui, &mut app.state));
    assert!(!painted.contains("Classification"), "{painted}");
    assert!(!painted.contains("Checked by"), "{painted}");
    assert!(!painted.contains("Language"), "{painted}");
    // RSpice fills in the sheet number itself, so the only "Sheet" is the
    // section's own heading.
    assert_eq!(painted.matches("Sheet\n").count(), 1, "{painted}");

    apply_drawing_sheet_edit(
        &mut app.state,
        DrawingSheetEdit::TitleBlock(DrawingSheetTitleBlockTemplate::None),
    )
    .unwrap();
    let painted = painted_panel(|ui| sheet_panel(ui, &mut app.state));
    assert!(!painted.contains("Document\n"), "{painted}");
    assert!(!painted.contains("Revision"), "{painted}");
}

/// The grid and net-name characters belong to the open schematic, not to
/// Preferences: each change lands as one undo step, and a new grid moves the
/// snap with it.
#[test]
fn the_open_schematics_grid_and_net_names_change_in_the_panel() {
    use rspice_app_state::state::{NetNamingPolicy, SchematicGridPitch};

    let mut app = RSpiceApp::test_instance();
    apply_schematic_edit(
        &mut app.state.model,
        &mut app.state.workbench,
        SchematicEdit::Grid(SchematicGridPitch::Mm1_25),
    );
    apply_schematic_edit(
        &mut app.state.model,
        &mut app.state.workbench,
        SchematicEdit::NetNameCharacters(NetNamingPolicy::SpiceCompatibleRelaxed),
    );
    // What the edits raised is answered as the shell answers a contribution.
    app.after_contribution();
    let schematic = &app.state.model.schematic;
    let policy = &schematic.document().document_policy;
    assert_eq!(policy.grid_pitch, SchematicGridPitch::Mm1_25);
    assert_eq!(policy.net_naming, NetNamingPolicy::SpiceCompatibleRelaxed);
    assert_eq!(schematic.document().grid_size, 5);
    assert_eq!(schematic.session.editor.snap_engine.grid_size, 5);
    assert_eq!(app.state.design.schematic_snap.grid_size, 5);
    let painted = painted_panel(|ui| sheet_panel(ui, &mut app.state));
    assert!(
        painted.ends_with("Grid\n1.25 mm\nNet names\nRelaxed\n"),
        "{painted}"
    );

    assert!(app.state.model.schematic.undo());
    let policy = &app.state.model.schematic.document().document_policy;
    assert_eq!(policy.net_naming, NetNamingPolicy::StrictCaseSensitive);
    assert_eq!(policy.grid_pitch, SchematicGridPitch::Mm1_25);
}

/// A typed title value lands when the field is left, as one undo step; the
/// keystrokes before it are not transactions.
#[test]
fn a_title_value_typed_and_entered_lands_on_the_sheet_as_one_undo_step() {
    let mut panel = SheetPanel::new();
    panel.type_into("Created by", "J. Whitfield");
    assert_eq!(panel.title_value(DrawingSheetTitleFieldId::DrawnBy), "");
    assert!(!panel.app.state.model.can_undo_project_design());

    panel.pass(vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
    assert_eq!(
        panel.title_value(DrawingSheetTitleFieldId::DrawnBy),
        "J. Whitfield"
    );

    assert!(panel.app.state.undo_project_design().unwrap().is_some());
    assert_eq!(panel.title_value(DrawingSheetTitleFieldId::DrawnBy), "");
    assert!(!panel.app.state.model.can_undo_project_design());
}

#[test]
fn escape_abandons_a_typed_title_value() {
    let mut panel = SheetPanel::new();
    panel.type_into("Created by", "J. Whitfield");
    panel.pass(vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
    panel.pass(Vec::new());
    assert_eq!(panel.title_value(DrawingSheetTitleFieldId::DrawnBy), "");
    assert!(!panel.app.state.model.can_undo_project_design());
}

/// A value pasted decomposed lands composed, the "é" it reads stored as the
/// one character a typed one is, on the sheet and on the project alike; the
/// same value entered decomposed again over it changes nothing.
#[test]
fn a_decomposed_title_value_lands_composed() {
    let mut panel = SheetPanel::new();
    panel.enter("Created by", " Rene\u{301} Cafe\u{301} ");
    panel.enter("Legal owner", "Re\u{301}seau Analogique");
    assert_eq!(
        panel.title_value(DrawingSheetTitleFieldId::DrawnBy),
        "Ren\u{e9} Caf\u{e9}"
    );
    assert_eq!(
        panel.document_value(DrawingSheetTitleFieldId::Organization),
        "R\u{e9}seau Analogique"
    );

    panel.enter("Created by", "Rene\u{301} Cafe\u{301}");
    assert!(panel.app.state.undo_project_design().unwrap().is_some());
    assert!(panel.app.state.undo_project_design().unwrap().is_some());
    assert!(!panel.app.state.model.can_undo_project_design());
}

/// Selecting something on the canvas mid-edit swaps the panel in the same
/// frame; what was typed still lands on the sheet it was typed on.
#[test]
fn a_value_still_being_typed_lands_when_the_panel_moves_on() {
    let mut panel = SheetPanel::new();
    panel.type_into("Created by", "J. Whitfield");
    commit_pending_sheet_text(
        &panel.ctx,
        &mut panel.app.state.model,
        &mut panel.app.state.workbench,
    );
    assert_eq!(
        panel.title_value(DrawingSheetTitleFieldId::DrawnBy),
        "J. Whitfield"
    );
}

/// A value typed on one sheet is dropped, not written, once another sheet is
/// active.
#[test]
fn a_value_typed_on_one_sheet_never_lands_on_another() {
    let mut panel = SheetPanel::new();
    let key = panel.app.state.model.workspace.content.active_key();
    let designs = &mut panel.app.state.model.workspace.content.design_management;
    let first = designs
        .bootstrap_for_cell_view(&key, "Sheet 1", [])
        .unwrap();
    let catalog = designs.sheet_catalog_mut(&key).unwrap();
    let second = catalog
        .create_sheet(
            SheetDefinition {
                name: "Sheet 2".to_owned(),
            },
            Some(first),
        )
        .unwrap();
    catalog.set_active(first).unwrap();

    panel.type_into("Created by", "J. Whitfield");
    panel
        .app
        .state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog_mut(&key)
        .unwrap()
        .set_active(second)
        .unwrap();
    commit_pending_sheet_text(
        &panel.ctx,
        &mut panel.app.state.model,
        &mut panel.app.state.workbench,
    );

    assert_eq!(panel.title_value(DrawingSheetTitleFieldId::DrawnBy), "");
    assert!(!panel.app.state.model.can_undo_project_design());
}

/// The Size field names the size, and its menu names each standard with its
/// oriented size. A choice from the menu lands on the sheet at once.
#[test]
fn a_size_chosen_in_the_panel_lands_on_the_sheet() {
    let mut panel = SheetPanel::new();
    apply_drawing_sheet_edit(
        &mut panel.app.state,
        DrawingSheetEdit::Size(DrawingSheetStandard::IsoA3),
    )
    .unwrap();
    let open = panel.open("Size");
    assert!(open.contains("Size\nISO A3\n"), "{open}");
    for entry in ["ISO A3 · 420 × 297 mm\n", "ISO A4 · 297 × 210 mm\n"] {
        assert!(open.contains(entry), "{open}");
    }
    panel.click_text("ISO A4 · 297 × 210 mm");
    panel.pass(Vec::new());
    assert_eq!(
        sheet_format(&panel.app.state).authored_size.label(),
        "ISO A4"
    );
    assert!(
        panel.words().contains("Size\nISO A4\n"),
        "{}",
        panel.words()
    );
}

/// A read-only sheet states the same properties, with nothing to operate.
#[test]
fn a_read_only_sheet_states_its_properties_without_controls() {
    let mut app = RSpiceApp::test_instance();
    app.state.model.safe_mode.activate(
        rspice_app_state::state::write_policy::LocalSafeModeOptions {
            open_project_read_only: true,
            ..Default::default()
        },
        String::new(),
    );
    assert!(app.state.model.schematic_edit_read_only());

    let painted = painted_panel(|ui| sheet_panel(ui, &mut app.state));
    assert!(painted.starts_with("Sheet\nSize\nISO A4"), "{painted}");
    let controls = accesskit_nodes(|ui| sheet_panel(ui, &mut app.state))
        .into_iter()
        .filter(|(_, node)| {
            matches!(
                node.role(),
                egui::accesskit::Role::ComboBox | egui::accesskit::Role::TextInput
            )
        })
        .count();
    assert_eq!(controls, 0);
}

/// Checks add a section only for this sheet's findings, and never the
/// toolbar's Check cellview button.
#[test]
fn checks_appear_only_for_findings_on_this_sheet() {
    let mut app = RSpiceApp::test_instance();
    rspice_app_state::workbench::examples::load_example(
        "RC Lowpass Filter",
        &mut app.state.model.schematic,
    );
    app.execute_command_key(DesignCommand::CheckCellview.key());
    let clean = painted_panel(|ui| sheet_panel(ui, &mut app.state));
    assert!(!clean.contains("Checks"), "{clean}");

    app.state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .pop();
    app.execute_command_key(DesignCommand::CheckCellview.key());
    let painted = painted_panel(|ui| sheet_panel(ui, &mut app.state));
    assert!(painted.contains("Checks\n"), "{painted}");
    assert!(painted.contains("Connectivity\n"), "{painted}");
    assert!(!painted.contains("Check cellview"), "{painted}");
}

fn sheet_format(state: &AppState) -> SchematicSheetFormat {
    state.model.active_drawing_sheet().format
}

/// A size the standard list does not hold is typed where the size is: the
/// sheet turns to a one-off size of its own edges, each edge lands as one
/// undo step, the edges stand the sheet the way they are typed, and the size
/// is named and saved to the project's custom sizes from the same rows.
#[test]
fn a_custom_size_is_typed_in_the_panel_and_saved_to_custom_sizes() {
    let mut panel = SheetPanel::new();
    let (width_um, height_um) = sheet_format(&panel.app.state).oriented_dimensions_um();
    apply_drawing_sheet_edit(
        &mut panel.app.state,
        DrawingSheetEdit::CustomSize {
            width_um,
            height_um,
        },
    )
    .unwrap();
    let painted = painted_panel(|ui| sheet_panel(ui, &mut panel.app.state));
    assert!(
        painted.contains(
            "Size\nCustom size\nWidth (mm)\n297\nHeight (mm)\n210\n\
             Size name\nOne-off custom size\nSave size\nProject\nPersonal\n"
        ),
        "{painted}"
    );

    panel.enter("Width (mm)", "250");
    panel.enter("Height (mm)", "400");
    let format = sheet_format(&panel.app.state);
    assert_eq!(format.oriented_dimensions_um(), (250_000, 400_000));
    assert_eq!(format.orientation, SchematicPageOrientation::Portrait);
    assert!(panel.app.state.undo_project_design().unwrap().is_some());
    assert_eq!(
        sheet_format(&panel.app.state).oriented_dimensions_um(),
        (250_000, 210_000)
    );
    panel.enter("Height (mm)", "400");

    panel.enter("Size name", "Lab panel");
    apply_drawing_sheet_edit(
        &mut panel.app.state,
        DrawingSheetEdit::SaveCustomSize(rspice_app_state::state::DrawingSheetPresetScope::Project),
    )
    .unwrap();
    let settings = panel
        .app
        .state
        .model
        .workspace
        .content
        .design_management
        .drawing_sheet_settings()
        .clone();
    assert_eq!(settings.presets.len(), 1);
    assert_eq!(settings.presets[0].name, "Lab panel");
    let painted = painted_panel(|ui| sheet_panel(ui, &mut panel.app.state));
    assert!(
        painted.contains("Size\nLab panel\nOrientation\nPortrait\n"),
        "{painted}"
    );
    assert!(!painted.contains("Width (mm)"), "{painted}");
}

fn project_sizes(state: &AppState) -> Vec<String> {
    state
        .model
        .workspace
        .content
        .design_management
        .drawing_sheet_settings()
        .presets
        .iter()
        .map(|preset| preset.name.clone())
        .collect()
}

/// Saving a one-off size as a personal size adds it to the person's own list
/// and nothing to the project's, and the sheet keeps the size under the name
/// it was saved by. Once a sheet picks it, the project carries a copy, and
/// the Size menu offers that size once rather than as both the project's and
/// the person's.
#[test]
fn save_as_personal_size_saves_only_that_and_the_menu_lists_each_size_once() {
    let mut panel = SheetPanel::new();
    for edit in [
        DrawingSheetEdit::CustomSize {
            width_um: 250_000,
            height_um: 400_000,
        },
        DrawingSheetEdit::CustomSizeName("Lab panel".to_owned()),
        DrawingSheetEdit::SaveCustomSize(rspice_app_state::state::DrawingSheetPresetScope::User),
    ] {
        apply_drawing_sheet_edit(&mut panel.app.state, edit).unwrap();
    }
    let personal = panel
        .app
        .state
        .model
        .preferences
        .drawing_sheet_personal_preferences()
        .presets;
    assert_eq!(
        personal
            .iter()
            .map(|preset| preset.name.as_str())
            .collect::<Vec<_>>(),
        ["Lab panel"]
    );
    assert!(project_sizes(&panel.app.state).is_empty());
    assert_eq!(
        sheet_format(&panel.app.state).authored_size.label(),
        "Lab panel"
    );

    // Back on a standard size, the menu offers the person's size once.
    apply_drawing_sheet_edit(
        &mut panel.app.state,
        DrawingSheetEdit::Size(DrawingSheetStandard::IsoA4),
    )
    .unwrap();
    panel.open("Size");
    let offered = |panel: &SheetPanel| {
        panel
            .named
            .iter()
            .filter(|name| name.contains("Lab panel"))
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(offered(&panel), ["Lab panel \u{00b7} personal"]);
    apply_drawing_sheet_edit(
        &mut panel.app.state,
        DrawingSheetEdit::Preset(Box::new(personal[0].clone())),
    )
    .unwrap();
    assert_eq!(project_sizes(&panel.app.state), ["Lab panel"]);
    assert_eq!(
        sheet_format(&panel.app.state).authored_size.label(),
        "Lab panel"
    );

    // The project's copy and the person's are one size, listed once.
    apply_drawing_sheet_edit(
        &mut panel.app.state,
        DrawingSheetEdit::Size(DrawingSheetStandard::IsoA4),
    )
    .unwrap();
    panel.pass(vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
    panel.open("Size");
    assert_eq!(offered(&panel), ["Lab panel \u{00b7} project"]);
}

/// Today beside the date of issue writes today's date there at once, in the
/// one form the document control reads, as one undo step.
#[test]
fn today_fills_the_date_of_issue_with_todays_date() {
    use rspice_app_state::time_compat::{local_iso_date, with_unix_epoch};
    let mut panel = SheetPanel::new();
    panel.pass(Vec::new());
    let field = panel.controls["Date of issue"];
    let today = egui::pos2(field.right() + 4.0 + field.height() / 2.0, field.center().y);
    // 2026-03-14 12:00 UTC: the 14th or the 15th on the reader's calendar.
    let epoch = Ok(std::time::Duration::from_secs(1_773_489_600));
    with_unix_epoch(epoch, || panel.click_at(today));
    let expected = with_unix_epoch(epoch, local_iso_date).unwrap();
    assert!(
        ["2026-03-14", "2026-03-15"].contains(&expected.as_str()),
        "{expected}"
    );
    let stored = |panel: &SheetPanel| {
        stored_title_value(
            &panel.app.state.model,
            &sheet_format(&panel.app.state),
            DrawingSheetTitleFieldId::Date,
        )
    };
    assert_eq!(stored(&panel), expected);
    panel.pass(Vec::new());
    assert!(panel.words().contains(&format!("{expected}\n")));
    assert!(panel.app.state.undo_project_design().unwrap().is_some());
    assert_eq!(stored(&panel), "");
}

/// An edge the sheet cannot have is refused in the words that say why, and
/// changes nothing.
#[test]
fn an_edge_the_sheet_cannot_have_is_refused_in_its_words() {
    let mut panel = SheetPanel::new();
    apply_drawing_sheet_edit(
        &mut panel.app.state,
        DrawingSheetEdit::CustomSize {
            width_um: 297_000,
            height_um: 210_000,
        },
    )
    .unwrap();
    let before = sheet_format(&panel.app.state);
    panel.enter("Width (mm)", "twelve");
    assert_eq!(
        panel.app.state.prompt_text(),
        Some("Use a decimal physical dimension.")
    );
    panel.enter("Width (mm)", "3000");
    assert_eq!(
        panel.app.state.prompt_text(),
        Some("Sheet edges must be between 50.8 mm and 2540 mm.")
    );
    assert_eq!(sheet_format(&panel.app.state), before);
}

/// The frame of the sheet's standard, its zones, its marks and the unit its
/// sizes are stated in are chosen in the panel, each as one undo step. A
/// sheet without a frame offers neither zones nor marks.
#[test]
fn the_frame_its_zones_its_marks_and_the_units_are_chosen_in_the_panel() {
    let mut app = RSpiceApp::test_instance();
    for edit in [
        DrawingSheetEdit::Zones(false),
        DrawingSheetEdit::CentringMarks(false),
        DrawingSheetEdit::Units(rspice_app_state::state::DrawingSheetDisplayUnit::Inches),
    ] {
        apply_drawing_sheet_edit(&mut app.state, edit).unwrap();
    }
    let format = sheet_format(&app.state);
    assert_eq!(
        format.zones.mode,
        rspice_app_state::state::DrawingSheetZoneMode::None
    );
    assert!(!format.marks.centring);
    let painted = painted_panel(|ui| sheet_panel(ui, &mut app.state));
    assert!(
        painted
            .contains("Frame\nISO 5457 frame\nZones\nNone\nCentring marks\nNone\nUnits\nInches\n"),
        "{painted}"
    );
    assert!(painted.contains("Size\nISO A4\n"), "{painted}");
    // The size menu states every size in the sheet's unit.
    let mut inches = SheetPanel::new();
    apply_drawing_sheet_edit(
        &mut inches.app.state,
        DrawingSheetEdit::Units(rspice_app_state::state::DrawingSheetDisplayUnit::Inches),
    )
    .unwrap();
    let menu = inches.open("Size");
    assert!(menu.contains("ISO A4 · 11.69291 × 8.26772 in\n"), "{menu}");

    apply_drawing_sheet_edit(
        &mut app.state,
        DrawingSheetEdit::Frame(rspice_app_state::state::DrawingSheetBorderTemplate::None),
    )
    .unwrap();
    let painted = painted_panel(|ui| sheet_panel(ui, &mut app.state));
    assert!(painted.contains("Frame\nNone\nUnits\n"), "{painted}");
    assert!(!painted.contains("Zones"), "{painted}");
    assert!(
        apply_drawing_sheet_edit(&mut app.state, DrawingSheetEdit::Zones(true)).is_err(),
        "a sheet without a frame has no zones"
    );

    for _ in 0..4 {
        assert!(app.state.undo_project_design().unwrap().is_some());
    }
    assert_eq!(
        sheet_format(&app.state).zones.mode,
        rspice_app_state::state::DrawingSheetZoneMode::Automatic
    );
}

/// An ANSI sheet takes ASME Y14.1's frame: its marks are microfilm arrows,
/// and the binding margin its standard allows is chosen beside them.
#[test]
fn an_asme_sheet_offers_its_arrows_and_its_binding_margin() {
    let mut app = RSpiceApp::test_instance();
    apply_drawing_sheet_edit(
        &mut app.state,
        DrawingSheetEdit::Size(DrawingSheetStandard::AnsiB),
    )
    .unwrap();
    let painted = painted_panel(|ui| sheet_panel(ui, &mut app.state));
    assert!(
        painted.contains(
            "Frame\nASME Y14.1 border\nZones\n4 × 2\nMicrofilm arrows\nNone\n\
             Binding margin\nNone\n"
        ),
        "{painted}"
    );
    apply_drawing_sheet_edit(&mut app.state, DrawingSheetEdit::BindingMargin(true)).unwrap();
    let format = sheet_format(&app.state);
    assert!(format.binding_margin);
    assert_eq!(format.margins().left_um, 19_050);
}

/// A sheet follows the project default until it is given a format of its
/// own, and can be put back on the default from the same row.
#[test]
fn a_sheet_follows_the_project_default_until_it_takes_its_own_format() {
    let mut app = RSpiceApp::test_instance();
    apply_drawing_sheet_edit(
        &mut app.state,
        DrawingSheetEdit::Size(DrawingSheetStandard::IsoA3),
    )
    .unwrap();
    let format = sheet_format(&app.state);
    assert_eq!(
        format.inheritance,
        rspice_app_state::state::DrawingSheetInheritance::Explicit
    );
    let painted = painted_panel(|ui| sheet_panel(ui, &mut app.state));
    assert!(painted.contains("Format from\nThis sheet\n"), "{painted}");

    apply_drawing_sheet_edit(&mut app.state, DrawingSheetEdit::FollowProjectDefault(true)).unwrap();
    let format = sheet_format(&app.state);
    assert_eq!(
        format.inheritance,
        rspice_app_state::state::DrawingSheetInheritance::ProjectDefault
    );
    assert_eq!(format.authored_size.label(), "ISO A4");
    let painted = painted_panel(|ui| sheet_panel(ui, &mut app.state));
    assert!(
        painted.contains("Format from\nProject default\n"),
        "{painted}"
    );
}

/// The boxes a form leaves optional are shown and hidden from one row, and a
/// box shown offers its value where its kind of value is typed: Checked by
/// on the sheet, the language on the document. A box the form requires
/// stays.
#[test]
fn the_optional_boxes_are_shown_and_hidden_in_the_panel() {
    let mut panel = SheetPanel::on_iso_7200();
    for edit in [
        DrawingSheetEdit::BoxShown(DrawingSheetTitleFieldId::CheckedBy, true),
        DrawingSheetEdit::BoxShown(DrawingSheetTitleFieldId::Language, true),
        DrawingSheetEdit::BoxShown(DrawingSheetTitleFieldId::Revision, false),
    ] {
        apply_drawing_sheet_edit(&mut panel.app.state, edit).unwrap();
    }
    let painted = painted_panel(|ui| sheet_panel(ui, &mut panel.app.state));
    assert!(
        painted.contains("Optional boxes\n4 of 6 shown\nCreated by\n\nChecked by\n\n"),
        "{painted}"
    );
    assert!(
        painted.contains("Date of issue\nYYYY-MM-DD\n\nLanguage\n\n"),
        "{painted}"
    );
    // The revision leaves the block, not the document: a release still
    // needs one, so it is still typed with the document's values.
    assert!(painted.contains("Revision\n\nDate of issue\n"), "{painted}");
    assert!(
        !panel
            .app
            .state
            .model
            .active_drawing_sheet()
            .format
            .title_field_shown(DrawingSheetTitleFieldId::Revision)
    );

    panel.enter("Language", "en");
    assert_eq!(
        panel.document_value(DrawingSheetTitleFieldId::Language),
        "en"
    );
    assert_eq!(
        apply_drawing_sheet_edit(
            &mut panel.app.state,
            DrawingSheetEdit::BoxShown(DrawingSheetTitleFieldId::DrawnBy, false),
        )
        .unwrap_err(),
        "ISO 7200 makes this field mandatory on its form."
    );
}

/// Optional boxes open as a checklist with each optional box ticked where it
/// is shown. A tick shows or hides that one box, and the list stays open for
/// the next one.
#[test]
fn the_optional_boxes_are_a_checklist() {
    let mut panel = SheetPanel::on_iso_7200();
    let shown = |panel: &SheetPanel, field: DrawingSheetTitleFieldId| {
        panel
            .app
            .state
            .model
            .active_drawing_sheet()
            .format
            .title_field_shown(field)
    };
    assert!(!shown(&panel, DrawingSheetTitleFieldId::CheckedBy));
    let open = panel.open("Optional boxes");
    assert!(open.contains("Optional boxes\n3 of 6 shown\n"), "{open}");
    assert!(open.contains("Checked by\n"), "{open}");

    panel.click_text("Checked by");
    panel.pass(Vec::new());
    assert!(shown(&panel, DrawingSheetTitleFieldId::CheckedBy));
    let words = panel.words();
    assert!(words.contains("Optional boxes\n4 of 6 shown\n"), "{words}");
    // Still open: the next box is a tick away.
    assert!(words.contains("Language\n"), "{words}");
    assert!(panel.app.state.undo_project_design().unwrap().is_some());
    assert!(!shown(&panel, DrawingSheetTitleFieldId::CheckedBy));
}

/// The change order a revision answers to is the document's, typed with the
/// rest of its values.
#[test]
fn the_change_reference_is_typed_with_the_documents_values() {
    let mut panel = SheetPanel::new();
    panel.enter("Change reference", "ECO-1042");
    assert_eq!(
        panel
            .app
            .state
            .model
            .workspace
            .content
            .design_management
            .drawing_sheet_settings()
            .document_control
            .change_reference,
        "ECO-1042"
    );
    assert!(panel.app.state.undo_project_design().unwrap().is_some());
}

/// What a size leaves outside the drawing area is one finding on the
/// Problems page, with the way to the first object and to the review of them
/// all, and nothing under the size: Size reads as a plain row. Every sheet of
/// the drawing is checked, a sheet never shown too, and a sheet deleted takes
/// its finding with it.
#[test]
fn content_outside_the_drawing_area_is_a_problem_not_a_line_under_the_size() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    // 12 mm from the left edge: on the paper, outside ISO 5457's 20 mm
    // filing border.
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(rspice_app_state::state::Wire::new(
            31,
            vec![
                rspice_app_state::state::Point::new(-92, 100),
                rspice_app_state::state::Point::new(-88, 100),
            ],
        ));
    let facts = app.state.slot_facts();
    app.state.model.refresh_sheet_overflow(facts);

    {
        let listed =
            rspice_app_state::workbench::app_state::diagnostic_store::listing::listing(&app.state);
        assert_eq!(listed.len(), 1, "the sheet's overflow is listed once");
        let row = listed.row(0).expect("the one finding");
        assert_eq!(
            row.message,
            "1 object lies outside the drawing area of ISO A4."
        );
        assert_eq!(row.details, "1 lies outside the border.");
        assert_eq!(
            row.verbs
                .iter()
                .map(|verb| verb.label.as_str())
                .collect::<Vec<_>>(),
            ["Show first", "Review all\u{2026}"]
        );
    }

    let painted = painted_panel(|ui| sheet_panel(ui, &mut app.state));
    assert!(
        painted.contains("Size\nISO A4\nOrientation\n"),
        "nothing stands between Size and Orientation: {painted}"
    );
    assert!(
        !painted.contains("outside the drawing area") && !painted.contains("Review all"),
        "{painted}"
    );

    // A second sheet, never shown, with an object of its own outside its
    // border.
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(rspice_app_state::state::Wire::new(
            32,
            vec![
                rspice_app_state::state::Point::new(-92, 140),
                rspice_app_state::state::Point::new(-88, 140),
            ],
        ));
    let key = app
        .state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let designs = &mut app.state.model.workspace.content.design_management;
    let first = designs
        .bootstrap_for_cell_view(&key, "Sheet 1", [31, 32])
        .expect("first sheet");
    let catalog = designs.sheet_catalog_mut(&key).expect("sheet catalog");
    let second = catalog
        .create_sheet(
            SheetDefinition {
                name: "Sheet 2".to_owned(),
            },
            Some(first),
        )
        .expect("second sheet");
    catalog
        .assign_objects(catalog.revision(), second, [32])
        .expect("the wire goes to Sheet 2");
    catalog.set_active(first).expect("Sheet 1 in front");
    let facts = app.state.slot_facts();
    app.state.model.refresh_sheet_overflow(facts);
    let rows = |state: &AppState| {
        let listed =
            rspice_app_state::workbench::app_state::diagnostic_store::listing::listing(state);
        let mut rows = (0..listed.len())
            .filter_map(|index| listed.row(index))
            .map(|row| (row.subject.clone(), row.message.to_owned()))
            .collect::<Vec<_>>();
        rows.sort();
        rows
    };
    let one = "1 object lies outside the drawing area of ISO A4.".to_owned();
    assert_eq!(
        rows(&app.state),
        [
            ("Sheet 1".to_owned(), one.clone()),
            ("Sheet 2".to_owned(), one)
        ],
        "each sheet is one finding, Sheet 2 though it was never shown"
    );

    // Deleting Sheet 2 moves its wire to Sheet 1: Sheet 2's finding goes,
    // and Sheet 1 counts both.
    let catalog = app
        .state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog_mut(&key)
        .expect("sheet catalog");
    catalog
        .delete_sheet(
            catalog.revision(),
            second,
            rspice_app_state::state::SheetDeleteResolution::MoveObjectsTo(first),
        )
        .expect("Sheet 2 is deleted");
    let facts = app.state.slot_facts();
    app.state.model.refresh_sheet_overflow(facts);
    assert_eq!(
        rows(&app.state),
        [(
            "Sheet 1".to_owned(),
            "2 objects lie outside the drawing area of ISO A4.".to_owned()
        )],
        "a deleted sheet leaves no finding"
    );
}

/// Lettering never shrinks to fit, so a value longer than its cell prints cut
/// short, and its row says so. An ANSI A sheet bound with the binding margin
/// steps down to the form's 6.25 in block, whose Created by cell holds a
/// twelve-character name and not a twenty-five-character one.
#[test]
fn a_value_the_block_cuts_short_says_so_under_its_row() {
    use rspice_app_state::state::DRAWING_SHEET_TITLE_VALUE_CUT_ADVISORY as CUT;

    let mut panel = SheetPanel::new();
    for edit in [
        DrawingSheetEdit::Size(DrawingSheetStandard::AnsiA),
        DrawingSheetEdit::BindingMargin(true),
    ] {
        apply_drawing_sheet_edit(&mut panel.app.state, edit).unwrap();
    }

    panel.enter("Created by", "J. Whitfield");
    let painted = painted_panel(|ui| sheet_panel(ui, &mut panel.app.state));
    assert!(painted.contains("Created by\nJ. Whitfield\n"), "{painted}");
    assert!(!painted.contains(CUT), "{painted}");

    panel.enter("Created by", "Christopher Featherstones");
    let painted = painted_panel(|ui| sheet_panel(ui, &mut panel.app.state));
    assert!(
        painted.contains("Created by\nChristopher Featherstones\n")
            && painted.contains(&format!("Christopher Featherstones\n{CUT}\n")),
        "{painted}"
    );
    assert_eq!(painted.matches(CUT).count(), 1, "{painted}");
}

/// Sheet properties ask the panel to bring its Sheet section into view, and
/// the panel does so the next time it shows, once.
#[test]
fn the_panel_brings_its_sheet_section_into_view_once_when_asked() {
    let mut app = RSpiceApp::test_instance();
    let state = &mut app.state;
    rspice_app_sheets::workbench::app::actions::sheets::reveal_sheet_properties_on(
        &mut state.model,
        &mut state.workbench,
        &mut state.sheets.reveal_sheet_section,
    );
    assert!(app.state.sheets.reveal_sheet_section);
    let painted = painted_panel(|ui| sheet_panel(ui, &mut app.state));
    assert!(painted.starts_with("Sheet\nSize\n"), "{painted}");
    assert!(!app.state.sheets.reveal_sheet_section);
}

/// A PNG file of a picture three times as wide as it is high, written where
/// a picker can choose it.
#[cfg(not(target_arch = "wasm32"))]
fn logo_file() -> (std::path::PathBuf, Vec<u8>) {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 6, 2);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[0x40; 6 * 2 * 4]).unwrap();
    writer.finish().unwrap();
    let folder = std::env::temp_dir().join(format!("rspice-logo-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("acme.png");
    std::fs::write(&path, &bytes).unwrap();
    (path, bytes)
}

/// Every picture the canvas paints for `state`'s sheet, where it stands on
/// screen, and the title block's rectangle there.
fn canvas_pictures(state: &AppState) -> (Vec<egui::Rect>, egui::Rect) {
    use rspice_schematic_editor::view::drawing_sheet::{DrawingSheetCanvas, draw_base};
    use rspice_schematic_editor::view::viewport::Viewport;
    let sheet = state.model.active_drawing_sheet();
    let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(2_000.0, 1_400.0));
    let viewport = Viewport {
        offset: egui::vec2(200.0, 100.0).to_pos2(),
        zoom: 1.0,
        bounds,
    };
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let frame = || {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(bounds),
                ..Default::default()
            },
            |ui| {
                draw_base(
                    &ui.ctx().layer_painter(egui::LayerId::background()),
                    bounds,
                    &viewport,
                    DrawingSheetCanvas {
                        layers: Default::default(),
                        grid: state.design.grid,
                        grid_size: 10,
                    },
                    &sheet,
                    || state.model.title_block_fields(&sheet),
                );
            },
        )
    };
    drop(frame());
    let pictures = frame()
        .shapes
        .into_iter()
        .filter_map(|clipped| match clipped.shape {
            egui::Shape::Mesh(mesh) if mesh.texture_id != egui::TextureId::default() => {
                Some(mesh.calc_bounds())
            }
            _ => None,
        })
        .collect();
    let block = sheet.geometry.title_block.unwrap().screen_rect(&viewport);
    (pictures, block)
}

/// The logo the printed page of `state`'s sheet carries in its title block,
/// where it stands on the page, and the owner's cell there, in micrometres
/// from the paper's top-left corner.
fn printed_logo(state: &AppState) -> Option<([u64; 4], [u64; 4])> {
    use rspice_hardcopy::render::{HardcopySceneMetadata, ScenePrimitive, scene_from_resolved};
    use rspice_hardcopy_contract::{
        HardcopyScope, OutsideSheetContentPolicy, SchematicHardcopyExtent, SchematicHardcopySetup,
    };
    let source_key = format!(
        "project:{}:cell-view:{}",
        state.model.workspace.content.project.id().as_uuid(),
        state.model.workspace.content.active_key()
    );
    let resolved = crate::feature_tests::hardcopy::resolve_retained_hardcopy_source(
        state,
        &source_key,
        HardcopyScope::CurrentSheet,
    )
    .unwrap();
    let scene = scene_from_resolved(
        &resolved,
        resolved.default_print_mapping(),
        SchematicHardcopySetup::new(
            SchematicHardcopyExtent::AuthoredDrawingSheet,
            OutsideSheetContentPolicy::Ask,
            false,
            false,
            false,
            true,
            false,
            false,
        ),
        HardcopySceneMetadata::try_new("Logo", "RSpice feature tests").unwrap(),
    )
    .unwrap();
    let rasters = scene
        .primitives()
        .iter()
        .filter_map(|primitive| match primitive {
            ScenePrimitive::RasterImage { rect, .. } => Some([
                rect.x.micrometres(),
                rect.y.micrometres(),
                rect.width.micrometres(),
                rect.height.micrometres(),
            ]),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(rasters.len() <= 1, "{rasters:?}");
    let sheet = state.model.active_drawing_sheet();
    let block = sheet.geometry.physical.title_block.unwrap();
    let (layout, _) = rspice_app_state::state::drawing_sheet_title_layout_with_owner_logo(
        &sheet.format,
        &sheet.geometry.physical,
        sheet.owner_logo.as_ref(),
    )
    .unwrap();
    let cell = layout.cell(DrawingSheetTitleFieldId::Organization).unwrap();
    let owner_cell = [
        block.x_um as u64 + cell.x_um,
        block.y_um as u64 + cell.y_um,
        cell.width_um,
        cell.height_um,
    ];
    rasters.first().map(|raster| (*raster, owner_cell))
}

/// Title block's Logo row: Import… puts a PNG picture in the owner's cell of
/// every form, on the canvas and on the printed page, Remove takes it out of
/// both, and undo puts it back.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_imported_logo_stands_in_every_forms_owner_cell_until_it_is_removed() {
    use rspice_app_services::io::file_exchange::{ScriptedChoice, script_next_choice};
    use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId;
    let (path, bytes) = logo_file();
    let mut panel = SheetPanel::new();
    // The drawing is the document in view, which Print prints.
    let reference = panel.app.state.model.workspace.content.active_view.clone();
    panel
        .app
        .state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::CellView(reference));
    panel.pass(Vec::new());
    assert!(panel.words().contains("Logo\nNone\n"), "{}", panel.words());
    assert!(canvas_pictures(&panel.app.state).0.is_empty());
    assert_eq!(printed_logo(&panel.app.state), None);

    script_next_choice(ScriptedChoice::Chose(path));
    panel.click_text("Import\u{2026}");
    panel.pass(Vec::new());
    let logo = panel
        .app
        .state
        .model
        .active_drawing_sheet()
        .owner_logo
        .expect("the picked picture is the project's logo");
    assert_eq!(logo.png(), bytes.as_slice());
    panel.pass(Vec::new());
    assert!(
        panel.words().contains("Logo\nImport\u{2026}\nRemove\n"),
        "{}",
        panel.words()
    );

    let in_every_form = |state: &mut AppState| {
        for edits in [
            vec![DrawingSheetEdit::TitleBlock(
                DrawingSheetTitleBlockTemplate::Compact,
            )],
            vec![DrawingSheetEdit::TitleBlock(
                DrawingSheetTitleBlockTemplate::Standard,
            )],
            vec![
                DrawingSheetEdit::Size(DrawingSheetStandard::AnsiB),
                DrawingSheetEdit::TitleBlock(DrawingSheetTitleBlockTemplate::AsmeY141),
            ],
        ] {
            for edit in edits {
                let _ = apply_drawing_sheet_edit(state, edit);
            }
            let template = state
                .model
                .active_drawing_sheet()
                .format
                .title_block
                .template;
            let (pictures, block) = canvas_pictures(state);
            let [picture] = pictures[..] else {
                panic!("{template:?}: the canvas paints {pictures:?}");
            };
            assert!(block.contains_rect(picture), "{template:?}");
            let ([x, y, width, height], [left, top, cell_width, cell_height]) =
                printed_logo(state).unwrap_or_else(|| panic!("{template:?} prints no logo"));
            assert!(
                x > left
                    && y > top
                    && x + width < left + cell_width
                    && y + height < top + cell_height,
                "{template:?}: the printed logo stands outside the owner's cell"
            );
        }
    };
    in_every_form(&mut panel.app.state);

    panel.pass(Vec::new());
    panel.click_text("Remove");
    panel.pass(Vec::new());
    assert_eq!(
        panel.app.state.model.active_drawing_sheet().owner_logo,
        None
    );
    assert!(canvas_pictures(&panel.app.state).0.is_empty());
    assert_eq!(printed_logo(&panel.app.state), None);

    assert!(panel.app.state.undo_project_design().unwrap().is_some());
    assert_eq!(
        panel.app.state.model.active_drawing_sheet().owner_logo,
        Some(logo)
    );
    assert_eq!(canvas_pictures(&panel.app.state).0.len(), 1);
    assert!(printed_logo(&panel.app.state).is_some());
}

/// With nothing selected the sheet's fields start where a part's fields do
/// in the same width, so the field column stays put as a part is selected
/// and let go.
#[test]
fn the_sheet_fields_start_where_a_parts_fields_do() {
    let mut panel = SheetPanel::new();
    panel.pass(Vec::new());
    panel.pass(Vec::new());
    let sheet = panel.controls["Size"].left();

    let resistor = panel.app.state.model.schematic.add_component(
        rspice_app_state::state::ComponentType::Resistor,
        rspice_app_state::state::Point::origin(),
    );
    panel
        .app
        .state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(resistor);
    let mut part = None;
    for _ in 0..2 {
        let app = &mut panel.app;
        let output = panel.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(320.0, 1_400.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        rspice_app_design::workbench::design::inspector::show(
                            ui,
                            &mut app.design_cx(),
                        );
                    });
            },
        );
        part = output
            .platform_output
            .accesskit_update
            .into_iter()
            .flat_map(|update| update.nodes)
            .find(|(_, node)| {
                node.role() == egui::accesskit::Role::TextInput && node.label() == Some("Name")
            })
            .and_then(|(_, node)| node.bounds())
            .map(|bounds| bounds.x0 as f32);
    }
    assert_eq!(part, Some(sheet), "the sheet's Size and a part's Name");
}
