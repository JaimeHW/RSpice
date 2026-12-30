//! What a search finds in the whole design, in place of the tree and the
//! lists while the search field holds text: one list under bands for the
//! parts, nets, ports, sheets and text found. A click shows a row's object
//! on the sheet that draws it, and Enter in the field steps through the rows
//! in the order they stand.
//!
//! With the Replace row unfolded, each text it could change is a row, which
//! reads as the text now and the text it becomes, with a tick in front that
//! says whether Replace changes it.

use std::borrow::Cow;
use std::sync::Arc;

use egui::{Response, Ui, vec2};
use rspice_design::properties::component::{get_primary_property_name, parameter_field};
use rspice_design::schematic::find_replace::{FindField, FindMatch};
use rspice_vocabulary::quantity::QuantityPresentationPolicy;

use super::excitations::path_to;
use super::lists::{part_icon, part_value, placed_part, port_icon};
use super::rows::{self, Column, Lead, Row, VirtualRows};
use super::{NavigatorObject, object_menu};
use crate::properties::PropertyEditorSchema;
use crate::state::{Component, SheetId};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::Button;
use crate::workbench::app::actions::property_edit::FieldReader;
use crate::workbench::app::dialogs::find_replace::found_objects::{
    Found, FoundGroup, FoundIn, FoundObjects, FoundRow, replaceable_row,
};
use crate::workbench::app::dialogs::find_replace::{
    FindState, NO_HIT_ON_THIS_SHEET, document_for, hit_on_this_sheet, replace_ticked,
    replaced_summary, select_all_hits, show_found, shown_objects, shown_replace_refusal,
};
use crate::workbench::app::dialogs::selection::shared_properties::shared_sheet;
use crate::workbench::app_state::Model;
use crate::workbench::design::DesignFeature;
use crate::workbench::design::inspector::component::is_binding_record;
use crate::workbench::design_system::{WorkbenchIcon, icon_button};
use crate::workbench::docks::navigator::{SCHEMATIC_NAV_ROW_HEIGHT, muted};
use crate::workbench::framework::feature::Cx;

/// Air at the ends of the search's own rows, as the field above has.
const ROW_MARGIN_X: f32 = 10.0;
/// The tick's box, and the column it stands in, before a row's icon.
const TICK_SIZE: f32 = 11.0;
const TICK_CENTER_X: f32 = 14.0;
/// How far from a row's left edge a click lands on its tick.
const TICK_HIT_W: f32 = 24.0;
/// How far a band stands out of the panel towards the ink of its title, and
/// how far its title is set in.
const BAND_CONTRAST: f32 = 0.16;
const BAND_INSET: f32 = 10.0;

/// The number of objects `find` finds, for the end of the search field:
/// `17`, and `3 of 17` once Enter has shown one of them.
pub(super) fn count(find: &str, form: &mut FindState, model: &Model) -> String {
    form.follow(find);
    let found = shown_objects(find, form, model);
    if found.hits.is_err() {
        return String::new();
    }
    let total = found.rows.len();
    match form.current_position(&found) {
        Some(at) => format!("{} of {total}", at + 1),
        None => total.to_string(),
    }
}

/// The options and the Replace row, over the rows found, or over the design
/// while the search field is empty.
pub(super) fn controls(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    let find = cx.wb.navigator_filter().trim().to_owned();
    let form = &mut cx.state.find_replace;
    form.follow(&find);
    let found = shown_objects(&find, form, cx.model);
    options_row(ui, cx, &found);
    if cx.state.find_replace.replacing && replace_controls(ui, cx, &find, &found) {
        return;
    }
    if find.is_empty() {
        return;
    }
    match found.hits.as_ref() {
        Err(reason) => muted(ui, reason),
        Ok(_) if found.rows.is_empty() => muted(ui, &format!("Nothing matches {find}.")),
        Ok(_) => {}
    }
}

/// The rows found under their bands, for the caller's scroll area.
pub(super) fn list(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    let find = cx.wb.navigator_filter().trim().to_owned();
    let found = shown_objects(&find, &mut cx.state.find_replace, cx.model);
    if found.rows.is_empty() {
        return;
    }
    let lines = Lines::of(&found);
    let current = cx.state.find_replace.current_position(&found);
    let asked = VirtualRows {
        scroll_to: cx
            .state
            .find_replace
            .take_into_view(current)
            .map(|row| lines.of_row(row)),
        ..VirtualRows::flat("workbench.design.navigator.results", lines.count)
    }
    .show(ui, |ui, line| match lines.at(line) {
        Line::Band(group, count) => (band(ui, group, count), None),
        Line::Row(index) => found_row(ui, cx, &found, index, current == Some(index)),
    });
    match asked {
        Some(Pick::Show(index)) => {
            cx.state.find_replace.current = found.key(index);
            show_found(cx.state, cx.model, cx.wb, cx.runs, &found, index);
        }
        Some(Pick::Tick(index)) => {
            if let Some((texts, hit)) = found.text(&found.rows[index]) {
                let key = texts.hit_key(hit);
                cx.state.find_replace.toggle_tick(&find, key);
            }
        }
        None => {}
    }
}

/// What a press on a row asks for.
enum Pick {
    Show(usize),
    /// Turn the row's tick over.
    Tick(usize),
}

/// The rows and the bands over them as one run of lines.
struct Lines {
    /// Each group that has rows, with its first line and its rows.
    groups: Vec<(FoundGroup, usize, std::ops::Range<usize>)>,
    count: usize,
}

enum Line {
    Band(FoundGroup, usize),
    Row(usize),
}

impl Lines {
    fn of(found: &FoundObjects) -> Self {
        let mut groups = Vec::new();
        let mut count = 0;
        for group in FoundGroup::ALL {
            let rows = found.group(group);
            if !rows.is_empty() {
                let first = count;
                count += 1 + rows.len();
                groups.push((group, first, rows));
            }
        }
        Self { groups, count }
    }

    fn at(&self, line: usize) -> Line {
        let at = self.groups.partition_point(|(_, first, _)| *first <= line);
        let (group, first, rows) = &self.groups[at.saturating_sub(1)];
        match (line - first).checked_sub(1) {
            None => Line::Band(*group, rows.len()),
            Some(row) => Line::Row(rows.start + row),
        }
    }

    fn of_row(&self, row: usize) -> usize {
        self.groups
            .iter()
            .find(|(_, _, rows)| rows.contains(&row))
            .map_or(0, |(_, first, rows)| first + 1 + row - rows.start)
    }
}

/// The band over one group: a filled bar across the panel with the group's
/// name in full ink, so that it reads as a heading and never as a result.
fn band(ui: &mut Ui, group: FoundGroup, count: usize) -> Response {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), SCHEMATIC_NAV_ROW_HEIGHT),
        egui::Sense::hover(),
    );
    let spoken = format!("{}, {count}", group.title());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &spoken)
    });
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Heading);
        node.set_label(spoken.as_str());
        node.set_level(3);
    });
    let fill = t.color.bg_panel.lerp_to_gamma(t.color.text, BAND_CONTRAST);
    ui.painter().rect_filled(rect, 0.0, fill);
    ui.painter().text(
        egui::pos2(rect.left() + BAND_INSET, rect.center().y),
        egui::Align2::LEFT_CENTER,
        group.title(),
        theme::sans(tokens::FS_1, FontWeight::SemiBold),
        t.color.text,
    );
    ui.painter().text(
        egui::pos2(rect.right() - BAND_INSET, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        count.to_string(),
        theme::mono(tokens::FS_0, FontWeight::Medium),
        t.color.text_dim,
    );
    response
}

/// How one row reads.
struct Reading {
    lead: Lead,
    name: String,
    meta: String,
    tooltip: Option<String>,
}

fn found_row(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    found: &Arc<FoundObjects>,
    index: usize,
    current: bool,
) -> (Response, Option<Pick>) {
    let row = &found.rows[index];
    let drawing = &found.drawings[row.drawing];
    let policy = cx.model.preferences.quantity_presentation_policy();
    let replacing = cx.state.find_replace.replacing;
    let field = cx.state.find_replace.field_name(found, index, || {
        let (_, hit) = found.text(row)?;
        let part = document_for(cx.model, &drawing.reference)?
            .components
            .iter()
            .find(|part| part.id == hit.object_id)?;
        field_name(&cx.state.property_registry, cx.model, part, &hit.field)
    });
    let field = field.as_deref();
    let reading = reading(cx.model, found, row, drawing, field, replacing, &policy);
    let front = cx
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let here = drawing.key.eq_ignore_ascii_case(&front);
    let sheet = sheet_of(cx.model, found, row, here);
    let meta = [reading.meta, sheet.unwrap_or_default()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" \u{00b7} ");
    let spoken = match reading.lead {
        Lead::Page(page) => format!("{page} {}", reading.name),
        Lead::Icon(_) => String::new(),
    };
    let response = rows::draw(
        ui,
        Row {
            spoken: &spoken,
            path: &path_to((!here).then_some(&drawing.occurrence)),
            meta: &meta,
            selected: current,
            ..Row::new(
                egui::Id::new(("navigator-found", index)),
                Column::UnderBand,
                reading.lead,
                &reading.name,
            )
        },
    )
    .row;
    let response = match reading.tooltip {
        Some(tooltip) => response.on_hover_text(tooltip),
        None => response,
    };
    let editable = replaceable_row(found, row);
    if replacing {
        let ticked = found
            .text(row)
            .is_some_and(|(texts, hit)| cx.state.find_replace.ticks(texts, hit));
        paint_tick(ui, &response, ticked, editable);
    }
    if here {
        match &row.found {
            Found::Part { id, .. } => {
                object_menu(&response, cx, |model| placed_part(model, *id), None);
            }
            Found::Net(net) => {
                let net = &drawing.nets[*net];
                object_menu(&response, cx, |_| Some(NavigatorObject::of_net(net)), None);
            }
            Found::Text(_) | Found::Sheet(_) => {}
        }
    }
    let pick = response.clicked().then(|| {
        let on_tick = replacing
            && editable
            && response
                .interact_pointer_pos()
                .is_some_and(|pointer| pointer.x < response.rect.left() + TICK_HIT_W);
        if on_tick {
            Pick::Tick(index)
        } else {
            Pick::Show(index)
        }
    });
    (response, pick)
}

fn reading(
    model: &Model,
    found: &FoundObjects,
    row: &FoundRow,
    drawing: &FoundIn,
    field: Option<&str>,
    replacing: bool,
    policy: &QuantityPresentationPolicy,
) -> Reading {
    let text = found.text(row);
    let read_only = text
        .filter(|(texts, _)| replacing && texts.read_only)
        .map(|(texts, _)| format!("{} is read-only, so Replace leaves it.", texts.path));
    match &row.found {
        Found::Part { place, id, .. } => {
            let part = document_for(model, &drawing.reference)
                .and_then(|document| document.components.get(*place))
                .filter(|part| part.id == *id);
            let Some(part) = part else {
                return Reading {
                    lead: Lead::Icon(WorkbenchIcon::Component),
                    name: String::new(),
                    meta: String::new(),
                    tooltip: None,
                };
            };
            let (icon, value) = match part.port_spec() {
                Some(port) => (
                    port_icon(port.direction),
                    port.direction.keyword().to_owned(),
                ),
                None => (part_icon(part), part_value(part)),
            };
            // A part found by a text its row does not show says which.
            let meta = match text {
                Some((_, hit)) => match &hit.field {
                    FindField::Parameter(key) => match field {
                        Some(field) => format!("{field} {}", hit.before),
                        None => format!("{key}={}", hit.before),
                    },
                    FindField::Master => hit.before.clone(),
                    _ => value,
                },
                None => value,
            };
            Reading {
                lead: Lead::Icon(icon),
                name: part.reader_name().to_owned(),
                meta,
                tooltip: read_only,
            }
        }
        Found::Net(net) => {
            let net = &drawing.nets[*net];
            Reading {
                lead: Lead::Icon(WorkbenchIcon::Design),
                name: net.name.clone(),
                meta: String::new(),
                tooltip: Some(net.domain.label().to_owned()),
            }
        }
        Found::Text(_) => {
            let Some((_, hit)) = text else {
                return Reading {
                    lead: Lead::Icon(WorkbenchIcon::Text),
                    name: String::new(),
                    meta: String::new(),
                    tooltip: None,
                };
            };
            let name = if replacing && hit.field.replaceable() {
                format!("{} \u{2192} {}", hit.before, written(hit, policy))
            } else {
                hit.before.clone()
            };
            Reading {
                lead: Lead::Icon(icon(&hit.field)),
                name,
                meta: whose(hit, field),
                tooltip: read_only,
            }
        }
        Found::Sheet(sheet) => {
            let catalog = model
                .workspace
                .content
                .design_management
                .sheet_catalog(&drawing.key);
            let (page, name) = catalog
                .and_then(|catalog| {
                    let page = catalog.page_number_and_count(*sheet)?.0;
                    Some((page, catalog.find(*sheet)?.name().to_owned()))
                })
                .unwrap_or_default();
            Reading {
                lead: Lead::Page(page),
                name,
                meta: String::new(),
                tooltip: None,
            }
        }
    }
}

/// `sheet 2`, where the object is on another sheet than the one in view.
fn sheet_of(model: &Model, found: &FoundObjects, row: &FoundRow, here: bool) -> Option<String> {
    let drawing = &found.drawings[row.drawing];
    let catalog = model
        .workspace
        .content
        .design_management
        .sheet_catalog(&drawing.key)
        .filter(|catalog| catalog.sheets().len() > 1)?;
    let on = |id: u64| catalog.sheet_for_object(id).or(catalog.active_sheet_id());
    let in_view = |sheet: &SheetId| here && catalog.active_sheet_id() == Some(*sheet);
    let sheet = match &row.found {
        Found::Part { id, .. } => on(*id)?,
        Found::Text(_) => on(found.text(row)?.1.object_id)?,
        // A net on several sheets is in view while any of it is.
        Found::Net(net) => {
            let net = &drawing.nets[*net];
            let mut sheets = net
                .wire_ids
                .iter()
                .copied()
                .chain(net.terminals.iter().map(|terminal| terminal.component_id))
                .filter_map(on)
                .peekable();
            let first = *sheets.peek()?;
            sheets.find(in_view).unwrap_or(first)
        }
        Found::Sheet(_) => return None,
    };
    if in_view(&sheet) {
        return None;
    }
    let (page, _) = catalog.page_number_and_count(sheet)?;
    Some(format!("sheet {page}"))
}

/// The text Replace writes for `found`: a value as the part's own field would
/// write it, so `1M` shows as the `1Meg` it becomes.
fn written<'a>(found: &'a FindMatch, policy: &QuantityPresentationPolicy) -> Cow<'a, str> {
    match found.field {
        FindField::Value | FindField::Parameter(_) => policy.deck_spelling(&found.after).into(),
        _ => found.after.as_str().into(),
    }
}

/// What the row's text is: an instance's own name, a label, bus or note, or
/// which of an instance's fields.
fn whose(found: &FindMatch, field: Option<&str>) -> String {
    match found.field {
        FindField::InstanceName => found.field.label(),
        FindField::NetLabel | FindField::Bus | FindField::Note => String::new(),
        _ => {
            let field = field.map_or_else(|| found.field.label(), str::to_owned);
            // A port's name is its own value: once is enough.
            if found.owner == found.before {
                field
            } else {
                format!("{} \u{00b7} {field}", found.owner)
            }
        }
    }
}

/// What the form of `part` calls the field a text was found in, as the name
/// reads inside a line. A parameter the form does not name keeps the name the
/// reader or its model gave it.
fn field_name(
    registry: &PropertyEditorSchema,
    model: &Model,
    part: &Component,
    field: &FindField,
) -> Option<String> {
    let key = match field {
        FindField::Value => get_primary_property_name(part.kind),
        FindField::Parameter(key) if is_binding_record(key) => {
            return Some("model library".to_owned());
        }
        FindField::Parameter(key) => parameter_field(part.kind, key),
        _ => return None,
    };
    let sheet = shared_sheet(registry, model, part)?;
    let definition = sheet
        .iter()
        .find(|definition| definition.name.eq_ignore_ascii_case(key))?;
    let named = &definition.display_name;
    if *named == definition.name {
        return None;
    }
    // An abbreviation, such as AC, stays in capitals.
    let mut letters = named.chars();
    let first = letters.next()?;
    let rest = letters.as_str();
    Some(if rest.starts_with(char::is_lowercase) {
        first.to_lowercase().chain(rest.chars()).collect()
    } else {
        named.clone()
    })
}

fn icon(field: &FindField) -> WorkbenchIcon {
    match field {
        FindField::InstanceName => WorkbenchIcon::Component,
        FindField::NetLabel | FindField::Pin => WorkbenchIcon::Label,
        FindField::Value | FindField::Parameter(_) => WorkbenchIcon::Sliders,
        FindField::Master => WorkbenchIcon::Models,
        FindField::Bus => WorkbenchIcon::Bus,
        FindField::Note => WorkbenchIcon::Text,
    }
}

/// The tick in front of a hit: filled where Replace changes it, empty where
/// the reader unticked it, faint where Replace cannot change it.
fn paint_tick(ui: &Ui, row: &Response, ticked: bool, editable: bool) {
    let t = Tokens::get(ui.ctx());
    let center = egui::pos2(row.rect.left() + TICK_CENTER_X, row.rect.center().y);
    let rect = egui::Rect::from_center_size(center, vec2(TICK_SIZE, TICK_SIZE));
    let ink = if editable {
        t.color.text_dim
    } else {
        t.color.text_faint
    };
    if ticked {
        ui.painter().rect_filled(rect, 2.0, t.color.accent);
        WorkbenchIcon::Check.paint(ui.painter(), rect.shrink(1.0), t.color.bg_panel);
    } else {
        ui.painter().rect_stroke(
            rect,
            2.0,
            egui::Stroke::new(1.0, ink),
            egui::StrokeKind::Inside,
        );
    }
}

/// The Replace row's fold, how the text is matched, and at the far end the
/// button that selects every hit on the sheet in view.
fn options_row(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>, found: &Arc<FoundObjects>) {
    let t = Tokens::get(ui.ctx());
    let square = vec2(t.metrics.ctl_h, t.metrics.ctl_h);
    let mut select_all = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        ui.add_space(ROW_MARGIN_X);
        let form = &mut cx.state.find_replace;
        let (icon, label) = if form.replacing {
            (WorkbenchIcon::ChevronDown, "Hide Replace")
        } else {
            (WorkbenchIcon::ChevronRight, "Replace")
        };
        if icon_button(ui, icon, label, false, square)
            .on_hover_text(label)
            .clicked()
        {
            form.replacing = !form.replacing;
        }
        for (on, icon, label) in [
            (
                &mut form.options.match_case,
                WorkbenchIcon::MatchCase,
                "Match case",
            ),
            (
                &mut form.options.whole_word,
                WorkbenchIcon::WholeWord,
                "Whole word",
            ),
            (
                &mut form.options.regex,
                WorkbenchIcon::RegularExpression,
                "Regular expression",
            ),
        ] {
            if icon_button(ui, icon, label, *on, square)
                .on_hover_text(label)
                .clicked()
            {
                *on = !*on;
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(ROW_MARGIN_X);
            // Only the sheet in view can be selected from.
            let here = hit_on_this_sheet(&mut cx.state.find_replace, cx.model, found);
            const SELECT_ALL: &str = "Select all hits on this sheet";
            select_all = ui
                .add_enabled_ui(here, |ui| {
                    icon_button(ui, WorkbenchIcon::SelectBox, SELECT_ALL, false, square)
                })
                .inner
                .on_hover_text(SELECT_ALL)
                .on_disabled_hover_text(NO_HIT_ON_THIS_SHEET)
                .clicked();
        });
    });
    ui.add_space(4.0);
    if select_all && let Ok(hits) = found.hits.as_ref() {
        select_all_hits(cx.model, cx.wb, hits);
    }
}

/// The Replace row, and what a press on it does. Returns whether it changed
/// the design, which the rows found before it no longer describe.
fn replace_controls(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    find: &str,
    found: &Arc<FoundObjects>,
) -> bool {
    let edit_in_progress = cx.state.schematic_edit_in_progress(cx.model);
    let reader = FieldReader {
        registry: &cx.state.property_registry,
        locale: cx.wb.number_locale,
    };
    let form = &mut cx.state.find_replace;
    let refusal = shown_replace_refusal(form, &found.hits, edit_in_progress, cx.model, reader);
    // Why the text cannot be searched for is said once, in place of the
    // rows; the Replace row only greys its button for it.
    let said = refusal.as_deref().filter(|_| found.hits.is_ok());
    if !replace_row(ui, &mut form.replace, refusal.is_none(), said) {
        return false;
    }
    let outcome = replace_ticked(
        form,
        find,
        edit_in_progress,
        cx.model,
        cx.wb,
        &cx.state.property_registry,
    );
    let said = outcome.map(|(texts, documents)| replaced_summary(texts, documents, cx.model));
    let _ = cx.wb.report(said);
    true
}

/// The replacement and the button that makes it, with the reason it is
/// refused under them. Returns whether Replace was pressed.
///
/// The field, the button and the toggles above stand one control tall, and
/// the field sets its words as the search field over it does.
fn replace_row(ui: &mut Ui, replace: &mut String, enabled: bool, refusal: Option<&str>) -> bool {
    let t = Tokens::get(ui.ctx());
    let mut pressed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.add_space(ROW_MARGIN_X);
        let button = Button::new("Replace").enabled(enabled);
        let button_width = button.measured_width(ui);
        let field_width = (ui.available_width() - button_width - 6.0 - ROW_MARGIN_X).max(60.0);
        ui.add_sized(
            [field_width, t.metrics.ctl_h],
            egui::TextEdit::singleline(replace)
                .hint_text("Replace with")
                .font(theme::field_sans())
                .margin(egui::Margin::symmetric(8, 5)),
        );
        pressed = button.show(ui).clicked();
    });
    if let Some(refusal) = refusal {
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(ROW_MARGIN_X as i8, 2))
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new(refusal)
                        .size(tokens::FS_1)
                        .color(t.color.warn),
                );
            });
    }
    ui.add_space(4.0);
    pressed
}
