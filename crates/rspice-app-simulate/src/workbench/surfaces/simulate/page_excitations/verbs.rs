//! The page's verbs: on Simulate's bar and on a row's right-click menu, both
//! acting on the selected rows, and the stimuli the Driven by select and
//! Assign stimulus… offer.
//!
//! Every verb reaches its instance at any depth: Show in schematic opens the
//! sheet it is drawn in first. Assign stimulus… acts on the selected sources
//! drawn on the testbench, all of them as one step of the test's Undo.

use egui::Ui;

use crate::simulation::placed_sources::{Following, PlacedRfPort, PlacedSource, TestDrive};
use crate::state::InstancePath;
use crate::state::stimulus_library::definition::{StimulusId, StimulusKind};
use crate::ui::widgets::Button;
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
    /// drive them all with the one chosen.
    Assign,
    /// Show the stimulus the lead row is driven by in the Stimulus Library.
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
    /// The stimulus that drives the lead row, by name.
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
        let lead_source = lead.and_then(|row| sources.get(row));
        let open = match lead_source {
            None if lead.is_some() => Err("An RF port follows no stimulus.".to_owned()),
            None => Err("Select a source first.".to_owned()),
            Some(source) => match (&source.test, &source.follows) {
                (TestDrive::Chosen(chosen), _) => Ok(chosen.name.clone()),
                (TestDrive::Missing(name), _) => Err(format!(
                    "This test chose {name}, which the project no longer has."
                )),
                (
                    TestDrive::AsDrawn | TestDrive::OtherQuantity(_),
                    Following::Stimulus { name, .. },
                ) => Ok(name.clone()),
                _ => Err(format!(
                    "{} is driven as drawn, by no stimulus.",
                    source.reference
                )),
            },
        };
        let assignable = rows
            .iter()
            .filter_map(|row| sources.get(*row))
            .filter(|source| source.on_testbench())
            .collect::<Vec<_>>();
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
        Self { show, assign, open }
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
/// selection does not offer it. Returns the verb pressed, and where under
/// its button a list it opens hangs.
pub(in super::super) fn bar(
    ui: &mut Ui,
    cx: &Cx<'_, SimulateFeature>,
) -> Option<(Verb, egui::Pos2)> {
    let (offer, _) = selection_offer(cx);
    let mut taken = None;
    for verb in Verb::ALL {
        let response = ui
            .push_id(("stimuli verb", verb.row_label()), |ui| {
                Button::new(verb.row_label())
                    .unavailable(offer.refusal(verb))
                    .show(ui)
            })
            .inner;
        if response.clicked() {
            taken = Some((verb, response.rect.left_bottom()));
        }
    }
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
    let (open, chosen) = stimulus_list(ui, cx.model, id, at, quantity, current);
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
    let Ok((components, quantity)) = Offer::of(&testbench(cx.model), sources, ports, &rows).assign
    else {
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
    let (open, chosen) = stimulus_list(ui, cx.model, id, at, quantity, shared);
    if !open || chosen.is_some() {
        cx.state.stimuli.assign = None;
    }
    if let Some(choice) = chosen
        && Some(choice) != shared
    {
        assign(cx, &components, choice);
    }
}

/// A list of As drawn and the project's stimuli of `quantity`, `current`
/// marked, hung from `at`. Returns whether it is still open, and the entry
/// chosen: `None` inside for As drawn.
fn stimulus_list(
    ui: &Ui,
    model: &Model,
    id: egui::Id,
    at: egui::Pos2,
    quantity: StimulusKind,
    current: Option<Option<StimulusId>>,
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
fn assign(cx: &mut Cx<'_, SimulateFeature>, components: &[u64], choice: Option<StimulusId>) {
    match cx.model.assign_test_stimulus(components, choice) {
        Ok(_) => crate::workbench::simulate::invalidate_preflight(cx),
        Err(refusal) => cx.wb.prompt(refusal),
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
