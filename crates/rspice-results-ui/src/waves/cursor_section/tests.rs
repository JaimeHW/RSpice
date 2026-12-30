use std::sync::Arc;

use rspice_results::result_presentation::{MarkerKind, WavePanePresentationKey};
use rspice_ui_kit::raster::HeadlessContext as _;
use rspice_ui_kit::tokens::Tokens;

use super::{ReadoutInput, ReadoutPolicy, SectionRequests, common_unit, figure};
use crate::session::{
    DocumentMarker, MarkerSelector, PersistentPaneContext, ReadingColumnId, ResultViewerState,
};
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

/// The sections in a panel as narrow as the workbench makes it.
struct Panel {
    ctx: egui::Context,
    models: Arc<Vec<StripModel>>,
    state: ResultViewerState,
}

impl Panel {
    const WIDTH: f32 = 278.0;

    fn new() -> Self {
        let ctx = egui::Context::default();
        rspice_ui_kit::theme::Theme::default().apply(&ctx);
        let models = Arc::new(vec![model()]);
        let mut state = ResultViewerState::default();
        state.working_view_panes.push(PersistentPaneContext {
            document_id: rspice_vocabulary::product::ResultDocumentId::new(),
            pane_id: entity_id(1),
            analysis: models[0].analysis_key,
        });
        Self { ctx, models, state }
    }

    fn place(&mut self, serial: u64, kind: MarkerKind, x: f64) -> MarkerSelector {
        let pane = self.state.working_view_panes[0];
        let model = &self.models[0];
        let marker = DocumentMarker {
            document_id: pane.document_id,
            pane_id: pane.pane_id,
            retained_id: entity_id(serial),
            analysis: pane.analysis,
            anchor: crate::waves::anchor_key(model, &model.traces[0]),
            trace_name: model.traces[0].name.clone(),
            x,
            kind,
            note: String::new(),
        };
        let selector = MarkerSelector {
            document_id: marker.document_id,
            pane_id: marker.pane_id,
            marker_id: marker.retained_id,
        };
        self.state.document_markers.push(marker);
        selector
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> (Vec<(String, egui::Rect)>, SectionRequests) {
        let size = egui::vec2(Self::WIDTH, 900.0);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            events,
            ..Default::default()
        };
        let source = ReadoutInput {
            models: &self.models,
            models_generation: 1,
            on_screen_strips: &[self.models[0].analysis_key],
            presentation: ReadoutPolicy::default(),
            quantity_policy: Default::default(),
            display_name: &|name| name.into(),
            unkept_strips: &[],
        };
        let mut requests = SectionRequests::default();
        let output = self.ctx.run_headless(input, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    requests = super::show(ui, &mut self.state, source);
                });
        });
        let mut texts = Vec::new();
        let mut shapes: Vec<egui::Shape> = output
            .shapes
            .into_iter()
            .rev()
            .map(|held| held.shape)
            .collect();
        while let Some(shape) = shapes.pop() {
            match shape {
                egui::Shape::Text(text) => texts.push((
                    text.galley.text().to_owned(),
                    text.galley.rect.translate(text.pos.to_vec2()),
                )),
                egui::Shape::Vec(inner) => shapes.extend(inner.into_iter().rev()),
                _ => {}
            }
        }
        (texts, requests)
    }

    fn texts(&mut self) -> Vec<(String, egui::Rect)> {
        self.frame(Vec::new());
        self.frame(Vec::new()).0
    }

    fn count(&mut self, words: &str) -> usize {
        let texts = self.texts();
        texts.iter().filter(|(text, _)| text == words).count()
    }

    fn click(&mut self, words: &str) {
        let texts = self.texts();
        let (_, rect) = texts
            .iter()
            .find(|(text, _)| text.contains(words))
            .unwrap_or_else(|| panic!("{words} in {texts:?}"));
        let at = rect.center();
        self.frame(vec![egui::Event::PointerMoved(at)]);
        for pressed in [true, false] {
            self.frame(vec![egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
    }
}

fn entity_id<T: serde::de::DeserializeOwned>(serial: u64) -> T {
    T::deserialize(serde::de::value::U64Deserializer::<serde::de::value::Error>::new(serial))
        .expect("a non-zero entity serial")
}

/// However many markers there are, each is a line of its own and none is
/// off the side of the narrowest panel.
#[test]
fn every_marker_keeps_to_the_width_of_the_narrowest_panel() {
    let mut panel = Panel::new();
    for serial in 1..=8 {
        panel.place(serial, MarkerKind::Note, serial as f64 * 0.1e-3);
    }
    let texts = panel.texts();
    for serial in 1..=8 {
        let name = format!("M{serial}");
        assert!(
            texts.iter().any(|(text, _)| text.starts_with(&name)),
            "{name} in {texts:?}"
        );
    }
    let past: Vec<_> = texts
        .iter()
        .filter(|(_, rect)| rect.right() > Panel::WIDTH)
        .collect();
    assert!(past.is_empty(), "off the panel's side: {past:?}");
}

/// A marker's line opens to what the other traces read where it stands, and
/// closes again; a vertical marker, with no value of its own, starts open.
#[test]
fn a_markers_line_opens_to_the_other_traces() {
    let mut panel = Panel::new();
    panel.place(1, MarkerKind::Note, 0.25e-3);
    panel.place(2, MarkerKind::Vertical, 0.75e-3);
    assert_eq!(panel.count("V(in)"), 1, "the vertical marker's");
    panel.click("M1");
    assert_eq!(panel.count("V(in)"), 2);
    panel.click("M1");
    assert_eq!(panel.count("V(in)"), 1);
    panel.click("M2");
    assert_eq!(panel.count("V(in)"), 0);
}

/// Picking a base puts each marker's difference from it under the marker,
/// and names it in the heading; the cursors' own difference stays between
/// the two of them.
#[test]
fn a_base_reads_each_marker_against_it() {
    let mut panel = Panel::new();
    panel.state.cursor_strip = Some(panel.models[0].analysis_index);
    panel.state.cursors.a = Some(0.25e-3);
    panel.state.cursors.b = Some(0.75e-3);
    let first = panel.place(1, MarkerKind::Note, 0.25e-3);
    panel.place(2, MarkerKind::Note, 0.75e-3);
    assert_eq!(panel.count("\u{394}"), 0);
    assert_eq!(panel.count("Markers"), 1);

    panel.state.readout_base = Some(ReadingColumnId::Marker(first));
    assert_eq!(panel.count("\u{394}"), 1, "M2's; M1 is the base");
    assert_eq!(panel.count("Markers \u{b7} \u{394} from M1"), 1);
    let texts = panel.texts();
    assert!(
        texts.iter().any(|(text, _)| text.starts_with("B\u{2212}A")),
        "{texts:?}"
    );
}

/// Where a marker stands is typed in its own line.
#[test]
fn a_markers_place_is_typed_in_its_line() {
    let mut panel = Panel::new();
    panel.place(1, MarkerKind::Note, 0.25e-3);
    let second = panel.place(2, MarkerKind::Note, 0.75e-3);
    panel.click("750.0");
    panel.frame(Vec::new());
    let key = |key| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    let mut typing = vec![key(egui::Key::End)];
    typing.extend(std::iter::repeat_with(|| key(egui::Key::Backspace)).take(10));
    typing.push(egui::Event::Text("0.5 ms".to_owned()));
    panel.frame(typing);
    let (_, requests) = panel.frame(vec![key(egui::Key::Enter)]);
    let moved = requests.markers.moved.expect("the marker moves");
    assert_eq!(moved.selector, second);
    assert!((moved.x - 0.5e-3).abs() < 1e-15, "to {}", moved.x);
}

/// A ramp from 0 V to 2 V over 1 ms, and a level of 1 V beside it.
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
            rspice_results::waveform::RetainedTrace::new(
                "V(in)",
                vec![0.0, 0.5e-3, 1.0e-3],
                vec![1.0, 1.0, 1.0],
                "#0af",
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
