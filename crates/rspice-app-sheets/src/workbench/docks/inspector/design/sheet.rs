//! Nothing selected: the sheet is the object, and the panel edits it.
//!
//! The rows are the sheet's own properties, editable where they stand: its
//! paper, frame and units, its title block and the boxes it shows, and every
//! value its title block shows that someone types — this sheet's own, then
//! the document's, which every sheet in the project letters alike. Each edit
//! is one sheet transaction, with its validation and undo entry. Below them
//! sit the grid and net-name characters every sheet of the schematic shares,
//! which Preferences only chooses for new schematics. The fields RSpice fills
//! in itself (project, cell, page, paper size) are not offered: nothing types
//! them. A value its cell cannot hold says so under its row, because the
//! block prints it cut short rather than shrinking it.
//!
//! What the document tab, the canvas path chip, the status bar and the
//! navigator already say about the sheet is not said again, and the toolbar's commands
//! are not repeated as buttons.

mod format;

use egui::Ui;

use super::super::shared::{
    checks_current, checks_status, count_label, findings_problem, sheet_floating_net_findings,
    sheet_open_pin_findings,
};
use crate::io::file_exchange::{self, FileKind};
use crate::state::policy_labels::grid_pitch_label;
use crate::state::{
    AuthoredDrawingSheetSize, DRAWING_SHEET_OWNER_LOGO_MAX_BYTES,
    DRAWING_SHEET_TITLE_VALUE_CUT_ADVISORY, DrawingSheetOwnerLogo, DrawingSheetReleaseStatus,
    DrawingSheetTitleBlockTemplate, DrawingSheetTitleFieldId, DrawingSheetTitleFieldValueAuthority,
    NetNamingPolicy, SchematicGridPitch, SchematicSheetFormat, SheetId, drawing_sheet_title_layout,
    entered_text,
};
use crate::ui::widgets::Button;
use crate::workbench::app::drawing_sheet_edit::{
    DrawingSheetEdit, apply_drawing_sheet_edit_on, drawing_sheet_editable, format_sheet_length,
    parse_sheet_length,
};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::schematic_preferences::NET_NAME_CHARACTERS;
use crate::workbench::design_system::{
    Problem, problem_line, property_row, property_row_checklist, property_row_combo,
    property_row_combo_showing, property_row_input_with_default, property_row_input_with_hint,
    property_row_problem,
};
use crate::workbench::framework::requests::FollowSchematicGrid;
use crate::workbench::state::WorkbenchSession;
use rspice_schematic_editor::view::drawing_sheet::{ActiveDrawingSheet, decode_owner_logo};
use rspice_ui_kit::panels::{
    PropertyRowAction, WorkbenchIcon, property_row_input_action_with_default,
    property_row_input_action_with_hint, section_header, section_header_explained,
    section_header_words,
};

/// The sheet's inspector section over the parts it reads and writes: the
/// model it inspects and edits, the session it reports to, and the sheets
/// slot's one-shot request to bring the Sheet section into view.
pub struct SheetInspector<'a> {
    pub model: &'a mut Model,
    pub workbench: &'a mut WorkbenchSession,
    pub reveal_sheet_section: &'a mut bool,
}

/// An edit the panel asks for this frame, or why what was typed is refused.
type PanelEdit = Result<DrawingSheetEdit, String>;

/// The title-block templates `format`'s sheet can choose for itself: the
/// compact block a new schematic starts on, then the formal forms, ISO
/// 7200's and ASME Y14.1's on an ANSI or ARCH sheet or one already on it,
/// or none. The organization block is assigned by the organization, never
/// chosen here.
pub fn template_choices(format: &SchematicSheetFormat) -> Vec<DrawingSheetTitleBlockTemplate> {
    let current = format.title_block.template;
    let asme_format =
        format.frame_convention() == crate::state::DrawingSheetFrameConvention::AsmeY141;
    [
        DrawingSheetTitleBlockTemplate::Compact,
        DrawingSheetTitleBlockTemplate::Standard,
        DrawingSheetTitleBlockTemplate::AsmeY141,
        DrawingSheetTitleBlockTemplate::None,
    ]
    .into_iter()
    .filter(|choice| {
        *choice != DrawingSheetTitleBlockTemplate::AsmeY141 || asme_format || current == *choice
    })
    .collect()
}

/// Draw the sheet's section: the inspector with nothing selected.
pub fn sheet_panel(ui: &mut Ui, mut panel: SheetInspector<'_>) {
    let sheet = panel.model.active_drawing_sheet();
    let identity = sheet_identity(panel.model);
    let editable = drawing_sheet_editable(panel.workbench, panel.model);
    let cut = cut_fields(panel.model, &sheet);
    let mut edit = None;
    let mut schematic_edit = None;
    // The column a part's panel states, so the fields stay on one x as the
    // selection comes and goes; the sheet's own labels widen it only where
    // one of them is wider.
    let labels = rspice_schematic_editor::component_properties::inspector_label_width(
        ui,
        std::iter::empty(),
    );
    rspice_ui_kit::panels::label_column_at_least(ui, "design-sheet-inspector", labels, |ui| {
        format::sheet_section(ui, &mut panel, &sheet, &identity, editable, &mut edit);
        title_block_section(
            ui,
            panel.model,
            &sheet,
            &identity,
            editable,
            &cut,
            &mut edit,
        );
        document_section(
            ui,
            panel.model,
            &sheet,
            &identity,
            editable,
            &cut,
            &mut edit,
        );
        schematic_section(ui, panel.model, editable, &mut schematic_edit);
        checks_section(ui, panel.model);
    });
    // A field asked for and not drawn, locked or left off the form, takes
    // nothing later.
    ui.data_mut(|data| data.remove::<SheetText>(focus_request_id()));
    if let Some(edit) = edit
        && let Err(error) =
            edit.and_then(|edit| apply_drawing_sheet_edit_on(panel.model, panel.workbench, edit))
    {
        panel.workbench.prompt(error);
    }
    if let Some(edit) = schematic_edit {
        apply_schematic_edit(panel.model, panel.workbench, edit);
    }
}

/// The title fields the sheet's block cuts short, as the sheet prints them:
/// lettering never shrinks to fit, so each prints with an ellipsis.
fn cut_fields(model: &Model, sheet: &ActiveDrawingSheet) -> Vec<DrawingSheetTitleFieldId> {
    drawing_sheet_title_layout(&sheet.format, &sheet.geometry.physical).map_or_else(
        Vec::new,
        |layout| {
            layout.cut_fields_measured(
                &model.title_block_fields(sheet),
                &rspice_schematic_editor::view::drawing_sheet::DrawingSheetTitleWidth,
            )
        },
    )
}

/// Say under a field's row when its value prints cut short.
fn cut_advisory(ui: &mut Ui, cut: &[DrawingSheetTitleFieldId], field: DrawingSheetTitleFieldId) {
    if cut.contains(&field) {
        problem_line(ui, Problem::Warning, DRAWING_SHEET_TITLE_VALUE_CUT_ADVISORY);
    }
}

/// A row choosing one of `choices`, each a value and how the row names it,
/// or stating `current` where the sheet cannot be edited. Returns the value
/// chosen this frame when it is another than `current`.
fn choice_row<T: Copy + PartialEq>(
    ui: &mut Ui,
    editable: bool,
    label: &str,
    id: &str,
    current: T,
    choices: &[(T, String)],
) -> Option<T> {
    choice_row_showing(ui, editable, label, id, current, choices, None)
}

/// [`choice_row`] whose field states `shown`, the current choice's short
/// name, where one is given. The menu still names every choice in full.
fn choice_row_showing<T: Copy + PartialEq>(
    ui: &mut Ui,
    editable: bool,
    label: &str,
    id: &str,
    current: T,
    choices: &[(T, String)],
    shown: Option<&str>,
) -> Option<T> {
    let position = choices.iter().position(|(choice, _)| *choice == current);
    if !editable {
        let full = position.map_or("\u{2014}", |index| choices[index].1.as_str());
        property_row(ui, label, shown.unwrap_or(full));
        return None;
    }
    let mut selected = position.map_or_else(String::new, |index| index.to_string());
    let options = choices
        .iter()
        .enumerate()
        .map(|(index, (_, name))| (index.to_string(), name.clone()))
        .collect::<Vec<_>>();
    let chosen = match shown {
        Some(shown) => {
            property_row_combo_showing(ui, label, id, &mut selected, &options, shown, true)
        }
        None => property_row_combo(ui, label, id, &mut selected, &options, true),
    };
    if !chosen {
        return None;
    }
    selected
        .parse::<usize>()
        .ok()
        .and_then(|index| choices.get(index))
        .map(|(choice, _)| *choice)
        .filter(|choice| *choice != current)
}

/// A change to a property the whole schematic shares, every sheet of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchematicEdit {
    Grid(SchematicGridPitch),
    NetNameCharacters(NetNamingPolicy),
}

/// The grid and net-name characters of the open schematic. Preferences only
/// seeds them for new schematics, so this is where an open one changes.
fn schematic_section(ui: &mut Ui, model: &Model, editable: bool, edit: &mut Option<SchematicEdit>) {
    section_header(ui, "Schematic", None);
    let policy = &model.schematic.document().document_policy;
    let unit = model.active_sheet_display_unit();
    let grids = SchematicGridPitch::ALL.map(|pitch| (pitch, grid_pitch_label(pitch, unit)));
    if let Some(pitch) = choice_row(
        ui,
        editable,
        "Grid",
        "sheet-inspector-grid",
        policy.grid_pitch,
        &grids,
    ) {
        *edit = Some(SchematicEdit::Grid(pitch));
    }
    let characters = NET_NAME_CHARACTERS.map(|(choice, label)| (choice, label.to_owned()));
    // The field names the rule; the characters each allows are in the menu
    // and on hover. Set at the field size, the strict set outran the field at
    // the inspector's default width.
    let shown = editable.then_some(match policy.net_naming {
        NetNamingPolicy::StrictCaseSensitive => "Strict",
        NetNamingPolicy::SpiceCompatibleRelaxed => "Relaxed",
    });
    if let Some(choice) = choice_row_showing(
        ui,
        editable,
        "Net names",
        "sheet-inspector-net-names",
        policy.net_naming,
        &characters,
        shown,
    ) {
        *edit = Some(SchematicEdit::NetNameCharacters(choice));
    }
}

/// Apply a schematic-wide change as one undo step. A new grid moves the
/// editor's snap with it, as Grid, snap and wire routing does, and asks that
/// design's snap follow it.
pub fn apply_schematic_edit(
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    edit: SchematicEdit,
) {
    let changed = match edit {
        SchematicEdit::Grid(pitch) => {
            let changed = model.schematic.change_grid_pitch(pitch);
            if changed {
                model.schematic.reconcile_grid_pitch_runtime();
                workbench.outbox.push(FollowSchematicGrid);
            }
            changed
        }
        SchematicEdit::NetNameCharacters(policy) => model.schematic.change_net_naming(policy),
    };
    if changed && let Some(prompt) = model.sync_active_schematic_to_workspace() {
        workbench.prompt(prompt);
    }
}

/// The title block's template, the boxes it shows that its form leaves
/// optional, and the values this sheet letters in it.
fn title_block_section(
    ui: &mut Ui,
    model: &Model,
    sheet: &ActiveDrawingSheet,
    identity: &SheetIdentity,
    editable: bool,
    cut: &[DrawingSheetTitleFieldId],
    edit: &mut Option<PanelEdit>,
) {
    section_header(ui, "Title block", None);
    let format = &sheet.format;
    let template = format.title_block.template;
    let managed = template == DrawingSheetTitleBlockTemplate::OrganizationManaged;
    let templates = template_choices(format)
        .into_iter()
        .map(|choice| (choice, template_name(format, choice).to_owned()))
        .collect::<Vec<_>>();
    if managed {
        property_row(ui, "Template", template_name(format, template));
    } else if let Some(choice) = choice_row(
        ui,
        editable,
        "Template",
        "sheet-inspector-title-template",
        template,
        &templates,
    ) {
        *edit = Some(Ok(DrawingSheetEdit::TitleBlock(choice)));
    }
    if format.title_block_substituted() {
        problem_line(
            ui,
            Problem::Warning,
            &match sheet.geometry.physical.effective_title_block_template {
                DrawingSheetTitleBlockTemplate::None => format!(
                    "{} doesn't fit this sheet's drawing area; no title block is printed.",
                    template_name(format, template)
                ),
                printed => format!(
                    "{} doesn't fit this size; {} is printed.",
                    template_name(format, template),
                    template_name(format, printed)
                ),
            },
        );
    }
    if template == DrawingSheetTitleBlockTemplate::None {
        return;
    }
    if !managed {
        optional_boxes_row(ui, format, editable, edit);
    }

    // The form's fields in the order it is read, named as it names them.
    for field in format.title_block_field_order() {
        let Some(authored) = format.title_block.fields.get(&field) else {
            continue;
        };
        if !format.title_field_shown(field)
            || is_document_field(field)
            || field.policy().value_authority != DrawingSheetTitleFieldValueAuthority::Authored
        {
            continue;
        }
        // What the block letters while the sheet leaves the value empty: a
        // signer's name is the project's until the sheet types its own.
        let project_name = project_signer(model, field);
        let fallback = match field {
            DrawingSheetTitleFieldId::SheetTitle => sheet.design_name.as_str(),
            _ if field.is_project_defaulted() => project_name.as_str(),
            _ => field.default_value(),
        };
        if editable && !locked_by_organization(format, field) {
            // An empty date shows the form it is written in, with Today
            // beside it; any other empty field shows what the block letters
            // in its place, with Apply to all sheets beside it where there
            // are other sheets to letter it.
            if field.is_signature_date() {
                if let Some(typed) = date_row(ui, identity, field, &authored.value) {
                    *edit = Some(Ok(DrawingSheetEdit::TitleField(field, typed)));
                }
            } else if let Some(applies) = applies_to_all_sheets(model, field, fallback) {
                if let Some(asked) =
                    applying_row(ui, identity, field, &authored.value, fallback, applies)
                {
                    *edit = Some(Ok(asked));
                }
            } else if let Some(typed) = text_row(
                ui,
                identity,
                SheetText::Field(field),
                field.display_label(),
                &authored.value,
                Empty::Prints(fallback),
            ) {
                *edit = Some(Ok(DrawingSheetEdit::TitleField(field, typed)));
            }
        } else {
            let shown = [authored.value.trim(), fallback]
                .into_iter()
                .find(|value| !value.is_empty())
                .unwrap_or("\u{2014}");
            property_row(ui, field.display_label(), shown);
        }
        cut_advisory(ui, cut, field);
    }
    logo_rows(ui, model, sheet, editable, edit);
}

/// The picker the Logo row's Import… opens.
const LOGO_FILE: FileKind = FileKind {
    label: "PNG picture",
    extensions: &["png"],
    subject: "The logo",
    fallback_name: "Logo",
};

fn logo_import_id() -> egui::Id {
    egui::Id::new("sheet-inspector-logo-import")
}

/// The project a logo is being picked for, so a picture chosen after the
/// project has closed goes nowhere.
fn logo_import_owner_id() -> egui::Id {
    egui::Id::new("sheet-inspector-logo-import-owner")
}

/// The project's logo, which every title block seats in the owner's cell,
/// with Import… to put a PNG picture there and Remove to take it away. A
/// block whose organization template draws its own logo seats no other.
fn logo_rows(
    ui: &mut Ui,
    model: &Model,
    sheet: &ActiveDrawingSheet,
    editable: bool,
    edit: &mut Option<PanelEdit>,
) {
    if let Some(picked) = take_picked_logo(ui.ctx(), model) {
        *edit = Some(picked.map(DrawingSheetEdit::OwnerLogo));
    }
    if sheet
        .format
        .title_block_logo(sheet.geometry.physical.effective_title_block_template)
        .is_some()
    {
        property_row(ui, "Logo", "The organization's");
        return;
    }
    let logo = sheet.owner_logo.as_ref();
    let shown = logo.map_or_else(
        || "None".to_owned(),
        |logo| {
            let (width, height) = logo.pixel_size();
            format!("{width} \u{00d7} {height} px")
        },
    );
    if !editable {
        property_row(ui, "Logo", &shown);
        return;
    }
    let mut buttons = vec![Button::new("Import\u{2026}").compact()];
    if logo.is_some() {
        buttons.push(Button::new("Remove").compact());
    }
    // With a picture set, its two buttons say so and its size is in their
    // hover, so neither the size nor a button is cut short.
    let (value, import_hover) = if logo.is_some() {
        (
            "",
            format!(
                "Replaces the {shown} picture in the owner's cell of every title block in the project."
            ),
        )
    } else {
        (
            shown.as_str(),
            "Puts a PNG picture in the owner's cell of every title block in the project."
                .to_owned(),
        )
    };
    let pressed = rspice_ui_kit::panels::property_row_actions(ui, "Logo", value, buttons);
    if pressed
        .first()
        .cloned()
        .is_some_and(|import| import.on_hover_text(import_hover).clicked())
    {
        match file_exchange::open_binary_file(
            ui.ctx(),
            logo_import_id(),
            LOGO_FILE,
            DRAWING_SHEET_OWNER_LOGO_MAX_BYTES,
        ) {
            Ok(()) => ui.data_mut(|data| {
                data.insert_temp(logo_import_owner_id(), model.workspace.content.project.id());
            }),
            Err(error) => *edit = Some(Err(error)),
        }
    }
    if pressed.get(1).is_some_and(egui::Response::clicked) {
        *edit = Some(Ok(DrawingSheetEdit::OwnerLogo(None)));
    }
}

/// The logo the picker has read, once it has: the picture as the project
/// keeps it, read by the owner's name where it cannot be seen, or why it
/// cannot be one. Nothing for a pick that was cancelled, is still open, or
/// was made for a project since closed.
fn take_picked_logo(
    ctx: &egui::Context,
    model: &Model,
) -> Option<Result<Option<DrawingSheetOwnerLogo>, String>> {
    let outcome = file_exchange::take_opened_binary(ctx, logo_import_id())?;
    let owner = ctx.data_mut(|data| {
        let owner = data.get_temp::<rspice_app_state::product::ProjectId>(logo_import_owner_id());
        data.remove::<rspice_app_state::product::ProjectId>(logo_import_owner_id());
        owner
    });
    if owner != Some(model.workspace.content.project.id()) {
        return None;
    }
    let file = match outcome {
        Ok(Some(file)) => file,
        Ok(None) => return None,
        Err(error) => return Some(Err(error)),
    };
    if let Err(refusal) = decode_owner_logo(&file.bytes) {
        return Some(Err(refusal.to_owned()));
    }
    let owner_name = model
        .workspace
        .content
        .design_management
        .drawing_sheet_settings()
        .title_block_field_values
        .get(&DrawingSheetTitleFieldId::Organization)
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
        .map_or_else(|| "Logo".to_owned(), |name| format!("{name} logo"));
    Some(
        DrawingSheetOwnerLogo::from_png(file.bytes, &owner_name)
            .map(Some)
            .map_err(|error| error.to_string()),
    )
}

/// The project's name for the signer `field` names, or nothing for any other
/// field or a signer the project names no one for.
fn project_signer(model: &Model, field: DrawingSheetTitleFieldId) -> String {
    if !field.is_project_defaulted() {
        return String::new();
    }
    model
        .workspace
        .content
        .design_management
        .drawing_sheet_settings()
        .title_block_field_values
        .get(&field)
        .map(|name| name.trim().to_owned())
        .unwrap_or_default()
}

/// Whether the row for `field` offers Apply to all sheets, and if it does,
/// why it is unavailable, if it is. A signer's name goes to every sheet in
/// the project, so the row offers it whenever it shows a name, its own or,
/// in `project`, the project's; any other value of a sheet's own goes to the
/// other sheets of the drawing, so a drawing of one sheet has none to offer
/// it to. The title is each sheet's own.
fn applies_to_all_sheets(
    model: &Model,
    field: DrawingSheetTitleFieldId,
    project: &str,
) -> Option<Option<&'static str>> {
    if field == DrawingSheetTitleFieldId::SheetTitle {
        None
    } else if field.is_project_defaulted() {
        Some(
            project
                .is_empty()
                .then_some("Type a name to give it to every sheet."),
        )
    } else {
        model.multi_sheet_catalog().map(|_| None)
    }
}

/// A sheet's own title value with Apply to all sheets beside it. Returns the
/// edit the row asks for: the value typed, landing when the field is left,
/// or Apply to all sheets with the value as it stands.
fn applying_row(
    ui: &mut Ui,
    sheet: &SheetIdentity,
    field: DrawingSheetTitleFieldId,
    stored: &str,
    fallback: &str,
    unavailable: Option<&'static str>,
) -> Option<DrawingSheetEdit> {
    let mut apply = false;
    let mut shown = stored.to_owned();
    let typed = text_row_showing(ui, sheet, SheetText::Field(field), stored, |ui, typed| {
        let (value, action) = property_row_input_action_with_default(
            ui,
            field.display_label(),
            typed,
            fallback,
            false,
            PropertyRowAction {
                icon: WorkbenchIcon::Copy,
                label: "Apply to all sheets",
                enabled: unavailable.is_none() || !typed.trim().is_empty(),
                disabled_reason: unavailable,
            },
        );
        apply = action.clicked();
        shown.clone_from(typed);
        value
    });
    if apply {
        return Some(DrawingSheetEdit::ApplyToAllSheets(field, shown));
    }
    typed.map(|typed| DrawingSheetEdit::TitleField(field, typed))
}

/// The boxes on the sheet's form that the form leaves optional, which a sheet
/// shows or not. One row holds them all: its checklist ticks each box shown,
/// shows or hides one box per tick and stays open for the next, and the row
/// says how many are shown.
fn optional_boxes_row(
    ui: &mut Ui,
    format: &SchematicSheetFormat,
    editable: bool,
    edit: &mut Option<PanelEdit>,
) {
    let template = format.title_block.template;
    let boxes = format
        .title_block_field_order()
        .into_iter()
        .filter(|field| !template.requires_field(*field))
        .map(|field| (field, format.title_field_shown(field)))
        .collect::<Vec<_>>();
    if boxes.is_empty() {
        return;
    }
    let shown = boxes.iter().filter(|(_, shown)| *shown).count();
    let summary = format!("{shown} of {} shown", boxes.len());
    if !editable {
        property_row(ui, "Optional boxes", &summary);
        return;
    }
    let items = boxes
        .iter()
        .map(|(field, shown)| (field.display_label().to_owned(), *shown))
        .collect::<Vec<_>>();
    if let Some((field, shown)) = property_row_checklist(
        ui,
        "Optional boxes",
        "sheet-inspector-optional-boxes",
        &summary,
        &items,
        true,
    )
    .and_then(|index| boxes.get(index))
    {
        *edit = Some(Ok(DrawingSheetEdit::BoxShown(*field, !shown)));
    }
}

/// The document's values that this sheet's title block shows: its revision,
/// date of issue and release status, the project's owner, document number,
/// classification, language, CAGE code and contract number, and the change
/// its revision answers to. Every sheet in the project letters the same
/// values, so the header says a change here changes them all.
fn document_section(
    ui: &mut Ui,
    model: &Model,
    sheet: &ActiveDrawingSheet,
    identity: &SheetIdentity,
    editable: bool,
    cut: &[DrawingSheetTitleFieldId],
    edit: &mut Option<PanelEdit>,
) {
    let format = &sheet.format;
    if format.title_block.template == DrawingSheetTitleBlockTemplate::None {
        return;
    }
    section_header_explained(
        ui,
        "Document",
        "All sheets",
        "Every sheet in the project letters these values, so a change here changes them all.",
    );
    let control = &model
        .workspace
        .content
        .design_management
        .drawing_sheet_settings()
        .document_control;
    let mut fields: Vec<_> = format
        .title_block_field_order()
        .into_iter()
        .filter(|field| {
            is_document_field(*field)
                && (is_release_record(*field) || format.title_field_shown(*field))
        })
        .collect();
    // A block that letters none of a release-record field, such as the ASME
    // form's date of issue, leaves it out of its order; it is still typed.
    for field in RELEASE_RECORD {
        if !fields.contains(&field) {
            fields.push(field);
        }
    }
    for field in fields {
        let writable = editable && !locked_by_organization(format, field);
        if field == DrawingSheetTitleFieldId::DocumentStatus {
            let statuses =
                DrawingSheetReleaseStatus::ALL.map(|choice| (choice, choice.label().to_owned()));
            if let Some(status) = choice_row(
                ui,
                writable,
                field.display_label(),
                "sheet-inspector-document-status",
                control.status,
                &statuses,
            ) {
                *edit = Some(Ok(DrawingSheetEdit::Status(status)));
            }
            cut_advisory(ui, cut, field);
            continue;
        }
        let stored = stored_title_value(model, format, field);
        if writable {
            // The date is refused unless it is written the one way the
            // document control reads it, and Today writes it so.
            let typed = if field == DrawingSheetTitleFieldId::Date {
                date_row(ui, identity, field, &stored)
            } else {
                text_row(
                    ui,
                    identity,
                    SheetText::Field(field),
                    field.display_label(),
                    &stored,
                    Empty::Blank,
                )
            };
            if let Some(typed) = typed {
                *edit = Some(Ok(DrawingSheetEdit::TitleField(field, typed)));
            }
        } else {
            property_row(ui, field.display_label(), or_dash(&stored));
        }
        // ISO 7200's advice on a revision index, or ASME Y14.35's on the
        // ASME form.
        if field == DrawingSheetTitleFieldId::Revision
            && let Some(advisory) = format.title_block.template.revision_advisory(&stored)
        {
            problem_line(ui, Problem::Warning, advisory);
        }
        cut_advisory(ui, cut, field);
    }
    if editable {
        if let Some(typed) = text_row(
            ui,
            identity,
            SheetText::ChangeReference,
            SheetText::ChangeReference.label(),
            &control.change_reference,
            Empty::Form("ECO or ticket"),
        ) {
            *edit = Some(Ok(DrawingSheetEdit::ChangeReference(typed)));
        }
    } else {
        property_row(
            ui,
            SheetText::ChangeReference.label(),
            or_dash(&control.change_reference),
        );
    }
}

/// `value`, or a dash where it is empty.
fn or_dash(value: &str) -> &str {
    if value.trim().is_empty() {
        "\u{2014}"
    } else {
        value
    }
}

/// Whether `field` holds a value of the whole document, kept by the project
/// and lettered alike on every sheet, rather than one of this sheet's own.
fn is_document_field(field: DrawingSheetTitleFieldId) -> bool {
    field.is_project_owned() || is_release_record(field)
}

/// The document's release record. A release is refused without its revision
/// and date, so the panel offers all three even where the sheet's block
/// letters none of them, such as the ASME form's date of issue or a revision
/// box hidden from an ISO 7200 block.
const RELEASE_RECORD: [DrawingSheetTitleFieldId; 3] = [
    DrawingSheetTitleFieldId::DocumentStatus,
    DrawingSheetTitleFieldId::Revision,
    DrawingSheetTitleFieldId::Date,
];

fn is_release_record(field: DrawingSheetTitleFieldId) -> bool {
    RELEASE_RECORD.contains(&field)
}

/// Whether the organization's block fixes `field`, so no sheet edits it.
fn locked_by_organization(format: &SchematicSheetFormat, field: DrawingSheetTitleFieldId) -> bool {
    format.title_block.template == DrawingSheetTitleBlockTemplate::OrganizationManaged
        && format
            .title_block
            .managed_template
            .as_ref()
            .is_some_and(|snapshot| snapshot.locks_field(field))
}

/// What `field` holds where it is kept — the document control, the project,
/// or this sheet — as the panel edits it.
pub fn stored_title_value(
    model: &Model,
    format: &SchematicSheetFormat,
    field: DrawingSheetTitleFieldId,
) -> String {
    let settings = model
        .workspace
        .content
        .design_management
        .drawing_sheet_settings();
    let on_sheet = || {
        format
            .title_block
            .fields
            .get(&field)
            .map(|authored| authored.value.clone())
            .unwrap_or_default()
    };
    match field {
        DrawingSheetTitleFieldId::Revision => settings.document_control.revision_index().to_owned(),
        DrawingSheetTitleFieldId::Date => settings.document_control.revision_date_utc.clone(),
        // The project's value, or one an older build left on the sheet, as
        // the title block resolves it.
        _ if field.is_project_owned() => settings
            .title_block_field_values
            .get(&field)
            .filter(|value| !value.trim().is_empty())
            .cloned()
            .unwrap_or_else(on_sheet),
        _ => on_sheet(),
    }
}

/// A value the panel takes as typed text: a title-block value, a one-off
/// custom size's edges and name, or the document's change reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SheetText {
    Field(DrawingSheetTitleFieldId),
    Width,
    Height,
    SizeName,
    ChangeReference,
}

impl SheetText {
    /// Every value the panel takes as typed text.
    fn all() -> impl Iterator<Item = Self> {
        DrawingSheetTitleFieldId::ALL
            .into_iter()
            .map(Self::Field)
            .chain([
                Self::Width,
                Self::Height,
                Self::SizeName,
                Self::ChangeReference,
            ])
    }

    /// The row's label. The edges' rows name the sheet's unit beside it.
    const fn label(self) -> &'static str {
        match self {
            Self::Field(field) => field.display_label(),
            Self::Width => "Width",
            Self::Height => "Height",
            Self::SizeName => "Size name",
            Self::ChangeReference => "Change reference",
        }
    }

    fn draft_id(self) -> egui::Id {
        egui::Id::new(("design-inspector-sheet-text", self.label()))
    }

    /// What the value holds now, as the panel shows it for editing.
    fn stored(self, model: &Model, format: &SchematicSheetFormat) -> String {
        let (width_um, height_um) = format.oriented_dimensions_um();
        match self {
            Self::Field(field) => stored_title_value(model, format, field),
            Self::Width => format_sheet_length(width_um, format.display_unit),
            Self::Height => format_sheet_length(height_um, format.display_unit),
            Self::SizeName => match &format.authored_size {
                AuthoredDrawingSheetSize::Custom { snapshot } => snapshot.name.clone(),
                AuthoredDrawingSheetSize::Standard { .. } => String::new(),
            },
            Self::ChangeReference => model
                .workspace
                .content
                .design_management
                .drawing_sheet_settings()
                .document_control
                .change_reference
                .clone(),
        }
    }

    /// The edit `typed` asks of the sheet `format` describes, or why it is
    /// refused.
    fn edit(self, format: &SchematicSheetFormat, typed: String) -> PanelEdit {
        let (width_um, height_um) = format.oriented_dimensions_um();
        match self {
            Self::Field(field) => Ok(DrawingSheetEdit::TitleField(field, typed)),
            Self::Width => Ok(DrawingSheetEdit::CustomSize {
                width_um: parse_sheet_length(&typed, format.display_unit)?,
                height_um,
            }),
            Self::Height => Ok(DrawingSheetEdit::CustomSize {
                width_um,
                height_um: parse_sheet_length(&typed, format.display_unit)?,
            }),
            Self::SizeName => Ok(DrawingSheetEdit::CustomSizeName(typed)),
            Self::ChangeReference => Ok(DrawingSheetEdit::ChangeReference(typed)),
        }
    }
}

/// A value being typed, held until the field is left. It names the sheet it
/// was typed on, so a value can only ever land on that sheet.
#[derive(Clone)]
struct TextDraft {
    sheet: SheetIdentity,
    text: String,
}

/// The cell view and governed sheet the inspector is editing.
type SheetIdentity = (String, Option<SheetId>);

/// Where the panel holds the value a reveal asks to put the cursor in, until
/// that value's field draws.
fn focus_request_id() -> egui::Id {
    egui::Id::new("sheet-inspector-focus-request")
}

/// Put the cursor in `field`'s value as the panel next draws it.
pub fn focus_title_field(ctx: &egui::Context, field: DrawingSheetTitleFieldId) {
    ctx.data_mut(|data| data.insert_temp(focus_request_id(), SheetText::Field(field)));
}

fn sheet_identity(model: &Model) -> SheetIdentity {
    let key = model.workspace.content.active_key();
    let sheet = model
        .workspace
        .content
        .design_management
        .sheet_catalog(&key)
        .and_then(|catalog| catalog.active_sheet_id());
    (key, sheet)
}

/// Remove and return the draft held for `text`.
fn take_text_draft(data: &mut egui::util::IdTypeMap, text: SheetText) -> Option<TextDraft> {
    let id = text.draft_id();
    let draft = data.get_temp::<TextDraft>(id);
    data.remove::<TextDraft>(id);
    draft
}

/// What an empty field shows in its value's place.
#[derive(Debug, Clone, Copy)]
enum Empty<'a> {
    /// Nothing.
    Blank,
    /// What the sheet prints while the field is empty. It reads as the value
    /// that applies, a step below a typed one.
    Prints(&'a str),
    /// The form a value is written in, such as "YYYY-MM-DD". It reads
    /// faintest, so it is never taken for a value.
    Form(&'a str),
}

/// One typed value. It lands once, as one undo step, when the field is left
/// — Enter, Tab or a click elsewhere — and Escape abandons it. Returns the
/// text that lands, as entered text is stored, when it differs from `stored`.
/// The field keeps what was typed; only the value that lands is composed.
fn text_row(
    ui: &mut Ui,
    sheet: &SheetIdentity,
    text: SheetText,
    label: &str,
    stored: &str,
    empty: Empty<'_>,
) -> Option<String> {
    text_row_showing(ui, sheet, text, stored, |ui, typed| match empty {
        Empty::Blank => property_row_input_with_hint(ui, label, typed, "", false),
        Empty::Prints(printed) => property_row_input_with_default(ui, label, typed, printed, false),
        Empty::Form(form) => property_row_input_with_hint(ui, label, typed, form, false),
    })
}

/// A date typed as `YYYY-MM-DD`, with Today beside it, which writes today's
/// date at once as one undo step.
fn date_row(
    ui: &mut Ui,
    sheet: &SheetIdentity,
    field: DrawingSheetTitleFieldId,
    stored: &str,
) -> Option<String> {
    let mut today = false;
    let typed = text_row_showing(ui, sheet, SheetText::Field(field), stored, |ui, typed| {
        let (value, action) = property_row_input_action_with_hint(
            ui,
            field.display_label(),
            typed,
            "YYYY-MM-DD",
            false,
            PropertyRowAction {
                icon: WorkbenchIcon::Calendar,
                label: "Today",
                enabled: true,
                disabled_reason: None,
            },
        );
        today = action.clicked();
        value
    });
    if today {
        return rspice_app_state::time_compat::local_iso_date().filter(|date| date != stored);
    }
    typed
}

/// [`text_row`] over the field `field` draws for the value being typed.
fn text_row_showing(
    ui: &mut Ui,
    sheet: &SheetIdentity,
    text: SheetText,
    stored: &str,
    field: impl FnOnce(&mut Ui, &mut String) -> egui::Response,
) -> Option<String> {
    let draft = ui
        .data_mut(|data| take_text_draft(data, text))
        .filter(|draft| draft.sheet == *sheet);
    let mut typed = draft
        .as_ref()
        .map_or_else(|| stored.to_owned(), |draft| draft.text.clone());
    let response = ui.push_id(text.label(), |ui| field(ui, &mut typed)).inner;
    if ui.data(|data| data.get_temp::<SheetText>(focus_request_id())) == Some(text) {
        ui.data_mut(|data| data.remove::<SheetText>(focus_request_id()));
        response.request_focus();
        response.scroll_to_me(Some(egui::Align::Center));
    }
    if response.has_focus() {
        let sheet = sheet.clone();
        ui.data_mut(|data| {
            data.insert_temp(text.draft_id(), TextDraft { sheet, text: typed });
        });
        return None;
    }
    let abandoned = ui.input(|input| input.key_pressed(egui::Key::Escape));
    let entered = entered_text(&typed);
    (draft.is_some() && !abandoned && entered != stored).then_some(entered)
}

/// Commit a value still being typed when the panel stops showing the sheet.
/// A click on the canvas can select something in the frame that takes the
/// field's focus, and leaving the field must not lose what was typed. A value
/// typed on another sheet than the active one is dropped rather than written
/// to the wrong sheet.
pub fn commit_pending_sheet_text(
    ctx: &egui::Context,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
) {
    let sheet = sheet_identity(model);
    for text in SheetText::all() {
        let Some(draft) = ctx.data_mut(|data| take_text_draft(data, text)) else {
            continue;
        };
        if draft.sheet != sheet {
            continue;
        }
        let format = model.active_drawing_sheet().format;
        let entered = entered_text(&draft.text);
        if entered == text.stored(model, &format) {
            continue;
        }
        if let Err(error) = text
            .edit(&format, entered)
            .and_then(|edit| apply_drawing_sheet_edit_on(model, workbench, edit))
        {
            workbench.prompt(error);
        }
    }
}

/// This sheet's open pins and floating nets from the last check, when it
/// found any. The header says whether that check still describes the drawing.
fn checks_section(ui: &mut Ui, model: &Model) {
    let open_pins = sheet_open_pin_findings(model);
    let floating_nets = sheet_floating_net_findings(model);
    if open_pins.is_empty() && floating_nets.is_empty() {
        return;
    }
    // A current check's status is its count of errors; any other says why
    // there is none to count, "not run" or "stale".
    let status = checks_status(model);
    if checks_current(model) {
        section_header(ui, "Checks", status.as_deref());
    } else {
        section_header_words(ui, "Checks", status.as_deref());
    }
    if !open_pins.is_empty() {
        property_row_problem(
            ui,
            "Connectivity",
            &count_label(open_pins.len(), "unconnected pin"),
            Some(findings_problem(&open_pins)),
        );
    }
    if !floating_nets.is_empty() {
        property_row_problem(
            ui,
            "Floating nets",
            &floating_nets.len().to_string(),
            Some(findings_problem(&floating_nets)),
        );
    }
}

/// The template's one name on `format`'s sheet, as every surface gives it.
pub fn template_name(
    format: &SchematicSheetFormat,
    template: DrawingSheetTitleBlockTemplate,
) -> &'static str {
    format.title_block_template_label(template)
}
