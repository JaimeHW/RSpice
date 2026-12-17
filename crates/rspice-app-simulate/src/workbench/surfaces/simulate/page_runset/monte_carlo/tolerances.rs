//! The component list belongs to the active design configuration. A path
//! identifies an occurrence for navigation. Edits address the component
//! definition and are committed by the shell as a single schematic edit.
use super::*;
use crate::state::workspace::DesignProjection;
use crate::ui::widgets::table::Column;
use crate::ui::widgets::{
    Dialog, DialogChoice, DialogHintTone, DialogInitialFocus, DialogSize, Problem, search_field,
};
use crate::workbench::framework::requests::{ToleranceEdit, ToleranceRequest, ToleranceTarget};
use rspice_design::schematic::tolerance::{
    PartTolerance, ToleranceDistribution as Distribution, parse_tolerance_percent,
};
use rspice_ui_kit::panels::{
    panel_inset, property_row_combo_labelled, property_row_input_with_hint_labelled,
    section_header_folding,
};
use std::collections::HashSet;
use std::sync::{Arc, Weak};

mod index;

const PAGE_SIZE: usize = 1000;
const TITLE: &str = "Part tolerances";
const FORM_LABEL_WIDTH: f32 = 99.;

const ID: &str = "workbench.simulate.run_set.tolerances";

#[derive(Debug, Clone, Default)]
pub(super) struct Parts {
    open: bool,
    table: TableState,
    all: Option<bool>,
    query: String,
    filtering: bool,
    projection: Weak<DesignProjection>,
    index: Option<Arc<index::Index>>,
    offset: usize,
    total: usize,
    rows: Option<Arc<Vec<Part>>>,
    form: Option<EditForm>,
}

#[derive(Debug, Clone)]
struct Part {
    path: String,
    target: ToleranceTarget,
    value: String,
    setting: Result<Option<PartTolerance>, String>,
}

impl Part {
    fn tolerance(&self) -> Option<PartTolerance> {
        self.setting.as_ref().ok().copied().flatten()
    }

    fn configured(&self) -> bool {
        self.setting.is_err() || self.tolerance().is_some_and(|tol| tol.percent > 0.0)
    }

    fn cells(&self) -> Vec<Cell> {
        let (amount, law) = match &self.setting {
            Ok(Some(tol)) if tol.percent > 0.0 => (
                Cell::number(format!("±{}%", tol.percent)).sort_by(SortKey::Number(tol.percent)),
                Cell::text(tol.distribution.label()),
            ),
            Ok(_) => (
                Cell::faint("—").sort_by(SortKey::Number(0.0)),
                Cell::faint("—"),
            ),
            Err(why) => (
                Cell::problem("Invalid", Problem::Failure),
                Cell::text(why.clone()),
            ),
        };
        vec![
            Cell::code(&self.path),
            Cell::number(&self.value),
            amount.editable(),
            law.trailing(crate::ui::icons::Icon::ChevronDown).editable(),
        ]
    }
}

#[derive(Debug, Clone)]
struct EditForm {
    targets: Vec<Part>,
    text: String,
    distribution: usize,
    mixed_law: bool,
    mixed_amount: bool,
    focus: bool,
}

impl Parts {
    fn refresh(&mut self, design: &Arc<DesignProjection>) {
        if !self.projection.ptr_eq(&Arc::downgrade(design)) {
            self.projection = Arc::downgrade(design);
            self.index = Some(Arc::new(index::Index::new(design)));
            self.rows = None;
        }
    }

    fn go_to(&mut self, offset: usize) {
        self.offset = offset;
        self.rows = None;
        self.table.selection = None;
        self.table.others.clear();
        self.table.anchor = None;
    }

    fn window(&mut self, design: &DesignProjection, index: &index::Index) -> Arc<Vec<Part>> {
        if let Some(held) = &self.rows {
            return Arc::clone(held);
        }
        let filter = self.query.trim().to_owned();
        let all = self.all == Some(true);
        let (mut shown, total) = index.page(design, all, &filter, self.offset, PAGE_SIZE);
        if self.offset > 0 && self.offset >= total {
            self.go_to((total.saturating_sub(1) / PAGE_SIZE) * PAGE_SIZE);
            shown = index.page(design, all, &filter, self.offset, PAGE_SIZE).0;
        }
        self.total = total;
        Arc::clone(self.rows.insert(Arc::new(shown)))
    }

    fn selection(&self, visible: &[Part]) -> Vec<Part> {
        let selected: HashSet<_> = self.table.selected_keys().into_iter().collect();
        visible
            .iter()
            .filter(|p| selected.contains(&RowKey::from(p.path.as_str())))
            .cloned()
            .collect()
    }

    fn edit(&mut self, mut parts: Vec<Part>) {
        let mut seen = HashSet::new();
        parts.retain(|p| seen.insert((p.target.cell_view.key(), p.target.component_id)));
        let Some(part) = parts.first() else {
            return;
        };
        let first = part.tolerance();
        let amount = first.map(|tol| tol.percent);
        let mixed_amount = parts
            .iter()
            .any(|p| p.tolerance().map(|tol| tol.percent) != amount);
        let law = first.unwrap_or(default_setting()).distribution;
        let mixed_law = parts
            .iter()
            .any(|p| p.tolerance().is_some_and(|tol| tol.distribution != law));
        self.form = Some(EditForm {
            targets: parts,
            text: if mixed_amount {
                String::new()
            } else {
                amount.map(|n| n.to_string()).unwrap_or_default()
            },
            mixed_amount,
            distribution: if mixed_law {
                2
            } else {
                usize::from(law == Distribution::Uniform)
            },
            mixed_law,
            focus: true,
        });
    }
}

fn default_setting() -> PartTolerance {
    PartTolerance {
        percent: 0.0,
        distribution: Distribution::Gaussian,
    }
}

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let model = &*cx.model;
    let page = &mut cx.state.run_set.monte_carlo.tolerances;
    let Ok(design) = model.plan_inspect_design_projection() else {
        return;
    };
    page.refresh(&design);
    let Some(index) = page.index.clone() else {
        return;
    };
    if index.is_empty() {
        return;
    }
    let (summary, hint) = if model
        .sim_setup
        .run_set
        .monte_carlo
        .variation
        .draws_mismatch()
    {
        (
            "Independent per placement",
            "Each placed part gets its own draw in each trial.",
        )
    } else {
        (
            "Held nominal",
            "Choose Mismatch or Both to vary individual parts.",
        )
    };
    let header = section_header_folding(ui, TITLE, (!page.open).then_some(summary), page.open)
        .on_hover_text(hint);
    if header.clicked() {
        page.open = !page.open;
        page.filtering = false;
    }
    if !page.open {
        return;
    }
    let all = *page.all.get_or_insert_with(|| !index.has_configured());
    heading_tools(ui, header.rect, page, all, summary);
    let visible = page.window(&design, &index);
    if visible.is_empty() {
        let _ = page_kit::card_empty(
            ui,
            if page.query.trim().is_empty() {
                "Choose All parts to set a tolerance."
            } else {
                "No matching parts."
            },
        );
        return;
    }
    let columns = [
        Column::words("Part", (ui.available_width() * 0.27).clamp(124., 240.)),
        Column::words("Value", 105.).tooltip("Value on the schematic before variation."),
        Column::words("Tolerance", 108.).tooltip("Enter a percentage. Zero clears the tolerance."),
        Column::name("Distribution", 120.)
            .tooltip("Gaussian at three standard deviations or uniform across the band."),
    ];
    let keys: Vec<_> = visible
        .iter()
        .map(|p| RowKey::from(p.path.as_str()))
        .collect();
    let row_h = crate::ui::tokens::Tokens::get(ui.ctx()).metrics.row_h;
    let height = row_h * (visible.len().min(8) + 1) as f32 + 2.0;
    let response = DataTable::new(ID, &columns, visible.len())
        .state(&mut page.table)
        .keys(&keys)
        .standard_rows()
        .cell_selection()
        .multi_select()
        .max_height(height)
        .show(ui, |i| visible[i].cells());

    if page.form.is_none()
        && let Some(row) = response.edit.map(|(i, _)| i).or(response.activate)
        && let Some(part) = visible.get(row)
    {
        let mut chosen = page.selection(&visible);
        if !chosen.iter().any(|p| p.path == part.path) {
            chosen = vec![part.clone()];
        }
        page.edit(chosen);
    }
    if page.total > PAGE_SIZE {
        page_navigation(ui, page);
    }
}

/// Keep only the current page of placements in memory, even when one
/// definition is repeated in a million occurrences of a hierarchical block.
fn page_navigation(ui: &mut Ui, page: &mut Parts) {
    use crate::ui::icons::Icon;
    use rspice_ui_kit::widgets::IconButton;
    let end = page.offset.saturating_add(PAGE_SIZE).min(page.total);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.;
        let prev = IconButton::new(Icon::ChevronLeft)
            .side(24.)
            .enabled(page.offset > 0)
            .tooltip("Previous page")
            .show(ui)
            .clicked();
        ui.label(format!("{}–{} of {}", page.offset + 1, end, page.total))
            .on_hover_text(
                "Sorting and Select All apply to this page. Search covers the entire design.",
            );
        let next = IconButton::new(Icon::ChevronRight)
            .side(24.)
            .enabled(end < page.total)
            .tooltip("Next page")
            .show(ui)
            .clicked();
        if prev {
            page.go_to(page.offset.saturating_sub(PAGE_SIZE));
        }
        if next {
            page.go_to(end);
        }
    });
}

/// Keep the fold and the controls on one line. A closed header shows only
/// the variation summary. On opening, the scope menu also holds the search.
fn heading_tools(ui: &mut Ui, band: egui::Rect, page: &mut Parts, all: bool, summary: &str) {
    let label = if page.query.trim().is_empty() {
        if all {
            "All parts".to_owned()
        } else {
            "Configured".to_owned()
        }
    } else {
        format!("“{}”", page.query.trim())
    };
    use rspice_ui_kit::{theme, tokens};
    // The fold mark and its gap precede the title. Measure the title in the
    // section's own face so font changes move the control along with it.
    let title = ui.painter().layout_no_wrap(
        TITLE.to_owned(),
        theme::sans(tokens::FS_0, theme::FontWeight::SemiBold),
        egui::Color32::PLACEHOLDER,
    );
    let left = band.left() + panel_inset(ui) + 16. + title.size().x;
    let right = band.right() - panel_inset(ui);
    let t = tokens::Tokens::get(ui.ctx());
    let font = theme::sans(tokens::FS_0, theme::FontWeight::SemiBold);
    let layout = |text: &str| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), t.color.text)
    };
    let width = (right - left - 32.).clamp(12., 154.);
    let shown = rspice_ui_kit::panels::elide_text(ui, &label, &font, width);
    let caption = layout(&shown);
    // Share the title's font, vertical origin and baseline. The full row
    // is clickable, but only the words and chevron show at rest.
    let start = left + 14.;
    let origin = egui::pos2(start, band.center().y - title.size().y * 0.5);
    let interactive = |name: &str, x: f32, end: f32, opened: bool| {
        let hit =
            egui::Rect::from_x_y_ranges((x - 6.)..=(end + 6.), band.y_range()).intersect(band);
        let response = ui.interact(hit, ui.id().with((ID, name)), egui::Sense::click());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
        let focus = hit.shrink2(egui::vec2(0., 3.));
        if response.hovered() || opened {
            ui.painter().rect_filled(focus, t.radius, t.color.bg_hover);
        }
        theme::paint_focus_ring(ui, &response, focus);
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    };
    let arrow = egui::Rect::from_center_size(
        egui::pos2(start + caption.size().x + 9., band.center().y),
        egui::Vec2::splat(12.),
    );
    let filter = interactive(
        "Filter part tolerances",
        start,
        arrow.right(),
        page.filtering,
    )
    .on_hover_text("Filter by part, value or tolerance assignment.");
    ui.ctx().accesskit_node_builder(filter.id, |node| {
        node.set_value(label.as_str());
        node.set_expanded(page.filtering);
    });
    ui.painter().galley(origin, caption, t.color.text);
    crate::ui::icons::Icon::ChevronDown.paint(ui.painter(), arrow, t.color.text_dim);
    if summary == "Held nominal" {
        let text = layout(summary);
        let x = right - text.size().x;
        if x > arrow.right() + 12. {
            ui.painter()
                .galley(egui::pos2(x, origin.y), text, t.color.text);
        }
    }
    if filter.clicked() {
        page.filtering = !page.filtering;
    }
    if page.filtering {
        let id = egui::Id::new((ID, "scope"));
        let mut open = true;
        let original = page.query.clone();
        let mut mode = usize::from(all);
        crate::ui::widgets::menu_popup_at(
            id,
            ui.ctx().clone(),
            egui::PopupAnchor::Position(filter.rect.left_bottom()),
            filter.layer_id,
        )
        .align(egui::RectAlign::BOTTOM_START)
        .open_bool(&mut open)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_width(222.);
            let search = search_field(
                ui,
                id.with("query"),
                "Filter parts",
                "Filter parts…",
                222.,
                &mut page.query,
            );
            if filter.clicked() {
                search.request_focus();
            }
            if search.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                ui.close();
            }
            ui.add_space(4.);
            if let Some(picked) = menu_radio_rows(ui, &["Configured", "All parts"], mode, false) {
                mode = picked;
                ui.close();
            }
        });
        page.filtering = open;
        if page.query != original || all != (mode == 1) {
            page.all = Some(mode == 1);
            page.go_to(0);
        }
    }
}

impl EditForm {
    fn settings(&self) -> Result<Vec<ToleranceEdit>, String> {
        let amount = if self.mixed_amount && self.text.trim().is_empty() {
            None
        } else {
            Some(parse_tolerance_percent(&self.text)?)
        };
        let mut edits = Vec::new();
        for part in &self.targets {
            let current = part.tolerance();
            let mut value = current.unwrap_or(default_setting());
            if let Some(amount) = amount {
                value.percent = amount;
            }
            if let Some(dist) = Distribution::ALL.get(self.distribution) {
                value.distribution = *dist;
            }
            let setting = (value.percent > 0.0).then_some(value);
            if current != setting || part.setting.is_err() {
                edits.push(ToleranceEdit {
                    target: part.target.clone(),
                    tolerance: setting,
                });
            }
        }
        Ok(edits)
    }

    fn show(&mut self, ctx: &egui::Context, model: &Model) -> DialogChoice {
        let shared = self.targets.iter().any(|p| p.target.placements > 1);
        let count = self
            .targets
            .iter()
            .map(|p| p.target.placements)
            .sum::<usize>();
        let first = &self.targets[0];
        let title = match self.targets.len() {
            1 => format!("Edit tolerance · {}", first.path),
            n => format!("Edit tolerances · {n} parts"),
        };
        let refusal = self
            .targets
            .iter()
            .find_map(|p| model.drawing_edit_refusal(&p.target.cell_view));
        let settings = self.settings();
        let reason = refusal.or_else(|| {
            settings
                .as_ref()
                .err()
                .cloned()
                .filter(|_| !self.text.is_empty())
        });
        let mut dialog = Dialog::new(title, "Apply")
            .description(
                "Set the tolerance and distribution for all placements of the selected parts.",
            )
            .size(DialogSize::Confirmation)
            .ghost("Cancel")
            .primary_enabled(reason.is_none() && settings.is_ok_and(|edits| !edits.is_empty()));
        dialog = dialog.initial_focus(DialogInitialFocus::BodyControl);
        if self.targets.iter().any(Part::configured) {
            dialog = dialog.secondary("Clear tolerance").secondary_leading();
        }
        if let Some(why) = &reason {
            dialog = dialog.hint(why).hint_tone(DialogHintTone::Error);
        }
        dialog.show_with_initial_body_focus(ctx, |ui| {
            let focus;
            {
                let entry = property_row_input_with_hint_labelled(
                    ui,
                    "Tolerance, %",
                    &mut self.text,
                    if self.mixed_amount {
                        "Keep existing"
                    } else {
                        "Enter percent"
                    },
                    reason.is_some(),
                    FORM_LABEL_WIDTH,
                );
                if self.focus {
                    self.focus = false;
                    let mut field = egui::TextEdit::load_state(ctx, entry.id).unwrap_or_default();
                    field
                        .cursor
                        .set_char_range(Some(egui::text::CCursorRange::two(
                            egui::text::CCursor::new(0),
                            egui::text::CCursor::new(self.text.chars().count()),
                        )));
                    egui::TextEdit::store_state(ctx, entry.id, field);
                }
                focus = Some(entry.id);
                let choices = ["Gaussian, 3σ", "Uniform", "Keep existing"];
                let length = if self.mixed_law { 3 } else { 2 };
                let options = choices[..length]
                    .iter()
                    .map(|&name| (name.to_owned(), name.to_owned()))
                    .collect::<Vec<_>>();
                let mut value = choices[self.distribution].to_owned();
                if property_row_combo_labelled(
                    ui,
                    "Distribution",
                    "mc.tol.law",
                    &mut value,
                    &options,
                    true,
                    FORM_LABEL_WIDTH,
                ) && let Some(index) = choices.iter().position(|&label| label == value)
                {
                    self.distribution = index;
                }
            }
            if shared || self.targets.len() > 1 {
                ui.add_space(6.);
                let subject = if self.targets.len() == 1 {
                    if shared {
                        format!(
                            "{} in {} · all {count} placements",
                            first.target.name, first.target.cell_view.cell
                        )
                    } else {
                        first.path.clone()
                    }
                } else {
                    format!("{} components · {count} placements", self.targets.len())
                };
                ui.horizontal(|ui| {
                    ui.add_space(10.);
                    ui.label(subject);
                });
            }
            focus
        })
    }
}

pub(super) fn overlays(ui: &Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let page = &mut cx.state.run_set.monte_carlo.tolerances;
    if let Some(mut form) = page.form.take() {
        match form.show(ui.ctx(), cx.model) {
            DialogChoice::Primary => {
                if let Ok(edits) = form.settings()
                    && !edits.is_empty()
                {
                    cx.wb.outbox.push(ToleranceRequest::Apply(edits));
                }
            }
            DialogChoice::Ghost | DialogChoice::Cancelled => {}
            DialogChoice::Secondary => {
                form.text = "0".to_owned();
                form.focus = true;
                page.form = Some(form);
            }
            DialogChoice::None => page.form = Some(form),
        }
    }
}
