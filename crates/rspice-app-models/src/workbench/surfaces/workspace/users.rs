//! Who uses the part in hand: the Used by fact, where each user is a link
//! that goes to it, the list of them all where they do not fit the fact's
//! line, and Replace with…, which gives every one of them another model.

use egui::{Response, Ui};

use crate::state::ComponentType;
use crate::state::model_library::one_model_can_fit;
use crate::ui::widgets::table::{Cell, Column, DataTable};
use crate::ui::widgets::{AnchoredPanel, Button};
use crate::workbench::app_state::Model;
use crate::workbench::design_system::{
    FACT_MARK_ROOM, Fact, LinkRun, LinksFact, fact_label_width, fact_row_links_on, fact_rows_on,
};
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::ReplaceModel;
use crate::workbench::models::ModelsFeature;
use rspice_schematic_editor::primitive_name;

use super::catalog::{PartRow, PartUser, by_drawing};

/// The fact that says who uses the part.
const USED_BY: &str = "Used by";
/// The command that gives every user of the part another model.
pub(super) const REPLACE_WITH: &str = "Replace with\u{2026}";
/// How wide the list of every user is: a component's name and the cell view
/// it is drawn in.
const LIST_WIDTH: f32 = 380.0;

/// The facts about `part`: `before`, who uses it, then `after`, on one label
/// column.
pub(super) fn facts(
    ui: &mut Ui,
    cx: &mut Cx<'_, ModelsFeature>,
    part: &PartRow,
    before: &[Fact<'_>],
    after: &[Fact<'_>],
) {
    let others = || before.iter().chain(after);
    let marked = others().any(|fact| fact.problem.is_some());
    let labels = others().map(|fact| fact.label).chain([USED_BY]);
    let label_width = fact_label_width(ui, labels) + if marked { FACT_MARK_ROOM } else { 0.0 };
    let _ = fact_rows_on(ui, before, label_width);
    used_by(ui, cx, part, label_width);
    let _ = fact_rows_on(ui, after, label_width);
}

/// The Used by fact, on one line however many users there are.
fn used_by(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>, part: &PartRow, label_width: f32) {
    let users = part.used_by.as_slice();
    if users.is_empty() {
        let nothing = [Fact::new(USED_BY, "Nothing in this design")];
        let _ = fact_rows_on(ui, &nothing, label_width);
        return;
    }
    let drawings = by_drawing(users)
        .map(|group| {
            let called = group[0].drawn_in.called.as_ref();
            let after = called.map_or_else(String::new, |called| format!(" in {called}"));
            (group.len(), after)
        })
        .collect::<Vec<_>>();
    let runs = drawings
        .iter()
        .map(|(count, after)| LinkRun {
            count: *count,
            after,
        })
        .collect::<Vec<_>>();
    let replaceable = replaceable(cx.model, users);
    let offered = matches!(replaceable, Some(Ok(())));
    let links = fact_row_links_on(
        ui,
        LinksFact {
            label: USED_BY,
            runs: &runs,
            rest_action: "List every part that uses it",
            end: replaceable
                .map(|able| Button::new(REPLACE_WITH).compact().unavailable(able.err())),
        },
        label_width,
        |index| users[index].name.as_str(),
        |index| going_to(&users[index]),
        |hidden, shown| match (hidden, shown) {
            (1, 0) => "1 part".to_owned(),
            (_, 0) => format!("{hidden} parts"),
            _ => format!("and {hidden} more"),
        },
    );
    let listed = links.rest.and_then(|rest| list(ui, cx, users, &rest));
    if let Some(index) = links.followed.or(listed) {
        go_to(cx, &users[index]);
    }
    if let Some(button) = links.end {
        let button = if offered {
            button.on_hover_text("Give every part that uses it another model.")
        } else {
            button
        };
        if offered && button.clicked() {
            cx.wb.outbox.push(ReplaceModel {
                users: users.to_vec(),
            });
        }
    }
}

/// Every one of `users` in words, as the Used by fact lists them:
/// "M1, M2 · M3 in amp".
pub(super) fn listed(users: &[PartUser]) -> String {
    by_drawing(users)
        .map(|group| {
            let names = group.iter().map(|user| user.name.as_str());
            let names = names.collect::<Vec<_>>().join(", ");
            match &group[0].drawn_in.called {
                Some(called) => format!("{names} in {called}"),
                None => names,
            }
        })
        .collect::<Vec<_>>()
        .join("  \u{b7}  ")
}

/// What following a user's name does, for its hover.
fn going_to(user: &PartUser) -> String {
    match &user.drawn_in.called {
        Some(called) => format!("Open {called} and show {} there", user.name),
        None => format!("Show {} on the schematic", user.name),
    }
}

/// Show `user` where it is drawn, selected and centred.
fn go_to(cx: &mut Cx<'_, ModelsFeature>, user: &PartUser) {
    rspice_app_workbench::workbench::app::reveal::component_drawn_in(
        cx.model,
        cx.wb,
        &user.drawn_in.cell_view,
        user.id,
        &user.name,
    );
}

/// Every user and the cell view it is drawn in, in a list opened from
/// `anchor`. The one the reader picked, by a click or by Enter.
fn list(
    ui: &Ui,
    cx: &mut Cx<'_, ModelsFeature>,
    users: &[PartUser],
    anchor: &Response,
) -> Option<usize> {
    let ctx = ui.ctx();
    let panel = AnchoredPanel::new("workbench.models.users", LIST_WIDTH);
    let opening = anchor.clicked() && !panel.is_open(ctx);
    let state = &mut cx.state.workspace.users;
    if opening {
        *state = Default::default();
        state.select(0, None);
    }
    let columns = [
        Column::name("Part", 110.0),
        Column::reading("Drawn in", 160.0),
    ];
    // The list scrolls itself, inside the room the panel has under its row.
    let room = ctx.content_rect().bottom() - anchor.rect.bottom() - 2.0 * crate::ui::tokens::SP_4;
    let standing = panel.is_open(ctx);
    let picked = panel
        .show(
            ui,
            anchor,
            |_| (),
            |ui| {
                let response = DataTable::new("workbench.models.users", &columns, users.len())
                    .state(state)
                    .standard_rows()
                    .focus(opening)
                    .max_height(room)
                    .show(ui, |row| {
                        let user = &users[row];
                        vec![
                            Cell::code(&user.name),
                            Cell::text(user.drawn_in.cell_view.display_path()).secondary(),
                        ]
                    });
                response.activate.or(response.clicked)
            },
            |_| (),
        )
        .and_then(|((), picked, ())| picked);
    let left = standing && ctx.input(|input| input.key_pressed(egui::Key::Escape));
    if left {
        anchor.request_focus();
    }
    if left || picked.is_some() {
        egui::Popup::close_id(ctx, panel.id());
    }
    picked
}

/// Whether every one of `users` can be given another model: `None` where one
/// of them names none, as a placed subcircuit runs what its symbol was made
/// for, and why not where they can, but not now.
pub(super) fn replaceable(model: &Model, users: &[PartUser]) -> Option<Result<(), String>> {
    if users.is_empty() || !users.iter().all(PartUser::takes_a_model) {
        return None;
    }
    let mut kinds: Vec<ComponentType> = Vec::new();
    for user in users {
        if !kinds.contains(&user.kind) {
            kinds.push(user.kind);
        }
    }
    let apart = kinds
        .iter()
        .enumerate()
        .flat_map(|(place, left)| kinds[place + 1..].iter().map(move |right| (*left, *right)))
        .find(|(left, right)| !one_model_can_fit(&[*left, *right]));
    if let Some((left, right)) = apart {
        return Some(Err(format!(
            "The parts are of different kinds, {} and {}, so no one model fits them all. Click \
             a name to open that part and give it a model of its own.",
            primitive_name(left),
            primitive_name(right)
        )));
    }
    let refusal = by_drawing(users)
        .find_map(|group| model.drawing_edit_refusal(&group[0].drawn_in.cell_view));
    Some(match refusal {
        Some(refusal) => Err(refusal),
        None => Ok(()),
    })
}
