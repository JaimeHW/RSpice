//! The inspector over several selected instances: the instances, one row
//! each, then the properties every one of them has, edited for all at once.
//!
//! KiCad, Altium and Virtuoso edit what a selection shares the same way. A
//! property is offered only where every selected part's sheet gives it the
//! same name, unit and type; one the parts disagree on reads "Mixed" until
//! something is typed there, and what is typed goes to every part as one
//! undo step.

use super::kept_selection::{InstanceWidths, SelectedInstances, SharedModel, SharedParameters};
use super::*;
use crate::workbench::app::dialogs::selection::shared_properties::{
    MIXED, SharedField, shared_edits,
};
use crate::workbench::state::SharedEdit;

/// The selected instances as a table: each one's name, kind and value. A
/// press on a row narrows the selection to that instance.
pub(super) fn instance_table(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    selected: &SelectedInstances,
    widths: InstanceWidths,
) {
    use rspice_ui_kit::widgets::table::{CELL_PAD, Column, DataTable, TableState, spare_width};
    // The Kind column is as wide as the longest kind selected, and the
    // values take the rest.
    // The kinds start where a form's fields start, so the table and the form
    // under it read down one edge, where that leaves the values room to show
    // whole; else the names give up what the values need, down to their own
    // width.
    let aligned = (crate::workbench::design_system::field_text_offset(ui) - CELL_PAD)
        .max(INSTANCE_NAME_MIN_W);
    let whole = [
        Column::words("Instance", aligned),
        Column::words("Kind", widths.kinds),
        Column::words("Value", widths.values),
    ];
    let name_width = (aligned + spare_width(ui, &whole).min(0.0)).max(widths.names.min(aligned));
    let columns = [
        Column::words("Instance", name_width).unsortable(),
        Column::words("Kind", widths.kinds).unsortable(),
        Column::name("Value", 0.0).unsortable(),
    ];
    // A press narrows the selection, not the table's: it keeps none of its
    // own between frames.
    let mut state = TableState::default();
    let response = DataTable::new("design-inspector-instances", &columns, selected.rows.len())
        .state(&mut state)
        .standard_rows()
        .without_head_rules()
        .show(ui, |index| selected.rows[index].to_vec());
    if let Some(id) = response.clicked.and_then(|index| selected.ids.get(index)) {
        select_component(cx, *id);
    }
}

/// The narrowest the Instance column is drawn, for a panel too narrow to
/// align the kinds with the form's fields.
const INSTANCE_NAME_MIN_W: f32 = 64.0;

/// A selected part's value, for its row of the instance table: as
/// [`part_value`] reads it, and for a part whose value is its model, the
/// model it names. A part that names none says what it runs without one,
/// in the words its own Model field uses: "SPICE defaults", muted, or "No
/// model" in the error tone where it cannot run without one.
pub(super) fn instance_value(
    design: &DesignState,
    component: &Component,
) -> rspice_ui_kit::widgets::table::Cell {
    use rspice_design::schematic::component::UnchosenModel;
    use rspice_ui_kit::widgets::table::{Cell, TextRun, Tone};
    match component.unchosen_model() {
        Some(UnchosenModel::StandardDefaults(_)) => {
            Cell::runs(vec![TextRun::Muted(STANDARD_SPICE_DEFAULTS.to_owned())])
        }
        Some(UnchosenModel::MustBeChosen(_)) => Cell::text(NO_MODEL).toned(Tone::Error),
        None => {
            let value = part_value(design, component);
            if value.is_empty() {
                Cell::text(
                    rspice_design::schematic::component::explicit_component_model(component)
                        .unwrap_or_default(),
                )
            } else {
                Cell::text(value)
            }
        }
    }
}

/// The properties the selected instances share, on the same form rows a
/// single part's panel draws, grouped and folded as its are.
pub(super) fn shared_form(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    shared: Option<&SharedParameters>,
) {
    // Properties asks for this section: bring it to the top once, with the
    // caret in its first field to type into. A drawer's measuring pass is
    // not the one the reader sees.
    let mut caret = ui.is_visible() && std::mem::take(&mut cx.state.reveal_shared_parameters);
    let Some(shared) = shared else {
        return;
    };
    let SharedParameters {
        kind,
        same_kind,
        fields,
        form,
        ..
    } = shared;
    let same_kind = *same_kind;
    let editable = !cx.model.schematic_edit_read_only();
    if caret {
        ui.scroll_to_cursor(Some(egui::Align::TOP));
    }
    section_header_words(
        ui,
        "Parameters",
        (!same_kind)
            .then_some("shared")
            .or((!editable).then_some("read-only")),
    );
    // The fields a stimulus sets are facts for the whole selection while any
    // part follows one.
    if let Some((followers, follower)) = &shared.followers {
        super::component::follows_row(ui, cx, followers, follower, editable);
    }
    let following = shared.followers.is_some();
    let field_of = |key: &str| fields.iter().find(|field| field.key == key);
    let fold_id = |category: &str| {
        if same_kind {
            rspice_schematic_editor::component_properties::fold_id(*kind, category)
        } else {
            egui::Id::new(("design-inspector-shared-group", category))
        }
    };
    // What the parts are drawn as leads, unheaded, as it stands with the
    // name on a single part's panel.
    let groups = std::iter::once(("", form.identity.as_slice())).chain(
        form.groups
            .iter()
            .map(|group| (group.category.as_str(), group.rows.as_slice())),
    );
    for (category, rows) in groups {
        let open = category.is_empty() || {
            let set = rows
                .iter()
                .filter_map(|row| field_of(&row.name))
                .filter(|field| field.common.as_deref().is_none_or(|text| !text.is_empty()))
                .count();
            shared_fold(ui, fold_id(category), category, set, rows.len())
        };
        if !open {
            continue;
        }
        for row in rows {
            if let Some(field) = field_of(&row.name) {
                let editable =
                    editable && !(following && super::component::set_by_stimulus(&row.name));
                shared_row(ui, cx, shared, field, row, editable, &mut caret);
            }
        }
    }
    let advanced = form.advanced_count();
    if advanced > 0 {
        let id = if same_kind {
            rspice_schematic_editor::component_properties::advanced_fold_id(*kind)
        } else {
            egui::Id::new("design-inspector-shared-advanced")
        };
        let open = crate::workbench::design_system::fold_is_open(ui, id, false);
        let count = advanced.to_string();
        let response = crate::workbench::design_system::group_fold(
            ui,
            "Advanced",
            (!open).then_some(count.as_str()),
            open,
        );
        let open = if crate::workbench::design_system::fold_pressed(&response) {
            crate::workbench::design_system::remember_fold(ui, id, !open);
            !open
        } else {
            open
        };
        if open {
            for group in &form.advanced {
                if !group.category.is_empty() {
                    crate::workbench::design_system::subsection_header(ui, &group.category);
                }
                for row in &group.rows {
                    if let Some(field) = field_of(&row.name) {
                        let editable = editable
                            && !(following && super::component::set_by_stimulus(&row.name));
                        shared_row(ui, cx, shared, field, row, editable, &mut caret);
                    }
                }
            }
        }
    }
}

/// One shared group's fold, and whether its rows show: open unless the
/// group is one a part rarely sets and no selected part sets any of it, and
/// remembered as a single part's fold is.
fn shared_fold(ui: &mut Ui, id: egui::Id, category: &str, set: usize, count: usize) -> bool {
    let rarely = rspice_schematic_editor::component_properties::folds_when_unset(category);
    let open = crate::workbench::design_system::fold_is_open(ui, id, !rarely || set > 0);
    let meta = (!open).then(|| {
        if set > 0 {
            format!("{set} of {count} set")
        } else {
            count.to_string()
        }
    });
    let response = crate::workbench::design_system::group_fold(ui, category, meta.as_deref(), open);
    if crate::workbench::design_system::fold_pressed(&response) {
        crate::workbench::design_system::remember_fold(ui, id, !open);
        return !open;
    }
    open
}

/// One shared property's row, edited as a single part's row is: a switch, a
/// drop-down or typed text. A value the parts disagree on reads "Mixed". A
/// change goes to every part at once, as one undo step, when the
/// switch is pressed, an option is chosen, or the typed text is entered or
/// left; text the parts refuse stays in the field, outlined, with the reason
/// under it.
fn shared_row(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    shared: &SharedParameters,
    field: &SharedField,
    definition: &PropertyDefinition,
    editable: bool,
    caret: &mut bool,
) {
    let label = if definition.display_name.is_empty() {
        definition.name.as_str()
    } else {
        definition.display_name.as_str()
    };
    if !editable || definition.read_only || definition.display_mode == DisplayMode::Readonly {
        let value = field.common.as_deref().unwrap_or(MIXED);
        property_row(ui, label, value);
        return;
    }
    let ids = shared.ids.as_slice();
    let id = ui.id().with(("design-inspector-shared", &field.key, ids));
    check_again(cx, ids, field, label);
    let (held, refused) = held_for(cx, ids, field);
    if field.key == "model"
        && let Some(model) = &shared.model
    {
        shared_model_row(ui, cx, (ids, model), field, label, caret);
        shared_refusal(ui, cx, ids, field);
        return;
    }
    match inline_editor(definition) {
        InlineEditor::Check => {
            let shown = held.as_ref().or(field.common.as_ref());
            let mixed = shown.is_none();
            let on = shown
                .map(String::as_str)
                .and_then(switch_is_on)
                .or_else(|| switch_is_on(&definition.default_value.display_string()))
                .unwrap_or(false);
            let response = ui
                .push_id(id, |ui| {
                    crate::workbench::design_system::property_row_switch_noted(
                        ui,
                        label,
                        on && !mixed,
                        true,
                        mixed.then_some(MIXED),
                    )
                })
                .inner;
            if response.changed() {
                // A mixed switch turns every part on, as its first press would
                // turn one part on that was off.
                let text = if on && !mixed { "0" } else { "1" };
                settle_shared(cx, ids, field, label, text);
            }
        }
        InlineEditor::Choice(options) => {
            let shown = held.or_else(|| field.common.clone());
            let mixed = shown.is_none();
            let mut selected = shown.unwrap_or_default();
            let mut choices = options
                .iter()
                .map(|option| (option.clone(), option.clone()))
                .collect::<Vec<_>>();
            if mixed {
                choices.insert(0, (String::new(), MIXED.to_owned()));
            }
            if crate::workbench::design_system::property_row_combo(
                ui,
                label,
                id,
                &mut selected,
                &choices,
                true,
            ) && !selected.is_empty()
            {
                settle_shared(cx, ids, field, label, &selected);
            }
        }
        InlineEditor::Text => {
            let mut text = held.or_else(|| field.common.clone()).unwrap_or_default();
            let hint = if field.common.is_none() {
                MIXED.to_owned()
            } else {
                definition.empty_reading()
            };
            let caption = PropertyRowCaption {
                unit: definition.unit.as_deref().filter(|unit| !unit.is_empty()),
                description: Some(definition.description.as_str())
                    .filter(|description| !description.trim().is_empty()),
            };
            let response = ui
                .push_id(id, |ui| {
                    property_row_input_captioned(ui, label, &mut text, &hint, refused, caption)
                })
                .inner;
            if std::mem::take(caret) {
                take_caret(ui, &response, &text);
            }
            take_shared_text(ui, cx, &response, ids, field, label, &text);
        }
    }
    shared_refusal(ui, cx, ids, field);
}

/// The text the field holds for the parts, and whether they refused it. Both
/// belong to this selection: a field of the same name on another selection
/// starts from what those parts hold.
fn held_for(
    cx: &Cx<'_, DesignFeature>,
    ids: &[u64],
    field: &SharedField,
) -> (Option<String>, bool) {
    match cx.wb.inline_edit.shared_for(ids, &field.key) {
        Some(edit) => (Some(edit.buffer.clone()), edit.refusal.is_some()),
        None => (None, false),
    }
}

/// Why the parts refused what the field holds for them, under its row.
fn shared_refusal(ui: &mut Ui, cx: &Cx<'_, DesignFeature>, ids: &[u64], field: &SharedField) {
    let edit = cx.wb.inline_edit.shared_for(ids, &field.key);
    let refused = edit.and_then(|edit| edit.refusal.as_deref());
    crate::workbench::design_system::field_refusal(ui, refused);
}

/// Hold what is typed in the field `response` for the parts, and write it to
/// them once the field is left. Escape gives it up.
fn take_shared_text(
    ui: &Ui,
    cx: &mut Cx<'_, DesignFeature>,
    response: &egui::Response,
    ids: &[u64],
    field: &SharedField,
    label: &str,
    text: &str,
) {
    if response.changed() {
        hold_shared(cx, ids, field, label, text);
    }
    if response.lost_focus() {
        if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            cx.wb.inline_edit.end_shared(ids, &field.key);
        } else {
            settle_shared(cx, ids, field, label, text);
        }
    }
}

/// Give the field `response` the keyboard with what it holds selected, so
/// its caret shows before anything is typed and typing replaces the value.
/// A field handed the keyboard by a command has no caret of its own until a
/// key reaches it.
fn take_caret(ui: &Ui, response: &egui::Response, text: &str) {
    response.request_focus();
    let mut state = egui::TextEdit::load_state(ui.ctx(), response.id).unwrap_or_default();
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(text.chars().count()),
        )));
    egui::TextEdit::store_state(ui.ctx(), response.id, state);
}

/// The Model row over several parts of one kind, drawn as a single part's
/// Model row is: Choose model… beside the field, and the empty field saying
/// what the parts run without a model, the standard SPICE defaults or
/// nothing until one is chosen. A model typed there, or chosen in Choose
/// model…, goes to every part at once, as one undo step.
fn shared_model_row(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    (ids, model): (&[u64], &SharedModel),
    field: &SharedField,
    label: &str,
    caret: &mut bool,
) {
    let id = ui.id().with(("design-inspector-shared", &field.key, ids));
    let (held, invalid) = held_for(cx, ids, field);
    let mut text = held.or_else(|| field.common.clone()).unwrap_or_default();
    let library = model.library.as_deref();
    let action = crate::workbench::design_system::PropertyRowAction {
        icon: crate::workbench::design_system::WorkbenchIcon::Models,
        label: CHOOSE_MODEL,
        enabled: true,
        disabled_reason: None,
    };
    let (response, browse) = ui
        .push_id(id, |ui| {
            if !text.is_empty() {
                crate::workbench::design_system::property_row_input_action_noted(
                    ui, label, &mut text, library, invalid, action,
                )
            } else if field.common.is_none() {
                crate::workbench::design_system::property_row_input_action_with_hint(
                    ui, label, &mut text, MIXED, invalid, action,
                )
            } else if model.standard_defaults {
                crate::workbench::design_system::property_row_input_action_with_default(
                    ui,
                    label,
                    &mut text,
                    STANDARD_SPICE_DEFAULTS,
                    invalid,
                    action,
                )
            } else {
                crate::workbench::design_system::property_row_input_action_with_hint(
                    ui,
                    label,
                    &mut text,
                    CHOOSE_A_MODEL,
                    invalid,
                    action,
                )
            }
        })
        .inner;
    if std::mem::take(caret) {
        take_caret(ui, &response, &text);
    }
    take_shared_text(ui, cx, &response, ids, field, label, &text);
    if browse.clicked() && commit_pending_inspector_edit(cx.model, cx.wb) {
        let named = model.requirement.map_or_else(
            || format!("{} selected instances", ids.len()),
            |requirement| requirement.counted(ids.len()),
        );
        let current = field
            .common
            .clone()
            .filter(|common| !common.is_empty())
            .map(|common| (common, library.map(str::to_owned)));
        cx.state
            .selection_model
            .open_for(cx.model, ids, model.kind, &named, current);
    }
}

/// Hold `text`, typed in `field`, for the parts in `ids`, with what it makes
/// of each of them. Text the field held already is nothing typed.
fn hold_shared(
    cx: &mut Cx<'_, DesignFeature>,
    ids: &[u64],
    field: &SharedField,
    label: &str,
    text: &str,
) {
    let typed = SharedField {
        text: text.to_owned(),
        ..field.clone()
    };
    if !typed.edited() {
        cx.wb.inline_edit.end_shared(ids, &field.key);
        return;
    }
    let candidate = shared_edits(ids, &[typed], &cx.state.property_registry, cx.model, cx.wb);
    cx.wb.inline_edit.set_shared(SharedEdit {
        parts: ids.to_vec(),
        field: field.key.clone(),
        label: label.to_owned(),
        authority: inline_edit_authority(cx.model),
        buffer: text.to_owned(),
        candidate,
        refusal: None,
    });
}

/// Work out again what the text held for the parts makes of them, once the
/// drawing was edited under it. A refusal stands until it reads.
fn check_again(cx: &mut Cx<'_, DesignFeature>, ids: &[u64], field: &SharedField, label: &str) {
    let Some(held) = cx.wb.inline_edit.shared_for(ids, &field.key).cloned() else {
        return;
    };
    if held.authority == inline_edit_authority(cx.model) {
        return;
    }
    hold_shared(cx, ids, field, label, &held.buffer);
    if let Some(edit) = cx.wb.inline_edit.shared_for(ids, &field.key).cloned()
        && let Err(reason) = &edit.candidate
        && held.refusal.is_some()
    {
        let refusal = Some(reason.clone());
        cx.wb.inline_edit.set_shared(SharedEdit { refusal, ..edit });
    }
}

/// Write `text` to `field` on every part in `ids`, as one undo step. Text the
/// parts refuse stays in the field with the reason.
fn settle_shared(
    cx: &mut Cx<'_, DesignFeature>,
    ids: &[u64],
    field: &SharedField,
    label: &str,
    text: &str,
) {
    hold_shared(cx, ids, field, label, text);
    let Some(edit) = cx.wb.inline_edit.shared_for(ids, &field.key).cloned() else {
        return;
    };
    if commit_shared_edit(cx.model, cx.wb, edit) == Ok(true) {
        rspice_app_runs::workbench::preflight::invalidate(
            &mut cx.runs.preflight,
            &mut *cx.handles.run_controller,
        );
    }
}
