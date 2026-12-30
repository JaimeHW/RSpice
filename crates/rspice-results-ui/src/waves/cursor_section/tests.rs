use std::sync::Arc;

use rspice_results::result_presentation::WavePanePresentationKey;
use rspice_ui_kit::raster::HeadlessContext as _;
use rspice_ui_kit::tokens::Tokens;

use super::{ReadoutInput, ReadoutPolicy, common_unit, figure};
use crate::session::ResultViewerState;
use crate::waves::StripModel;
use crate::waves::readout::READOUT_ABSENT;

/// A column's head states its unit only when every value printed in it ends
/// in that one, prefix and all; the values are then figures alone.
#[test]
fn a_column_states_the_unit_all_its_values_share() {
    let unit = |cells: &[&str]| {
        let cells: Vec<String> = cells.iter().map(|cell| (*cell).to_owned()).collect();
        common_unit(cells.iter())
    };
    assert_eq!(unit(&["1.20 V", "\u{2212}3.40 V"]).as_deref(), Some("V"));
    assert_eq!(
        unit(&["1.20 V", READOUT_ABSENT]).as_deref(),
        Some("V"),
        "a trace with nothing there says nothing of the unit"
    );
    assert_eq!(unit(&["1.20 V", "3.40 mV"]), None);
    assert_eq!(unit(&["1.20 V", "3.40 A"]), None);
    assert_eq!(unit(&["1.20 V", "0x3F"]), None, "a bus word has none");
    assert_eq!(unit(&[READOUT_ABSENT]), None);
    assert_eq!(figure("\u{2212}3.40 V"), "\u{2212}3.40");
}

/// A frame that moves no cursor and changes no data reads no sample: the
/// section draws what it last read, of the vertical cursors and of the
/// horizontal ones, until one of them moves or the strips are built anew.
#[test]
fn the_readings_are_kept_until_a_cursor_or_the_data_moves() {
    let models = Arc::new(vec![model()]);
    let key = models[0].analysis_key;
    let pane = WavePanePresentationKey {
        analysis: key,
        unit: "V".to_owned(),
    };
    let mut state = ResultViewerState::default();
    state.cursor_strip = Some(models[0].analysis_index);
    state.cursors.a = Some(0.25e-3);
    state.cursors.b = Some(0.75e-3);
    state.set_horizontal_cursor(pane.clone(), 0, 1.0);

    let ctx = egui::Context::default();
    rspice_ui_kit::theme::Theme::default().apply(&ctx);
    let draw = |state: &mut ResultViewerState, generation: u64| {
        let _ = ctx.run_headless(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                super::show(
                    ui,
                    state,
                    ReadoutInput {
                        models: &models,
                        models_generation: generation,
                        on_screen_strips: &[key],
                        presentation: ReadoutPolicy::default(),
                        quantity_policy: Default::default(),
                        display_name: &|name| name.into(),
                        unkept_strips: &[],
                    },
                );
            });
        });
        let table = state.cursor_section.as_ref().expect("the table is kept");
        let levels = state.cursor_levels.as_ref().expect("the levels are kept");
        (Arc::clone(&table.shown), Arc::clone(&levels.section))
    };

    let (table, levels) = draw(&mut state, 1);
    assert_eq!(levels.rows[0].crossings[0].len(), 1);
    let (same, same_levels) = draw(&mut state, 1);
    assert!(Arc::ptr_eq(&table, &same) && Arc::ptr_eq(&levels, &same_levels));

    state.cursors.b = Some(1.0e-3);
    let (moved, same_levels) = draw(&mut state, 1);
    assert!(!Arc::ptr_eq(&table, &moved), "B moved");
    assert!(Arc::ptr_eq(&levels, &same_levels), "no level did");

    state.set_horizontal_cursor(pane, 0, 1.5);
    let (same, other_levels) = draw(&mut state, 1);
    assert!(Arc::ptr_eq(&moved, &same) && !Arc::ptr_eq(&levels, &other_levels));

    let (rebuilt, rebuilt_levels) = draw(&mut state, 2);
    assert!(!Arc::ptr_eq(&same, &rebuilt) && !Arc::ptr_eq(&other_levels, &rebuilt_levels));
}

/// A ramp from 0 V to 2 V over 1 ms.
fn model() -> StripModel {
    use rspice_results::analysis_result::AnalysisResult;
    use rspice_results::run::{ExecutionTarget, SimulationRun};

    let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
    run.analyses.push(
        AnalysisResult::new(
            1,
            rspice_results::analysis_type::AnalysisType::Transient,
            "Tran",
            0.0,
        )
        .with_waveforms(vec![
            rspice_results::waveform::RetainedTrace::new(
                "V(out)",
                vec![0.0, 0.5e-3, 1.0e-3],
                vec![0.0, 1.2, 2.0],
                "#fff",
            )
            .with_unit("V"),
        ]),
    );
    let mut derived = crate::derived::DerivedSeries::default();
    let mut models = crate::waves::build_models(
        &[&run],
        &mut derived,
        &Tokens::default(),
        crate::waves::ProjectionOptions {
            phase_continuous: false,
            complex_display: Default::default(),
            ac: Default::default(),
            selection: None,
            hidden_family_traces: &std::collections::HashSet::new(),
            waveform_visibility: &Default::default(),
            signals: None,
        },
        |_| None,
    );
    crate::waves::extent::resolve_x_ranges(&mut models, &mut derived);
    models.remove(0)
}
