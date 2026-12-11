//! The page's verbs: on Simulate's bar and on a row's right-click menu, both
//! acting on the selected rows, and the stimuli the Driven by select and
//! Assign stimulus… offer.
//!
//! Every verb reaches its instance at any depth: Show in schematic opens the
//! sheet it is drawn in first. Assign stimulus… acts on the selected sources
//! drawn on the testbench, all of them as one step of the test's Undo, and
//! the status line names the selected sources drawn inside a cell, which it
//! leaves as drawn. Open in Stimulus Library is offered while the selected
//! sources are driven by exactly one stimulus.

use egui::Ui;

use crate::simulation::placed_sources::{Following, PlacedRfPort, PlacedSource, TestDrive};
use crate::state::InstancePath;
use crate::state::stimulus_library::definition::{StimulusId, StimulusKind};
use crate::ui::widgets::{bar_actions, bar_button};
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::OpenStimulusDefinition;
use crate::workbench::simulate::SimulateFeature;

use super::{AS_DRAWN, TABLE_ID, instance_at, open_test};

/// One verb the page offers on the selected rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Verb {
    /// Show the drawing with the lead row's instance selected and centred,
    /// as a double-click on the row does.
    Show,
    /// Offer the stimuli the selected sources can take, and make the test
    /// drive each of them that it can choose for with the one chosen.
    Assign,
    /// Show the one stimulus the selected sources are driven by in the
    /// Stimulus Library.
    Open,
}

impl Verb {
    const ALL: [Self; 3] = [Self::Show, Self::Assign, Self::Open];

    /// The verb in the words the bar and the menu show.
    ///
    /// Named `row_label` rather than `label` because the studio's font guard
    /// scans this tree for `.label(` with an argument and flags every hit that
    /// names no font: a getter that hands back a word is not a call that paints
    /// one, and the guard is worth more than the shorter name.
    pub(in super::super) const fn row_label(self) -> &'static str {
        match self {
            Self::Show => "Show in schematic",
            Self::Assign => "Assign stimulus\u{2026}",
            Self::Open => "Open in Stimulus Library",
        }
    }
}

/// What the selected rows offer each verb, or why they do not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Offer {
    /// The lead row's instance: the occurrence it is reached through, and
    /// its id there.
    pub show: Result<(Option<InstancePath>, u64), String>,
    /// The selected sources a test can drive, by component, and the quantity
    /// they share.
    pub assign: Result<(Vec<u64>, StimulusKind), String>,
    /// What the status line says Assign left as drawn: the selected sources
    /// drawn inside a cell, which a test chooses nothing for. `None` when
    /// every selected source takes the stimulus.
    pub left_as_drawn: Option<String>,
    /// What the Assign stimulus menu says before the choice: the selected
    /// sources drawn inside a cell keep their drawing. `None` when every
    /// selected source takes the stimulus.
    pub keeps_drawing: Option<String>,
    /// The one stimulus the selected sources are driven by, by name.
    pub open: Result<String, String>,
}

impl Offer {
    /// What `rows`, the selected rows of `sources` then `ports` with the lead
    /// first, offer in a test whose testbench is the cell `testbench`.
    pub(super) fn of(
        testbench: &str,
        sources: &[PlacedSource],
        ports: &[PlacedRfPort],
        rows: &[usize],
    ) -> Self {
        let lead = rows.first().copied();
        let show = lead
            .and_then(|row| instance_at(sources, ports, row))
            .map(|(occurrence, id)| (occurrence.cloned(), id))
            .ok_or_else(|| "Select a source first.".to_owned());
        let selected = rows
            .iter()
            .filter_map(|row| sources.get(*row))
            .collect::<Vec<_>>();
        let open = one_stimulus(&selected, lead.is_some());
        let (assignable, in_cells): (Vec<_>, Vec<_>) = selected
            .iter()
            .copied()
            .partition(|source| source.on_testbench());
        let partial = !assignable.is_empty() && !in_cells.is_empty();
        let left_as_drawn = partial.then(|| left_as_drawn(&in_cells, testbench));
        let keeps_drawing = partial.then(|| keeps_drawing(&in_cells, testbench));
        let assign = if assignable.is_empty() {
            Err(if lead.is_none() {
                "Select a source first.".to_owned()
            } else {
                format!(
                    "A test chooses stimuli only for the sources drawn on {testbench}. Select \
                     one."
                )
            })
        } else if assignable
            .iter()
            .any(|source| source.is_voltage != assignable[0].is_voltage)
        {
            Err("Select voltage sources or current sources, not both.".to_owned())
        } else {
            Ok((
                assignable
                    .iter()
                    .map(|source| source.component_id)
                    .collect(),
                if assignable[0].is_voltage {
                    StimulusKind::Voltage
                } else {
                    StimulusKind::Current
                },
            ))
        };
        Self {
            show,
            assign,
            left_as_drawn,
            keeps_drawing,
            open,
        }
    }

    /// Why `verb` is not offered, `None` when it is.
    fn refusal(&self, verb: Verb) -> Option<&str> {
        match verb {
            Verb::Show => self.show.as_ref().err(),
            Verb::Assign => self.assign.as_ref().err(),
            Verb::Open => self.open.as_ref().err(),
        }
        .map(String::as_str)
    }
}

/// The stimulus a source is driven by in the open test: the one the test
/// chose, or, where the test drives it as drawn, the one its drawing follows.
fn driven_by(source: &PlacedSource) -> Option<(StimulusId, &str)> {
    match (&source.test, &source.follows) {
        (TestDrive::Chosen(chosen), _) => Some((chosen.id, chosen.name.as_str())),
        (TestDrive::AsDrawn | TestDrive::OtherQuantity(_), Following::Stimulus { id, name }) => {
            Some((*id, name.as_str()))
        }
        _ => None,
    }
}

/// The one stimulus the `selected` sources are driven by, by name, or why
/// there is not exactly one. `any_row` says whether anything is selected, so
/// a selection of ports alone is told apart from none.
///
/// One rule, whichever row leads: a selection whose sources are all driven by
/// one stimulus opens it, the sources driven as drawn among them included.
fn one_stimulus(selected: &[&PlacedSource], any_row: bool) -> Result<String, String> {
    let mut driving: Vec<(StimulusId, &str)> = Vec::new();
    for stimulus in selected.iter().filter_map(|source| driven_by(source)) {
        if !driving.iter().any(|(id, _)| *id == stimulus.0) {
            driving.push(stimulus);
        }
    }
    match driving.as_slice() {
        [(_, name)] => Ok((*name).to_owned()),
        [] => Err(match selected {
            [] if any_row => "An RF port follows no stimulus.".to_owned(),
            [] => "Select a source first.".to_owned(),
            // What stands in the way is what this source is: a choice of
            // the test's that cannot drive it, or a drawing that follows
            // nothing the project holds.
            [source] => match (&source.test, &source.follows) {
                (TestDrive::Missing(name), _) => {
                    format!("This test chose {name}, which the project no longer has.")
                }
                (_, Following::Missing) => format!(
                    "{} follows a stimulus the project no longer has.",
                    source.reference
                ),
                (TestDrive::OtherQuantity(name), _) => format!(
                    "This test chose {name}, a stimulus of the other quantity, and {} has values \
                     of its own.",
                    source.reference
                ),
                _ => format!(
                    "{} has values of its own and follows no stimulus.",
                    source.reference
                ),
            },
            _ => "None of the selected sources is driven by a stimulus.".to_owned(),
        }),
        several => Err(format!(
            "The selected sources are driven by {} stimuli, {}. Select the sources of one.",
            several.len(),
            listed(&several.iter().map(|(_, name)| *name).collect::<Vec<_>>())
        )),
    }
}

/// What Assign says it left as drawn, `in_cells` being the selected sources
/// drawn inside a cell.
///
/// The paths and the reason lead, so a status line too narrow for the whole
/// sentence still says which sources and why.
fn left_as_drawn(in_cells: &[&PlacedSource], testbench: &str) -> String {
    let paths = in_cells
        .iter()
        .map(|source| format!("{}/{}", source.occurrence_label(), source.reference))
        .collect::<Vec<_>>();
    let paths = paths.iter().map(String::as_str).collect::<Vec<_>>();
    let why = format!("a test chooses stimuli only for the sources drawn on {testbench}");
    match paths.as_slice() {
        [path] => format!("{path} was left as drawn: {why}."),
        _ => format!(
            "{} sources were left as drawn, {}: {why}.",
            paths.len(),
            listed(&paths)
        ),
    }
}

/// What the Assign stimulus menu says before the choice, `in_cells` being
/// the selected sources drawn inside a cell: they keep their drawing.
fn keeps_drawing(in_cells: &[&PlacedSource], testbench: &str) -> String {
    let paths = in_cells
        .iter()
        .map(|source| format!("{}/{}", source.occurrence_label(), source.reference))
        .collect::<Vec<_>>();
    let paths = paths.iter().map(String::as_str).collect::<Vec<_>>();
    let why = format!("a test chooses stimuli only for the sources drawn on {testbench}");
    match paths.as_slice() {
        [path] => format!("{path} keeps its drawing: {why}."),
        _ => format!(
            "{} sources keep their drawing, {}: {why}.",
            paths.len(),
            listed(&paths)
        ),
    }
}

/// `a, b and c`.
fn listed(names: &[&str]) -> String {
    match names.split_last() {
        None => String::new(),
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// What the selected rows of the page offer, read afresh.
fn selection_offer(cx: &Cx<'_, SimulateFeature>) -> (Offer, Vec<usize>) {
    let (sources, ports) = super::super::pages::design_excitations(cx.model);
    let rows = cx
        .state
        .stimuli
        .selected_rows(open_test(cx.model), sources.len() + ports.len());
    (
        Offer::of(&testbench(cx.model), &sources, &ports, &rows),
        rows,
    )
}

/// The cell the open test's testbench is.
fn testbench(model: &Model) -> String {
    model.plan_root_reference().cell
}

/// The page's verbs on Simulate's bar, acting on the selected rows, in the
/// order the row menu lists them: each greyed, with why, while the
/// selection does not offer it. A window too narrow for all of them folds
/// the last into the bar's More menu rather than cutting one. Returns the
/// verb pressed, and where under it a list it opens hangs.
pub(in super::super) fn bar(
    ui: &mut Ui,
    cx: &Cx<'_, SimulateFeature>,
) -> Option<(Verb, egui::Pos2)> {
    let (offer, _) = selection_offer(cx);
    let mut taken = None;
    bar_actions(ui, "stimuli verbs", &Verb::ALL, |ui, verb, place| {
        let response = bar_button(ui, place, verb.row_label(), offer.refusal(verb));
        if response.clicked() {
            taken = Some((verb, response.rect.left_bottom()));
        }
    });
    taken
}

/// Act on the selected rows with the verb the bar pressed.
pub(in super::super) fn hold_presses(
    cx: &mut Cx<'_, SimulateFeature>,
    pressed: Option<(Verb, egui::Pos2)>,
) {
    if let Some((verb, at)) = pressed {
        let (offer, _) = selection_offer(cx);
        take(cx, &offer, verb, at);
    }
}

/// Act with `verb` on what `offer` holds; a list `verb` opens hangs from
/// `at`.
fn take(cx: &mut Cx<'_, SimulateFeature>, offer: &Offer, verb: Verb, at: egui::Pos2) {
    match verb {
        Verb::Show => {
            if let Ok((occurrence, component_id)) = &offer.show {
                show_in_schematic(cx, occurrence.as_ref(), *component_id);
            }
        }
        Verb::Assign => {
            if offer.assign.is_ok() {
                cx.state.stimuli.assign = Some(at);
            }
        }
        Verb::Open => {
            if let Ok(name) = &offer.open {
                cx.wb.outbox.push(OpenStimulusDefinition(name.clone()));
            }
        }
    }
}

/// The menu a right-click opened on a row, acting on the selection the
/// press left, and the verb taken from it acted on. A port's row offers
/// only to show the port.
pub(super) fn row_menu(
    ui: &Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    sources: &[PlacedSource],
    ports: &[PlacedRfPort],
) {
    let Some((row, at)) = cx.state.stimuli.menu else {
        return;
    };
    let count = sources.len() + ports.len();
    if row >= count {
        cx.state.stimuli.menu = None;
        return;
    }
    let mut rows = cx.state.stimuli.selected_rows(open_test(cx.model), count);
    if let Some(at) = rows.iter().position(|selected| *selected == row) {
        rows.swap(0, at);
    } else {
        rows = vec![row];
    }
    let offer = Offer::of(&testbench(cx.model), sources, ports, &rows);
    let offered = if row < sources.len() {
        Verb::ALL.to_vec()
    } else {
        vec![Verb::Show]
    };
    let menu_id = egui::Id::new((TABLE_ID, "menu"));
    let mut open = true;
    let mut taken = None;
    crate::ui::widgets::menu_popup_at(
        menu_id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(at),
        egui::LayerId::new(egui::Order::Foreground, menu_id),
    )
    .open_bool(&mut open)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        for verb in &offered {
            let refusal = offer.refusal(*verb);
            let response = ui.add_enabled(refusal.is_none(), egui::Button::new(verb.row_label()));
            let response = match refusal {
                Some(why) => response.on_disabled_hover_text(why),
                None => response,
            };
            if response.clicked() {
                taken = Some(*verb);
            }
        }
    });
    if !open || taken.is_some() {
        cx.state.stimuli.menu = None;
    }
    if let Some(verb) = taken {
        take(cx, &offer, verb, at);
    }
}

/// The Driven by select of one row: As drawn, then the stimuli of the
/// source's quantity.
pub(super) fn driven_select(ui: &Ui, cx: &mut Cx<'_, SimulateFeature>, sources: &[PlacedSource]) {
    let Some((row, at)) = cx.state.stimuli.select else {
        return;
    };
    let Some(source) = sources.get(row).filter(|source| source.on_testbench()) else {
        cx.state.stimuli.select = None;
        return;
    };
    let quantity = if source.is_voltage {
        StimulusKind::Voltage
    } else {
        StimulusKind::Current
    };
    let current = match &source.test {
        TestDrive::AsDrawn => Some(None),
        TestDrive::Chosen(chosen) => Some(Some(chosen.id)),
        TestDrive::Missing(_) | TestDrive::OtherQuantity(_) => None,
    };
    let id = egui::Id::new((TABLE_ID, "driven by"));
    let (open, chosen) = stimulus_list(ui, cx.model, id, at, quantity, current, None);
    if !open || chosen.is_some() {
        cx.state.stimuli.select = None;
    }
    if let Some(choice) = chosen
        && Some(choice) != current
    {
        assign(cx, &[source.component_id], choice);
    }
}

/// The stimuli Assign stimulus… offers the selected sources, and the one
/// chosen made what the test drives each of them with.
pub(super) fn assign_menu(
    ui: &Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    sources: &[PlacedSource],
    ports: &[PlacedRfPort],
) {
    let Some(at) = cx.state.stimuli.assign else {
        return;
    };
    let rows = cx
        .state
        .stimuli
        .selected_rows(open_test(cx.model), sources.len() + ports.len());
    let offer = Offer::of(&testbench(cx.model), sources, ports, &rows);
    let Ok((components, quantity)) = offer.assign else {
        cx.state.stimuli.assign = None;
        return;
    };
    // The entry every selected source already has is marked.
    let drives = sources
        .iter()
        .filter(|source| components.contains(&source.component_id) && source.on_testbench())
        .map(|source| match &source.test {
            TestDrive::AsDrawn => Some(None),
            TestDrive::Chosen(chosen) => Some(Some(chosen.id)),
            TestDrive::Missing(_) | TestDrive::OtherQuantity(_) => None,
        })
        .collect::<Vec<_>>();
    let shared = drives
        .first()
        .copied()
        .flatten()
        .filter(|first| drives.iter().all(|drive| *drive == Some(*first)));
    let id = egui::Id::new((TABLE_ID, "assign"));
    let (open, chosen) = stimulus_list(
        ui,
        cx.model,
        id,
        at,
        quantity,
        shared,
        offer.keeps_drawing.as_deref(),
    );
    if !open || chosen.is_some() {
        cx.state.stimuli.assign = None;
    }
    // A source drawn inside a cell among the selection keeps its drawing, and
    // the status line says which and why rather than leaving the reader to
    // find the rows the stimulus did not reach.
    if let Some(choice) = chosen
        && Some(choice) != shared
        && assign(cx, &components, choice)
        && choice.is_some()
        && let Some(left) = offer.left_as_drawn
    {
        cx.wb.prompt(left);
    }
}

/// A list of As drawn and the project's stimuli of `quantity`, `current`
/// marked, hung from `at`, under `note`, greyed, where there is one: what
/// the choice will not reach. Returns whether it is still open, and the
/// entry chosen: `None` inside for As drawn.
fn stimulus_list(
    ui: &Ui,
    model: &Model,
    id: egui::Id,
    at: egui::Pos2,
    quantity: StimulusKind,
    current: Option<Option<StimulusId>>,
    note: Option<&str>,
) -> (bool, Option<Option<StimulusId>>) {
    let stimuli = model
        .workspace
        .content
        .stimulus_library
        .definitions()
        .iter()
        .filter(|definition| definition.kind() == quantity)
        .map(|definition| (definition.id(), definition.name().to_owned()))
        .collect::<Vec<_>>();
    let mut open = true;
    let mut chosen = None;
    crate::ui::widgets::menu_popup_at(
        id,
        ui.ctx().clone(),
        egui::PopupAnchor::Position(at),
        egui::LayerId::new(egui::Order::Foreground, id),
    )
    .open_bool(&mut open)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(|ui| {
        if let Some(note) = note {
            ui.scope(|ui| {
                // As wide as a greyed row's reason beside a menu wraps.
                ui.set_max_width(ui.spacing().tooltip_width);
                ui.add_enabled(false, egui::Label::new(note).wrap());
            });
            ui.separator();
        }
        if ui
            .selectable_label(current == Some(None), AS_DRAWN)
            .on_hover_text("The source's own drawing drives it.")
            .clicked()
        {
            chosen = Some(None);
        }
        if !stimuli.is_empty() {
            ui.separator();
        }
        for (stimulus, name) in &stimuli {
            if ui
                .selectable_label(current == Some(Some(*stimulus)), name)
                .clicked()
            {
                chosen = Some(Some(*stimulus));
            }
        }
    });
    (open, chosen)
}

/// Make the open test drive `components` with `choice`, or as drawn, as one
/// step of its Undo; a refusal says what to change on the status line.
/// Returns whether the test took it.
fn assign(
    cx: &mut Cx<'_, SimulateFeature>,
    components: &[u64],
    choice: Option<StimulusId>,
) -> bool {
    match cx.model.assign_test_stimulus(components, choice) {
        Ok(_) => {
            crate::workbench::simulate::invalidate_preflight(cx);
            true
        }
        Err(refusal) => {
            cx.wb.prompt(refusal);
            false
        }
    }
}

/// Select the instance and centre the drawing on it, then show the drawing.
///
/// The transaction itself is
/// [`rspice_app_workbench::workbench::app::reveal::placed_instance_in`], which
/// every list that names an instance elsewhere comes through, and which opens
/// the occurrence the instance is drawn in first.
pub(super) fn show_in_schematic(
    cx: &mut Cx<'_, SimulateFeature>,
    occurrence: Option<&InstancePath>,
    component_id: u64,
) {
    rspice_app_workbench::workbench::app::reveal::placed_instance_in(
        cx.model,
        cx.wb,
        occurrence,
        component_id,
    );
}
