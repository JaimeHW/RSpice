//! The Sheet section: the paper, where the sheet's format comes from, the
//! frame its standard draws, and the unit its sizes are stated in. What does
//! not fit on the sheet they make is the Problems page's, as one finding for
//! the sheet.

use egui::Ui;

use super::{
    Empty, PanelEdit, SheetIdentity, SheetInspector, SheetText, choice_row, choice_row_showing,
    text_row,
};
use rspice_schematic_editor::view::drawing_sheet::ActiveDrawingSheet;

use crate::state::{
    AuthoredDrawingSheetSize, DrawingSheetBorderTemplate, DrawingSheetDisplayUnit,
    DrawingSheetFrameConvention, DrawingSheetInheritance, DrawingSheetPreset,
    DrawingSheetPresetScope, DrawingSheetStandard, SchematicPageOrientation, SchematicSheetFormat,
    drawing_sheet_automatic_zone_counts,
};
use crate::ui::widgets::Button;
use crate::workbench::app::drawing_sheet_edit::{
    DrawingSheetEdit, current_size_choice_label, mixed_size_advisory, sheet_unit_suffix,
    standard_orientation_advisory, standard_size_choice_label,
};
use crate::workbench::app_state::Model;
use crate::workbench::design_system::{Problem, problem_line};
use rspice_ui_kit::panels::section_header;

/// What the Size menu offers: a standard size, a saved custom size, or a
/// one-off size the sheet states its own edges for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SizeChoice {
    Standard(DrawingSheetStandard),
    /// The saved custom size at this index of the menu's list.
    Saved(usize),
    OneOff,
}

/// Paper size and orientation, where the format comes from, the frame and
/// the unit.
pub(super) fn sheet_section(
    ui: &mut Ui,
    panel: &mut SheetInspector<'_>,
    sheet: &ActiveDrawingSheet,
    identity: &SheetIdentity,
    editable: bool,
    edit: &mut Option<PanelEdit>,
) {
    let top = ui.cursor().min;
    section_header(ui, "Sheet", None);
    // Sheet properties asks for this section; bring it to the top once.
    if std::mem::take(panel.reveal_sheet_section) {
        ui.scroll_to_rect(
            egui::Rect::from_min_max(top, ui.cursor().min),
            Some(egui::Align::TOP),
        );
    }
    let format = &sheet.format;
    size_rows(ui, panel.model, format, identity, editable, edit);
    if let Some(advisory) = mixed_size_advisory(panel.model, format) {
        problem_line(ui, Problem::Warning, advisory);
    }

    let orientations = [
        (SchematicPageOrientation::Landscape, "Landscape"),
        (SchematicPageOrientation::Portrait, "Portrait"),
    ]
    .map(|(choice, name)| (choice, name.to_owned()));
    if let Some(orientation) = choice_row(
        ui,
        editable,
        "Orientation",
        "sheet-inspector-orientation",
        format.orientation,
        &orientations,
    ) {
        *edit = Some(Ok(DrawingSheetEdit::Orientation(orientation)));
    }
    if let Some(advisory) = standard_orientation_advisory(&format.authored_size, format.orientation)
    {
        problem_line(ui, Problem::Warning, advisory);
    }

    let mut sources = vec![
        (
            DrawingSheetInheritance::ProjectDefault,
            "Project default".to_owned(),
        ),
        (DrawingSheetInheritance::Explicit, "This sheet".to_owned()),
    ];
    if format.inheritance == DrawingSheetInheritance::UserDefault {
        sources.push((
            DrawingSheetInheritance::UserDefault,
            "Personal default".to_owned(),
        ));
    }
    if let Some(source) = choice_row(
        ui,
        editable,
        "Format from",
        "sheet-inspector-format-source",
        format.inheritance,
        &sources,
    ) {
        *edit = Some(Ok(DrawingSheetEdit::FollowProjectDefault(
            source == DrawingSheetInheritance::ProjectDefault,
        )));
    }

    frame_rows(ui, format, editable, edit);

    let units = [
        (DrawingSheetDisplayUnit::Millimetres, "Millimetres"),
        (DrawingSheetDisplayUnit::Centimetres, "Centimetres"),
        (DrawingSheetDisplayUnit::Inches, "Inches"),
    ]
    .map(|(unit, name)| (unit, name.to_owned()));
    if let Some(unit) = choice_row(
        ui,
        editable,
        "Units",
        "sheet-inspector-units",
        format.display_unit,
        &units,
    ) {
        *edit = Some(Ok(DrawingSheetEdit::Units(unit)));
    }
}

/// The Size menu, and for a one-off size its edges and name and the two
/// places it can be saved to.
fn size_rows(
    ui: &mut Ui,
    model: &Model,
    format: &SchematicSheetFormat,
    identity: &SheetIdentity,
    editable: bool,
    edit: &mut Option<PanelEdit>,
) {
    let saved = saved_sizes(ui, model);
    let one_off = match &format.authored_size {
        AuthoredDrawingSheetSize::Standard { .. } => false,
        AuthoredDrawingSheetSize::Custom { snapshot } => !saved.iter().any(|preset| {
            snapshot
                .preset_id
                .as_deref()
                .is_some_and(|id| preset.id.eq_ignore_ascii_case(id))
        }),
    };
    let current = match &format.authored_size {
        AuthoredDrawingSheetSize::Standard { standard } => SizeChoice::Standard(*standard),
        AuthoredDrawingSheetSize::Custom { .. } if one_off => SizeChoice::OneOff,
        AuthoredDrawingSheetSize::Custom { snapshot } => saved
            .iter()
            .position(|preset| {
                snapshot
                    .preset_id
                    .as_deref()
                    .is_some_and(|id| preset.id.eq_ignore_ascii_case(id))
            })
            .map_or(SizeChoice::OneOff, SizeChoice::Saved),
    };
    let mut choices = DrawingSheetStandard::ALL
        .into_iter()
        .map(|standard| {
            (
                SizeChoice::Standard(standard),
                standard_size_choice_label(standard, format),
            )
        })
        .collect::<Vec<_>>();
    choices.extend(saved.iter().enumerate().map(|(index, preset)| {
        (
            SizeChoice::Saved(index),
            if current == SizeChoice::Saved(index) {
                current_size_choice_label(format)
            } else {
                format!(
                    "{} \u{00b7} {}",
                    preset.name,
                    match preset.scope {
                        DrawingSheetPresetScope::User => "personal",
                        _ => "project",
                    }
                )
            },
        )
    }));
    choices.push((
        SizeChoice::OneOff,
        match (one_off, editable) {
            // Its edges and its name are the rows under it.
            (true, true) => "Custom size".to_owned(),
            (true, false) => current_size_choice_label(format),
            (false, _) => "Custom size\u{2026}".to_owned(),
        },
    ));
    // The field names the size; its dimensions are in the menu and on hover.
    // Name and dimensions together outran the field at the inspector's width
    // for every size. A one-off size being edited is "Custom size", as its
    // name and edges are the rows under it; one that cannot be edited keeps
    // its dimensions, since no row gives them.
    let shown = match (current, editable) {
        (SizeChoice::OneOff, true) => Some("Custom size"),
        (SizeChoice::OneOff, false) => None,
        _ => Some(format.authored_size.label()),
    };
    match choice_row_showing(
        ui,
        editable,
        "Size",
        "sheet-inspector-size",
        current,
        &choices,
        shown,
    ) {
        Some(SizeChoice::Standard(standard)) => {
            *edit = Some(Ok(DrawingSheetEdit::Size(standard)));
        }
        Some(SizeChoice::Saved(index)) => {
            *edit = Some(Ok(DrawingSheetEdit::Preset(Box::new(saved[index].clone()))));
        }
        Some(SizeChoice::OneOff) => {
            let (width_um, height_um) = format.oriented_dimensions_um();
            *edit = Some(Ok(DrawingSheetEdit::CustomSize {
                width_um,
                height_um,
            }));
        }
        None => {}
    }
    if !(one_off && editable) {
        return;
    }
    let unit = sheet_unit_suffix(format.display_unit);
    for text in [SheetText::Width, SheetText::Height, SheetText::SizeName] {
        let label = match text {
            SheetText::SizeName => text.label().to_owned(),
            _ => format!("{} ({unit})", text.label()),
        };
        if let Some(typed) = text_row(
            ui,
            identity,
            text,
            &label,
            &text.stored(model, format),
            Empty::Blank,
        ) {
            *edit = Some(text.edit(format, typed));
        }
    }
    // The size saved for reuse: on the project's list, or on the person's
    // own, from one row.
    let pressed = rspice_ui_kit::panels::property_row_actions(
        ui,
        "Save size",
        "",
        vec![
            Button::new("Project").compact(),
            Button::new("Personal").compact(),
        ],
    );
    let mut pressed = pressed.into_iter();
    if pressed.next().is_some_and(|project| {
        project
            .on_hover_text("Adds this size to the project's list, for every sheet in the project.")
            .clicked()
    }) {
        *edit = Some(Ok(DrawingSheetEdit::SaveCustomSize(
            DrawingSheetPresetScope::Project,
        )));
    }
    if pressed.next().is_some_and(|personal| {
        personal
            .on_hover_text(
                "Adds this size to your own list, for any project. This sheet keeps it as its own size.",
            )
            .clicked()
    }) {
        *edit = Some(Ok(DrawingSheetEdit::SaveCustomSize(
            DrawingSheetPresetScope::User,
        )));
    }
}

/// The saved custom sizes the Size menu offers: the project's, and the
/// person's own while a menu is open to show them. Reading the personal ones
/// parses preferences, which a closed menu has no use for every frame. A
/// personal size the project already carries, because a sheet picked it, is
/// offered once, as the project's.
fn saved_sizes(ui: &Ui, model: &Model) -> Vec<DrawingSheetPreset> {
    let mut saved = model
        .workspace
        .content
        .design_management
        .drawing_sheet_settings()
        .presets
        .clone();
    if egui::Popup::is_any_open(ui.ctx()) {
        let personal = model
            .preferences
            .drawing_sheet_personal_preferences()
            .presets
            .into_iter()
            .filter(|preset| !Model::project_carries_personal_preset(&saved, preset))
            .collect::<Vec<_>>();
        saved.extend(personal);
    }
    saved.retain(|preset| {
        !matches!(
            &preset.format.authored_size,
            AuthoredDrawingSheetSize::Custom { snapshot } if snapshot.source_preset_unavailable
        )
    });
    saved
}

/// The frame of the sheet's standard, and on it the standard's zones, its
/// centring marks or microfilm arrows, and ASME Y14.1's binding margin.
fn frame_rows(
    ui: &mut Ui,
    format: &SchematicSheetFormat,
    editable: bool,
    edit: &mut Option<PanelEdit>,
) {
    let convention = format.frame_convention();
    let frames = [
        (
            DrawingSheetBorderTemplate::Standard,
            match convention {
                DrawingSheetFrameConvention::Iso5457 => "ISO 5457 frame",
                DrawingSheetFrameConvention::AsmeY141 => "ASME Y14.1 border",
            },
        ),
        (DrawingSheetBorderTemplate::None, "None"),
    ]
    .map(|(border, name)| (border, name.to_owned()));
    if let Some(border) = choice_row(
        ui,
        editable,
        "Frame",
        "sheet-inspector-frame",
        format.border,
        &frames,
    ) {
        *edit = Some(Ok(DrawingSheetEdit::Frame(border)));
    }
    if format.border == DrawingSheetBorderTemplate::None {
        return;
    }

    let (columns, rows) =
        drawing_sheet_automatic_zone_counts(&format.authored_size, format.orientation);
    let zones = [
        (true, format!("{columns} \u{00d7} {rows}")),
        (false, "None".to_owned()),
    ];
    let zoned = format.zones.mode != crate::state::DrawingSheetZoneMode::None;
    if let Some(on) = choice_row(
        ui,
        editable,
        "Zones",
        "sheet-inspector-zones",
        zoned,
        &zones,
    ) {
        *edit = Some(Ok(DrawingSheetEdit::Zones(on)));
    }

    let marks = [(true, "Drawn"), (false, "None")].map(|(on, name)| (on, name.to_owned()));
    let marks_label = match convention {
        DrawingSheetFrameConvention::Iso5457 => "Centring marks",
        DrawingSheetFrameConvention::AsmeY141 => "Microfilm arrows",
    };
    if let Some(on) = choice_row(
        ui,
        editable,
        marks_label,
        "sheet-inspector-marks",
        format.marks.centring,
        &marks,
    ) {
        *edit = Some(Ok(DrawingSheetEdit::CentringMarks(on)));
    }

    if format.can_bind() {
        let margins =
            [(false, "None"), (true, "0.75 in left")].map(|(on, name)| (on, name.to_owned()));
        if let Some(on) = choice_row(
            ui,
            editable,
            "Binding margin",
            "sheet-inspector-binding",
            format.binding_margin,
            &margins,
        ) {
            *edit = Some(Ok(DrawingSheetEdit::BindingMargin(on)));
        }
    }
}
