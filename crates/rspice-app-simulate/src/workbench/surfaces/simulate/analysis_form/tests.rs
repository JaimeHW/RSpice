//! What the per-analysis forms promise, checked by rendering them.
//!
//! Split from `analysis_form.rs` so the forms and the contract they are held
//! to are separate files: the assertions here render a form off-screen and
//! read the text it painted, which is a different concern from painting it and
//! is the half that grows every time a form makes a new claim.

use super::envelope::ENVELOPE_FIELD_LABELS;
use super::harmonic_balance::HB_FIELD_LABELS;
use super::noise::NOISE_FIELD_LABELS;
use super::operating_point::{
    OP_INITIAL_GUESS_CHOICES, OP_NODE_INITIALIZATION_CHOICES, op_initial_guess_disabled,
    op_node_initialization_disabled, op_startup_indices_compatible,
};
use super::pss::{PSS_ENGINE_DEFAULT_METHOD, PSS_FIELD_LABELS, pss_integration_method_choices};
use super::transfer_function::XF_FIELD_LABELS;
#[cfg(not(target_arch = "wasm32"))]
use super::transfer_function::XF_INFER_LABEL;
use super::*;
#[cfg(not(target_arch = "wasm32"))]
use rspice_ui_kit::raster::HeadlessContext as _;

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn hbnoise_form_exposes_source_reference_when_noise_figure_is_enabled() {
    let mut setup = crate::simulation::plan::HbNoiseDraft::default();
    for enabled in [false, true] {
        setup.noise_figure = enabled;
        let (_, painted) =
            render_analysis_form(AnalysisDraft::Hbnoise(setup.clone()), FormNames::default());
        for field in ["Source resistor", "Reference temperature (K)"] {
            assert_eq!(
                painted.iter().filter(|text| text.as_str() == field).count(),
                usize::from(enabled),
                "{field}: {painted:?}"
            );
        }
    }
}
#[cfg(not(target_arch = "wasm32"))]
use crate::simulation::dialog::HbDialogState;
use crate::simulation::plan::AnalysisKind;
#[cfg(not(target_arch = "wasm32"))]
use rspice_simulation_contract::hb_draft::HbConfig;

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn the_accuracy_row_names_its_preset_and_reads_custom_over_a_bound_set_by_hand() {
    use rspice_simulation_contract::accuracy::TransientAccuracy;
    let shown = |accuracy, max_step: &str, stated: Vec<&'static str>| {
        let mut draft = AnalysisDraft::Transient(crate::workbench::app_state::TranSetup {
            accuracy,
            max_step: max_step.to_owned(),
            ..Default::default()
        });
        let facts = TestFacts {
            accuracy: AccuracyFacts {
                stated,
                options_preset: "Balanced".to_owned(),
            },
            ..Default::default()
        };
        render_analysis_form_knowing(
            &mut draft,
            FormNames::default(),
            &[],
            None,
            VIEWPORT_HEIGHT,
            &facts,
        )
        .1
    };
    let conservative = Some(TransientAccuracy::Conservative);
    for (accuracy, max_step, stated, expected) in [
        (None, "auto", vec![], "Options page"),
        (conservative, "auto", vec![], "Conservative"),
        (conservative, "1u", vec![], "Custom"),
        (conservative, "auto", vec!["Truncation bound"], "Custom"),
    ] {
        let painted = shown(accuracy, max_step, stated.clone());
        assert!(
            painted.iter().any(|text| text == expected),
            "{accuracy:?} {max_step} {stated:?}: {painted:?}"
        );
    }
}

#[test]
fn operating_point_startup_choices_match_the_execution_contract() {
    for initial_guess in 0..OP_INITIAL_GUESS_CHOICES.len() {
        let disabled = op_node_initialization_disabled(initial_guess);
        for node_initialization in 0..OP_NODE_INITIALIZATION_CHOICES.len() {
            assert_eq!(
                disabled
                    .iter()
                    .any(|(disabled_idx, _)| *disabled_idx == node_initialization),
                !op_startup_indices_compatible(initial_guess, node_initialization),
            );
        }
    }
    assert!(
        op_initial_guess_disabled(1, false, false)
            .iter()
            .any(|(index, _)| *index == 1),
        "previous-state policy remains disabled without bound evidence"
    );
    let old_revision = op_initial_guess_disabled(1, false, true);
    assert!(old_revision.iter().any(|(index, _)| *index == 1));
    assert!(!old_revision.iter().any(|(index, _)| *index == 4));
}

/// Render one analysis form off-screen: the height it occupied, and every
/// line of text it painted.
///
/// The painted text is what lets a test read a *rendered* label rather than
/// the constant behind it. A form that stopped asking
/// [`sweep_point_field_label`] what its point field is called would still
/// satisfy an assertion about the resolver, and would still paint the wrong
/// units beside the mode selector.
#[cfg(not(target_arch = "wasm32"))]
fn render_analysis_form(draft: AnalysisDraft, noise_domain: FormNames<'_>) -> (f32, Vec<String>) {
    render_analysis_form_against(draft, noise_domain, &[])
}

/// Render one analysis form off-screen against a design that places the given
/// RF ports.
#[cfg(not(target_arch = "wasm32"))]
fn render_analysis_form_against(
    mut draft: AnalysisDraft,
    noise_domain: FormNames<'_>,
    placed_rf_ports: &[crate::simulation::placed_sources::PlacedRfPort],
) -> (f32, Vec<String>) {
    render_analysis_form_into(
        &mut draft,
        noise_domain,
        placed_rf_ports,
        None,
        VIEWPORT_HEIGHT,
    )
}

/// The viewport every geometry assertion is measured in. A form taller than
/// this still lays out, but egui does not paint a widget it can see is
/// off-screen, so a test reading painted text from the bottom of a long form
/// has to say how tall a viewport it is reading.
#[cfg(not(target_arch = "wasm32"))]
const VIEWPORT_HEIGHT: f32 = 600.0;

/// The same render, keeping the draft the form edited.
///
/// A form is a mutation as much as a painting, and what it did *not* write is
/// as much of its contract as what it painted.
#[cfg(not(target_arch = "wasm32"))]
fn render_analysis_form_into(
    draft: &mut AnalysisDraft,
    noise_domain: FormNames<'_>,
    placed_rf_ports: &[crate::simulation::placed_sources::PlacedRfPort],
    tf_inference: Option<&Result<TfRunConfig, String>>,
    viewport_height: f32,
) -> (f32, Vec<String>) {
    render_analysis_form_knowing(
        draft,
        noise_domain,
        placed_rf_ports,
        tf_inference,
        viewport_height,
        &TestFacts::default(),
    )
}

/// The same render, with what the form reads from its test.
#[cfg(not(target_arch = "wasm32"))]
fn render_analysis_form_knowing(
    draft: &mut AnalysisDraft,
    noise_domain: FormNames<'_>,
    placed_rf_ports: &[crate::simulation::placed_sources::PlacedRfPort],
    tf_inference: Option<&Result<TfRunConfig, String>>,
    viewport_height: f32,
    facts: &TestFacts,
) -> (f32, Vec<String>) {
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let mut height = 0.0;
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(964.0, viewport_height),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    let top = ui.cursor().top();
                    form(
                        ui,
                        draft,
                        QuantityPresentationPolicy::default(),
                        UiNumberLocale::default(),
                        CircuitSources {
                            names: &["VIN_AM".to_owned(), "VIN_IQ".to_owned()],
                            reading: false,
                        },
                        placed_rf_ports,
                        noise_domain,
                        tf_inference,
                        OpContextAvailability::default(),
                        facts,
                    );
                    height = ui.cursor().top() - top;
                });
        },
    );
    let painted = painted_lines(&output.shapes);
    // A form repeats rows, one port or tone after another. Two of one identity
    // are one field to the keyboard, and egui writes that over them.
    assert!(
        !painted.iter().any(|line| line.contains("use of widget ID")),
        "two fields of a form are one widget: {painted:?}"
    );
    (height, painted)
}

/// Every line of text a rendered frame painted, in paint order.
#[cfg(not(target_arch = "wasm32"))]
fn painted_lines(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
    fn collect(shape: &egui::epaint::Shape, lines: &mut Vec<String>) {
        match shape {
            egui::epaint::Shape::Text(text) => lines.push(text.galley.job.text.clone()),
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, lines);
                }
            }
            _ => {}
        }
    }
    let mut lines = Vec::new();
    for clipped in shapes {
        collect(&clipped.shape, &mut lines);
    }
    lines
}

#[test]
fn pss_integration_methods_are_the_engines_own() {
    assert_eq!(
        pss_integration_method_choices(),
        [
            PSS_ENGINE_DEFAULT_METHOD,
            "Trapezoidal",
            "Backward Euler",
            "Gear-2 (BDF)",
            "Trap/Gear (auto)",
        ],
        "the chooser offers the engine's own methods, in the engine's order"
    );
}

/// Every solver control the form owns is painted, once.
///
/// Read off the render rather than off [`HB_FIELD_LABELS`]: a form that
/// stopped drawing a row would still satisfy an assertion about the constant.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn every_hb_solver_control_is_painted_by_the_form() {
    let setup = HbDialogState::from_config(&HbConfig::default());
    let (_, painted) =
        render_analysis_form(AnalysisDraft::HarmonicBalance(setup), FormNames::default());
    for label in HB_FIELD_LABELS {
        assert_eq!(
            painted.iter().filter(|line| *line == label).count(),
            1,
            "the HB form paints {label} exactly once: {painted:?}"
        );
    }
}

/// Where a form pairs a point count with a graded [`SWEEP_KINDS`] mode,
/// select that mode on the form's own draft. `false` means this kind has no
/// graded sweep at all.
#[cfg(not(target_arch = "wasm32"))]
fn select_graded_sweep_mode(draft: &mut AnalysisDraft, mode: usize) -> bool {
    match draft {
        AnalysisDraft::Ac(setup) => setup.sweep = mode,
        AnalysisDraft::Disto(setup) => setup.sweep.sweep = mode,
        AnalysisDraft::AcMismatch(setup) => setup.sweep.sweep = mode,
        AnalysisDraft::Stb(setup) | AnalysisDraft::Hbstb(setup) | AnalysisDraft::Pstb(setup) => {
            setup.sweep_type_idx = mode
        }
        AnalysisDraft::SParameter(setup) => setup.sweep_type_idx = mode,
        AnalysisDraft::Pac(setup) | AnalysisDraft::Hbac(setup) => setup.sweep_type_idx = mode,
        AnalysisDraft::Pnoise(setup) => setup.sweep_type_idx = mode,
        AnalysisDraft::Pxf(setup) => setup.sweep_type_idx = mode,
        AnalysisDraft::Hbsp(setup) | AnalysisDraft::Psp(setup) => setup.sweep.sweep = mode,
        AnalysisDraft::Hbnoise(setup) => setup.sweep.sweep = mode,
        AnalysisDraft::Qpac(setup) => setup.sweep.sweep = mode,
        AnalysisDraft::Qpnoise(setup) => setup.sweep.sweep = mode,
        AnalysisDraft::Qpxf(setup) => setup.sweep.sweep = mode,
        AnalysisDraft::Qpsp(setup) => setup.sweep.sweep = mode,
        AnalysisDraft::Sensitivity(setup) => setup.ac_sweep_idx = mode,
        _ => return false,
    }
    true
}

/// Every form that grades its sweep names its point field after the mode
/// selected beside it, and no form paints the ungraded spelling.
///
/// A bare `Points` beside the three-mode selector is a false unit in two modes
/// out of three, and it fails silently: nothing refuses the run, no diagnostic
/// names it, and the sweep simply resolves to the wrong density by the span of
/// the decade or octave range. The grid the engine actually builds is the
/// shared SPICE one (see
/// `services::simulation_runner::helpers::generate_freq_points_with_abort`,
/// where `dec` counts per decade, `oct` per octave and `lin` is the whole
/// count), so `lin` really does mean the total.
///
/// The assertion reads the *painted* text rather than the resolver, so a
/// form that goes back to a literal fails here instead of passing on the
/// owner's behalf.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn every_graded_sweep_form_names_what_a_point_is() {
    let graded_labels = (0..SWEEP_KINDS.len())
        .map(sweep_point_field_label)
        .collect::<Vec<_>>();
    let mut graded = Vec::new();
    for kind in AnalysisKind::ALL {
        if !select_graded_sweep_mode(&mut AnalysisDraft::for_kind(kind), 0) {
            // A form with no graded sweep must not paint a point field at
            // all, in either spelling — otherwise this test would skip a
            // form that quietly grew one. The noise form is the one
            // deliberate exception: its sweep is a typed enum rather than a
            // `SWEEP_KINDS` index, resolved by `noise_point_field_label`
            // and pinned by `noise_sweep_modes_are_graded_the_way_the_shared_sweep_is`.
            if kind == AnalysisKind::Noise {
                continue;
            }
            let painted =
                render_analysis_form(AnalysisDraft::for_kind(kind), FormNames::default()).1;
            for label in graded_labels.iter().chain([&SWEEP_POINT_NEUTRAL_LABEL]) {
                assert!(
                    !painted.iter().any(|line| line == label),
                    "{kind:?} paints a `{label}` row but no graded sweep reaches it"
                );
            }
            continue;
        }
        graded.push(kind);
        for (mode, expected) in graded_labels.iter().enumerate() {
            let mut draft = AnalysisDraft::for_kind(kind);
            assert!(select_graded_sweep_mode(&mut draft, mode));
            let painted = render_analysis_form(draft, FormNames::default()).1;
            assert!(
                painted.iter().any(|line| line == expected),
                "{kind:?} in {} mode painted no `{expected}` row: {painted:?}",
                SWEEP_KINDS[mode]
            );
            assert!(
                !painted.iter().any(|line| line == SWEEP_POINT_NEUTRAL_LABEL),
                "{kind:?} in {} mode still paints the ungraded `{SWEEP_POINT_NEUTRAL_LABEL}`",
                SWEEP_KINDS[mode]
            );
        }
    }
    assert_eq!(
        graded,
        [
            AnalysisKind::Ac,
            AnalysisKind::Sensitivity,
            AnalysisKind::Stb,
            AnalysisKind::SParameter,
            AnalysisKind::Pac,
            AnalysisKind::Pnoise,
            AnalysisKind::Pxf,
            AnalysisKind::Pstb,
            AnalysisKind::Disto,
            AnalysisKind::Hbsp,
            AnalysisKind::Hbnoise,
            AnalysisKind::Psp,
            AnalysisKind::Qpac,
            AnalysisKind::Qpnoise,
            AnalysisKind::Qpxf,
            AnalysisKind::Hbac,
            AnalysisKind::AcMismatch,
            AnalysisKind::Qpsp,
            AnalysisKind::Hbstb,
        ],
        "a new graded sweep form has to be added to `select_graded_sweep_mode` \
             before this test can see it"
    );
}

/// Every kind the catalog offers draws a form with something in it.
///
/// A kind reaches the catalog by being added to `AnalysisKind::ALL`, and the
/// form dispatch is a separate match: a kind can therefore be offered, be
/// insertable, validate, and run, while its panel is blank — which is what the
/// reader would see after picking it. Nothing else notices, because every
/// other test about a form names the form it is about.
///
/// Painted text rather than height, because an empty form still allocates the
/// panel it was given.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn every_catalog_kind_draws_a_form() {
    let mut blank = Vec::new();
    for kind in AnalysisKind::ALL {
        let (height, painted) =
            render_analysis_form(AnalysisDraft::for_kind(kind), FormNames::default());
        if painted.is_empty() || height <= 0.0 {
            blank.push(format!("{} ({kind:?})", kind.label()));
        }
    }
    assert!(
        blank.is_empty(),
        "catalog kinds whose form paints nothing:\n  {}",
        blank.join("\n  ")
    );
}

/// Every loop-stability form designates its probe the same way.
///
/// STB, and its loop around a harmonic-balance or a PSS steady state, break
/// the same loop at the same element, and for a long time only one of them
/// said so: the periodic probe was free text, so a name that matched nothing
/// on the drawing produced a run that failed in the solver against a source
/// the schematic had never held. Rendering both and reading
/// the hint is what proves the field is the picker rather than a text box that
/// happens to hold the same string — the hint is derived from the placed list,
/// and a free-text field has nothing to derive it from.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn both_loop_stability_forms_offer_the_probes_the_drawing_holds() {
    use crate::simulation::dialog::StbProbeReference;
    use crate::workbench::app_state::design_names::DesignNames;

    let design = DesignNames::listed(
        "amp",
        vec!["0".to_owned()],
        Vec::new(),
        Vec::new(),
        vec!["VLOOP1".to_owned()],
    );
    let names = FormNames {
        names: &design,
        variables: &[],
    };
    for kind in [AnalysisKind::Stb, AnalysisKind::Hbstb, AnalysisKind::Pstb] {
        let (_, painted) = render_analysis_form(AnalysisDraft::for_kind(kind), names);
        assert!(
            painted.iter().any(|line| line == "Probe"),
            "{kind:?} paints no probe row: {painted:?}"
        );
        // The design holds one placed probe, and a fresh draft has
        // not been shown a drawing, so both must report the entered form and
        // both must offer the placed one to switch to.
        assert!(
            painted.iter().any(|line| line == "entered by hand"),
            "{kind:?} must say where its probe name came from: {painted:?}"
        );
    }

    // And the placed count is what the hint states once a probe is chosen,
    // for both forms, from the one resolver.
    let mut stb = AnalysisDraft::for_kind(AnalysisKind::Stb);
    let AnalysisDraft::Stb(setup) = &mut stb else {
        unreachable!("for_kind returns the draft of the kind it was given");
    };
    setup.probe_source = "VLOOP1".to_owned();
    setup.probe_reference = StbProbeReference::Placed;
    let mut pstb = AnalysisDraft::for_kind(AnalysisKind::Pstb);
    let AnalysisDraft::Pstb(setup) = &mut pstb else {
        unreachable!("for_kind returns the draft of the kind it was given");
    };
    setup.probe_source = "VLOOP1".to_owned();
    setup.probe_reference = StbProbeReference::Placed;

    for draft in [stb, pstb] {
        let kind = draft.kind();
        let (_, painted) = render_analysis_form(draft, names);
        assert!(
            painted.iter().any(|line| line == "1 placed"),
            "{kind:?} must state how many probes the drawing holds: {painted:?}"
        );
    }
}

/// A design that places the given RF ports, resolved through the one
/// derivation the navigator and the studio also read.
#[cfg(not(target_arch = "wasm32"))]
fn placed_ports(ports: &[(&str, &str)]) -> Vec<crate::simulation::placed_sources::PlacedRfPort> {
    let mut schematic = crate::state::SchematicState::default();
    schematic.document_mut_for_test().components = ports
        .iter()
        .enumerate()
        .map(|(index, (name, params))| {
            let mut component = crate::state::Component::new(
                index as u64 + 1,
                crate::state::ComponentType::RfPort,
                crate::state::Point::origin(),
            )
            .with_name_value(*name, "");
            component.params = (*params).to_owned();
            component
        })
        .collect();
    crate::simulation::placed_sources::placed_rf_ports(&schematic, None)
}

/// A fresh S-parameter setup, as inserting the analysis produces one.
#[cfg(not(target_arch = "wasm32"))]
fn sp_setup() -> crate::simulation::dialog::SpDialogState {
    let mut draft = AnalysisDraft::for_kind(AnalysisKind::SParameter);
    let AnalysisDraft::SParameter(setup) = &mut draft else {
        unreachable!("for_kind returns the draft of the kind it was given");
    };
    setup.ensure_initialized();
    setup.clone()
}

/// The S-parameter form asks the design which declaration owns its ports, and
/// a form nobody has told takes the design's answer: an RF bench reads its
/// placed ports, a netlist-first sheet keeps the node table.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn the_port_source_defaults_to_whichever_declaration_the_design_makes() {
    let bench = placed_ports(&[("P1", "port=1 z0=50"), ("P2", "port=2 z0=75")]);
    let (_, painted) = render_analysis_form_against(
        AnalysisDraft::SParameter(sp_setup()),
        FormNames::default(),
        &bench,
    );
    assert!(
        painted.iter().any(|line| line == "From placed RF ports"),
        "a design that places ports enters placed mode: {painted:?}"
    );
    assert!(
        !painted.iter().any(|line| line == "Node +"),
        "and the ad-hoc node table goes quiet: {painted:?}"
    );

    let (_, painted) =
        render_analysis_form(AnalysisDraft::SParameter(sp_setup()), FormNames::default());
    assert!(
        painted.iter().any(|line| line == "Ad-hoc node ports"),
        "a design that places none keeps the node table: {painted:?}"
    );
    assert!(painted.iter().any(|line| line == "Node +"), "{painted:?}");
}

/// The placed rows are the derivation's, read-only: number, reference, and
/// what the port does behind which impedance.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn placed_mode_states_each_placed_port_without_offering_to_edit_it() {
    let bench = placed_ports(&[("PIN", "port=1 ac_mag=1 z0=50"), ("POUT", "port=2 z0=75")]);
    let (_, painted) = render_analysis_form_against(
        AnalysisDraft::SParameter(sp_setup()),
        FormNames::default(),
        &bench,
    );

    for expected in [
        "Port 1",
        "Port 2",
        "PIN",
        "POUT",
        "AC drive \u{00b7} Z0 50",
        "term \u{00b7} Z0 75",
    ] {
        assert!(
            painted.iter().any(|line| line == expected),
            "the placed roster must state {expected:?}: {painted:?}"
        );
    }
    assert!(
        !painted.iter().any(|line| line == "+ Add port"),
        "the design owns the roster, so the form does not add to it: {painted:?}"
    );
}

/// Every placed-mode refusal is stated on the form, beside the ports it is
/// about, in the same words dispatch refuses with.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_placed_roster_that_cannot_run_says_so_on_the_form() {
    let mut setup = sp_setup();
    setup.port_source_idx = Some(crate::simulation::dialog::SpPortSource::Placed.index());

    for (ports, expected) in [
        (vec![("PA", "port=1"), ("PB", "port=1")], "port number 1"),
        (vec![("PA", "port=1"), ("PB", "port=3")], "skip port 2"),
        (Vec::new(), "the sheet places none"),
    ] {
        let placed = placed_ports(&ports);
        let reason = crate::simulation::dialog::sp::port_roster_error(&setup, &placed)
            .expect("this roster cannot run");
        assert!(reason.contains(expected), "{reason}");

        let (_, painted) = render_analysis_form_against(
            AnalysisDraft::SParameter(setup.clone()),
            FormNames::default(),
            &placed,
        );
        assert!(
            painted.contains(&reason),
            "the form must state the refusal dispatch will give: {painted:?}"
        );
    }
}

/// Ad-hoc mode beside placed ports states the true consequence: the deck's own
/// `P` cards are what the run measures, so the table below would not be used.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn ad_hoc_mode_beside_placed_ports_states_that_the_table_is_not_what_runs() {
    let mut setup = sp_setup();
    setup.port_source_idx = Some(crate::simulation::dialog::SpPortSource::AdHoc.index());
    let bench = placed_ports(&[("P1", "port=1"), ("P2", "port=2")]);

    let reason = crate::simulation::dialog::sp::port_roster_error(&setup, &bench)
        .expect("two declarations of one thing is no run");
    assert!(reason.contains("would not be used"), "{reason}");

    // The node table plus its advisory runs past a 600-point viewport, and
    // egui does not paint what it can see is off-screen.
    let (_, painted) = render_analysis_form_into(
        &mut AnalysisDraft::SParameter(setup),
        FormNames::default(),
        &bench,
        None,
        1200.0,
    );
    assert!(painted.contains(&reason), "{painted:?}");
    assert!(
        painted.iter().any(|line| line == "Node +"),
        "the table stays visible, because switching back to it is a real answer: {painted:?}"
    );
}

/// Drawing the form must not record a choice nobody made: an untouched row
/// leaves the analysis following the design.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn drawing_the_form_does_not_stamp_a_port_source_choice() {
    let mut draft = AnalysisDraft::SParameter(sp_setup());
    render_analysis_form_into(
        &mut draft,
        FormNames::default(),
        &placed_ports(&[("P1", "port=1"), ("P2", "port=2")]),
        None,
        VIEWPORT_HEIGHT,
    );
    let AnalysisDraft::SParameter(setup) = &mut draft else {
        unreachable!("the draft is the one just built");
    };
    assert_eq!(
        setup.port_source_idx, None,
        "an untouched row leaves the choice to the design"
    );
}

// ------------------------------------------------- the transfer-function deck

/// Render the transfer-function form against one deck reading, optionally
/// pressing one of the controls it publishes.
///
/// The press is delivered by the AccessKit action the node advertises, the way
/// the studio's own sweep delivers one, so a control that paints a label but
/// publishes nothing pressable fails here instead of passing on a rectangle's
/// behalf. Returns the last frame's painted text and the nodes it published.
#[cfg(not(target_arch = "wasm32"))]
fn xf_form_frames(
    draft: &mut AnalysisDraft,
    noise_domain: FormNames<'_>,
    inference: &Result<TfRunConfig, String>,
    press: Option<&str>,
) -> (Vec<String>, Vec<egui::accesskit::Node>) {
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();

    let pass = |draft: &mut AnalysisDraft, events: Vec<egui::Event>| {
        let output = ctx.run_headless(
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
                        form(
                            ui,
                            draft,
                            QuantityPresentationPolicy::default(),
                            UiNumberLocale::default(),
                            CircuitSources::default(),
                            &[],
                            noise_domain,
                            Some(inference),
                            OpContextAvailability::default(),
                            &TestFacts::default(),
                        );
                    });
            },
        );
        let nodes = output
            .platform_output
            .accesskit_update
            .expect("the form publishes an AccessKit tree")
            .nodes;
        (painted_lines(&output.shapes), nodes)
    };

    let (painted, nodes) = pass(draft, Vec::new());
    let Some(label) = press else {
        return (painted, nodes.into_iter().map(|(_, node)| node).collect());
    };
    let target = nodes
        .iter()
        .find(|(_, node)| node.label() == Some(label))
        .map(|(id, _)| *id)
        .unwrap_or_else(|| panic!("no node announces {label:?}"));
    pass(
        draft,
        vec![egui::Event::AccessKitActionRequest(
            egui::accesskit::ActionRequest {
                action: egui::accesskit::Action::Click,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node: target,
                data: None,
            },
        )],
    );
    let (painted, nodes) = pass(draft, Vec::new());
    (painted, nodes.into_iter().map(|(_, node)| node).collect())
}

#[cfg(not(target_arch = "wasm32"))]
fn xf_ports(draft: &AnalysisDraft) -> (String, String) {
    let AnalysisDraft::TransferFunction(setup) = draft else {
        unreachable!("the draft is the one just built");
    };
    (setup.input_source.clone(), setup.output_expression.clone())
}

/// Every editable field the form publishes, by value.
#[cfg(not(target_arch = "wasm32"))]
fn editable_values(nodes: &[egui::accesskit::Node]) -> Vec<String> {
    nodes
        .iter()
        .filter(|node| node.role() == egui::accesskit::Role::TextInput && !node.is_disabled())
        .filter_map(|node| node.value().map(str::to_owned))
        .collect()
}

/// The affordance the deck-inference decision bought: the form fills its own
/// two ports, and they stay the reader's to change.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn the_transfer_function_form_fills_both_ports_from_the_deck() {
    let inference = Ok(TfRunConfig {
        input_source: "VIN".to_owned(),
        output_expression: "V(OUT)".to_owned(),
        ..TfRunConfig::default()
    });
    let mut draft = AnalysisDraft::for_kind(AnalysisKind::TransferFunction);

    let (offered, _) = xf_form_frames(&mut draft, FormNames::default(), &inference, None);
    assert!(
        offered
            .iter()
            .any(|line| line == "This design offers input VIN and output V(OUT)."),
        "the offer states what pressing it would write: {offered:?}"
    );
    assert_eq!(
        xf_ports(&draft),
        (String::new(), String::new()),
        "painting the offer must not write it"
    );

    let (painted, nodes) = xf_form_frames(
        &mut draft,
        FormNames::default(),
        &inference,
        Some(XF_INFER_LABEL),
    );

    assert_eq!(xf_ports(&draft), ("VIN".to_owned(), "V(OUT)".to_owned()));
    let editable = editable_values(&nodes);
    assert!(
        editable.contains(&"VIN".to_owned()) && editable.contains(&"V(OUT)".to_owned()),
        "both ports stay editable after the fill: {editable:?}"
    );
    assert!(
        !painted
            .iter()
            .any(|line| line.starts_with("This design offers")),
        "the offer retires once the form already says it: {painted:?}"
    );
}

/// The two ports name the design's own source and nodes, and a name the
/// design does not hold is marked where it is typed, saying what is missing
/// from where, rather than kept for the run to fail on.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_transfer_function_port_the_design_does_not_hold_is_marked_stale() {
    use crate::workbench::app_state::design_names::DesignNames;

    let design = DesignNames::listed(
        "amp",
        vec!["0".to_owned(), "MID".to_owned(), "OUT".to_owned()],
        vec!["VDD".to_owned(), "VIN".to_owned()],
        vec!["VDD".to_owned(), "VIN".to_owned(), "R1".to_owned()],
        Vec::new(),
    );
    let names = FormNames {
        names: &design,
        variables: &[],
    };
    let inference = Ok(TfRunConfig {
        input_source: "VIN".to_owned(),
        output_expression: "V(OUT)".to_owned(),
        ..TfRunConfig::default()
    });
    let field = |nodes: &[egui::accesskit::Node], label: &str| {
        nodes
            .iter()
            .find(|node| {
                node.role() == egui::accesskit::Role::TextInput && node.label() == Some(label)
            })
            .unwrap_or_else(|| panic!("{label} publishes no field"))
            .clone()
    };

    let mut draft = AnalysisDraft::for_kind(AnalysisKind::TransferFunction);
    let (_, filled) = xf_form_frames(&mut draft, names, &inference, Some(XF_INFER_LABEL));
    assert_eq!(xf_ports(&draft), ("VIN".to_owned(), "V(OUT)".to_owned()));
    for label in [XF_FIELD_LABELS[0], XF_FIELD_LABELS[1]] {
        assert!(
            field(&filled, label).invalid().is_none(),
            "{label}: a name the design holds is not marked"
        );
    }

    if let AnalysisDraft::TransferFunction(setup) = &mut draft {
        setup.input_source = "V9".to_owned();
        setup.output_expression = "V(OUT,vref)".to_owned();
    }
    let (painted, stale) = xf_form_frames(&mut draft, names, &inference, None);
    for (label, reason) in [
        (XF_FIELD_LABELS[0], "No source V9 in amp"),
        (XF_FIELD_LABELS[1], "No net vref in amp"),
    ] {
        let node = field(&stale, label);
        assert!(node.invalid().is_some(), "{label} is marked stale");
        assert_eq!(node.description(), Some(reason));
        assert!(
            painted.iter().any(|line| line == reason),
            "{label}: the reason is said under the field: {painted:?}"
        );
    }
    assert_eq!(
        xf_ports(&draft),
        ("V9".to_owned(), "V(OUT,vref)".to_owned()),
        "a stale name is shown, not quietly replaced"
    );
}

/// QPXF's selected sources are a set of the design's sources in one name
/// field: each is read against the design, and one it lacks is marked with
/// the fields' own sentence and kept as written.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn qpxf_selected_sources_are_read_against_the_design() {
    use crate::workbench::app_state::design_names::DesignNames;
    use rspice_simulation_contract::quasi_periodic_draft::QpxfSourceSelection;

    let design = DesignNames::listed(
        "amp",
        vec!["0".to_owned(), "OUT".to_owned()],
        vec!["VDD".to_owned(), "VIN".to_owned()],
        vec!["VDD".to_owned(), "VIN".to_owned()],
        Vec::new(),
    );
    let names = FormNames {
        names: &design,
        variables: &[],
    };
    let mut draft = AnalysisDraft::for_kind(AnalysisKind::Qpxf);
    let AnalysisDraft::Qpxf(setup) = &mut draft else {
        unreachable!("the draft is the one just built");
    };
    setup.source_selection = QpxfSourceSelection::Named;
    setup.input_sources = "VIN, V9".to_owned();
    let (painted, nodes) = xf_form_frames(&mut draft, names, &Err(String::new()), None);
    let field = nodes
        .iter()
        .find(|node| {
            node.role() == egui::accesskit::Role::TextInput
                && node.label() == Some("Selected sources")
        })
        .expect("the selected sources are one name field");
    assert!(
        field.invalid().is_some(),
        "a source the design lacks is marked"
    );
    assert_eq!(field.description(), Some("No source V9 in amp"));
    assert!(painted.iter().any(|line| line == "No source V9 in amp"));
    let AnalysisDraft::Qpxf(setup) = &draft else {
        unreachable!("the draft is the one just built");
    };
    assert_eq!(setup.input_sources, "VIN, V9", "kept as written");
}

/// A deck with a supply beside its signal generator is exactly the case an
/// inference must not answer, and the form says so where the offer would be.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn the_transfer_function_form_refuses_a_deck_that_names_no_single_input() {
    const REFUSAL: &str = "This design places 2 independent sources (VIN, VDD), so no single \
                           one is the input. Name the input source yourself.";
    let inference = Err(REFUSAL.to_owned());
    let mut draft = AnalysisDraft::for_kind(AnalysisKind::TransferFunction);

    let (painted, nodes) = xf_form_frames(&mut draft, FormNames::default(), &inference, None);

    assert!(painted.iter().any(|line| line == REFUSAL), "{painted:?}");
    let action = nodes
        .iter()
        .find(|node| node.label() == Some(XF_INFER_LABEL))
        .expect("the action is still announced, so its refusal has something to sit under");
    assert!(
        action.is_disabled(),
        "an action whose only answer is a refusal is not offered"
    );
    assert_eq!(
        xf_ports(&draft),
        (String::new(), String::new()),
        "a refused inference writes nothing"
    );
}

/// One quantity, one control: a form never paints a name twice.
///
/// An analysis form carries its own fields and, under them, the advanced
/// options that analysis owns. Both are fields in one grid, so a quantity the
/// form already owns must not reappear as an option — the PSS form shipped
/// with two `Integration method` controls, one writing `METHOD=` on the `.PSS`
/// card and one writing `.OPTIONS METHOD`, and only the first reaches a
/// shooting solve.
///
/// Compared on the quantity rather than the whole label, because an option
/// label states its key after a middle dot (`Update bound · RELTOL`) and the
/// part before it is the name a reader is choosing between. A collision there
/// is a collision on screen whether or not the keys differ.
///
/// Asked of every kind whose form declares a label table, which is every kind
/// that has one to collide with; a kind whose fields are built inline has no
/// list for this test to read and nothing for the option fields to shadow.
#[test]
fn a_form_never_paints_a_quantity_it_already_owns() {
    use crate::simulation::dialog::SimulationOptions;
    use crate::simulation::plan::AnalysisDraft;
    use crate::workbench::surfaces::simulate::advanced_options::form_rows;

    /// The name before the key, which is what a reader reads.
    fn quantity(label: &str) -> String {
        label
            .split_once(" \u{b7} ")
            .map_or(label, |(name, _)| name)
            .trim()
            .to_ascii_lowercase()
    }

    let tables: [(AnalysisKind, &[&str]); 6] = [
        (AnalysisKind::Pss, &PSS_FIELD_LABELS),
        (AnalysisKind::HarmonicBalance, &HB_FIELD_LABELS),
        (AnalysisKind::Envelope, &ENVELOPE_FIELD_LABELS),
        (AnalysisKind::Noise, &NOISE_FIELD_LABELS),
        (
            AnalysisKind::OperatingPoint,
            &super::operating_point::OP_FIELD_LABELS,
        ),
        (AnalysisKind::TransferFunction, &XF_FIELD_LABELS),
    ];

    let options = SimulationOptions::default();
    let mut collisions = Vec::new();
    for (kind, labels) in tables {
        let owned: Vec<String> = labels.iter().copied().map(quantity).collect();
        let draft = AnalysisDraft::for_kind(kind);
        for section in form_rows(kind, &draft, None, &options) {
            for row in section.rows {
                if owned.contains(&quantity(row.option.label())) {
                    collisions.push(format!(
                        "  {} paints \"{}\" as its own field and again as {}",
                        kind.label(),
                        row.option.label(),
                        row.option.key()
                    ));
                }
            }
        }
    }
    assert!(
        collisions.is_empty(),
        "two controls for one quantity on one form — suppress the option through its refusal, \
         naming the field that owns it:\n{}",
        collisions.join("\n")
    );

    // Named, so a failure reads as this case rather than as an anonymous
    // collision. Refused rather than merely unoffered: a PSS run ignores
    // `.OPTIONS METHOD` entirely, so a stored value would be a bound nothing
    // reads.
    let refusal = crate::simulation::plan::NumericOverrideOption::IntegrationMethod
        .refusal_for(AnalysisKind::Pss)
        .expect("a shooting solve reads its formula off the .PSS card");
    assert!(
        refusal.contains(".PSS card") && refusal.contains("Integration method"),
        "the refusal must name the card it is read from and the chooser that reaches it: {refusal}"
    );
    // And a kind whose transient really does read the key still carries it.
    assert_eq!(
        crate::simulation::plan::NumericOverrideOption::IntegrationMethod
            .refusal_for(AnalysisKind::Transient),
        None,
        "a transient integrates with .OPTIONS METHOD"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn envelope_initializer_form_paints_each_active_solver_control() {
    for method in [0, 1, 2] {
        let mut draft = AnalysisDraft::for_kind(AnalysisKind::Envelope);
        if let AnalysisDraft::Envelope(setup) = &mut draft {
            setup.initial_periodic_solve_idx = method;
        }
        let (_, painted) = render_analysis_form(draft, FormNames::default());
        for label in [
            "Iteration limit",
            "Relative tolerance",
            "Absolute tolerance",
            "Newton damping",
            "Solver logging",
        ] {
            assert_eq!(
                painted.iter().filter(|text| *text == label).count(),
                usize::from(method != 2),
                "{method}: {label}: {painted:?}"
            );
        }
        for label in [
            "Minimum damping",
            "Oversampling",
            "Collocation points",
            "Force Krylov",
            "GMRES restart",
            "Source stepping",
            "Exact Jacobian",
        ] {
            assert_eq!(
                painted.iter().filter(|text| *text == label).count(),
                usize::from(method == 0),
                "{method}: {label}: {painted:?}"
            );
        }
        for label in [
            "Stabilization periods",
            "Stabilization time",
            "Points per period",
            "Shooting integration",
        ] {
            assert_eq!(
                painted.iter().filter(|text| *text == label).count(),
                usize::from(method == 1),
                "{method}: {label}: {painted:?}"
            );
        }
    }
}

/// The QPSP form picks its ports from the RF ports the schematic places, and
/// names a port it lists that the schematic does not place before a run.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn the_qpsp_ports_are_picked_from_the_placed_rf_ports() {
    let bench = placed_ports(&[("PIN", "port=1 z0=50"), ("POUT", "port=2 z0=50")]);
    let qpsp = |ports: &str| {
        let mut draft = AnalysisDraft::for_kind(AnalysisKind::Qpsp);
        if let AnalysisDraft::Qpsp(setup) = &mut draft {
            setup.ports = ports.to_owned();
        }
        draft
    };
    let (_, painted) = render_analysis_form_against(qpsp(""), FormNames::default(), &bench);
    assert!(
        painted.iter().any(|line| line == "Every placed port"),
        "the empty well reports every placed port: {painted:?}"
    );
    let (_, painted) = render_analysis_form_against(qpsp("2, 3"), FormNames::default(), &bench);
    assert!(
        painted
            .iter()
            .any(|line| line == "The schematic places no port 3"),
        "{painted:?}"
    );
    let (_, painted) = render_analysis_form_against(qpsp("2, 2"), FormNames::default(), &bench);
    assert!(
        painted.iter().any(|line| line == "Port 2 is listed twice"),
        "{painted:?}"
    );
    let (_, painted) = render_analysis_form_against(qpsp(""), FormNames::default(), &[]);
    assert!(
        painted
            .iter()
            .any(|line| line == "The schematic places no RF ports"),
        "{painted:?}"
    );
}
