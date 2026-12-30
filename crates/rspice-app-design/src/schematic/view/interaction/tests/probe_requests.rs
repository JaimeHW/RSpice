//! What a probe click asks for: the waveform it shows or hides, the plan
//! output it saves once, and the observable a wire, terminal or component
//! body names, which fails closed rather than inventing one.

use super::*;
use crate::workbench::design::test_host::{DesignTestHost, canvas_parts};

/// The cross-probe map a run of the drawing in front installs, read off it
/// as it stands now: the run is of this drawing.
fn run_is_of_the_drawing(state: &mut DesignTestHost) {
    let reference = state.model.workspace.content.active_view.clone();
    let topology = state.model.schematic.topology_version();
    state.model.simulation.source.cross_probe.install(
        reference,
        Default::default(),
        topology,
        Vec::new(),
    );
}

/// A transient run of the drawing as it stands whose active analysis holds
/// `V(OUT)`.
fn hold_out_in_the_last_run(state: &mut DesignTestHost) {
    let mut run = crate::state::SimulationRun::new(1);
    run.add_analysis(
        crate::state::AnalysisResult::new(1, crate::state::AnalysisType::Transient, "TRAN")
            .with_waveforms(vec![RetainedTrace::new(
                "V(OUT)",
                vec![0.0, 1.0],
                vec![0.0, 1.0],
                "#ffffff",
            )]),
    );
    state.model.simulation.retained.runs.insert(0, run);
    state.model.simulation.place_shown_run(Some(0));
    state.model.simulation.view.active_analysis_idx = Some(0);
    run_is_of_the_drawing(state);
}

/// What the probe asked the results workspace to plot, if anything.
fn plot_request(state: &DesignTestHost) -> Option<(String, ProbePlot, String)> {
    state
        .workbench
        .outbox
        .peek::<PlotProbedTrace>()
        .map(|probed| {
            (
                probed.trace.source_name().to_owned(),
                probed.plot,
                probed.display.clone(),
            )
        })
}

/// A probe of a signal the last run holds asks the results workspace to
/// plot that run's trace, through its Data Browser's tick, and never to take
/// one off. Looking writes nothing: the plan saves no output for it, so the
/// run looked at stays current.
#[test]
fn a_probe_of_a_signal_the_run_holds_asks_the_results_to_plot_it() {
    let mut state = DesignTestHost::default();
    hold_out_in_the_last_run(&mut state);

    for _ in 0..2 {
        assert_eq!(
            request_probe_signal(
                &mut canvas_parts(&mut state),
                &OccurrenceProbeSpelling::verbatim("V(OUT)"),
                ProbePlot::Show
            ),
            ProbeSignalOutcome::PlotRequested
        );
        assert_eq!(
            plot_request(&state),
            Some(("V(OUT)".to_owned(), ProbePlot::Show, "V(OUT)".to_owned()))
        );
        assert!(saved_outputs(&state).is_empty());
        state.workbench.outbox = Default::default();
    }
}

/// A probe of a net the active analysis did not keep shows another
/// analysis's trace of it, the run's first that holds it; one the active
/// analysis holds is shown from there.
#[test]
fn a_probe_finds_a_signal_only_another_analysis_of_the_run_kept() {
    let mut state = DesignTestHost::default();
    let wave = |name: &str| RetainedTrace::new(name, vec![0.0, 1.0], vec![0.0, 1.0], "#ffffff");
    let mut run = crate::state::SimulationRun::new(1);
    run.add_analysis(
        crate::state::AnalysisResult::new(1, crate::state::AnalysisType::Transient, "TRAN")
            .with_waveforms(vec![wave("V(IN)")]),
    );
    run.add_analysis(
        crate::state::AnalysisResult::new(2, crate::state::AnalysisType::Transient, "TRAN2")
            .with_waveforms(vec![wave("V(IN)"), wave("V(OUT)")]),
    );
    state.model.simulation.retained.runs.insert(0, run);
    state.model.simulation.place_shown_run(Some(0));
    state.model.simulation.view.active_analysis_idx = Some(0);
    run_is_of_the_drawing(&mut state);
    let run = &state.model.simulation.retained.runs[0];
    let expected = [
        (
            "V(IN)",
            rspice_results_ui::selection::SelectedResultTrace::from_run_indices(run, 0, 0),
        ),
        (
            "V(OUT)",
            rspice_results_ui::selection::SelectedResultTrace::from_run_indices(run, 1, 1),
        ),
    ];

    for (signal, trace) in expected {
        assert_eq!(
            request_probe_signal(
                &mut canvas_parts(&mut state),
                &OccurrenceProbeSpelling::verbatim(signal),
                ProbePlot::Show
            ),
            ProbeSignalOutcome::PlotRequested
        );
        let probed = state
            .workbench
            .outbox
            .peek::<PlotProbedTrace>()
            .map(|probed| probed.trace.clone());
        assert_eq!(
            probed, trace,
            "{signal} is shown from the analysis that holds it"
        );
        state.workbench.outbox = Default::default();
    }
}

/// The inspector's Plot button asks for its trace to be put on the plot or
/// taken off; the results workspace knows which. A trace the run holds needs
/// no saved output.
#[test]
fn the_inspector_plot_button_asks_for_a_toggle() {
    let mut state = DesignTestHost::default();
    hold_out_in_the_last_run(&mut state);

    toggle_probe_with_feedback(&mut canvas_parts(&mut state), "OUT", "V(OUT)");

    assert_eq!(
        plot_request(&state),
        Some(("V(OUT)".to_owned(), ProbePlot::Toggle, "V(OUT)".to_owned()))
    );
    assert!(saved_outputs(&state).is_empty());
}

#[test]
fn wire_probe_resolves_from_live_connectivity_without_retained_run_data() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::new(91, vec![Point::new(0, 20), Point::new(80, 20)]));
    state
        .model
        .schematic
        .document_mut_for_test()
        .net_labels
        .push(NetLabel::new(92, Point::new(40, 20), "OUT"));

    assert!(
        state
            .model
            .simulation
            .source
            .cross_probe
            .net_at_in(
                &state.model.workspace.content.active_view,
                state.model.schematic.topology_version(),
                None,
                Point::new(40, 20),
            )
            .is_none(),
        "the fixture must not depend on retained simulation cross-probe data"
    );
    assert_eq!(
        live_wire_probe_net_name(&canvas_parts(&mut state), 91).as_deref(),
        Some("OUT")
    );
}

#[test]
fn component_probe_never_fabricates_a_voltage_node_from_instance_identity() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(
            Component::new(17, ComponentType::CellInstance, Point::origin())
                .with_name_value("XAMP", ""),
        );
    let symbols = schematic_symbol_context(&state);

    assert_eq!(
        component_probe_expression(&canvas_parts(&mut state), 17, Point::origin(), &symbols),
        None,
        "an unresolved terminal must fail closed instead of inventing V(XAMP)"
    );
}

#[test]
fn voltage_source_component_probe_preserves_device_current_semantics() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(
            Component::new(23, ComponentType::VoltageSource, Point::origin())
                .with_name_value("VBIAS", "1.8"),
        );
    let symbols = schematic_symbol_context(&state);

    assert_eq!(
        component_probe_expression(&canvas_parts(&mut state), 23, Point::origin(), &symbols),
        Some(ComponentProbe::Current {
            drawn: "VBIAS".to_owned(),
            engine: "VBIAS".to_owned(),
        })
    );
}

#[test]
fn ordinary_component_body_probe_requests_device_current_not_nearest_pin_voltage() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(
            Component::new(24, ComponentType::Resistor, Point::origin())
                .with_name_value("RLOAD", "1k"),
        );
    let symbols = schematic_symbol_context(&state);

    assert_eq!(
        component_probe_expression(&canvas_parts(&mut state), 24, Point::origin(), &symbols),
        Some(ComponentProbe::Current {
            drawn: "RLOAD".to_owned(),
            engine: "RLOAD".to_owned(),
        })
    );
}

/// The engine knows an element by its own name: a resistor drawn `C4` is
/// `RC4`, a VCVS with an output limit is the behavioural source `B1`, and a
/// memristor is filed under its keyword, `YMEMRISTOR!MR1`. A body click asks
/// the engine for that element.
#[test]
fn component_current_probe_asks_for_the_element_the_engine_knows() {
    let mut state = DesignTestHost::default();
    let mut limited =
        Component::new(26, ComponentType::Vcvs, Point::new(400, 0)).with_name_value("E1", "2");
    limited.params = "vmax=1".to_owned();
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .extend([
            Component::new(27, ComponentType::Resistor, Point::origin())
                .with_name_value("C4", "1k"),
            limited,
            Component::new(28, ComponentType::Memristor, Point::new(800, 0))
                .with_name_value("MR1", ""),
        ]);
    let symbols = schematic_symbol_context(&state);

    assert_eq!(
        component_probe_expression(&canvas_parts(&mut state), 27, Point::origin(), &symbols),
        Some(ComponentProbe::Current {
            drawn: "C4".to_owned(),
            engine: "RC4".to_owned(),
        })
    );
    assert_eq!(
        component_probe_expression(&canvas_parts(&mut state), 26, Point::new(400, 0), &symbols),
        Some(ComponentProbe::Current {
            drawn: "E1".to_owned(),
            engine: "B1".to_owned(),
        })
    );
    assert_eq!(
        component_probe_expression(&canvas_parts(&mut state), 28, Point::new(800, 0), &symbols),
        Some(ComponentProbe::Current {
            drawn: "MR1".to_owned(),
            engine: "YMEMRISTOR!MR1".to_owned(),
        })
    );
}

/// A two-pin part carries one current, the one into its first pin: a click
/// on either pin asks for it, as a click on its body does.
#[test]
fn a_two_pin_part_pin_probes_the_part_current() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(
            Component::new(25, ComponentType::Resistor, Point::origin())
                .with_name_value("RLOAD", "1k"),
        );
    let symbols = schematic_symbol_context(&state);

    for pin in [Point::new(-20, 0), Point::new(20, 0)] {
        assert_eq!(
            component_probe_expression(&canvas_parts(&mut state), 25, pin, &symbols),
            Some(ComponentProbe::Current {
                drawn: "RLOAD".to_owned(),
                engine: "RLOAD".to_owned(),
            })
        );
    }
}

/// A click on a transistor's pin probes the current into that pin, which the
/// engine reports as its own terminal current, and keeps a flag lettered in
/// Spectre's terminal spelling, `I(M1:d)`. A click on the wire that ends on
/// the pin still probes the net's voltage, and the pin menu's Probe voltage
/// probes the voltage at the pin. Each is one undo step.
#[test]
fn a_pin_click_probes_the_current_into_the_pin_and_the_menu_its_voltage() {
    use crate::schematic::view::context_menu::execute_context_action;
    use crate::workbench::app_state::ContextTarget;
    use rspice_schematic_editor::view::context_menu::ContextAction;

    let mut state = DesignTestHost::default();
    let document = state.model.schematic.document_mut_for_test();
    document.components.clear();
    document.wires.clear();
    // Drain (120, 60), gate (80, 100), source (120, 140), bulk (120, 100).
    document.components.push(
        Component::new(31, ComponentType::Nmos, Point::new(100, 100)).with_name_value("M1", "nmos"),
    );
    document.wires.push(Wire::new(
        41,
        vec![Point::new(120, 60), Point::new(120, 20)],
    ));
    document
        .net_labels
        .push(NetLabel::new(42, Point::new(120, 30), "OUT"));
    state.sync_active_schematic_to_workspace();
    state.model.schematic.init_undo_history();
    saving_selected_only(&mut state);
    let symbol_context = schematic_symbol_context(&state);
    let flags = |state: &DesignTestHost| {
        state
            .model
            .schematic
            .document()
            .probes
            .iter()
            .map(|probe| {
                (
                    probe.position,
                    probe.reference.clone(),
                    probe.source_expression.clone().unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>()
    };

    for at in [
        Point::new(120, 60),
        Point::new(80, 100),
        Point::new(120, 40),
    ] {
        handle_probe_click(
            &mut canvas_parts(&mut state),
            at,
            &symbol_context,
            ProbePlot::Show,
        );
    }
    let expected = [
        (Point::new(120, 60), "I(M1:d)", "@m1[id]"),
        (Point::new(80, 100), "I(M1:g)", "@m1[ig]"),
        (Point::new(120, 40), "V(OUT)", "V(OUT)"),
    ]
    .map(|(at, shown, asked)| (at, shown.to_owned(), asked.to_owned()));
    assert_eq!(flags(&state), expected);
    assert_eq!(
        saved_outputs(&state)
            .iter()
            .map(|output| output.source_expression.as_str())
            .collect::<Vec<_>>(),
        ["@m1[id]", "@m1[ig]", "V(OUT)"]
    );

    // The drain pin's menu: the voltage there, on the net the wire names.
    let drain = Point::new(120, 60);
    state.design.interaction.context_target = Some((ContextTarget::Pin(31), (drain.x, drain.y)));
    execute_context_action(
        ContextAction::ProbeVoltage,
        &mut canvas_parts(&mut state),
        drain,
        &symbol_context,
    );
    let placed = flags(&state);
    assert_eq!(placed.len(), 4, "{placed:?}");
    assert_eq!(placed[3], (drain, "V(OUT)".to_owned(), "V(OUT)".to_owned()));

    // One undo takes back the last probe alone.
    assert!(state.model.schematic.undo());
    assert_eq!(flags(&state), expected);
}

#[test]
fn synthesized_and_multi_port_component_bodies_fail_closed() {
    for (index, kind) in [
        ComponentType::Ground,
        ComponentType::Port,
        ComponentType::Transformer,
        ComponentType::CoupledInductor,
    ]
    .into_iter()
    .enumerate()
    {
        let mut state = DesignTestHost::default();
        let id = 100 + index as u64;
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(Component::new(id, kind, Point::origin()));
        let symbols = schematic_symbol_context(&state);

        assert_eq!(
            component_probe_expression(&canvas_parts(&mut state), id, Point::origin(), &symbols),
            None,
            "{kind:?} must not fabricate a single body-current observable"
        );
    }
}

#[test]
fn unmaterialized_probe_creates_one_plan_owned_output_idempotently() {
    let mut state = DesignTestHost::default();
    saving_selected_only(&mut state);
    let before_revision = state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("stable plan")
        .revision();

    assert!(matches!(
        request_probe_signal(
            &mut canvas_parts(&mut state),
            &OccurrenceProbeSpelling::verbatim("V(OUT)"),
            ProbePlot::Show
        ),
        ProbeSignalOutcome::SavedOutputCreated { .. }
    ));
    let after_first_revision = state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("stable plan")
        .revision();
    assert!(after_first_revision > before_revision);
    let outputs = saved_outputs(&state);
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].kind(), SavedOutputKind::RawVoltageOrCurrent);
    assert_eq!(outputs[0].name, "V(OUT)");
    assert_eq!(outputs[0].source_expression, "V(OUT)");
    assert_eq!(
        outputs[0].compatible_analyses,
        SavedOutputCompatibility::AllCompatibleAnalyses
    );
    assert!(outputs[0].save, "a probe keeps every point");

    assert!(matches!(
        request_probe_signal(
            &mut canvas_parts(&mut state),
            &OccurrenceProbeSpelling::verbatim("v(out)"),
            ProbePlot::Show
        ),
        ProbeSignalOutcome::SavedOutputAlreadyPresent { .. }
    ));
    assert_eq!(saved_outputs(&state).len(), 1);
    assert_eq!(
        state
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("stable plan")
            .revision(),
        after_first_revision,
        "an idempotent probe must not create a second configuration revision"
    );
}

#[test]
fn probe_without_stable_plan_fails_closed() {
    let mut state = DesignTestHost::default();
    let payloads_before = state
        .model
        .workspace
        .content
        .simulation_plan_payloads
        .clone();
    state.model.sim_setup.analysis_plan = None;

    let outcome = request_probe_signal(
        &mut canvas_parts(&mut state),
        &OccurrenceProbeSpelling::verbatim("V(OUT)"),
        ProbePlot::Show,
    );

    assert!(matches!(outcome, ProbeSignalOutcome::Rejected { .. }));
    assert_eq!(
        state.model.workspace.content.simulation_plan_payloads,
        payloads_before
    );
    assert!(state.model.sim_setup.analysis_plan.is_none());
}

/// A wire labelled OUT on an otherwise empty sheet, whose menu was opened at
/// `click`.
fn wire_menu_host(click: Point) -> DesignTestHost {
    use crate::workbench::app_state::ContextTarget;
    let mut state = DesignTestHost::default();
    let document = state.model.schematic.document_mut_for_test();
    document.components.clear();
    document.wires.clear();
    document
        .wires
        .push(Wire::new(91, vec![Point::new(0, 20), Point::new(80, 20)]));
    document
        .net_labels
        .push(NetLabel::new(92, Point::new(70, 20), "OUT"));
    state.sync_active_schematic_to_workspace();
    state.model.schematic.init_undo_history();
    state.design.interaction.context_target = Some((ContextTarget::Wire(91), (click.x, click.y)));
    state
}

#[test]
fn the_probe_row_on_a_wire_probes_it_with_no_second_click() {
    use crate::schematic::view::context_menu::execute_context_action;
    use crate::workbench::app_state::ContextTarget;
    use rspice_schematic_editor::view::context_menu::ContextAction;
    // The menu opened a couple of units off the wire, where a right-click
    // still lands on it.
    let click = Point::new(40, 22);
    let mut state = wire_menu_host(click);
    saving_selected_only(&mut state);
    let tool_before = state.model.schematic.session.editor.tool;
    let symbol_context = schematic_symbol_context(&state);

    execute_context_action(
        ContextAction::Probe,
        &mut canvas_parts(&mut state),
        click,
        &symbol_context,
    );

    let outputs = saved_outputs(&state);
    assert_eq!(outputs.len(), 1, "the wire's signal is asked of the run");
    assert_eq!(
        normalized_probe_expression(&outputs[0].source_expression),
        "v(out)"
    );
    let probes = &state.model.schematic.document().probes;
    assert_eq!(probes.len(), 1, "the probe's marker stays on the wire");
    assert_eq!(probes[0].position, Point::new(40, 20));
    assert_eq!(probes[0].reference, "V(OUT)");
    assert_eq!(
        state.model.schematic.session.editor.tool, tool_before,
        "nothing is left armed for a second click"
    );

    // On the bare canvas there is nothing to probe: the row arms the tool.
    state.design.interaction.context_target = Some((ContextTarget::Canvas, (200, 200)));
    execute_context_action(
        ContextAction::Probe,
        &mut canvas_parts(&mut state),
        Point::new(200, 200),
        &symbol_context,
    );
    assert_eq!(state.model.schematic.session.editor.tool, Tool::Probe);
    assert_eq!(state.model.schematic.document().probes.len(), 1);
}

/// A probe beside a net label puts its flag in the free room nearest the
/// dot, never over the label, on a stem that crosses none of its text; the
/// flag's usual spot, up and to the right, is where the label stands.
#[test]
fn a_probe_flag_stands_off_the_net_label_beside_it() {
    use crate::schematic::view::context_menu::execute_context_action;
    use rspice_design::schematic::probe::{PROBE_FLAG_STEM, flag_tag_at, flag_text_size};
    use rspice_schematic_editor::view::context_menu::ContextAction;
    use rspice_schematic_editor::view::net_labels::world_bounds;

    let click = Point::new(64, 22);
    let mut state = wire_menu_host(click);
    saving_selected_only(&mut state);
    let symbol_context = schematic_symbol_context(&state);
    execute_context_action(
        ContextAction::Probe,
        &mut canvas_parts(&mut state),
        click,
        &symbol_context,
    );

    let document = state.model.schematic.document();
    let probe = &document.probes[0];
    assert_eq!(probe.position, Point::new(64, 20));
    let (min, max) = world_bounds(&document.net_labels[0]);
    let meets = |tag: rspice_design::schematic::label_layout::LayoutRect| {
        tag.min.x < max.x as f32
            && min.x as f32 <= tag.max.x
            && tag.min.y < max.y as f32
            && min.y as f32 <= tag.max.y
    };
    let name = "OUT".chars().count();
    assert!(
        meets(flag_tag_at(
            probe.position,
            PROBE_FLAG_STEM,
            flag_text_size(name)
        )),
        "the usual spot is the label's"
    );
    assert!(
        !meets(probe.flag_tag(name)),
        "the flag stands off the label: {:?} vs {min:?}..{max:?}",
        probe.flag_stem
    );
    // The stem, from the dot to the tag, crosses no letter of the label.
    let inside = |x: f32, y: f32| {
        x > min.x as f32 + 1.0
            && x < max.x as f32 - 1.0
            && y > min.y as f32 + 1.0
            && y < max.y as f32 - 1.0
    };
    assert!(
        (0..=32).all(|step| {
            let along = step as f32 / 32.0;
            !inside(
                probe.position.x as f32 + probe.flag_stem.x as f32 * along,
                probe.position.y as f32 + probe.flag_stem.y as f32 * along,
            )
        }),
        "the stem crosses no letter of the label: {:?}",
        probe.flag_stem
    );
}

/// A read-only view (a block descended read-only, a shipped library, safe
/// mode) still probes: the Probe tool's click is a probe rather than a
/// refused edit, it plots what the last run holds, and it writes neither a
/// marker into the drawing nor an output into the plan.
#[test]
fn a_read_only_view_probes_without_a_marker_or_a_plan_output() {
    let click = Point::new(40, 20);
    let mut state = wire_menu_host(click);
    state.model.schematic.session.read_only = true;
    hold_out_in_the_last_run(&mut state);
    let payloads_before = state
        .model
        .workspace
        .content
        .simulation_plan_payloads
        .clone();
    let symbol_context = schematic_symbol_context(&state);
    let viewport = pointer_viewport();

    let action = tool_pointer_view(&canvas_parts(&mut state)).action(
        Tool::Probe,
        &viewport,
        &symbol_context,
        viewport.schematic_to_screen(click),
    );
    let Some(ToolPointerAction::Probe(position)) = action else {
        panic!("a probe click on a read-only view is a probe, not a refused edit: {action:?}");
    };
    handle_probe_click(
        &mut canvas_parts(&mut state),
        position,
        &symbol_context,
        ProbePlot::Replace,
    );

    assert_eq!(
        plot_request(&state),
        Some(("V(OUT)".to_owned(), ProbePlot::Replace, "V(OUT)".to_owned()))
    );
    assert!(state.model.schematic.document().probes.is_empty());
    assert!(!state.model.schematic.can_undo());
    assert_eq!(
        state.model.workspace.content.simulation_plan_payloads,
        payloads_before
    );
}

/// The net inspector's Plot, pressed before a run under the default Save
/// all, which keeps the net anyway, flags the net as a probe click does and
/// writes no output to the plan: the flag has the next run plot the net,
/// and taking it off drops that. Under Selected only it keeps no marker, so
/// the output it saves is the plan's and the next run saves it, where a
/// probe-owned output with no marker behind it would be dropped. An output
/// a probe once owned becomes the plan's the same way.
#[test]
fn the_net_inspector_plot_before_a_run_is_saved_by_the_next_run() {
    use crate::state::SavedOutputOrigin;
    let next_run_saves_out = |state: &DesignTestHost| {
        let plan_id = state
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("stable plan")
            .id();
        let effective =
            rspice_simulation::output_contract::selection::effective_plan_saved_outputs(
                state.model.sim_setup.save_policy.output_selection_mode,
                saved_outputs(state),
                &state.model.schematic.document().probes,
                &[],
                plan_id,
            )
            .expect("the plan resolves its outputs");
        effective
            .iter()
            .any(|output| normalized_probe_expression(&output.source_expression) == "v(out)")
    };

    let mut state = wire_menu_host(Point::new(40, 22));
    toggle_probe_with_feedback(&mut canvas_parts(&mut state), "OUT", "V(OUT)");
    assert!(
        saved_outputs(&state).is_empty(),
        "Save all keeps it already"
    );
    let flags: Vec<_> = state
        .model
        .schematic
        .document()
        .probes
        .iter()
        .map(|probe| (probe.id, probe.source_expression.clone()))
        .collect();
    assert_eq!(
        flags
            .iter()
            .map(|(_, signal)| signal.as_deref())
            .collect::<Vec<_>>(),
        [Some("V(OUT)")],
        "one flag on the net, as a probe click leaves"
    );
    assert!(
        next_run_saves_out(&state),
        "the flag has the next run keep it"
    );
    assert_eq!(
        state.prompt_text(),
        Some("V(OUT) is plotted after the next run.")
    );
    state.model.schematic.remove_probes(&[flags[0].0]);
    assert!(
        !next_run_saves_out(&state),
        "taking the flag off drops the plot it waited for"
    );

    let mut state = DesignTestHost::default();
    saving_selected_only(&mut state);
    toggle_probe_with_feedback(&mut canvas_parts(&mut state), "OUT", "V(OUT)");
    assert_eq!(saved_outputs(&state).len(), 1);
    assert_eq!(saved_outputs(&state)[0].origin, SavedOutputOrigin::Plan);
    assert!(next_run_saves_out(&state));

    let mut state = DesignTestHost::default();
    saving_selected_only(&mut state);
    request_probe_signal(
        &mut canvas_parts(&mut state),
        &OccurrenceProbeSpelling::verbatim("V(OUT)"),
        ProbePlot::Show,
    );
    assert_eq!(
        saved_outputs(&state)[0].origin,
        SavedOutputOrigin::SchematicProbe
    );
    assert!(!next_run_saves_out(&state), "no marker owns it");
    toggle_probe_with_feedback(&mut canvas_parts(&mut state), "OUT", "V(OUT)");
    assert_eq!(saved_outputs(&state).len(), 1);
    assert_eq!(saved_outputs(&state)[0].origin, SavedOutputOrigin::Plan);
    assert!(next_run_saves_out(&state));
}

/// A cell open on its own is neither the root the plan simulates nor a
/// block descended from it, so its OUT is not the run's OUT: a probe click,
/// the net's Plot V and a pick there name the root and how to reach the
/// cell from it, and plot, save and pick nothing. Descended into from the
/// root, the same wire is the run's `x1.out`.
#[test]
fn a_cell_open_on_its_own_is_not_probed_as_the_simulated_root() {
    use crate::state::{CellViewRef, InstancePath, SchematicState};
    use crate::workbench::design::navigator::hierarchy_tree::open_occurrence;
    use crate::workbench::design::navigator::tests::{add_master, placed};
    use rspice_app_workbench::workbench::state::schematic_pick::PickKind;

    // The root draws OUT and places X1 of work/amp, which draws its own OUT;
    // the last run holds the root's.
    let click = Point::new(40, 20);
    let mut state = wire_menu_host(click);
    hold_out_in_the_last_run(&mut state);
    let root = state.model.workspace.content.active_view.clone();
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(placed(101, "X1", "work", "amp"));
    state.sync_active_schematic_to_workspace();
    let mut amp = SchematicState::default();
    let drawing = amp.document_mut_for_test();
    drawing
        .wires
        .push(Wire::new(91, vec![Point::new(0, 20), Point::new(80, 20)]));
    drawing
        .net_labels
        .push(NetLabel::new(92, Point::new(70, 20), "OUT"));
    add_master(&mut state.model, "work", "amp", amp);
    state.open_workspace_view(CellViewRef::new("work", "amp", "schematic"));
    let symbol_context = schematic_symbol_context(&state);
    let refusal = format!(
        "the test simulates {0}, and amp is open on its own: open {0} and descend into amp.",
        root.cell
    );

    handle_probe_click(
        &mut canvas_parts(&mut state),
        click,
        &symbol_context,
        ProbePlot::Show,
    );
    assert_eq!(
        plot_request(&state),
        None,
        "the root's V(OUT) is not plotted"
    );
    assert!(saved_outputs(&state).is_empty(), "nothing is saved");
    assert!(state.model.schematic.document().probes.is_empty());
    assert_eq!(
        state.prompt_text(),
        Some(format!("Nothing probed: {refusal}").as_str())
    );

    toggle_probe_with_feedback(&mut canvas_parts(&mut state), "OUT", "V(OUT)");
    assert_eq!(plot_request(&state), None);
    assert!(saved_outputs(&state).is_empty());
    assert_eq!(
        state.prompt_text(),
        Some(format!("V(OUT) not plotted: {refusal}").as_str())
    );

    assert_eq!(
        name_pick::picked_name(
            &canvas_parts(&mut state),
            click,
            PickKind::Signal,
            &symbol_context
        ),
        Err(format!("Nothing picked: {refusal}"))
    );

    // Descended into from the root, the wire is X1's OUT.
    state.open_workspace_view(root);
    open_occurrence(
        &mut state.design,
        &mut state.model,
        &mut state.workbench,
        &state.runs,
        &InstancePath::parse("/X1").expect("a drawn occurrence"),
    );
    assert_eq!(
        name_pick::picked_name(
            &canvas_parts(&mut state),
            click,
            PickKind::Signal,
            &symbol_context
        ),
        Ok("V(x1.out)".to_owned())
    );
    handle_probe_click(
        &mut canvas_parts(&mut state),
        click,
        &symbol_context,
        ProbePlot::Show,
    );
    assert_eq!(
        saved_outputs(&state)
            .iter()
            .map(|output| normalized_probe_expression(&output.source_expression))
            .collect::<Vec<_>>(),
        ["v(x1.out)"],
        "the next run saves X1's OUT: {:?}",
        state.prompt_text()
    );
}

/// After an edit the last run is of another drawing, whose generated names
/// may belong to other conductors: a probe plots nothing from it, as the
/// wires take no trace colour from it, and says why. An editable view saves
/// the signal for the next run; a read-only one only says so.
#[test]
fn a_probe_after_an_edit_plots_nothing_from_the_older_run() {
    let click = Point::new(40, 20);
    let mut state = wire_menu_host(click);
    hold_out_in_the_last_run(&mut state);
    state
        .model
        .schematic
        .add_wire(vec![Point::new(0, 100), Point::new(80, 100)]);
    state.sync_active_schematic_to_workspace();
    let symbol_context = schematic_symbol_context(&state);

    state.model.schematic.session.read_only = true;
    handle_probe_click(
        &mut canvas_parts(&mut state),
        click,
        &symbol_context,
        ProbePlot::Show,
    );
    assert_eq!(
        plot_request(&state),
        None,
        "the older run's V(OUT) stays off"
    );
    assert_eq!(
        state.prompt_text(),
        Some("V(OUT) is not plotted: the drawing has changed since the last run.")
    );

    state.model.schematic.session.read_only = false;
    handle_probe_click(
        &mut canvas_parts(&mut state),
        click,
        &symbol_context,
        ProbePlot::Show,
    );
    assert_eq!(
        plot_request(&state),
        None,
        "the older run's V(OUT) stays off"
    );
    assert_eq!(
        saved_outputs(&state)
            .iter()
            .map(|output| normalized_probe_expression(&output.source_expression))
            .collect::<Vec<_>>(),
        ["v(out)"],
        "the next run saves it"
    );
    assert_eq!(
        state.prompt_text(),
        Some("V(OUT) is plotted after the next run: the drawing has changed since the last run.")
    );
}

/// Nets A and B on the drawing, and a run of it whose operating point,
/// the analysis shown, holds `shown` and whose transient holds `other`.
fn two_nets_and_a_run(shown: &[&str], other: &[&str]) -> DesignTestHost {
    let mut state = DesignTestHost::default();
    let document = state.model.schematic.document_mut_for_test();
    document.components.clear();
    document.wires.clear();
    for (id, y, name) in [(91, 20, "A"), (93, 60, "B")] {
        document
            .wires
            .push(Wire::new(id, vec![Point::new(0, y), Point::new(80, y)]));
        document
            .net_labels
            .push(NetLabel::new(id + 1, Point::new(70, y), name));
    }
    state.sync_active_schematic_to_workspace();
    state.model.schematic.init_undo_history();
    let waves = |names: &[&str]| {
        names
            .iter()
            .map(|name| RetainedTrace::new(*name, vec![0.0, 1.0], vec![0.0, 1.0], "#ffffff"))
            .collect::<Vec<_>>()
    };
    let mut run = crate::state::SimulationRun::new(1);
    run.add_analysis(
        crate::state::AnalysisResult::new(1, crate::state::AnalysisType::DcOp, "OP")
            .with_waveforms(waves(shown)),
    );
    run.add_analysis(
        crate::state::AnalysisResult::new(2, crate::state::AnalysisType::Transient, "TRAN")
            .with_waveforms(waves(other)),
    );
    state.model.simulation.retained.runs.insert(0, run);
    state.model.simulation.place_shown_run(Some(0));
    state.model.simulation.view.active_analysis_idx = Some(0);
    run_is_of_the_drawing(&mut state);
    state
}

/// A two-net probe plots its difference on the analysis both nets' traces
/// come from, as a single net's probe follows its trace, not on the
/// analysis shown; two nets held only in different analyses plot nothing,
/// and a notice says why.
#[test]
fn a_two_net_probe_plots_where_its_nets_are() {
    let drag = |state: &mut DesignTestHost| {
        let symbol_context = schematic_symbol_context(state);
        probe_difference(
            &mut canvas_parts(state),
            Point::new(40, 20),
            Point::new(40, 60),
            &symbol_context,
        );
        state
            .workbench
            .outbox
            .peek::<PlotProbedDifference>()
            .map(|probed| probed.on)
    };

    let mut state = two_nets_and_a_run(&[], &["V(A)", "V(B)"]);
    let run = &state.model.simulation.retained.runs[0];
    let transient = rspice_results::result_presentation::AnalysisPresentationKey::new(
        run.dataset_id,
        &run.analyses[1],
    );
    assert_eq!(drag(&mut state), Some(DifferencePlot::Analysis(transient)));

    let mut state = two_nets_and_a_run(&["V(A)"], &["V(B)"]);
    assert_eq!(drag(&mut state), None);
    assert_eq!(
        state.prompt_text(),
        Some("V(A) - V(B) is not plotted: V(A) and V(B) are in different analyses of the run.")
    );
}

/// An Alt-click on a part plots the power it absorbs from the analysis that
/// holds its voltages and its current: their product at an instant, half the
/// real part of the one amplitude by the conjugate of the other after an AC
/// analysis. Values that are no voltages and currents, or that two analyses
/// hold between them, make no power, and the reason is said.
#[test]
fn an_alt_click_plots_the_power_the_analysis_has() {
    use crate::state::AnalysisType;

    let probe = |kind: AnalysisType, shown: &[&str], other: &[&str]| {
        let mut state = two_nets_and_a_run(shown, other);
        let part = Component::new(95, ComponentType::Resistor, Point::new(40, 40))
            .with_name_value("R1", "1k");
        let symbols = schematic_symbol_context(&state);
        let ends = part.terminal_positions_resolved(symbols.resolved_symbol(&part));
        let document = state.model.schematic.document_mut_for_test();
        for (index, (_, at)) in ends.iter().enumerate() {
            let far = Point::new(at.x, at.y + 60);
            document.wires[index].points = vec![*at, far];
            document.net_labels[index].pos = far;
        }
        document.components.push(part);
        state.model.schematic.bump_topology_version();
        run_is_of_the_drawing(&mut state);
        let run = &mut state.model.simulation.retained.runs[0];
        run.analyses[1].analysis_type = kind;
        let on = rspice_results::result_presentation::AnalysisPresentationKey::new(
            run.dataset_id,
            &run.analyses[1],
        );
        let symbols = schematic_symbol_context(&state);
        probe_power(&mut canvas_parts(&mut state), Point::new(40, 40), &symbols);
        match state.workbench.outbox.peek::<PlotProbedDifference>() {
            Some(probed) => {
                assert_eq!(probed.on, DifferencePlot::Analysis(on));
                probed.expression.clone()
            }
            None => state.prompt_text().expect("a reason").to_owned(),
        }
    };
    let all = ["V(A)", "V(B)", "I(R1)"];

    assert_eq!(
        probe(AnalysisType::Transient, &[], &all),
        "(V(A) - V(B)) * I(R1)"
    );
    assert_eq!(
        probe(AnalysisType::Ac, &[], &all),
        "0.5 * real((V(A) - V(B)) * conj(I(R1)))"
    );
    assert_eq!(
        probe(AnalysisType::Noise, &[], &all),
        "P(R1) is not plotted: power is read from an operating point, a DC sweep, a transient or an AC analysis."
    );
    assert_eq!(
        probe(AnalysisType::Ac, &["V(A)", "V(B)"], &["I(R1)"]),
        "P(R1) is not plotted: the voltages and the current of R1 are in different analyses of the run."
    );
}
