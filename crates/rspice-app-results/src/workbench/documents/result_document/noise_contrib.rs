//! Noise contributor source binding and CSV export at the application boundary.

use super::bode;
use crate::results::visualization_document::{PinnedContributor, SheetSettingValue};
use crate::state::SimulationState;
#[cfg(test)]
use crate::workbench::documents::result_document::test_host::ResultsTestHost;
use crate::workbench::documents::result_document::{ResultViewer, ResultsParts, ResultsReads};
use egui::Ui;
use rspice_results::noise_spectrum::output_density_unit;
use rspice_results::result_presentation::{AnalysisPresentationKey, ResultIdentity};
use rspice_results_ui::bode::inspector::NoiseSpan;
use rspice_results_ui::noise_contrib as view;
use rspice_results_ui::table::SheetPrint;

mod csv;
pub(crate) mod reading;
pub(crate) use csv::{export_csv, is_listed};
use reading::Progress;

fn selected_evidence(
    simulation: &SimulationState,
    index: Option<usize>,
) -> view::ContributorEvidence<'_> {
    let Some((run, analysis)) = index.and_then(|index| {
        let run = simulation.active_run()?;
        Some((run, run.analyses.get(index)?))
    }) else {
        return view::ContributorEvidence::Unavailable;
    };
    match &analysis.noise_summary {
        Some(summary) => view::ContributorEvidence::Retained {
            summary,
            output_density: output_density_unit(&analysis.waveforms),
            label: &analysis.label,
            result: ResultIdentity::new(
                AnalysisPresentationKey::new(run.dataset_id, analysis),
                simulation.view.data_version,
            ),
        },
        None => view::ContributorEvidence::NotRetained,
    }
}

/// What the reader set the noise sheet to, as the view keeps it for the
/// analysis shown: the contributors pinned above the rest, the band the noise
/// is read over and the frequency it is read at, in hertz.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct ContributorSettings {
    pub pinned: Vec<PinnedContributor>,
    pub band: Option<[f64; 2]>,
    pub spot: Option<f64>,
}

fn settings(state: ResultsReads<'_>) -> ContributorSettings {
    match super::sheet_settings::kept(state, ResultViewer::NoiseContrib) {
        Some(SheetSettingValue::NoiseContributors { pinned, band, spot }) => {
            ContributorSettings { pinned, band, spot }
        }
        _ => ContributorSettings::default(),
    }
}

/// Keep them in the view, where undo steps them back and the next run of the
/// plan lists the same sources first over the same band.
fn keep_settings(state: &mut ResultsParts<'_>, settings: ContributorSettings) {
    let set = settings != ContributorSettings::default();
    let ContributorSettings { pinned, band, spot } = settings;
    super::sheet_settings::keep(
        state,
        ResultViewer::NoiseContrib,
        set.then_some(SheetSettingValue::NoiseContributors { pinned, band, spot }),
    );
}

/// Where the contributor table says its figures were read.
fn read_words(state: ResultsReads<'_>, asked: NoiseSpan) -> String {
    let quantities = state.model.preferences.quantity_presentation_policy();
    match (asked.spot, asked.band) {
        (Some(spot), _) => {
            let digits = state.shown_digits();
            let at = rspice_results_ui::presentation::frequency_readout(&quantities, spot, digits);
            format!("at {at}")
        }
        (None, Some(band)) => super::waves::hertz_range_text(band, quantities),
        (None, None) => String::new(),
    }
}

/// What the contributor table reads its figures from.
fn ranking<'a>(asked: NoiseSpan, words: &'a str, progress: &'a Progress) -> view::Ranking<'a> {
    match progress {
        Progress::NotAsked => view::Ranking::Run,
        Progress::UnderWay => view::Ranking::UnderWay,
        Progress::Refused(reason) => view::Ranking::Refused(reason),
        Progress::Read(reading) => view::Ranking::Read {
            asked,
            words,
            reading,
        },
    }
}

/// What the sheet shows beside its spectrum in its words, for a printed
/// page: the noise over the band and the totals, then every source the run
/// ranked, the reader's pins first.
pub(super) fn printed(state: ResultsReads<'_>) -> SheetPrint {
    use super::view_context::resolve_displayed_result_view;
    if let Ok(view) = resolve_displayed_result_view(state)
        && let Some(analysis) = view.primary_analysis(state)
        && let Some(crate::state::AnalysisResultPayload::Qpnoise { response }) =
            &analysis.result_payload
    {
        let tables = rspice_results_ui::qpnoise::printed(response, state.shown_digits());
        return SheetPrint::tables(Some(analysis.id), tables);
    }
    let index = bode::selected_noise_analysis_index(state);
    let run = state.model.simulation.active_run();
    let analysis = index.and_then(|index| run?.analyses.get(index));
    let digits = state.shown_digits();
    let selected = bode::selected_noise(state);
    let asked = selected
        .as_ref()
        .map(|selected| reading::asked(state, selected))
        .unwrap_or_default();
    let progress = selected.as_ref().map_or(Progress::NotAsked, |selected| {
        reading::printed(state, selected, asked)
    });
    let spectrum = selected.map(|selected| {
        let model = bode::noise_model(state, &selected, asked, &progress);
        rspice_results_ui::bode::inspector::printed_noise_spectrum(&model, digits)
    });
    let words = read_words(state, asked);
    let ranking = ranking(asked, &words, &progress);
    let ranked = analysis
        .filter(|_| !matches!(progress, Progress::Refused(_)))
        .and_then(|analysis| {
            view::printed(
                analysis.noise_summary.as_ref()?,
                output_density_unit(&analysis.waveforms),
                ranking,
                digits,
                &settings(state).pinned,
            )
        });
    SheetPrint::tables(
        analysis.map(|analysis| analysis.id),
        spectrum.into_iter().chain(ranked),
    )
}

/// Bind the contributor inspector to the same qualified analysis as the
/// noise spectrum. A contributor the reader opens is shown on the schematic.
pub fn right_panel(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    reading::settle(state);
    if let Some(NoiseSpan { band, spot }) =
        bode::noise_spectrum_right_panel(ui, state.results_reads())
    {
        let set = ContributorSettings {
            band: band.map(|(low, high)| [low, high]),
            spot,
            ..settings(state.results_reads())
        };
        keep_settings(state, set);
        reading::settle(state);
    }
    let reads = state.results_reads();
    let (asked, progress) = match bode::selected_noise(reads) {
        Some(selected) => {
            let asked = reading::asked(reads, &selected);
            (asked, reading::progress(reads, selected.key, asked))
        }
        None => (NoiseSpan::default(), Progress::NotAsked),
    };
    if matches!(progress, Progress::UnderWay) {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(30));
    }
    let words = read_words(reads, asked);
    let index = bode::selected_noise_analysis_index(state.results_reads());
    let evidence = selected_evidence(&state.model.simulation, index);
    let quantity_policy = state.model.preferences.quantity_presentation_policy();
    let digits = usize::from(
        state
            .results_reads()
            .presentation_policy()
            .displayed_significant_digits()
            .get(),
    );
    let mut set = settings(state.results_reads());
    let model = &*state.model;
    let locate = |device: &str| contributor_locate_refusal(model, device);
    let response = view::right_panel(
        ui,
        evidence,
        ranking(asked, &words, &progress),
        &quantity_policy,
        digits,
        &mut set.pinned,
        &locate,
    );
    if response.pins_changed {
        keep_settings(state, set);
    }
    if let Some(device) = response.shown {
        show_on_schematic(state, &device);
    }
}

/// Why the part a noise contributor of the shown run names cannot be shown on
/// the schematic, known before its menu item is pressed.
pub(super) fn contributor_locate_refusal(
    model: &crate::workbench::app_state::Model,
    device: &str,
) -> Option<String> {
    let run = model.simulation.active_run()?;
    crate::workbench::commands::schematic_cross_probe::locate_refusal(
        model,
        run.dataset_id,
        &format!("I({device})"),
    )
}

/// Show the part a noise contributor names on the schematic, or say on the
/// status line why it cannot be.
pub(super) fn show_on_schematic(state: &mut ResultsParts<'_>, device: &str) {
    use crate::workbench::commands::schematic_cross_probe::show_noise_contributor_on_schematic;
    let Some(run) = state.model.simulation.active_run() else {
        return;
    };
    let dataset = run.dataset_id;
    if let Err(reason) = show_noise_contributor_on_schematic(state, dataset, device) {
        state.workbench.prompt_warning(reason);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{AnalysisResult, AnalysisType, NoiseSummary, RetainedTrace, SimulationRun};
    use rspice_ui_kit::raster::HeadlessContext;

    #[test]
    fn hbnoise_csv_separates_decibels_from_density_and_retains_source_reference() {
        let figure = std::sync::Arc::new(crate::state::NoiseFigureEvidence {
            input_source: "V1".into(),
            source_resistor: "Rs".into(),
            source_resistance_ohm: 50.0,
            source_temperature_kelvin: 300.15,
            reference_temperature_kelvin: 290.0,
            frequencies: vec![1e3, 1e4],
            decibels: vec![2.0, 3.0],
        });
        let mut run = SimulationRun::new(1);
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Hbnoise, "HBNOISE")
                .with_waveforms(vec![
                    RetainedTrace::new(
                        "onoise",
                        figure.frequencies.clone(),
                        vec![1e-18, 2e-18],
                        "#fff",
                    ),
                    RetainedTrace::new(
                        "Noise figure (SSB)",
                        figure.frequencies.clone(),
                        figure.decibels.clone(),
                        "#fff",
                    )
                    .with_unit("dB"),
                ])
                .with_noise_summary(NoiseSummary {
                    input_quantity: None,
                    conversion: Some(crate::state::PeriodicNoiseConversionEvidence {
                        sampling: None,
                        input_source: "V1".into(),
                        carrier_hz: 1e6,
                        input_sideband: 1,
                        output_sideband: -1,
                        max_sideband: 4,
                    }),
                    noise_figure: Some(figure),
                    band: (1e3, 1e4),
                    rows: vec![crate::state::NoiseContributorRow {
                        device: "Rs".into(),
                        mechanism: "thermal".into(),
                        power: 9e-15,
                        share_pct: 50.0,
                    }],
                    ..Default::default()
                }),
        );
        let export = export_csv(&run.analyses).unwrap();
        let lines: Vec<Vec<&str>> = export
            .contents
            .lines()
            .map(|line| line.split(',').collect())
            .collect();
        assert_eq!(lines.len(), 7);
        assert!(lines.iter().all(|row| row.len() == 34), "{:?}", lines);
        let figure_rows: Vec<_> = lines
            .iter()
            .filter(|row| row[0] == "noise_figure")
            .collect();
        assert_eq!(figure_rows.len(), 2);
        assert_eq!(figure_rows[0][15].parse::<f64>().unwrap(), 2.0);
        assert_eq!(figure_rows[1][15].parse::<f64>().unwrap(), 3.0);
        for row in figure_rows {
            assert!(row[8].is_empty());
            assert_eq!(row[16], "V1");
            assert_eq!(row[17], "Rs");
            assert_eq!(row[18].parse::<f64>().unwrap(), 50.0);
            assert_eq!(row[19].parse::<f64>().unwrap(), 300.15);
            assert_eq!(row[20].parse::<f64>().unwrap(), 290.0);
        }
        for row in lines.iter().skip(1) {
            assert_eq!(row[21], "offset_hz");
            assert_eq!(row[22].parse::<f64>().unwrap(), 1e6);
            assert_eq!(row[23], "1");
            assert_eq!(row[24], "-1");
            assert_eq!(row[25], "4");
            if !row[7].is_empty() {
                let offset = row[7].parse::<f64>().unwrap();
                assert_eq!(row[26].parse::<f64>().unwrap(), offset + 1e6);
                assert_eq!(row[27].parse::<f64>().unwrap(), offset - 1e6);
            }
        }
        let densities: Vec<_> = lines.iter().filter(|row| row[0] == "spectrum").collect();
        assert_eq!(densities.len(), 2);
        assert!(
            densities
                .iter()
                .all(|row| row[3] == "onoise" && row[15].is_empty())
        );
    }

    #[test]
    fn selected_summary_is_bound_to_the_same_renderable_noise_analysis() {
        let mut first = AnalysisResult::new(1, AnalysisType::Noise, "first").with_waveforms(vec![
            RetainedTrace::new("inoise", vec![1.0, 10.0], vec![1.0e-9, 2.0e-9], "#fff"),
        ]);
        first.noise_summary = Some(NoiseSummary {
            input_quantity: None,
            conversion: None,
            noise_figure: None,
            band: (1.0, 10.0),
            ..NoiseSummary::default()
        });
        let mut second =
            AnalysisResult::new(2, AnalysisType::Noise, "second").with_waveforms(vec![
                RetainedTrace::new("inoise", vec![1.0, 10.0], vec![3.0e-9, 4.0e-9], "#fff"),
            ]);
        second.noise_summary = Some(NoiseSummary {
            input_quantity: None,
            conversion: None,
            noise_figure: None,
            band: (2.0, 20.0),
            ..NoiseSummary::default()
        });
        let mut state = ResultsTestHost::default();
        let mut run = SimulationRun::new(1);
        run.add_analysis(first);
        run.add_analysis(second);
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        assert!(state.model.simulation.select_analysis(1));

        let view::ContributorEvidence::Retained { summary, label, .. } = selected_evidence(
            &state.model.simulation,
            bode::selected_noise_analysis_index(state.results_reads()),
        ) else {
            panic!("selected noise summary");
        };
        assert_eq!(label, "second");
        assert_eq!(summary.band, (2.0, 20.0));
    }

    /// A stored periodic-noise run over `frequency`: its output density in
    /// `unit`, each contributor's density after it, and the summary the
    /// engine keeps, on a 1 GHz carrier.
    fn stored_periodic_noise_run(
        frequency: Vec<f64>,
        unit: &str,
        densities: Vec<(String, Vec<f64>)>,
        output_quantity: crate::state::PeriodicNoiseOutputQuantity,
        summary: NoiseSummary,
    ) -> SimulationRun {
        stored_plan_run(
            (
                crate::product::SimulationPlanId::new(),
                crate::product::AnalysisInstanceId::new(),
            ),
            frequency,
            unit,
            densities,
            output_quantity,
            summary,
        )
    }

    /// The same, as a run of the authored analysis `ids` names.
    fn stored_plan_run(
        ids: (
            crate::product::SimulationPlanId,
            crate::product::AnalysisInstanceId,
        ),
        frequency: Vec<f64>,
        unit: &str,
        densities: Vec<(String, Vec<f64>)>,
        output_quantity: crate::state::PeriodicNoiseOutputQuantity,
        summary: NoiseSummary,
    ) -> SimulationRun {
        use super::super::test_fixtures::{completed_prepared_run, digest, stored_transient};
        let (mut stored, _) = stored_transient(frequency, densities, Some([0x5e; 32]));
        for waveform in &mut stored.waveforms {
            waveform.unit = Some(unit.to_owned());
        }
        stored.analysis_type = AnalysisType::Pnoise;
        stored.label = "PNOISE".to_owned();
        stored.family_metadata = Some(crate::state::AnalysisResultFamilyMetadata::PeriodicNoise {
            output_quantity,
            carrier_frequency_hz: Some(1.0e9),
        });
        let mut run =
            completed_prepared_run(ids.0, crate::product::ObjectRevision::INITIAL, digest(0x5e));
        run.add_analysis(
            stored.with_noise_summary(summary).with_provenance(
                crate::state::AnalysisResultProvenance::new(
                    ids.1,
                    crate::product::ObjectRevision::INITIAL,
                    digest(0x5f),
                    Vec::new(),
                )
                .expect("analysis provenance"),
            ),
        );
        run
    }

    /// The contributors the reader pins and where the noise is read are the
    /// view's: the next run of the plan lists the same sources first over the
    /// same band, and undo steps a change back.
    #[test]
    fn the_pins_and_the_band_of_the_noise_sheet_are_kept_by_the_view() {
        use super::super::view_edits;
        let ids = (
            crate::product::SimulationPlanId::new(),
            crate::product::AnalysisInstanceId::new(),
        );
        let row = |device: &str, mechanism: &str, power: f64| crate::state::NoiseContributorRow {
            device: device.into(),
            mechanism: mechanism.into(),
            power,
            share_pct: 0.0,
        };
        let run = || {
            stored_plan_run(
                ids,
                vec![1.0e3, 1.0e6],
                "V²/Hz",
                vec![("onoise".to_owned(), vec![1.0e-16, 1.0e-16])],
                crate::state::PeriodicNoiseOutputQuantity::OutputNoisePowerSpectralDensity,
                NoiseSummary {
                    rows: vec![
                        row("R1", "thermal", 3.0e-11),
                        row("M1", "flicker", 2.0e-11),
                        row("M1", "thermal", 1.0e-11),
                    ],
                    band: (1.0e3, 1.0e6),
                    ..NoiseSummary::default()
                },
            )
        };
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run()].into();
        assert!(state.model.simulation.select_run(0));
        state.results.results.session.viewer = super::super::ResultViewer::NoiseContrib;
        state.quick_frame();
        assert_eq!(
            settings(state.results_reads()),
            ContributorSettings::default()
        );

        let pin = |device: &str, mechanism: &str| PinnedContributor {
            device: device.into(),
            mechanism: mechanism.into(),
        };
        let chosen = ContributorSettings {
            pinned: vec![pin("M1", "thermal"), pin("R1", "thermal")],
            band: Some([2.0e3, 1.0e5]),
            spot: Some(1.0e4),
        };
        keep_settings(&mut state.results_parts(), chosen.clone());
        state.quick_frame();

        // The session forgets them, as a restart does; then the plan runs
        // again.
        super::super::working_view::release(&mut state.results_parts());
        state.results.results.session.sheet_settings.clear();
        state.model.simulation.retained.runs.insert(0, run());
        assert!(state.model.simulation.select_run(0));
        state.quick_frame();
        assert_eq!(settings(state.results_reads()), chosen);

        let fewer = ContributorSettings {
            pinned: chosen.pinned[..1].to_vec(),
            ..ContributorSettings::default()
        };
        keep_settings(&mut state.results_parts(), fewer);
        state.quick_frame();
        let view = state.working_view().expect("the run's view").id();
        view_edits::step(&mut state.results_parts(), view, view_edits::Step::Undo)
            .expect("the change is undone");
        state.quick_frame();
        assert_eq!(settings(state.results_reads()), chosen);
    }

    /// A periodic-noise run referred to the output opens on the Noise sheet:
    /// its V²/Hz density and every contributor's are the spectrum, and the
    /// contributor table lists the run's ranked rows.
    #[test]
    fn a_periodic_noise_run_opens_on_its_spectrum_with_its_ranked_contributors() {
        let frequency = vec![1.0e3, 1.0e4, 1.0e5, 1.0e6];
        let thermal = vec![4.0e-17; 4];
        let flicker: Vec<f64> = frequency.iter().map(|f| 1.0e-12 / f).collect();
        let output = thermal.iter().zip(&flicker).map(|(a, b)| a + b).collect();
        let rows = vec![
            crate::state::NoiseContributorRow {
                device: "R1".into(),
                mechanism: "thermal".into(),
                power: 4.0e-11,
                share_pct: 85.0,
            },
            crate::state::NoiseContributorRow {
                device: "M1".into(),
                mechanism: "flicker".into(),
                power: 6.9e-12,
                share_pct: 15.0,
            },
        ];
        let run = stored_periodic_noise_run(
            frequency,
            "V²/Hz",
            vec![
                ("onoise".to_owned(), output),
                ("noise(M1 flicker)".to_owned(), flicker),
                ("noise(R1 thermal)".to_owned(), thermal),
            ],
            crate::state::PeriodicNoiseOutputQuantity::OutputNoisePowerSpectralDensity,
            NoiseSummary {
                rows: rows.clone(),
                total_rms: Some(6.9e-6),
                band: (1.0e3, 1.0e6),
                ..NoiseSummary::default()
            },
        );
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        state.quick_frame();

        assert_eq!(
            super::super::opening_sheet(state.results_reads()),
            Some(super::super::ResultViewer::NoiseContrib)
        );
        let index = bode::selected_noise_analysis_index(state.results_reads());
        assert_eq!(index, Some(0));
        let view::ContributorEvidence::Retained { summary, .. } =
            selected_evidence(&state.model.simulation, index)
        else {
            panic!("the run's contributors are bound");
        };
        assert_eq!(summary.rows, rows);
        let model = bode::build_noise_model(state.results_reads()).expect("the spectrum is read");
        assert_eq!(&model.frequency[..], &[1.0e3, 1.0e4, 1.0e5, 1.0e6]);
        assert_eq!(model.total_rms_unit, "V rms");
        assert_eq!(model.jitter, None);
    }

    /// Asked for a band, the sheet reads the run's densities over it: the
    /// totals and the ranking are the band's, at a frequency they are that
    /// frequency's, and a printed page says the same. Emptied, the run's own
    /// figures stand again.
    #[test]
    fn the_noise_over_a_band_is_read_from_the_densities_the_run_kept() {
        let frequency = vec![1.0e3, 1.0e4, 1.0e5, 1.0e6];
        let thermal = vec![4.0e-17; 4];
        let flicker: Vec<f64> = frequency.iter().map(|f| 1.0e-12 / f).collect();
        let output = thermal.iter().zip(&flicker).map(|(a, b)| a + b).collect();
        let row = |device: &str, mechanism: &str, power| crate::state::NoiseContributorRow {
            device: device.into(),
            mechanism: mechanism.into(),
            power,
            share_pct: 50.0,
        };
        let run = stored_periodic_noise_run(
            frequency,
            "V²/Hz",
            vec![
                ("onoise".to_owned(), output),
                ("noise(M1 flicker)".to_owned(), flicker),
                ("noise(R1 thermal)".to_owned(), thermal),
            ],
            crate::state::PeriodicNoiseOutputQuantity::OutputNoisePowerSpectralDensity,
            NoiseSummary {
                rows: vec![row("R1", "thermal", 4.0e-11), row("M1", "flicker", 6.9e-12)],
                total_rms: Some(6.9e-6),
                band: (1.0e3, 1.0e6),
                ..NoiseSummary::default()
            },
        );
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        state.quick_frame();
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        let panel = |state: &mut ResultsTestHost| {
            let _ = ctx.run_headless(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default()
                    .show(ctx, |ui| right_panel(ui, &mut state.results_parts()));
            });
        };
        let read = |state: &mut ResultsTestHost, band, spot| {
            let set = ContributorSettings {
                band,
                spot,
                ..ContributorSettings::default()
            };
            keep_settings(&mut state.results_parts(), set);
            panel(state);
            if (band, spot) != (None, None) {
                state.results.results.noise_reading.wait();
                panel(state);
            }
            let model = bode::build_noise_model(state.results_reads()).expect("the spectrum");
            let tables = printed(state.results_reads());
            (model, format!("{tables:?}"))
        };
        let first = |printed: &str| {
            let at = |device: &str| printed.find(device).expect("both sources are listed");
            if at("M1") < at("R1") { "M1" } else { "R1" }
        };

        let (model, page) = read(&mut state, Some([1.0e3, 1.0e4]), None);
        // The power law through 1.04e-15 at 1 kHz and 1.4e-16 at 10 kHz.
        let slope = (1.4e-16f64 / 1.04e-15).log10();
        let power = (1.4e-16 * 1.0e4 - 1.04e-15 * 1.0e3) / (slope + 1.0);
        let rms = model.total_rms.expect("the band's total");
        assert!((rms * rms / power - 1.0).abs() < 1.0e-9, "{rms}");
        assert_eq!(first(&page), "M1");
        assert!(!page.contains("band-integrated"), "{page}");

        let (model, page) = read(&mut state, None, Some(1.0e6));
        assert_eq!(model.total_rms, Some(6.9e-6), "the run's own total");
        let spot = model.spot.expect("the noise at 1 MHz").output.unwrap();
        assert!((spot * spot / 4.1e-17 - 1.0).abs() < 1.0e-9, "{spot}");
        assert_eq!(first(&page), "R1");

        let (model, page) = read(&mut state, None, None);
        assert_eq!((model.total_rms, model.spot), (Some(6.9e-6), None));
        assert!(page.contains("band-integrated"), "{page}");
    }

    /// A periodic-noise run referred to the carrier's phase keeps decibels:
    /// it is the Phase Noise sheet's, and the Noise sheet beside it draws
    /// only the run's densities.
    #[test]
    fn a_phase_referenced_periodic_noise_run_stays_off_the_noise_sheet() {
        let offsets = vec![1.0e3, 1.0e4, 1.0e5];
        let mut run = stored_periodic_noise_run(
            offsets.clone(),
            "dBc/Hz",
            vec![
                ("phase_noise".to_owned(), vec![-80.0, -100.0, -120.0]),
                ("noise(R1 thermal)".to_owned(), vec![-90.0, -110.0, -130.0]),
            ],
            crate::state::PeriodicNoiseOutputQuantity::PhaseNoiseDbcPerHz,
            NoiseSummary {
                band: (1.0e3, 1.0e5),
                ..NoiseSummary::default()
            },
        );
        run.add_analysis(
            AnalysisResult::new(2, AnalysisType::Noise, "NOISE").with_waveforms(vec![
                RetainedTrace::new("onoise", offsets, vec![1.0e-16, 1.0e-17, 1.0e-18], "#fff")
                    .with_unit("V²/Hz"),
            ]),
        );
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        // The data browser picks the analysis; the Noise sheet is the NOISE
        // analysis' sheet, and the phase-referenced run must not join it.
        assert!(state.model.simulation.select_analysis(1));
        state.results.results.session.viewer = super::super::ResultViewer::NoiseContrib;
        state.quick_frame();
        assert_eq!(
            state.results.results.session.viewer,
            super::super::ResultViewer::NoiseContrib
        );

        let tokens = crate::ui::tokens::Tokens::default();
        let presentation = state.model.preferences.result_presentation_policy();
        let models = super::super::waves::cached_models(
            &state.model.simulation,
            &mut state.results.results,
            presentation.complex_number_display(),
            &tokens,
        );
        let drawn: Vec<_> = models.iter().map(|model| model.analysis_type).collect();
        assert_eq!(drawn, [AnalysisType::Noise]);
    }

    /// A periodic-noise run sampled at an edge's timing reads as that edge's
    /// jitter: a flat s²/Hz density S to half the carrier integrates to
    /// √(SΔf), and Jc and Jcc are the closed forms of its weighted integrals.
    #[test]
    fn a_timing_noise_run_reads_its_edge_jitter_where_the_closed_form_puts_it() {
        use rspice_core::analysis::pnoise::{
            PeriodicNoiseSamplePoint, PeriodicNoiseSampling, PeriodicNoiseSamplingEvidence,
        };
        let (carrier, density) = (1.0e9_f64, 1.0e-34_f64);
        let frequency = vec![1.0e3, 1.0e4, 1.0e5, 1.0e6, 1.0e7, 1.0e8, 5.0e8];
        let sampling = PeriodicNoiseSamplingEvidence {
            carrier_frequency_hz: carrier,
            request: PeriodicNoiseSampling::Edge {
                edge: Default::default(),
            },
            output: PeriodicNoiseSamplePoint {
                node: "clk".into(),
                reference: None,
                phase_degrees: 0.0,
                voltage: 0.5,
                slew_volts_per_second: 1.0e10,
            },
            reference: None,
            nominal_delay_seconds: None,
        };
        let run = stored_periodic_noise_run(
            frequency.clone(),
            "s²/Hz",
            vec![("onoise".to_owned(), vec![density; frequency.len()])],
            crate::state::PeriodicNoiseOutputQuantity::TimingNoisePowerSpectralDensity,
            NoiseSummary {
                conversion: Some(crate::state::PeriodicNoiseConversionEvidence {
                    sampling: Some(sampling),
                    input_source: String::new(),
                    carrier_hz: carrier,
                    input_sideband: 0,
                    output_sideband: 0,
                    max_sideband: 4,
                }),
                band: (1.0e3, 5.0e8),
                ..NoiseSummary::default()
            },
        );
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        state.quick_frame();

        assert_eq!(
            super::super::opening_sheet(state.results_reads()),
            Some(super::super::ResultViewer::NoiseContrib)
        );
        let model = bode::build_noise_model(state.results_reads()).expect("the spectrum is read");
        let jitter = model.jitter.expect("a timing run reads as jitter");
        let (low, high) = (1.0e3, carrier / 2.0);
        let close = |value: f64, expected: f64| (value / expected - 1.0).abs() < 1.0e-6;
        let rms = jitter.rms_s.expect("the band is inside the sweep");
        assert!(close(rms, (density * (high - low)).sqrt()), "{rms}");

        // ∫ sin²(af) = f/2 − sin(2af)/4a; ∫ sin⁴(af) = 3f/8 − sin(2af)/4a + sin(4af)/32a.
        let a = std::f64::consts::PI / carrier;
        let sin2 = |f: f64| f / 2.0 - (2.0 * a * f).sin() / (4.0 * a);
        let sin4 = |f: f64| {
            3.0 * f / 8.0 - (2.0 * a * f).sin() / (4.0 * a) + (4.0 * a * f).sin() / (32.0 * a)
        };
        let cycle = jitter.cycle.expect("the sweep reaches half the carrier");
        let jc = (4.0 * density * (sin2(high) - sin2(low))).sqrt();
        let jcc = (16.0 * density * (sin4(high) - sin4(low))).sqrt();
        assert!(close(cycle.cycle_s, jc), "{} vs {jc}", cycle.cycle_s);
        assert!(
            close(cycle.cycle_to_cycle_s, jcc),
            "{} vs {jcc}",
            cycle.cycle_to_cycle_s
        );
    }
}
