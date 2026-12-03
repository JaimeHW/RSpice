//! The global bindings: the top cell and the DUT instance; the view list,
//! the order the netlister tries a cell's views in, and the stop list, the
//! views it descends no further at; and what it does when a cell has none of
//! the listed views. One band of facts packed from the page's left edge:
//! columns of label and value, each column's values on one edge, the columns
//! a gap apart, two rows tall where the page has the room and one fact under
//! another where it has not. The view list and the stop list share a column,
//! so the two lists of views stand one over the other, drawn alike. On
//! Default the band states the built-ins and edits nothing; on a
//! configuration every value is its control.

use super::*;

use crate::state::{
    CellViewRef, ConfigurationSetDefinition, DEFAULT_STOP_VIEW_TYPES, UnresolvedBindingPolicy,
    default_view_search_order,
};
use crate::ui::widgets::{
    OrderedChipsEdit, compact_select_mono_width, compact_select_mono_with_response,
    compact_select_mono_with_response_muted, compact_select_with_response, ordered_chips,
    ordered_chips_width, search_order_chips, search_order_chips_width, select_width,
};
use rspice_ui_kit::panels::PANEL_INSET;

/// The gap between a label and its value.
const LABEL_GAP: f32 = tokens::SP_5;
/// The gap between one column of facts and the next: wide enough that a
/// value reads with its own label, not the next column's.
const COLUMN_GAP: f32 = 32.0;
/// The rows of the band where the page has the room for its columns.
const ROWS: usize = 2;

/// What a cell does when it has none of the listed views, in the band's
/// words.
const UNRESOLVED_CHOICES: [(UnresolvedBindingPolicy, &str); 2] = [
    (UnresolvedBindingPolicy::BlockNetlist, "Stop netlisting"),
    (
        UnresolvedBindingPolicy::ExplicitFallbackWithReview,
        "Use Default's view list and flag it",
    ),
];
const UNRESOLVED_LABEL: &str = "If a cell has no view";
/// What an unset DUT reads as.
const NOT_SET: &str = "Not set";
/// What the Default view list tries first, in words: it is no one view.
const OWN_VIEW: &str = "instance's own view";

/// One committed change to the global bindings.
#[derive(Debug, Clone, PartialEq, Eq)]
enum GridEdit {
    TopCell(CellViewRef),
    Dut(String),
    Unresolved(UnresolvedBindingPolicy),
    Views(OrderedChipsEdit),
    Stops(OrderedChipsEdit),
}

/// What a fact draws in its value's place, and the edit it asks for.
type FactBody<'a> = Box<dyn FnOnce(&mut Ui) -> Option<GridEdit> + 'a>;

/// One fact of the band: its label, how wide its value stands on one line,
/// and what it draws there.
struct Fact<'a> {
    label: &'static str,
    width: f32,
    body: FactBody<'a>,
}

impl<'a> Fact<'a> {
    fn new(
        label: &'static str,
        width: f32,
        body: impl FnOnce(&mut Ui) -> Option<GridEdit> + 'a,
    ) -> Self {
        Self {
            label,
            width,
            body: Box::new(body),
        }
    }
}

fn label_font() -> egui::FontId {
    theme::sans(tokens::FS_1, FontWeight::Regular)
}

fn text_width(ui: &Ui, text: &str, font: egui::FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font, egui::Color32::WHITE)
        .size()
        .x
        .ceil()
}

pub(super) fn global_bindings(
    ui: &mut Ui,
    cx: &mut Cx<'_, ProjectFeature>,
    selection: ConfigurationSelection,
    resolution: &ConfigurationResolution,
) {
    let ConfigurationSelection::Configuration(id) = selection else {
        let facts = default_facts(ui, cx);
        band(ui, facts);
        problems(ui, resolution, None);
        return;
    };
    let catalog = &cx.model.workspace.content.configuration_sets;
    let Some(definition) = cx.state.configuration.definition(catalog, id) else {
        return;
    };
    let write_allowed = !cx.model.safe_mode.project_read_only();
    let facts = configuration_facts(ui, definition, resolution, write_allowed);
    let edit = band(ui, facts);
    problems(ui, resolution, Some(definition));
    if let Some(edit) = edit {
        cx.state.configuration.edit(
            &cx.model.workspace.content.configuration_sets,
            id,
            |definition| apply(definition, edit),
        );
    }
}

fn apply(definition: &mut ConfigurationSetDefinition, edit: GridEdit) {
    match edit {
        GridEdit::TopCell(root) => definition.root = root,
        GridEdit::Dut(path) => definition.dut_path = path,
        GridEdit::Unresolved(policy) => definition.unresolved_policy = policy,
        GridEdit::Views(edit) => {
            edit.apply(&mut definition.executable_view_policy);
            // A stop is a view the list descends no further at, so a view
            // the list drops cannot stay a stop.
            let views = definition.executable_view_policy.clone();
            definition
                .stop_views
                .retain(|stop| views.iter().any(|view| view.eq_ignore_ascii_case(stop)));
        }
        GridEdit::Stops(edit) => {
            edit.apply(&mut definition.stop_views);
        }
    }
}

/// The band: `facts`, in reading order, down columns of [`ROWS`] facts each
/// where those columns fit the page side by side, else one column of every
/// fact. Each column is as wide as its widest label and widest value; every
/// row is a list row tall, its controls centred in it. A rule closes the
/// band.
fn band(ui: &mut Ui, facts: Vec<Fact<'_>>) -> Option<GridEdit> {
    let t = Tokens::get(ui.ctx());
    let width = visible_workspace_width(ui);
    let row_h = t.metrics.row_h;
    let font = label_font();
    let columns_of = |rows: usize| -> Vec<(f32, f32)> {
        facts
            .chunks(rows)
            .map(|column| {
                let label = column
                    .iter()
                    .map(|fact| text_width(ui, fact.label, font.clone()))
                    .fold(0.0, f32::max);
                let value = column.iter().map(|fact| fact.width).fold(0.0, f32::max);
                (label, value)
            })
            .collect()
    };
    let needed = |columns: &[(f32, f32)]| {
        2.0 * PANEL_INSET
            + columns
                .iter()
                .map(|(label, value)| label + LABEL_GAP + value)
                .sum::<f32>()
            + COLUMN_GAP * columns.len().saturating_sub(1) as f32
    };
    let side_by_side = columns_of(ROWS);
    let (rows, columns) = if needed(&side_by_side) <= width {
        (ROWS, side_by_side)
    } else {
        let rows = facts.len().max(1);
        (rows, columns_of(rows))
    };
    let origin = ui.cursor().min;
    let (rect, _) = ui.allocate_exact_size(vec2(width, rows as f32 * row_h), Sense::hover());
    let mut edit = None;
    let mut left = origin.x + PANEL_INSET;
    let mut facts = facts.into_iter();
    for (label_width, value_width) in columns {
        let value_left = left + label_width + LABEL_GAP;
        // A column that is the page's only one takes the page's width.
        let value_right = (value_left + value_width).min(rect.right() - PANEL_INSET);
        for row in 0..rows {
            let Some(fact) = facts.next() else {
                break;
            };
            let top = origin.y + row as f32 * row_h;
            let galley =
                ui.painter()
                    .layout_no_wrap(fact.label.to_owned(), font.clone(), t.color.text_dim);
            let at = pos2(left, top + (row_h - galley.size().y) * 0.5);
            let said = ui.interact(
                Rect::from_min_size(at, galley.size()),
                ui.id().with(("configuration-band", fact.label)),
                Sense::hover(),
            );
            said.widget_info(|| {
                WidgetInfo::labeled(WidgetType::Label, ui.is_enabled(), fact.label)
            });
            ui.painter().galley(at, galley, t.color.text_dim);
            let value = Rect::from_x_y_ranges(
                value_left..=value_right.max(value_left + 1.0),
                top..=top + row_h,
            );
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(value)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            child.spacing_mut().item_spacing = vec2(tokens::SP_3, 0.0);
            if let Some(asked) = (fact.body)(&mut child) {
                edit = Some(asked);
            }
        }
        left = value_left + value_width + COLUMN_GAP;
    }
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, t.color.border_strong),
    );
    edit
}

/// A read-only value: a name in the chips' mono face, or words in the
/// fields' face, muted where the value is the absence of one.
fn value(ui: &mut Ui, text: &str, mono: bool, muted: bool) {
    let t = Tokens::get(ui.ctx());
    ui.add(
        egui::Label::new(
            egui::RichText::new(text)
                .font(if mono {
                    theme::chip_mono()
                } else {
                    theme::field_sans()
                })
                .color(if muted {
                    t.color.text_faint
                } else {
                    t.color.text
                }),
        )
        .truncate(),
    );
}

/// The built-in Default, stated fact for fact in the same band.
fn default_facts(ui: &Ui, cx: &Cx<'_, ProjectFeature>) -> Vec<Fact<'static>> {
    let project = &cx.model.workspace.content.project;
    let top = format!("{}/{}/schematic", project.root_library, project.top_cell);
    // The built-in order tries the view the instance names, then these.
    let views = default_view_search_order("schematic", false)
        .into_iter()
        .skip(1)
        .collect::<Vec<_>>();
    let stops = DEFAULT_STOP_VIEW_TYPES
        .iter()
        .map(|view_type| view_type.display_name().to_owned())
        .collect::<Vec<_>>();
    let top_width = text_width(ui, &top, theme::chip_mono());
    let views_width = search_order_chips_width(ui, Some(OWN_VIEW), &views, false, false);
    let stops_width = ordered_chips_width(ui, &stops, false, false, false);
    let unresolved = UNRESOLVED_CHOICES[0].1;
    vec![
        Fact::new("Top cell", top_width, move |ui| {
            value(ui, &top, true, false);
            None
        }),
        Fact::new("DUT", text_width(ui, NOT_SET, theme::field_sans()), |ui| {
            value(ui, NOT_SET, false, true);
            None
        }),
        Fact::new("View list", views_width, move |ui| {
            search_order_chips(
                ui,
                "default-view-list",
                "View list",
                "View",
                Some(OWN_VIEW),
                &views,
                &[],
                false,
            );
            None
        }),
        Fact::new("Stop list", stops_width, move |ui| {
            ordered_chips(
                ui,
                "default-stop-list",
                "Stop list",
                "View",
                &stops,
                &[],
                false,
            );
            None
        }),
        Fact::new(
            UNRESOLVED_LABEL,
            text_width(ui, unresolved, theme::field_sans()),
            move |ui| {
                value(ui, unresolved, false, false);
                None
            },
        ),
    ]
}

/// A configuration's global bindings, each edited in its place.
fn configuration_facts<'a>(
    ui: &Ui,
    definition: &'a ConfigurationSetDefinition,
    resolution: &'a ConfigurationResolution,
    write_allowed: bool,
) -> Vec<Fact<'a>> {
    let tables = &resolution.tables;
    let views_width = search_order_chips_width(
        ui,
        None,
        &definition.executable_view_policy,
        !tables.addable_views.is_empty(),
        write_allowed,
    );
    let stops_width = ordered_chips_width(
        ui,
        &definition.stop_views,
        !tables.addable_stops.is_empty(),
        write_allowed,
        false,
    )
    .max(text_width(ui, "None", theme::field_sans()));
    let top_width = compact_select_mono_width(ui, &tables.top_cell_labels).max(
        compact_select_mono_width(ui, &[definition.root.display_path()]),
    );
    let dut = if definition.dut_path.is_empty() {
        NOT_SET.to_owned()
    } else {
        definition.dut_path.clone()
    };
    let dut_width = compact_select_mono_width(ui, &tables.dut_choices)
        .max(compact_select_mono_width(ui, std::slice::from_ref(&dut)));
    // The two selects stand one over the other in a column: one width.
    let top_width = top_width.max(dut_width);
    let dut_width = top_width;
    let unresolved_labels = UNRESOLVED_CHOICES
        .iter()
        .map(|(_, label)| (*label).to_owned())
        .collect::<Vec<_>>();
    let unresolved_width = select_width(ui, &unresolved_labels);
    vec![
        Fact::new("Top cell", top_width, move |ui| {
            let choices = &tables.top_cell_choices;
            ui.add_enabled_ui(write_allowed, |ui| {
                compact_select_mono_with_response(
                    ui,
                    "configuration-top-cell",
                    "Top cell",
                    &definition.root.display_path(),
                    &tables.top_cell_labels,
                    top_width,
                )
                .picked
                .filter(|index| choices[*index] != definition.root)
                .map(|index| GridEdit::TopCell(choices[index].clone()))
            })
            .inner
        }),
        Fact::new("DUT", dut_width, move |ui| {
            let choices = &tables.dut_choices;
            ui.add_enabled_ui(write_allowed, |ui| {
                compact_select_mono_with_response_muted(
                    ui,
                    "configuration-dut-instance",
                    "DUT instance",
                    &dut,
                    choices,
                    dut_width,
                    definition.dut_path.is_empty(),
                )
                .picked
                .filter(|index| choices[*index] != definition.dut_path)
                .map(|index| GridEdit::Dut(choices[index].clone()))
            })
            .inner
        }),
        Fact::new("View list", views_width, move |ui| {
            search_order_chips(
                ui,
                "configuration-view-list",
                "View list",
                "View",
                None,
                &definition.executable_view_policy,
                &tables.addable_views,
                write_allowed,
            )
            .map(GridEdit::Views)
        }),
        Fact::new("Stop list", stops_width, move |ui| {
            // An empty list with nothing to add reads as empty, not blank.
            if definition.stop_views.is_empty()
                && (tables.addable_stops.is_empty() || !write_allowed)
            {
                value(ui, "None", false, true);
                return None;
            }
            // Only a view the list searches can stop it.
            ordered_chips(
                ui,
                "configuration-stop-list",
                "Stop list",
                "View",
                &definition.stop_views,
                &tables.addable_stops,
                write_allowed,
            )
            .map(GridEdit::Stops)
        }),
        Fact::new(UNRESOLVED_LABEL, unresolved_width, move |ui| {
            let current = UNRESOLVED_CHOICES
                .iter()
                .find(|(policy, _)| *policy == definition.unresolved_policy)
                .map_or(UNRESOLVED_CHOICES[0].1, |(_, label)| label);
            ui.add_enabled_ui(write_allowed, |ui| {
                compact_select_with_response(
                    ui,
                    "configuration-unresolved-cells",
                    UNRESOLVED_LABEL,
                    current,
                    &unresolved_labels,
                    unresolved_width,
                )
                .picked
                .filter(|index| UNRESOLVED_CHOICES[*index].0 != definition.unresolved_policy)
                .map(|index| GridEdit::Unresolved(UNRESOLVED_CHOICES[index].0))
            })
            .inner
        }),
    ]
}

/// What stops the edited configuration from binding the design, said once
/// under the grid with what to do about it.
fn problems(
    ui: &mut Ui,
    resolution: &ConfigurationResolution,
    definition: Option<&ConfigurationSetDefinition>,
) {
    let mut lines = Vec::new();
    match &resolution.hierarchy {
        Err(error) => lines.push(format!("The design does not resolve: {error}")),
        Ok(_) => {
            if let Some(definition) = definition
                && !resolution.tables.dut_in_design
            {
                lines.push(format!(
                    "DUT instance {} is not in {}. Pick one of its instances.",
                    definition.dut_path,
                    definition.root.display_path()
                ));
            }
        }
    }
    if lines.is_empty() {
        return;
    }
    egui::Frame::new()
        .inner_margin(Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            for line in lines {
                problem_mark_line(ui, Problem::Failure, &line);
            }
        });
}
