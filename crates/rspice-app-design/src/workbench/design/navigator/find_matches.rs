//! Find's hits, at the top of the Navigator while its search box holds
//! text: one row per hit, the current one marked, each a click from being
//! shown on its sheet. The band counts them and says which one Enter showed
//! last ("3 of 17"). Unfolded, the Replace row sits under the band, every
//! hit reads as the text now and the text it becomes, and the tick in front
//! of it says whether Replace changes it.

use std::borrow::Cow;

use egui::{Ui, vec2};
use rspice_design::schematic::find_replace::{FindField, FindMatch};
use rspice_vocabulary::quantity::QuantityPresentationPolicy;

use super::{DesignNavigatorSection, nav_row_indented_mono_response, navigator_section_header};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::Button;
use crate::workbench::app::actions::property_edit::FieldReader;
use crate::workbench::app::dialogs::find_replace::{
    DocumentMatches, FindState, NO_HIT_ON_THIS_SHEET, ShownHits, hits, hits_on_this_sheet,
    replace_ticked, replaceable, replaced_summary, select_all_hits, show_hit, shown_hits,
    shown_replace_refusal,
};
use crate::workbench::design::DesignFeature;
use crate::workbench::design_system::{WorkbenchIcon, icon_button};
use crate::workbench::docks::navigator::empty_navigator_row;
use crate::workbench::framework::feature::Cx;

/// More rows than this are summed up in one, so a pattern that matches
/// everything cannot bury the rails under it.
const MAX_ROWS: usize = 200;
/// Air at the ends of the band's own rows, as the search box above has.
const ROW_MARGIN_X: f32 = 10.0;
/// The tick's box, in the column a disclosure caret takes on other rows.
const TICK_SIZE: f32 = 11.0;
const TICK_CENTER_X: f32 = 14.0;
/// How far from a row's left edge a click lands on its tick.
const TICK_HIT_W: f32 = 24.0;

pub(super) fn find_section(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) -> bool {
    let find = cx.wb.navigator_filter().trim().to_owned();
    if find.is_empty() && !cx.state.find_replace.replacing {
        return false;
    }
    cx.state.find_replace.follow(&find);
    let shown = if find.is_empty() {
        ShownHits::new(Err("Type the text to find in the search box.".to_owned()))
    } else {
        shown_hits(&find, &mut cx.state.find_replace, cx.model)
    };
    let found = &*shown;
    let total = found.as_ref().map_or(0, |found| hits(found).count());
    let position = found
        .as_ref()
        .ok()
        .and_then(|found| cx.state.find_replace.current_position(found));
    let count = match (&found, position) {
        (Err(_), _) => "\u{2014}".to_owned(),
        (Ok(_), Some(at)) => format!("{} of {total}", at + 1),
        (Ok(_), None) => total.to_string(),
    };
    if !navigator_section_header(ui, DesignNavigatorSection::Find, &count) {
        return false;
    }
    options_row(ui, &mut cx.state.find_replace);
    if cx.state.find_replace.replacing {
        let edit_in_progress = cx.state.schematic_edit_in_progress(cx.model);
        let reader = FieldReader {
            registry: &cx.state.property_registry,
            locale: cx.wb.number_locale,
        };
        let refusal = shown_replace_refusal(
            &mut cx.state.find_replace,
            &shown,
            edit_in_progress,
            cx.model,
            reader,
        );
        // Why the text cannot be searched for is said once, as the hint
        // under the band; the Replace row only greys its button for it.
        let said = refusal.as_deref().filter(|_| found.is_ok());
        if replace_row(
            ui,
            &mut cx.state.find_replace.replace,
            refusal.is_none(),
            said,
        ) {
            let outcome = replace_ticked(
                &mut cx.state.find_replace,
                &find,
                edit_in_progress,
                cx.model,
                cx.wb,
                &cx.state.property_registry,
            );
            let said =
                outcome.map(|(texts, documents)| replaced_summary(texts, documents, cx.model));
            let _ = cx.wb.report(said);
            return false;
        }
    }
    let found = match found {
        Ok(found) => found,
        Err(reason) => {
            empty_navigator_row(ui, reason);
            return false;
        }
    };
    // Whether nothing at all matches is the rails' answer too, so the
    // navigator says it once they are drawn.
    if total == 0 {
        return true;
    }
    let policy = cx.model.preferences.quantity_presentation_policy();
    if let Some((document, hit)) = hit_rows(ui, &cx.state.find_replace, found, position, &policy) {
        match hit {
            Pick::Show(at) => {
                let Some((_, found_hit)) = hits(found).nth(at) else {
                    return false;
                };
                cx.state.find_replace.current = Some(document.hit_key(found_hit));
                show_hit(cx.state, cx.model, cx.wb, cx.runs, &document, found_hit);
            }
            Pick::Tick(key) => cx.state.find_replace.toggle_tick(&find, key),
        }
    }
    // Only the sheet in view can be selected from; with no hit on it the
    // row is greyed, saying so.
    let on_this_sheet = hits_on_this_sheet(cx.model, found) > 0;
    let response = ui
        .add_enabled_ui(on_this_sheet, |ui| {
            nav_row_indented_mono_response(
                ui,
                WorkbenchIcon::SelectBox,
                "Select all hits",
                false,
                None,
                0,
            )
        })
        .inner
        .on_disabled_hover_text(NO_HIT_ON_THIS_SHEET);
    if response.clicked() {
        select_all_hits(cx.model, cx.wb, found);
    }
    false
}

/// What a press on a hit row asks for.
enum Pick {
    /// Show the hit at this place in the stepping order.
    Show(usize),
    /// Turn the hit's tick over.
    Tick(crate::workbench::app::dialogs::find_replace::HitKey),
}

/// The text Replace writes for `found`: a value as the part's own field would
/// write it, so `1M` shows as the `1Meg` it becomes.
fn written<'a>(found: &'a FindMatch, policy: &QuantityPresentationPolicy) -> Cow<'a, str> {
    match found.field {
        FindField::Value | FindField::Parameter(_) => policy.deck_spelling(&found.after).into(),
        _ => found.after.as_str().into(),
    }
}

/// The hit rows, under a row naming each cell view where more than one has
/// hits. Returns what a press asked for, with the cell view it is in.
fn hit_rows(
    ui: &mut Ui,
    form: &FindState,
    found: &[DocumentMatches],
    current: Option<usize>,
    policy: &QuantityPresentationPolicy,
) -> Option<(DocumentMatches, Pick)> {
    let several = found.len() > 1;
    let total = hits(found).count();
    let mut shown = 0;
    let mut picked = None;
    for document in found {
        if several {
            let count = document.matches.len().to_string();
            let meta = if document.read_only {
                format!("read-only \u{00b7} {count}")
            } else {
                count
            };
            nav_row_indented_mono_response(
                ui,
                WorkbenchIcon::Design,
                &document.path,
                false,
                Some(&meta),
                0,
            );
        }
        for found in &document.matches {
            if shown == MAX_ROWS {
                let rest = format!("{} more", total - shown);
                nav_row_indented_mono_response(ui, WorkbenchIcon::Search, &rest, false, None, 1);
                return picked;
            }
            let at = shown;
            shown += 1;
            let label = if form.replacing {
                format!("{} \u{2192} {}", found.before, written(found, policy))
            } else {
                found.before.clone()
            };
            let level = usize::from(several);
            let response = nav_row_indented_mono_response(
                ui,
                icon(&found.field),
                &label,
                current == Some(at),
                Some(&meta(found)),
                level,
            );
            if form.replacing {
                paint_tick(
                    ui,
                    &response,
                    level,
                    form.ticks(document, found),
                    replaceable(document, found),
                );
            }
            if response.clicked() {
                let on_tick = form.replacing
                    && replaceable(document, found)
                    && response.interact_pointer_pos().is_some_and(|pointer| {
                        pointer.x < response.rect.left() + TICK_HIT_W + 14.0 * level as f32
                    });
                let pick = if on_tick {
                    Pick::Tick(document.hit_key(found))
                } else {
                    Pick::Show(at)
                };
                picked = Some((document.clone(), pick));
            }
        }
    }
    picked
}

/// The tick in front of a hit: filled where Replace changes it, empty where
/// the reader unticked it, faint where Replace cannot change it.
fn paint_tick(ui: &Ui, row: &egui::Response, level: usize, ticked: bool, editable: bool) {
    let t = Tokens::get(ui.ctx());
    let center = egui::pos2(
        row.rect.left() + TICK_CENTER_X + 14.0 * level as f32,
        row.rect.center().y,
    );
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

/// The Replace row's fold, then how the text is matched.
fn options_row(ui: &mut Ui, form: &mut FindState) {
    let t = Tokens::get(ui.ctx());
    let square = vec2(t.metrics.ctl_h, t.metrics.ctl_h);
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        ui.add_space(ROW_MARGIN_X);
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
    });
    ui.add_space(4.0);
}

/// The replacement and the button that makes it, with the reason it is
/// refused under them. Returns whether Replace was pressed.
///
/// The field, the button and the toggles above stand one control tall, and
/// the field sets its words as the search box over it does.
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
                .font(crate::ui::theme::field_sans())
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
                        .size(crate::ui::tokens::FS_1)
                        .color(t.color.warn),
                );
            });
    }
    ui.add_space(4.0);
    pressed
}

fn icon(field: &FindField) -> WorkbenchIcon {
    match field {
        FindField::InstanceName => WorkbenchIcon::Component,
        FindField::NetLabel => WorkbenchIcon::Label,
        FindField::Value | FindField::Parameter(_) => WorkbenchIcon::Sliders,
        FindField::Master => WorkbenchIcon::Models,
        FindField::Bus => WorkbenchIcon::Bus,
        FindField::Note => WorkbenchIcon::Text,
    }
}

/// What the row's text is: an instance's own name, a label, bus or note, or
/// which of an instance's fields.
fn meta(found: &FindMatch) -> String {
    match found.field {
        FindField::InstanceName | FindField::NetLabel | FindField::Bus | FindField::Note => {
            found.field.label()
        }
        _ => format!("{} {}", found.owner, found.field.label()),
    }
}
