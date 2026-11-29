//! The transient form: the window the run walks, and whether it starts from
//! the deck's initial conditions rather than the operating point.
//!
//! Max step is the one row with two spellings. `auto` is a word rather than a
//! time, so it is edited as text and only a stated bound is normalized as a
//! quantity: a field that rewrote `auto` into a number would be answering a
//! question the reader deliberately left to the solver.

use egui::Ui;

use crate::quantity::QuantityInputKind;
use crate::workbench::app_state::TranSetup;

use super::{
    QuantityPresentationPolicy, UiNumberLocale, input_row, quantity_input_row, switch_row,
};

/// Render the transient fields.
pub(super) fn fields(
    ui: &mut Ui,
    setup: &mut TranSetup,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    quantity_input_row(
        ui,
        "Stop time",
        &mut setup.stop,
        QuantityInputKind::Time,
        policy,
        locale,
    );
    quantity_input_row(
        ui,
        "Step time",
        &mut setup.step,
        QuantityInputKind::Time,
        policy,
        locale,
    );
    quantity_input_row(
        ui,
        "Start time",
        &mut setup.start,
        QuantityInputKind::Time,
        policy,
        locale,
    );
    if !setup.max_step.eq_ignore_ascii_case("auto") {
        quantity_input_row(
            ui,
            "Max step",
            &mut setup.max_step,
            QuantityInputKind::Time,
            policy,
            locale,
        );
    } else {
        input_row(ui, "Max step", &mut setup.max_step);
    }
    switch_row(ui, "Use initial conditions", &mut setup.uic);
    let mut capture = setup
        .checkpoint
        .as_ref()
        .is_some_and(|draft| draft.interval.is_some());
    if switch_row(ui, "Retain checkpoints", &mut capture) {
        if capture {
            setup
                .checkpoint
                .get_or_insert_with(Default::default)
                .interval = Some("10u".into());
        } else if let Some(draft) = &mut setup.checkpoint {
            draft.interval = None;
        }
    }
    if let Some(interval) = setup
        .checkpoint
        .as_mut()
        .and_then(|draft| draft.interval.as_mut())
    {
        quantity_input_row(
            ui,
            "Checkpoint interval",
            interval,
            QuantityInputKind::Time,
            policy,
            locale,
        );
    }
}

/// What the Resume from row says, on its hover, while there is nothing to
/// resume from.
const NO_CHECKPOINTS: &str =
    "No checkpoints yet. Turn on Retain checkpoints and run, or import a checkpoint file.";

/// The refusal a chosen checkpoint that has gone away earns.
const CHECKPOINT_GONE: &str = "A selected checkpoint is unavailable. Restore its run, import its file, or clear the selection.";
/// The Noise block, under its own header: off, or the band, seed and scale of
/// the device noise the run injects on this transient's own card.
///
/// Last of the transient's own rows, after the checkpoint it resumes from,
/// so the rows after its header are its own. What an empty or zero field
/// means is each field's hover, not a line on the form.
pub(in crate::workbench::surfaces::simulate) fn noise_block(
    ui: &mut Ui,
    setup: &mut TranSetup,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    super::sub_header_words(ui, "Noise", if setup.noise.enabled { "On" } else { "Off" });
    switch_row(ui, "Transient noise", &mut setup.noise.enabled);
    if setup.noise.enabled {
        let noise = &mut setup.noise;
        quantity_input_row(
            ui,
            "Max frequency",
            &mut noise.fmax,
            QuantityInputKind::Frequency,
            policy,
            locale,
        );
        quantity_input_row(
            ui,
            "Min frequency",
            &mut noise.fmin,
            QuantityInputKind::Frequency,
            policy,
            locale,
        )
        .on_hover_text("Empty: one over the stop time");
        input_row(ui, "Seed", &mut noise.seed)
            .on_hover_text("Empty: the run's own seed. 0 is a seed like any other.");
        input_row(ui, "Scale", &mut noise.scale).on_hover_text("0 injects no noise");
    }
}

/// One checkpoint the transient can resume from: a run's retained one or an
/// imported one, as the Resume from panel lists it.
struct Checkpoint {
    /// Where it came from: the run and analysis, or the imported file.
    label: String,
    image: rspice_results::transient_checkpoint::TransientCheckpointEvidence,
    imported: bool,
}

/// The Resume from row: what the transient continues from, chosen in a panel
/// of the checkpoints there are, with Import beside it. A run set of several
/// points resumes each from its own checkpoint, so the panel ticks one or
/// more; ticking none starts fresh. The panel inspects the row it has
/// selected, and removes an imported copy.
///
/// Immutable image buffers are shared while rendering; compatibility is checked
/// during preparation after the actual circuit and Run Set point are known.
pub(in crate::workbench::surfaces::simulate) fn checkpoint_sources(
    ui: &mut Ui,
    setup: &mut TranSetup,
    simulation: &crate::state::SimulationState,
    selected: crate::product::AnalysisInstanceId,
) -> Option<crate::workbench::surfaces::simulate::transient_checkpoint_exchange::Action> {
    use crate::workbench::surfaces::simulate::transient_checkpoint_exchange::Action;
    let candidates = checkpoints(setup, simulation, selected);
    let resume = setup
        .checkpoint
        .as_ref()
        .map_or_else(Vec::new, |draft| draft.resume.clone());
    let shown = match resume.as_slice() {
        [] => "None".to_owned(),
        [one] => candidates
            .iter()
            .find(|checkpoint| checkpoint.image.digest() == *one)
            .map_or_else(
                || "1 checkpoint".to_owned(),
                |checkpoint| checkpoint.label.clone(),
            ),
        many => format!("{} checkpoints", many.len()),
    };
    // The panel spans the editor, as the Points row's does.
    let span = ui.max_rect().x_range();
    let mut chosen = resume.clone();
    let mut action = None;
    super::field_cell(ui, "Resume from", None, |ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = crate::ui::tokens::FORM_ROW_GAP;
            if crate::ui::widgets::Button::new("Import\u{2026}")
                .show(ui)
                .on_hover_text("Import a transient checkpoint file")
                .clicked()
            {
                action = Some(Action::Import);
            }
            let width = ui.available_width();
            let well = ui.add_enabled_ui(!candidates.is_empty(), |ui| {
                crate::ui::widgets::select_panel(
                    ui,
                    "transient-resume-from",
                    "Resume from",
                    &shown,
                    width,
                    |_| span,
                    |ui, room| resume_panel(ui, &candidates, &mut chosen, room),
                )
            });
            if candidates.is_empty() {
                well.response.on_disabled_hover_text(NO_CHECKPOINTS);
            }
            if let Some(Some(asked)) = well.inner.1 {
                action = Some(asked);
            }
        });
    });
    if let Some(Action::Remove(digest)) = &action {
        chosen.retain(|id| id != digest);
    }
    if chosen != resume {
        setup
            .checkpoint
            .get_or_insert_with(|| {
                rspice_simulation_contract::tran_checkpoint::TranCheckpointDraft {
                    interval: None,
                    resume: Vec::new(),
                }
            })
            .resume = chosen;
    }
    if let Some(draft) = &setup.checkpoint {
        let available = |digest: &crate::product::ContentDigest| {
            candidates
                .iter()
                .any(|checkpoint| checkpoint.image.digest() == *digest)
        };
        if !draft.resume.iter().all(available) {
            super::field_advisory(ui, CHECKPOINT_GONE);
        }
        if draft.resume.is_empty() && draft.interval.is_none() {
            setup.checkpoint = None;
        }
    }
    action
}

/// What the Resume from row opens: a box on every checkpoint, ticked while
/// the transient resumes from it, `room` tall at most, and under it what can
/// be done with the one the panel has selected.
fn resume_panel(
    ui: &mut Ui,
    candidates: &[Checkpoint],
    chosen: &mut Vec<crate::product::ContentDigest>,
    room: f32,
) -> Option<crate::workbench::surfaces::simulate::transient_checkpoint_exchange::Action> {
    use crate::ui::widgets::CheckState;
    use crate::ui::widgets::table::{
        Align as ColumnAlign, Cell, Column, DataTable, RowKey, TableState, fitted_standard_width,
    };
    use crate::workbench::surfaces::simulate::transient_checkpoint_exchange::Action;

    let state_id = egui::Id::new("transient-resume-from").with("state");
    let mut state = ui
        .data_mut(|data| data.get_temp::<TableState>(state_id))
        .unwrap_or_default();
    let rows = candidates
        .iter()
        .map(|checkpoint| {
            vec![
                Cell::text(&checkpoint.label).check(chosen.contains(&checkpoint.image.digest())),
                Cell::text(rspice_results::number_format::fmt_si_significant(
                    checkpoint.image.accepted_time(),
                    "s",
                    4,
                )),
            ]
        })
        .collect::<Vec<_>>();
    let ticked = candidates
        .iter()
        .filter(|checkpoint| chosen.contains(&checkpoint.image.digest()))
        .count();
    let columns = vec![
        Column::name("Checkpoint", 160.0)
            .checks(CheckState::of(ticked, candidates.len()))
            .unsortable(),
        Column::words(
            "Taken at",
            fitted_standard_width(ui, "Taken at", rows.iter().map(|row| &row[1])),
        )
        .align(ColumnAlign::Right)
        .unsortable(),
    ];
    let keys = candidates
        .iter()
        .map(|checkpoint| RowKey::Text(checkpoint.image.digest().to_string()))
        .collect::<Vec<_>>();
    let actions = crate::ui::widgets::control_height(ui) + 2.0 * crate::ui::tokens::FORM_ROW_GAP;
    let response = DataTable::new("workbench.simulate.resume_from", &columns, rows.len())
        .state(&mut state)
        .keys(&keys)
        .standard_rows()
        .max_height((room - actions).max(0.0))
        .show(ui, |index| rows[index].clone());
    let lead = state
        .selected_key()
        .and_then(|key| keys.iter().position(|candidate| candidate == key))
        .and_then(|index| candidates.get(index));
    ui.data_mut(|data| data.insert_temp(state_id, state));
    if let Some((index, on)) = response.checked
        && let Some(checkpoint) = candidates.get(index)
    {
        let digest = checkpoint.image.digest();
        chosen.retain(|id| *id != digest);
        if on {
            chosen.push(digest);
        }
    }
    if let Some((_, on)) = response.checked_all {
        chosen.clear();
        if on {
            chosen.extend(
                candidates
                    .iter()
                    .map(|checkpoint| checkpoint.image.digest()),
            );
        }
    }
    let mut action = None;
    egui::Frame::NONE
        .inner_margin(egui::Margin::same(crate::ui::tokens::FORM_ROW_GAP as i8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = crate::ui::tokens::FORM_ROW_GAP;
                if crate::ui::widgets::Button::new("Inspect\u{2026}")
                    .enabled(lead.is_some())
                    .show(ui)
                    .clicked()
                    && let Some(checkpoint) = lead
                {
                    action = Some(Action::Inspect(
                        checkpoint.label.clone(),
                        checkpoint.image.clone(),
                    ));
                }
                let imported = lead.filter(|checkpoint| checkpoint.imported);
                if crate::ui::widgets::Button::new("Remove imported copy")
                    .enabled(imported.is_some())
                    .show(ui)
                    .clicked()
                    && let Some(checkpoint) = imported
                {
                    action = Some(Action::Remove(checkpoint.image.digest()));
                }
            });
        });
    action
}

/// Every checkpoint the transient can resume from: its own runs' retained
/// ones, newest first, then the imported ones, each once.
fn checkpoints(
    setup: &TranSetup,
    simulation: &crate::state::SimulationState,
    selected: crate::product::AnalysisInstanceId,
) -> Vec<Checkpoint> {
    let mut seen = std::collections::HashSet::new();
    let selected_images = setup
        .checkpoint
        .as_ref()
        .map_or(&[][..], |draft| draft.resume.as_slice());
    simulation
        .retained
        .runs
        .iter()
        .rev()
        .flat_map(|run| {
            run.analyses.iter().filter_map(move |analysis| {
                let checkpoint = analysis.transient_checkpoint.as_ref()?;
                // Cloning an analysis preserves its selected input. Keep that
                // image visible even when it belongs to the original analysis.
                if analysis.provenance()?.authored_source_instance_id() != selected
                    && !selected_images.contains(&checkpoint.digest())
                {
                    return None;
                }
                Some(Checkpoint {
                    label: format!("{} \u{00b7} {}", run.label, analysis.label),
                    image: checkpoint.clone(),
                    imported: false,
                })
            })
        })
        .chain(
            simulation
                .retained
                .imported_transient_checkpoints
                .iter()
                .map(|entry| Checkpoint {
                    label: format!("Imported \u{00b7} {}", entry.name()),
                    image: entry.checkpoint().clone(),
                    imported: true,
                }),
        )
        .filter(|checkpoint| seen.insert(checkpoint.image.digest()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A simulation holding one imported checkpoint of a small RC transient,
    /// imported as `name`.
    fn imported(name: &str) -> crate::state::SimulationState {
        use rspice_core::engine::{TransientCheckpointEncoding, TransientStartupMode};

        let deck = rspice_core::Netlist::parse(
            "Resume\nV1 in 0 1\nR1 in out 1k\nC1 out 0 1p\n.tran 1n 20n\n.end\n",
        )
        .expect("the deck parses");
        let (_, images) = rspice_core::Engine::default()
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &deck,
                20e-9,
                1e-9,
                TransientStartupMode::OperatingPoint,
                &[7e-9],
                &rspice_core::NoAbort,
            )
            .expect("the deck solves");
        let bytes = images[0]
            .checkpoint
            .to_bytes(TransientCheckpointEncoding::Packed)
            .expect("the checkpoint packs");
        let image = rspice_results::transient_checkpoint::TransientCheckpointEvidence::from_bytes(
            bytes.into(),
        )
        .expect("the checkpoint reads back");
        let mut simulation = crate::state::SimulationState::default();
        simulation
            .retained
            .imported_transient_checkpoints
            .insert(name.to_owned(), image)
            .expect("the checkpoint imports");
        simulation
    }

    /// Draw the Resume from row for `setup`, pressing each of `presses` in
    /// turn by what its control announces. What the last frame announces.
    fn pressed(
        setup: &mut TranSetup,
        simulation: &crate::state::SimulationState,
        presses: &[&str],
    ) -> Vec<egui::accesskit::Node> {
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let selected = crate::product::AnalysisInstanceId::new();
        let pass = |setup: &mut TranSetup, events: Vec<egui::Event>| {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(964.0, 900.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ctx, |ui| {
                            let _ = checkpoint_sources(ui, setup, simulation, selected);
                        });
                },
            )
            .platform_output
            .accesskit_update
            .expect("the row publishes an AccessKit tree")
            .nodes
        };
        let mut nodes = pass(setup, Vec::new());
        for label in presses {
            let target = nodes
                .iter()
                .find(|(_, node)| node.label() == Some(label))
                .map(|(id, _)| *id)
                .unwrap_or_else(|| panic!("no control announces {label:?}"));
            pass(
                setup,
                vec![egui::Event::AccessKitActionRequest(
                    egui::accesskit::ActionRequest {
                        action: egui::accesskit::Action::Click,
                        target_tree: egui::accesskit::TreeId::ROOT,
                        target_node: target,
                        data: None,
                    },
                )],
            );
            nodes = pass(setup, Vec::new());
        }
        nodes.into_iter().map(|(_, node)| node).collect()
    }

    /// What the Resume from well says.
    fn shown(nodes: &[egui::accesskit::Node]) -> Option<String> {
        nodes
            .iter()
            .find(|node| node.label() == Some("Resume from"))
            .and_then(|node| node.value().map(str::to_owned))
    }

    /// The Resume from row says None until a checkpoint is ticked in its
    /// panel; ticked, the transient resumes from it and the row names it,
    /// and the head's box clears the choice again, which starts fresh.
    #[test]
    fn a_checkpoint_ticked_under_resume_from_is_what_the_transient_resumes_from() {
        let simulation = imported("rc.rspice-tran");
        let digest = simulation
            .retained
            .imported_transient_checkpoints
            .iter()
            .next()
            .expect("one checkpoint")
            .checkpoint()
            .digest();
        let label = "Imported \u{00b7} rc.rspice-tran";

        let mut setup = TranSetup::default();
        let nodes = pressed(&mut setup, &simulation, &[]);
        assert_eq!(shown(&nodes).as_deref(), Some("None"));

        let nodes = pressed(&mut setup, &simulation, &["Resume from", label]);
        assert_eq!(
            setup.checkpoint.as_ref().map(|draft| draft.resume.clone()),
            Some(vec![digest]),
            "the tick chose the checkpoint"
        );
        assert_eq!(shown(&nodes).as_deref(), Some(label));

        pressed(
            &mut setup,
            &simulation,
            &["Resume from", "Every row: Checkpoint"],
        );
        assert!(
            setup.checkpoint.is_none(),
            "clearing every tick with no capture left starts fresh"
        );
    }
}
