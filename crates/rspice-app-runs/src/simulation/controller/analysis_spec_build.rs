//! Borrow application context for headless analysis preparation.

use super::*;

pub(super) type AnalysisInputs<'a> = rspice_simulation::analysis_preparation::AnalysisInputs<
    'a,
    crate::state::SimulationRun,
    crate::state::AnalysisResult,
>;

pub(super) fn analysis_inputs(model: &Model) -> AnalysisInputs<'_> {
    AnalysisInputs {
        sim_setup: &model.sim_setup,
        schematic: model.schematic.document(),
        selected_components: &model.schematic.session.editor.selection.components,
        selection_occurrence: model.workspace.content.active_occurrence(),
        runs: &model.simulation.retained.runs,
        active_run: model.simulation.active_run().map(|run| &run.data),
        project_revision: model.workspace.content.project.revision(),
        plan_payloads: &model.workspace.content.simulation_plan_payloads,
    }
}

#[cfg(test)]
mod manifest_tests {
    use super::*;
    use crate::simulation::controller::test_host::RunTestHost;
    use crate::simulation::multi_run::{
        EnvelopeAdaptiveMode, EnvelopeExtractionPath, EnvelopeInitialPeriodicSolve,
    };
    use crate::simulation::plan::{AnalysisDraft, AnalysisKind};

    #[test]
    fn single_frequency_noise_stb_and_disto_drafts_reach_valid_worker_specs() {
        use rspice_simulation_contract::worker_spec::WorkerAnalysisSpec;

        let state = RunTestHost::default();
        for (index, noise_sweep) in [
            NoiseSweepType::Decade,
            NoiseSweepType::Octave,
            NoiseSweepType::Linear,
        ]
        .into_iter()
        .enumerate()
        {
            let noise = crate::simulation::plan::NoiseDraft {
                output: "out".into(),
                input: "VIN".into(),
                fstart: "1k".into(),
                fstop: "1k".into(),
                points: "1".into(),
                sweep: noise_sweep,
                ..Default::default()
            };
            noise.to_config().unwrap();
            let mut disto = crate::simulation::plan::DistoDraft::default();
            disto.sweep.fstart = "1k".into();
            disto.sweep.fstop = "1k".into();
            disto.sweep.points = "1".into();
            disto.sweep.sweep = index;

            let mut stb = rspice_simulation_contract::stb_draft::StbDialogState::default();
            stb.ensure_initialized();
            stb.start_freq = "1k".into();
            stb.stop_freq = "1k".into();
            stb.num_points = "1".into();
            stb.sweep_type_idx = index;

            let specs = [
                rspice_simulation::analysis_preparation::analysis_draft_spec(
                    &analysis_inputs(&state.model),
                    &AnalysisDraft::Noise(noise),
                )
                .unwrap(),
                rspice_simulation::analysis_preparation::analysis_draft_spec(
                    &analysis_inputs(&state.model),
                    &AnalysisDraft::Disto(disto),
                )
                .unwrap(),
                rspice_simulation::analysis_preparation::build_stb_spec(&stb).unwrap(),
            ];
            for spec in specs {
                spec.validate().unwrap();
                let packet = WorkerAnalysisSpec::from(&spec);
                let encoded = serde_json::to_string(&packet).unwrap();
                let restored = AnalysisSpec::from(
                    serde_json::from_str::<WorkerAnalysisSpec>(&encoded).unwrap(),
                );
                restored.validate().unwrap();
                assert_eq!(
                    serde_json::to_value(&restored).unwrap(),
                    serde_json::to_value(&spec).unwrap()
                );

                for invalid in [0.0, 999.0, f64::NAN, f64::INFINITY] {
                    let mut invalid_spec = spec.clone();
                    match &mut invalid_spec {
                        AnalysisSpec::Noise { stop_freq, .. }
                        | AnalysisSpec::Stb { stop_freq, .. }
                        | AnalysisSpec::Disto { stop_freq, .. } => *stop_freq = invalid,
                        _ => unreachable!(),
                    }
                    assert!(invalid_spec.validate().is_err(), "{invalid_spec:?}");
                }
            }
        }
    }

    #[test]
    fn noise_manifest_freezes_every_selected_field() {
        let mut state = RunTestHost::default();
        state.model.sim_setup.reference_pvt.temperature_celsius = 125.0;
        let mut draft = crate::simulation::plan::NoiseDraft::default();
        draft.output = "V(out,ref)".to_owned();
        draft.input = "VIN_EXACT".to_owned();
        draft.sweep = NoiseSweepType::ExplicitFrequencyList;
        draft.explicit_frequencies = "3, 7, 11".to_owned();
        draft.contribution_detail =
            crate::simulation::config::NoiseContributionDetail::AllContributors;
        draft.integration_mode = crate::simulation::config::NoiseIntegrationMode::OutputNoiseOnly;

        let spec = rspice_simulation::analysis_preparation::analysis_draft_spec(
            &analysis_inputs(&state.model),
            &AnalysisDraft::Noise(draft),
        )
        .expect("exact noise draft parses");
        assert!(matches!(
            spec,
            AnalysisSpec::Noise {
                output_node,
                reference_node,
                input_source,
                sweep: NoiseSweepType::ExplicitFrequencyList,
                explicit_frequencies: Some(frequencies),
                contribution_detail:
                    crate::simulation::config::NoiseContributionDetail::AllContributors,
                integration_mode:
                    crate::simulation::config::NoiseIntegrationMode::OutputNoiseOnly,
                temperature,
                ..
            } if output_node == "out"
                && reference_node == "ref"
                && input_source == "VIN_EXACT"
                && frequencies == vec![3.0, 7.0, 11.0]
                && (temperature - 398.15).abs() < 1.0e-12
        ));
    }

    #[test]
    fn disto_manifest_freezes_its_owned_sweep() {
        let state = RunTestHost::default();

        let mut draft = crate::simulation::plan::DistoDraft::default();
        draft.sweep.fstart = "3k".to_owned();
        draft.sweep.fstop = "30k".to_owned();
        draft.sweep.points = "41".to_owned();
        draft.sweep.sweep = 2;
        draft.f2_over_f1 = "0.8".to_owned();

        let spec = rspice_simulation::analysis_preparation::analysis_draft_spec(
            &analysis_inputs(&state.model),
            &AnalysisDraft::Disto(draft),
        )
        .expect("exact DISTO draft parses");
        assert!(matches!(
            spec,
            AnalysisSpec::Disto {
                start_freq,
                stop_freq,
                points_per_unit,
                sweep: FrequencySweep::Linear,
                f2_over_f1: Some(ratio),
            } if start_freq == 3_000.0
                && stop_freq == 30_000.0
                && points_per_unit == 41
                && ratio == 0.8
        ));
    }

    /// The field this alignment is about, read end to end: what a reader types
    /// into the Simulate form's transient stop time is what the run is
    /// configured with.
    ///
    /// `1ns` used to be refused outright by the parser behind this field — a
    /// unit letter after a scale factor was an unsupported suffix — while `1A`
    /// was accepted as 1e-18 seconds, because that table still had atto. Both
    /// now read the way the engine reads them out of a deck: one nanosecond,
    /// and one second with `A` as a neutral unit designator.
    #[test]
    fn a_transient_stop_time_is_the_number_a_deck_would_read_from_the_same_text() {
        for (typed, expected) in [
            ("1ns", 1e-9),
            ("1A", 1.0),
            ("1", 1.0),
            ("2.5s", 2.5),
            ("1m", 1e-3),
            ("1mil", 25.4e-6),
        ] {
            let state = RunTestHost::default();
            let mut draft = rspice_simulation_contract::drafts::TranSetup::default();
            draft.stop = typed.to_owned();

            let spec = rspice_simulation::analysis_preparation::analysis_draft_spec(
                &analysis_inputs(&state.model),
                &AnalysisDraft::Transient(draft),
            )
            .unwrap_or_else(|error| panic!("a stop time of {typed} must be accepted: {error}"));
            let AnalysisSpec::Transient { stop_time, .. } = spec else {
                panic!("the authored transient draft builds a transient analysis");
            };
            assert!(
                (stop_time - expected).abs() <= expected * 1e-12,
                "a stop time typed {typed} reached the draft as {stop_time:e}, not {expected:e}"
            );
        }

        // The spellings no deck reader has stay refused, rather than reaching a
        // run at a decade the engine would not have agreed with.
        for typed in ["1micro", "1wat", "1k5"] {
            let state = RunTestHost::default();
            let mut draft = rspice_simulation_contract::drafts::TranSetup::default();
            draft.stop = typed.to_owned();
            assert!(
                rspice_simulation::analysis_preparation::analysis_draft_spec(
                    &analysis_inputs(&state.model),
                    &AnalysisDraft::Transient(draft)
                )
                .is_err(),
                "a stop time of {typed} must not reach a run"
            );
        }
    }

    #[test]
    fn ac_and_dc_specs_read_exact_authored_drafts() {
        let state = RunTestHost::default();
        let mut ac = rspice_simulation_contract::drafts::AcSetup::default();
        ac.fstart = "3k".to_owned();
        ac.fstop = "30k".to_owned();
        ac.points = "41".to_owned();
        ac.sweep = 2;
        let spec = rspice_simulation::analysis_preparation::analysis_draft_spec(
            &analysis_inputs(&state.model),
            &AnalysisDraft::Ac(ac),
        )
        .expect("the authored AC draft builds its spec");
        assert!(matches!(
            spec,
            AnalysisSpec::Ac {
                start_freq: 3_000.0,
                stop_freq: 30_000.0,
                points_per_unit: 41,
                sweep: FrequencySweep::Linear,
            }
        ));

        let mut dc = rspice_simulation_contract::drafts::DcSetup::default();
        dc.source = "VEXACT".to_owned();
        dc.stop = "3".to_owned();
        let spec = rspice_simulation::analysis_preparation::analysis_draft_spec(
            &analysis_inputs(&state.model),
            &AnalysisDraft::DcSweep(dc),
        )
        .expect("the authored DC draft builds its spec");
        assert!(matches!(
            spec,
            AnalysisSpec::DcSweep {
                source_name,
                stop: 3.0,
                ..
            } if source_name == "VEXACT"
        ));
    }

    /// The three step sizes the search actually uses are authored, not
    /// hardcoded.
    ///
    /// The configuration, its bounds and the runner's copy were all in place;
    /// what was missing was any control, so every run used the literals in
    /// `OptimizationConfig::default`. The assertion is against the typed
    /// specification the runner dispatches on, which is what
    /// `runner::spec::device::run_optimization` copies field by field into
    /// `OptimizationRunConfig` — not against the numbers themselves, which
    /// would pass just as well if the form were still ignored.
    #[test]
    fn the_optimizer_step_sizes_are_authorable_and_reach_the_run() {
        let state = RunTestHost::default();
        let mut optimization =
            rspice_simulation_contract::optimization_draft::OptimizationDialogState::default();
        optimization.ensure_initialized();

        let defaults = optimization
            .to_config()
            .expect("the default optimization draft is runnable");

        optimization.fd_step = "2.5e-3".to_owned();
        optimization.initial_step = "0.25".to_owned();
        optimization.min_step = "1e-6".to_owned();
        let draft = AnalysisDraft::Optimization(optimization.clone());

        let spec = rspice_simulation::analysis_preparation::analysis_draft_spec(
            &analysis_inputs(&state.model),
            &draft,
        )
        .expect("an authored optimization draft builds its spec");
        let line = rspice_simulation::analysis_preparation::analysis_spec_to_spice_line(
            &analysis_inputs(&state.model),
            &draft,
            &spec,
        )
        .expect("the authored optimization draft builds its card");
        assert!(line.contains("fd=2.500000e-3"), "{line}");
        let AnalysisSpec::Optimization {
            fd_step,
            initial_step,
            min_step,
            ..
        } = spec
        else {
            panic!("the optimization draft builds an optimization spec");
        };

        assert_eq!(fd_step, 2.5e-3);
        assert_eq!(initial_step, 0.25);
        assert_eq!(min_step, 1e-6);
        assert!(
            fd_step != defaults.fd_step
                && initial_step != defaults.initial_step
                && min_step != defaults.min_step,
            "the authored values must differ from the defaults, or this test cannot tell a \
             wired form from an ignored one"
        );

        // The engine's own bound, refused at the boundary rather than clamped:
        // a first step smaller than the smallest one describes no search.
        let mut invalid_draft = draft;
        let AnalysisDraft::Optimization(invalid) = &mut invalid_draft else {
            unreachable!()
        };
        invalid.min_step = "0.5".to_owned();
        let error = rspice_simulation::analysis_preparation::analysis_draft_spec(
            &analysis_inputs(&state.model),
            &invalid_draft,
        )
        .expect_err("a smallest step above the first step is not a search");
        assert!(
            error.contains("min_step"),
            "the refusal must name the control it is about: {error}"
        );
    }

    #[test]
    fn sp_noise_dialog_reaches_the_typed_request() {
        let state = RunTestHost::default();
        let mut sp = rspice_simulation_contract::sp_draft::SpDialogState::default();
        sp.port_source_idx = Some(1);
        for requested in [false, true] {
            let mut draft = sp.clone();
            draft.do_noise = requested;
            let draft = AnalysisDraft::SParameter(draft);
            let spec = rspice_simulation::analysis_preparation::analysis_draft_spec(
                &analysis_inputs(&state.model),
                &draft,
            )
            .unwrap();
            assert!(
                matches!(&spec, AnalysisSpec::SParameter { do_noise, .. } if *do_noise == requested)
            );
            let line = rspice_simulation::analysis_preparation::analysis_spec_to_spice_line(
                &analysis_inputs(&state.model),
                &draft,
                &spec,
            )
            .unwrap();
            assert_eq!(line.split_whitespace().nth(5) == Some("1"), requested);
        }
    }

    #[test]
    fn every_new_manifest_draft_builds_its_exact_typed_spec() {
        for kind in [
            AnalysisKind::Qpss,
            AnalysisKind::Hbsp,
            AnalysisKind::Hbnoise,
            AnalysisKind::Psp,
            AnalysisKind::Qpac,
            AnalysisKind::Qpnoise,
            AnalysisKind::Qpxf,
            AnalysisKind::DcMismatch,
            AnalysisKind::Fft,
        ] {
            let draft = AnalysisDraft::for_kind(kind);
            let spec = rspice_simulation::analysis_preparation::analysis_draft_spec(
                &analysis_inputs(&RunTestHost::default().model),
                &draft,
            )
            .expect("default draft parses");
            assert!(matches!(
                (kind, &spec),
                (AnalysisKind::Qpss, AnalysisSpec::Qpss { .. })
                    | (AnalysisKind::Hbsp, AnalysisSpec::Hbsp { .. })
                    | (AnalysisKind::Hbnoise, AnalysisSpec::Hbnoise { .. })
                    | (AnalysisKind::Psp, AnalysisSpec::Psp { .. })
                    | (AnalysisKind::Qpac, AnalysisSpec::Qpac { .. })
                    | (AnalysisKind::Qpnoise, AnalysisSpec::Qpnoise { .. })
                    | (AnalysisKind::Qpxf, AnalysisSpec::Qpxf { .. })
                    | (AnalysisKind::DcMismatch, AnalysisSpec::DcMismatch { .. })
                    | (AnalysisKind::Fft, AnalysisSpec::Fft { .. })
            ));
            assert!(spec.validate().is_ok());
        }
    }

    #[test]
    fn periodic_network_tolerances_reach_both_typed_specs() {
        for kind in [AnalysisKind::Hbsp, AnalysisKind::Psp] {
            let mut draft = AnalysisDraft::for_kind(kind);
            let (AnalysisDraft::Hbsp(network) | AnalysisDraft::Psp(network)) = &mut draft else {
                unreachable!("the loop only creates periodic network drafts")
            };
            network.reltol = "2.5e-6".into();
            network.abstol = "7e-13".into();
            let spec = rspice_simulation::analysis_preparation::analysis_draft_spec(
                &analysis_inputs(&RunTestHost::default().model),
                &draft,
            )
            .expect("periodic network draft parses");
            match spec {
                AnalysisSpec::Hbsp { reltol, abstol, .. }
                | AnalysisSpec::Psp { reltol, abstol, .. } => {
                    assert_eq!(reltol, 2.5e-6);
                    assert_eq!(abstol, 7e-13);
                }
                _ => unreachable!("the loop only creates periodic network specs"),
            }
        }
    }

    #[test]
    fn pss_draft_projects_every_owned_execution_field() {
        let mut pss = rspice_simulation_contract::pss_draft::PssDialogState::default();
        pss.ensure_initialized();
        pss.fund_freq = "2.5Meg".to_owned();
        pss.tone_sources = "VIN_LO, VIN_MOD".to_owned();
        pss.tstab_periods = "37".to_owned();
        pss.points_per_period = "1024".to_owned();
        pss.tolerance = "2e-9".to_owned();
        pss.num_harmonics = "17".to_owned();
        pss.integration_method_idx = 0;
        // Driven: this draft names two tones, and an autonomous solve naming a
        // tone is a refused contradiction rather than a projectable draft. The
        // retained oscillator node is deliberately left set to prove the driven
        // projection drops it rather than carrying a node it will not use.
        pss.osc_mode = false;
        pss.osc_node = "osc_out".to_owned();

        let spec =
            rspice_simulation::analysis_preparation::build_pss_spec(&pss).expect("PSS spec builds");
        assert_eq!(
            spec,
            AnalysisSpec::Pss {
                method: PssMethod::Shooting,
                fundamental_freq: 2.5e6,
                tone_sources: vec!["VIN_LO".to_owned(), "VIN_MOD".to_owned()],
                tstab_periods: 37,
                points_per_period: 1024,
                tolerance: 2.0e-9,
                oscillator_mode: false,
                oscillator_node: None,
                num_harmonics: 17,
                integration_method: None,
                tstab: 0.0,
                max_iterations: 100,
                abstol: 1.0e-12,
                damping: 1.0,
                max_period_change: 0.1,
                verbose: false,
            }
        );
    }

    /// The other half of the same projection: an autonomous draft names no
    /// tone, and the oscillator node it does name reaches the spec.
    #[test]
    fn an_autonomous_pss_draft_projects_its_oscillator_node_and_no_tones() {
        let mut pss = rspice_simulation_contract::pss_draft::PssDialogState::default();
        pss.ensure_initialized();
        pss.integration_method_idx = 0;
        pss.tone_sources.clear();
        pss.osc_mode = true;
        pss.osc_node = "osc_out".to_owned();

        let spec =
            rspice_simulation::analysis_preparation::build_pss_spec(&pss).expect("PSS spec builds");
        assert!(
            matches!(
                spec,
                AnalysisSpec::Pss {
                    oscillator_mode: true,
                    ref oscillator_node,
                    ref tone_sources,
                    ..
                } if oscillator_node.as_deref() == Some("osc_out") && tone_sources.is_empty()
            ),
            "{spec:?}"
        );
    }

    #[test]
    fn fourier_spec_and_command_use_frozen_draft() {
        let state = RunTestHost::default();
        let mut fourier = rspice_simulation_contract::fourier_draft::FourierDialogState::default();
        fourier.ensure_initialized();
        fourier.compute_thd = false;
        fourier.normalize = true;
        fourier.fundamental = "2k".into();
        fourier.stop_time = "5m".into();
        let draft = AnalysisDraft::Fourier(fourier.clone());

        let spec = rspice_simulation::analysis_preparation::analysis_draft_spec(
            &analysis_inputs(&state.model),
            &draft,
        )
        .expect("Fourier spec builds");
        assert!(matches!(
            &spec,
            AnalysisSpec::Fourier {
                compute_thd: false,
                normalize: true,
                ..
            }
        ));
        assert!(
            rspice_simulation::analysis_preparation::analysis_spec_to_spice_line(
                &analysis_inputs(&state.model),
                &draft,
                &spec
            )
            .unwrap()
            .starts_with(".four 2000 ")
        );
    }

    #[test]
    fn envelope_spec_uses_frozen_draft_execution_fields() {
        let state = RunTestHost::default();
        let mut envelope =
            rspice_simulation_contract::envelope_draft::EnvelopeDialogState::default();
        envelope.ensure_initialized();
        envelope.carrier_tones = "1Meg, 2.5Meg".to_owned();
        envelope.stop_time = "10m".to_owned();
        envelope.envelope_step = "1u".to_owned();
        envelope.harmonic_order = "11".to_owned();
        envelope.modulation_sources = "VIN_AM, VCTRL".to_owned();
        envelope.initial_periodic_solve_idx = 1;
        envelope.adaptive_mode_idx = 2;
        let draft = AnalysisDraft::Envelope(Box::new(envelope.clone()));

        let spec = rspice_simulation::analysis_preparation::analysis_draft_spec(
            &analysis_inputs(&state.model),
            &draft,
        )
        .expect("Envelope spec builds");
        assert_eq!(
            spec,
            AnalysisSpec::Envelope {
                multirate: None,
                initialization: Default::default(),
                fundamental_freq: 1.0e6,
                additional_carrier_tones: vec![2.5e6],
                stop_time: 10.0e-3,
                num_harmonics: 11,
                envelope_step: Some(1.0e-6),
                modulation_sources: vec!["VIN_AM".to_owned(), "VCTRL".to_owned()],
                initial_periodic_solve: EnvelopeInitialPeriodicSolve::PeriodicSteadyState,
                adaptive_mode: EnvelopeAdaptiveMode::EventAlignedOnly,
                extraction_path: EnvelopeExtractionPath::Projection,
            }
        );
        assert!(
            rspice_simulation::analysis_preparation::analysis_spec_to_spice_line(
                &analysis_inputs(&state.model),
                &draft,
                &spec
            )
            .unwrap()
            .starts_with(".envlp carriers=[1Meg,2.5Meg] ")
        );
    }

    /// A plan with SOA limits checks each transient on its own task, over
    /// that transient's own window: two transients are two tasks, each
    /// carrying the limits, and no task of their own. A plan without limits
    /// checks nothing.
    #[test]
    fn the_soa_limits_ride_on_each_transient_task_over_its_window() {
        use crate::simulation::controller::SimulationController;
        use crate::simulation::plan::AnalysisKind;

        let mut state = RunTestHost::default();
        let plan = state.model.sim_setup.analysis_plan.as_mut().unwrap();
        for id in plan
            .instances()
            .iter()
            .map(|instance| instance.id())
            .collect::<Vec<_>>()
        {
            plan.set_enabled(id, false).unwrap();
        }
        for (stop, step) in [("2m", "2u"), ("1m", "1u")] {
            let (transient, _) = plan.insert(AnalysisKind::Transient).unwrap();
            plan.edit(transient, |draft| {
                *draft = AnalysisDraft::Transient(rspice_simulation_contract::drafts::TranSetup {
                    stop: stop.into(),
                    step: step.into(),
                    ..Default::default()
                });
            })
            .unwrap();
        }
        let tasks = |state: &RunTestHost| {
            let plan = SimulationController::build_analysis_plan(&state.model.sim_setup)
                .unwrap_or_else(|errors| panic!("the plan compiles: {}", errors.join("; ")));
            SimulationController::build_queue_from_plan(&state.model, &plan)
                .unwrap_or_else(|errors| panic!("the queue builds: {}", errors.join("; ")))
        };
        let unchecked = tasks(&state);
        assert_eq!(unchecked.len(), 2, "two transients are two tasks");
        assert!(
            unchecked
                .iter()
                .all(|task| task.queued_analysis().spec_options.soa_checks.is_none()),
            "a plan without limits checks nothing"
        );

        let mut limits = rspice_simulation_contract::soa_draft::SoaDialogState::default();
        limits.ensure_initialized();
        state.model.sim_setup.soa_checks = Some(limits);
        let checked = tasks(&state);
        let windows = checked
            .iter()
            .map(|task| {
                assert!(
                    matches!(task.queued_analysis().spec, AnalysisSpec::Transient { .. }),
                    "every task is a transient: {:?}",
                    task.queued_analysis().spec
                );
                let checks = task
                    .queued_analysis()
                    .spec_options
                    .soa_checks
                    .as_deref()
                    .expect("each transient carries the limits");
                (checks.stop_time, checks.step_time)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            windows,
            [(2e-3, 2e-6), (1e-3, 1e-6)],
            "the limits are checked over each transient's own window, on its own task"
        );
    }

    #[test]
    fn pole_zero_sensitivity_and_transfer_function_use_frozen_drafts() {
        let state = RunTestHost::default();

        let mut pz = rspice_simulation_contract::pz_draft::PzDialogState::default();
        pz.ensure_initialized();
        pz.input_pos = "PZ_IN".into();
        let pz_draft = AnalysisDraft::PoleZero(pz.clone());
        let pz_spec = rspice_simulation::analysis_preparation::analysis_draft_spec(
            &analysis_inputs(&state.model),
            &pz_draft,
        )
        .unwrap();
        assert!(matches!(
            &pz_spec,
            AnalysisSpec::PoleZero { input_node, .. } if input_node == "PZ_IN"
        ));
        assert!(
            rspice_simulation::analysis_preparation::analysis_spec_to_spice_line(
                &analysis_inputs(&state.model),
                &pz_draft,
                &pz_spec
            )
            .unwrap()
            .contains("PZ_IN")
        );

        let mut sens = rspice_simulation_contract::sens_draft::SensDialogState::default();
        sens.ensure_initialized();
        sens.output_expr = "V(SENS_OUT)".into();
        let sens_draft = AnalysisDraft::Sensitivity(sens.clone());
        let sens_spec = rspice_simulation::analysis_preparation::analysis_draft_spec(
            &analysis_inputs(&state.model),
            &sens_draft,
        )
        .unwrap();
        assert!(matches!(
            &sens_spec,
            AnalysisSpec::Sensitivity { output_var, .. } if output_var == "V(SENS_OUT)"
        ));
        assert!(
            rspice_simulation::analysis_preparation::analysis_spec_to_spice_line(
                &analysis_inputs(&state.model),
                &sens_draft,
                &sens_spec
            )
            .unwrap()
            .contains("V(SENS_OUT)")
        );

        let mut xf = rspice_simulation_contract::xf_draft::XfDialogState::default();
        xf.ensure_initialized();
        xf.input_source = "VTF".into();
        xf.output_expression = "V(TF_OUT)".into();
        let tf_draft = AnalysisDraft::TransferFunction(xf.clone());
        let tf_spec = rspice_simulation::analysis_preparation::analysis_draft_spec(
            &analysis_inputs(&state.model),
            &tf_draft,
        )
        .unwrap();
        assert!(matches!(
            &tf_spec,
            AnalysisSpec::Tf { input_source, .. } if input_source == "VTF"
        ));
        assert!(
            rspice_simulation::analysis_preparation::analysis_spec_to_spice_line(
                &analysis_inputs(&state.model),
                &tf_draft,
                &tf_spec
            )
            .unwrap()
            .contains("VTF")
        );
    }

    #[test]
    fn operating_point_uses_frozen_draft_and_live_reference_temperature() {
        let mut state = RunTestHost::default();
        state.model.sim_setup.reference_pvt.temperature_celsius = 42.0;
        let mut authored = rspice_simulation_contract::op_draft::OpDialogState::default();
        authored.temperature_mode_idx = 0;
        authored.temperature = "unfinished edit".into();
        let draft = AnalysisDraft::OperatingPoint(authored.clone());
        let spec = rspice_simulation::analysis_preparation::analysis_draft_spec(
            &analysis_inputs(&state.model),
            &draft,
        )
        .unwrap();
        assert!(matches!(
            spec,
            AnalysisSpec::DcOp {
                temperature_celsius: 42.0,
                ..
            }
        ));

        authored.temperature_mode_idx = 2;
        authored.temperature = "-15".into();
        let spec = rspice_simulation::analysis_preparation::analysis_draft_spec(
            &analysis_inputs(&state.model),
            &AnalysisDraft::OperatingPoint(authored),
        )
        .unwrap();
        assert!(matches!(
            spec,
            AnalysisSpec::DcOp {
                temperature_celsius: -15.0,
                ..
            }
        ));
    }
}
