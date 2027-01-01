//! The transient form: the window the run walks, whether it starts from the
//! deck's initial conditions rather than the operating point and with its
//! supplies at zero, and whether it stops once the circuit reaches its
//! periodic steady state.
//!
//! Max step is the one row with two spellings. `auto` is a word rather than a
//! time, so it is edited as text and only a stated bound is normalized as a
//! quantity: a field that rewrote `auto` into a number would be answering a
//! question the reader deliberately left to the solver.

use egui::Ui;

use crate::quantity::StatedUnit;
use crate::workbench::app_state::TranSetup;

use rspice_simulation_contract::accuracy::TransientAccuracy;
use rspice_simulation_contract::design_names::DesignNameKind;
use rspice_simulation_contract::drafts::TranSteadyState;

use super::{
    FormNames, QuantityPresentationPolicy, UiNumberLocale, choice_width, field_cell,
    hinted_switch_row, input_row, placeholder_input, quantity_input_row, switch_row, value_width,
};
use crate::ui::widgets::select;
use crate::workbench::surfaces::simulate::drafts;

/// What the Accuracy row reads beyond the draft.
#[derive(Debug, Clone, Default)]
pub(in crate::workbench::surfaces::simulate) struct AccuracyFacts {
    /// The preset's tolerance bounds this analysis states itself, by the
    /// labels their fields carry.
    pub(in crate::workbench::surfaces::simulate) stated: Vec<&'static str>,
    /// The Options page's preset, where the tolerances come from without one
    /// here.
    pub(in crate::workbench::surfaces::simulate) options_preset: String,
}

/// The Accuracy row's choice for no preset: the Options page's tolerances.
const OPTIONS_PAGE: &str = "Options page";

/// Render the transient fields. What the Accuracy row reads comes with the
/// stop time as the number it stands for.
pub(super) fn fields(
    ui: &mut Ui,
    setup: &mut TranSetup,
    accuracy: (&AccuracyFacts, &str),
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    window_fields(ui, setup, policy, locale);
    accuracy_row(ui, setup, accuracy);
    switch_row(ui, "Use initial conditions", &mut setup.uic);
    hinted_switch_row(
        ui,
        "Ramp supplies from zero",
        &mut setup.ramp_supplies,
        "over the first 20 \u{b5}s",
    );
    steady_rows(ui, &mut setup.steady, names, policy, locale);
    let held = setup
        .checkpoint
        .as_ref()
        .and_then(|draft| draft.interval.clone());
    let mut every = held.clone().unwrap_or_default();
    quantity_input_row(
        ui,
        "Save state every",
        &mut every,
        StatedUnit::of("s"),
        policy,
        locale,
    )
    .on_hover_text(
        "How often the run saves the state a later run can continue from. Empty saves none.",
    );
    let every = (!every.trim().is_empty()).then_some(every);
    if every != held {
        let draft = setup.checkpoint.get_or_insert_with(Default::default);
        draft.interval = every;
        if draft.interval.is_none() && draft.resume.is_empty() {
            setup.checkpoint = None;
        }
    }
}

/// What an empty Switching node counts cycles by.
const SOURCES_PERIOD: &str = "sources' period";

/// The stop at steady state, `STEADY` on the card: the switch, and while it
/// is on, whether the start-up is kept and the settings `.OPTIONS` gives it.
/// An empty setting is the engine's own, which its well says faint.
fn steady_rows(
    ui: &mut Ui,
    steady: &mut TranSteadyState,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    switch_row(ui, "Stop at steady state", &mut steady.enabled);
    if !steady.enabled {
        return;
    }
    switch_row(ui, "Keep start-up", &mut steady.keep_startup);
    let tolerance = TranSteadyState::DEFAULT_TOLERANCE.to_string();
    field_cell(
        ui,
        "Tolerance",
        Some(
            "SSTOL: the fraction of each capacitor's and inductor's swing over a cycle that its \
             change must fall under",
        ),
        |ui| {
            let width = value_width(ui);
            placeholder_input(ui, "Tolerance", &mut steady.tolerance, width, &tolerance)
        },
    );
    drafts::expect_unit(ui, StatedUnit::of("s"), policy, locale);
    field_cell(
        ui,
        "Delay",
        Some("STSTDELAY: no cycle ending before this time is tested"),
        |ui| {
            let width = value_width(ui);
            placeholder_input(ui, "Delay", &mut steady.delay, width, "0 s")
        },
    );
    let cycles = TranSteadyState::DEFAULT_CYCLES.to_string();
    field_cell(
        ui,
        "Cycles",
        Some("STSTCLOCKS: the whole cycles the run keeps after it finds steady state"),
        |ui| {
            let width = value_width(ui);
            placeholder_input(ui, "Cycles", &mut steady.cycles, width, &cycles)
        },
    );
    super::defaulted_design_name_row(
        ui,
        "Switching node",
        "STSTNODE: the node whose rising crossings count the cycles of a circuit that clocks \
         itself. Empty: the common period of the periodic sources.",
        SOURCES_PERIOD,
        DesignNameKind::Net,
        &mut steady.node,
        names,
    );
}

/// The window the run walks: stop, step, start and the largest step, the
/// rows Design's Setup tab opens a transient to.
pub(in crate::workbench::surfaces::simulate) fn window_fields(
    ui: &mut Ui,
    setup: &mut TranSetup,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    quantity_input_row(
        ui,
        "Stop time",
        &mut setup.stop,
        StatedUnit::of("s"),
        policy,
        locale,
    );
    quantity_input_row(
        ui,
        "Step time",
        &mut setup.step,
        StatedUnit::of("s"),
        policy,
        locale,
    );
    quantity_input_row(
        ui,
        "Start time",
        &mut setup.start,
        StatedUnit::of("s"),
        policy,
        locale,
    );
    quantity_input_row(
        ui,
        "Max step",
        &mut setup.max_step,
        StatedUnit::of("s"),
        policy,
        locale,
    );
}

/// The Accuracy row: the Options page's tolerances, or a preset that states
/// the truncation relative bound, the truncation bound and the step ceiling
/// together. A bound set here by hand keeps its value under the preset, and
/// the row then reads Custom. Its hover gives what each choice sets.
fn accuracy_row(ui: &mut Ui, setup: &mut TranSetup, (facts, stop): (&AccuracyFacts, &str)) {
    let mut stated = facts.stated.clone();
    let max_step = setup.max_step.trim();
    if !max_step.is_empty() && !max_step.eq_ignore_ascii_case("auto") {
        stated.push("Max step");
    }
    let shown = match setup.accuracy {
        None => OPTIONS_PAGE,
        Some(_) if !stated.is_empty() => "Custom",
        Some(preset) => preset.display_name(),
    };
    let choices = std::iter::once(OPTIONS_PAGE)
        .chain(TransientAccuracy::ALL.map(TransientAccuracy::display_name))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let hover = accuracy_hover(setup, stop, facts, &stated);
    let picked = field_cell(ui, "Accuracy", Some(&hover), |ui| {
        let salt = format!("analysis-field-{}-accuracy", ui.id().value());
        let width = choice_width(ui);
        select(ui, &salt, "Accuracy", shown, &choices, width)
    });
    if let Some(index) = picked {
        setup.accuracy = index
            .checked_sub(1)
            .and_then(|preset| TransientAccuracy::ALL.get(preset).copied());
    }
}

/// What each Accuracy choice sets, with this window's step ceilings, and
/// which bounds set here by hand a preset leaves alone.
fn accuracy_hover(setup: &TranSetup, stop: &str, facts: &AccuracyFacts, stated: &[&str]) -> String {
    let stop = rspice_simulation_contract::options::parse_si_value(stop)
        .ok()
        .filter(|stop| *stop > 0.0);
    let mut lines = vec![format!(
        "{OPTIONS_PAGE}: the Options page's tolerances ({}) and the engine's own step \
         ceiling",
        facts.options_preset
    )];
    for preset in TransientAccuracy::ALL {
        let ceiling = stop.map_or_else(
            || format!("a {}th of the stop time", preset.stop_divisions()),
            |stop| {
                rspice_results::number_format::fmt_si_significant(preset.step_ceiling(stop), "s", 4)
            },
        );
        lines.push(format!(
            "{}: truncation relative bound {:e}, truncation bound {}, max step {ceiling}",
            preset.display_name(),
            preset.relative_tolerance(),
            preset.lte_ratio(),
        ));
    }
    if setup.accuracy.is_some() && !stated.is_empty() {
        lines.push(format!(
            "Set here and kept under the preset: {}. Clear to use the preset's.",
            stated.join(", ")
        ));
    }
    lines.join("\n")
}

/// What Continue from says when the state it continued from has gone.
const STATE_GONE: &str =
    "The state this continued from is no longer kept. Choose another run, or Nothing.";

/// What Continue from offers first: a run that starts afresh.
const NOTHING: &str = "Nothing";

/// What Continue from shows while it names a state no longer kept.
const GONE: &str = "A state no longer kept";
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
            StatedUnit::of("Hz"),
            policy,
            locale,
        );
        quantity_input_row(
            ui,
            "Min frequency",
            &mut noise.fmin,
            StatedUnit::of("Hz"),
            policy,
            locale,
        )
        .on_hover_text("Empty: one over the stop time");
        input_row(ui, "Seed", &mut noise.seed)
            .on_hover_text("Empty: the run's own seed. 0 is a seed like any other.");
        input_row(ui, "Scale", &mut noise.scale).on_hover_text("0 injects no noise");
    }
}

/// What the transient can continue from: a run that saved this analysis'
/// state, every point's together, or an imported state file.
struct Source {
    /// The run's name, or the file's.
    label: String,
    /// The states it holds, one per point the run solved.
    states: Vec<crate::product::ContentDigest>,
    imported: bool,
}

/// Every run that saved this analysis' state, newest first, then every
/// imported state file.
fn sources(
    simulation: &crate::state::SimulationState,
    selected: crate::product::AnalysisInstanceId,
) -> Vec<Source> {
    let mut sources = simulation
        .retained
        .runs
        .iter()
        .filter_map(|run| {
            let states = run
                .analyses
                .iter()
                .filter(|analysis| {
                    analysis.provenance().is_some_and(|provenance| {
                        provenance.authored_source_instance_id() == selected
                    })
                })
                .filter_map(|analysis| analysis.transient_checkpoint.as_ref())
                .map(rspice_results::transient_checkpoint::TransientCheckpointEvidence::digest)
                .collect::<Vec<_>>();
            (!states.is_empty()).then(|| Source {
                label: run.name().to_owned(),
                states,
                imported: false,
            })
        })
        .collect::<Vec<_>>();
    sources.extend(
        simulation
            .retained
            .imported_transient_checkpoints
            .iter()
            .map(|entry| Source {
                label: entry.name().to_owned(),
                states: vec![entry.checkpoint().digest()],
                imported: true,
            }),
    );
    sources
}

/// The Continue from row: the run, or the imported state file, the transient
/// continues from. A run of several points continues each from its own state:
/// choosing the run chooses them all, and preparation pairs each point with
/// the state saved at it. An imported file chosen here can be removed again.
///
/// The states are checked against the circuit and the points at preparation,
/// once the actual run set is known.
pub(in crate::workbench::surfaces::simulate) fn checkpoint_sources(
    ui: &mut Ui,
    setup: &mut TranSetup,
    simulation: &crate::state::SimulationState,
    selected: crate::product::AnalysisInstanceId,
) -> Option<crate::workbench::surfaces::simulate::transient_checkpoint_exchange::Action> {
    use crate::workbench::surfaces::simulate::transient_checkpoint_exchange::Action;
    let sources = sources(simulation, selected);
    let resume = setup
        .checkpoint
        .as_ref()
        .map_or_else(Vec::new, |draft| draft.resume.clone());
    let chosen = if resume.is_empty() {
        Some(0)
    } else {
        sources
            .iter()
            .position(|source| {
                source.states.len() == resume.len()
                    && source.states.iter().all(|state| resume.contains(state))
            })
            .map(|index| index + 1)
    };
    let mut options = vec![NOTHING];
    options.extend(sources.iter().map(|source| source.label.as_str()));
    if chosen.is_none() {
        options.push(GONE);
    }
    let mut index = chosen.unwrap_or(options.len() - 1);
    if super::choice_row(ui, "Continue from", &options, &mut index) {
        match index.checked_sub(1).map(|index| sources.get(index)) {
            None => continue_from(setup, Vec::new()),
            Some(Some(source)) => continue_from(setup, source.states.clone()),
            Some(None) => {}
        }
    }
    let mut action = None;
    if let Some(source) = chosen
        .and_then(|index| index.checked_sub(1))
        .and_then(|index| sources.get(index))
        .filter(|source| source.imported)
        && super::action_line(ui, "Remove imported file")
    {
        action = Some(Action::Remove(source.states[0]));
        continue_from(setup, Vec::new());
    }
    if chosen.is_none() {
        super::field_advisory(ui, STATE_GONE);
    }
    action
}

/// Continue from `states`; none starts afresh. Choosing a state never turns
/// saving on.
fn continue_from(setup: &mut TranSetup, states: Vec<crate::product::ContentDigest>) {
    let draft = setup.checkpoint.get_or_insert_with(|| {
        rspice_simulation_contract::tran_checkpoint::TranCheckpointDraft {
            interval: None,
            resume: Vec::new(),
        }
    });
    draft.resume = states;
    if draft.resume.is_empty() && draft.interval.is_none() {
        setup.checkpoint = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_ui_kit::raster::HeadlessContext as _;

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

    /// Draw the Continue from row for `setup`, pressing each of `presses` in
    /// turn by what its control announces. What the last frame announces.
    fn pressed(
        setup: &mut TranSetup,
        simulation: &crate::state::SimulationState,
        selected: crate::product::AnalysisInstanceId,
        presses: &[&str],
    ) -> Vec<egui::accesskit::Node> {
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let pass = |setup: &mut TranSetup, events: Vec<egui::Event>| {
            ctx.run_headless(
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

    /// What the Continue from well says.
    fn shown(nodes: &[egui::accesskit::Node]) -> Option<String> {
        nodes
            .iter()
            .find(|node| node.label() == Some("Continue from"))
            .and_then(|node| node.value().map(str::to_owned))
    }

    /// Continue from says Nothing until a source is chosen; an imported state
    /// file chosen there is what the transient continues from, and Nothing
    /// starts afresh again.
    #[test]
    fn continue_from_names_what_the_transient_continues_from() {
        let simulation = imported("rc.rspice-tran");
        let digest = simulation
            .retained
            .imported_transient_checkpoints
            .iter()
            .next()
            .expect("one state file")
            .checkpoint()
            .digest();
        let selected = crate::product::AnalysisInstanceId::new();

        let mut setup = TranSetup::default();
        let nodes = pressed(&mut setup, &simulation, selected, &[]);
        assert_eq!(shown(&nodes).as_deref(), Some("Nothing"));

        let nodes = pressed(
            &mut setup,
            &simulation,
            selected,
            &["Continue from", "rc.rspice-tran"],
        );
        assert_eq!(
            setup.checkpoint.as_ref().map(|draft| draft.resume.clone()),
            Some(vec![digest]),
            "the file is what the transient continues from"
        );
        assert_eq!(shown(&nodes).as_deref(), Some("rc.rspice-tran"));

        let nodes = pressed(
            &mut setup,
            &simulation,
            selected,
            &["Continue from", "Nothing"],
        );
        assert!(
            setup.checkpoint.is_none(),
            "Nothing, with no state being saved, starts afresh"
        );
        assert_eq!(shown(&nodes).as_deref(), Some("Nothing"));
    }

    /// Continue from a run of several points chooses the state every point
    /// saved, and a later run continues each point from its own: one state
    /// matches each point, or preparation refuses the run.
    #[test]
    fn continuing_from_a_run_of_several_points_continues_every_point() {
        use crate::simulation::controller::test_execution::{pvt, run_generated_batches};
        use crate::simulation::plan::AnalysisDraft;

        let mut setup = TranSetup {
            stop: "20n".into(),
            step: "1n".into(),
            max_step: "1n".into(),
            ..Default::default()
        };
        setup.checkpoint = Some(Default::default());
        if let Some(draft) = &mut setup.checkpoint {
            draft.interval = Some("7n".into());
        }
        let mut host = run_generated_batches(
            pvt::run_set_divider(AnalysisDraft::Transient(setup.clone()), &["-40", "125"]),
            1,
        );
        let run = host
            .model
            .simulation
            .retained
            .runs
            .first()
            .expect("the run");
        let name = run.name().to_owned();
        let selected = run.analyses[0]
            .provenance()
            .expect("a prepared task")
            .authored_source_instance_id();
        let saved = run
            .analyses
            .iter()
            .map(|result| {
                result
                    .transient_checkpoint
                    .as_ref()
                    .expect("every point's state")
                    .digest()
            })
            .collect::<Vec<_>>();
        assert_eq!(saved.len(), 4, "one state per point");

        let nodes = pressed(
            &mut setup,
            &host.model.simulation,
            selected,
            &["Continue from", &name],
        );
        assert_eq!(shown(&nodes).as_deref(), Some(name.as_str()));
        let resume = setup
            .checkpoint
            .as_ref()
            .map(|draft| draft.resume.clone())
            .unwrap_or_default();
        assert!(
            resume.len() == saved.len() && saved.iter().all(|state| resume.contains(state)),
            "every point's state is chosen"
        );

        setup.stop = "40n".into();
        host.model
            .sim_setup
            .analysis_plan
            .as_mut()
            .expect("the plan")
            .edit(selected, |draft| {
                *draft = AnalysisDraft::Transient(setup.clone())
            })
            .expect("the transient takes the edit");
        let host = run_generated_batches(host, 1);
        let run = host
            .model
            .simulation
            .retained
            .runs
            .first()
            .expect("the later run");
        let continued = run
            .analyses
            .iter()
            .map(|result| {
                result
                    .transient_checkpoint
                    .as_ref()
                    .map(|state| state.accepted_time())
            })
            .collect::<Vec<_>>();
        assert_eq!(
            continued,
            vec![Some(40e-9); 4],
            "every point ran on to the new stop"
        );
    }
}
