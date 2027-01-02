//! The editor of several analyses at once: the fields they share, each
//! showing the value they hold in common, or, where they hold different
//! values, saying so and naming them. A value typed there is written to
//! every one of them, as one step of the setup's Undo.

use super::*;
use crate::quantity::StatedUnit;
use crate::simulation::config::NoiseSweepType;
use crate::ui::widgets::{Problem, problem_line, select};
use rspice_simulation_contract::analysis_run_at::AnalysisRunAt;
use rspice_simulation_contract::drafts::FrequencySweepDraft;
use rspice_ui_kit::panels::{
    escape_pressed, panel_body, property_row_control, property_row_input_with_hint, section_header,
};

/// A field several analyses can hold in common.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum SharedField {
    Start,
    Stop,
    Points,
    Spacing,
}

/// What one shared field holds across the selection: one value per
/// analysis, in the selection's order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SharedValue(pub(super) Vec<String>);

impl SharedValue {
    /// The value every analysis holds, when they all hold the same one.
    pub(super) fn common(&self) -> Option<&str> {
        let first = self.0.first()?;
        self.0
            .iter()
            .all(|value| value == first)
            .then_some(first.as_str())
    }

    /// What the field says while the analyses hold different values.
    pub(super) fn differs(&self) -> String {
        format!("Differs: {}", self.0.join(", "))
    }
}

/// How a draft spells its sweep's spacing: an index into the spacing
/// choices, or the noise form's own mode, whose list mode has no spacing.
enum Spacing<'a> {
    Index(&'a mut usize),
    Noise(&'a mut NoiseSweepType),
}

impl Spacing<'_> {
    fn get(&self) -> Option<usize> {
        match self {
            Self::Index(index) => Some(**index),
            Self::Noise(mode) => mode.selection_index(),
        }
        .filter(|index| *index < analysis_form::SWEEP_KINDS.len())
    }

    fn set(&mut self, index: usize) {
        match self {
            Self::Index(held) => **held = index,
            Self::Noise(mode) => {
                **mode = match index {
                    0 => NoiseSweepType::Decade,
                    1 => NoiseSweepType::Octave,
                    _ => NoiseSweepType::Linear,
                }
            }
        }
    }
}

/// One analysis's frequency band, as its own draft spells it.
struct Band<'a> {
    start: &'a mut String,
    stop: &'a mut String,
    points: &'a mut String,
    spacing: Spacing<'a>,
}

impl<'a> Band<'a> {
    fn indexed(
        start: &'a mut String,
        stop: &'a mut String,
        points: &'a mut String,
        spacing: &'a mut usize,
    ) -> Self {
        Self {
            start,
            stop,
            points,
            spacing: Spacing::Index(spacing),
        }
    }

    fn of_sweep(sweep: &'a mut FrequencySweepDraft) -> Self {
        Self::indexed(
            &mut sweep.start,
            &mut sweep.stop,
            &mut sweep.points,
            &mut sweep.sweep,
        )
    }

    fn text(&mut self, field: SharedField) -> Option<&mut String> {
        match field {
            SharedField::Start => Some(self.start),
            SharedField::Stop => Some(self.stop),
            SharedField::Points => Some(self.points),
            SharedField::Spacing => None,
        }
    }
}

/// The frequency band of `draft`, for every kind that sweeps one.
fn band(draft: &mut AnalysisDraft) -> Option<Band<'_>> {
    use AnalysisDraft as D;

    Some(match draft {
        D::Ac(s) => Band::indexed(&mut s.fstart, &mut s.fstop, &mut s.points, &mut s.sweep),
        D::Disto(s) => Band::indexed(
            &mut s.sweep.fstart,
            &mut s.sweep.fstop,
            &mut s.sweep.points,
            &mut s.sweep.sweep,
        ),
        D::Noise(s) => Band {
            start: &mut s.fstart,
            stop: &mut s.fstop,
            points: &mut s.points,
            spacing: Spacing::Noise(&mut s.sweep),
        },
        D::Stb(s) | D::Hbstb(s) | D::Pstb(s) => Band::indexed(
            &mut s.start_freq,
            &mut s.stop_freq,
            &mut s.num_points,
            &mut s.sweep_type_idx,
        ),
        D::Pac(s) | D::Hbac(s) => Band::indexed(
            &mut s.start_freq,
            &mut s.stop_freq,
            &mut s.num_points,
            &mut s.sweep_type_idx,
        ),
        D::Pxf(s) => Band::indexed(
            &mut s.start_freq,
            &mut s.stop_freq,
            &mut s.num_points,
            &mut s.sweep_type_idx,
        ),
        D::Pnoise(s) => Band::indexed(
            &mut s.start_freq,
            &mut s.stop_freq,
            &mut s.num_points,
            &mut s.sweep_type_idx,
        ),
        D::SParameter(s) => Band::indexed(
            &mut s.start_freq,
            &mut s.stop_freq,
            &mut s.num_points,
            &mut s.sweep_type_idx,
        ),
        D::Hbsp(s) | D::Psp(s) => Band::of_sweep(&mut s.sweep),
        D::Hbnoise(s) => Band::of_sweep(&mut s.sweep),
        D::Qpac(s) => Band::of_sweep(&mut s.sweep),
        D::Qpxf(s) => Band::of_sweep(&mut s.sweep),
        D::Qpnoise(s) => Band::of_sweep(&mut s.sweep),
        D::Qpsp(s) => Band::of_sweep(&mut s.sweep),
        _ => return None,
    })
}

/// What the selection's drafts hold in each field of a frequency band, when
/// every one of them sweeps one with a graded spacing.
pub(super) fn shared_band(drafts: &[AnalysisDraft]) -> Option<Vec<(SharedField, SharedValue)>> {
    let mut start = Vec::new();
    let mut stop = Vec::new();
    let mut points = Vec::new();
    let mut spacing = Vec::new();
    for draft in drafts {
        let mut copy = draft.clone();
        let band = band(&mut copy)?;
        let index = band.spacing.get()?;
        start.push(band.start.clone());
        stop.push(band.stop.clone());
        points.push(band.points.clone());
        spacing.push(analysis_form::SWEEP_KINDS[index].to_owned());
    }
    Some(vec![
        (SharedField::Start, SharedValue(start)),
        (SharedField::Stop, SharedValue(stop)),
        (SharedField::Points, SharedValue(points)),
        (SharedField::Spacing, SharedValue(spacing)),
    ])
}

/// Write `text` into `field` of every analysis in `ids`, as one step of the
/// setup's Undo. A spacing is written as its position among the choices.
/// Text one of them refuses is written to none of them, and the reason
/// names the field.
pub(super) fn write_shared_field(
    cx: &mut Cx<'_, SimulateFeature>,
    ids: &[AnalysisInstanceId],
    field: SharedField,
    text: &str,
) -> Result<(), String> {
    let spacing = match field {
        SharedField::Spacing => Some(
            analysis_form::SWEEP_KINDS
                .iter()
                .position(|choice| *choice == text)
                .ok_or_else(|| format!("{text} is not a spacing"))?,
        ),
        _ => None,
    };
    let label = field_label(field, spacing);
    let read = match field {
        SharedField::Start | SharedField::Stop => drafts::read_number_or_expression(
            text,
            StatedUnit::of("Hz"),
            cx.model.preferences.quantity_presentation_policy(),
            cx.wb.number_locale,
        )
        .map_err(|reason| drafts::field_reason(label, &reason))?,
        SharedField::Points | SharedField::Spacing => None,
    };
    let text = read.as_deref().unwrap_or(text);
    let mut edits = Vec::new();
    for id in ids {
        let Some(committed) = drafts::committed_draft(cx.model, *id) else {
            continue;
        };
        let mut edited = committed.clone();
        if let Some(mut band) = band(&mut edited) {
            match spacing {
                Some(index) => band.spacing.set(index),
                None => {
                    if let Some(held) = band.text(field) {
                        text.clone_into(held);
                    }
                }
            }
        }
        if drafts::same_draft(&edited, &committed) {
            continue;
        }
        if let Some(problem) = drafts::new_problem(
            cx.model,
            &mut cx.state.periodic_sources,
            &edited,
            &committed,
            label,
        ) {
            return Err(drafts::field_reason(label, &problem));
        }
        edits.push((*id, edited));
    }
    if edits.is_empty() {
        return Ok(());
    }
    commit_drafts(cx, edits, label)
}

/// What the editor of several analyses asks for once it has drawn.
enum SharedAsk {
    Write(SharedField, String),
    RunAt(AnalysisRunAt),
}

/// Draw the editor of the analyses `ids`, the selection's, and carry out
/// what is asked of it.
pub(super) fn shared_editor(
    ui: &mut Ui,
    cx: &mut Cx<'_, SimulateFeature>,
    ids: &[AnalysisInstanceId],
    resolved: &participation::PlanParticipation,
) {
    let Ok(plan) = cx.model.sim_setup.stable_analysis_plan() else {
        return;
    };
    let chosen = ids
        .iter()
        .filter_map(|id| plan.instance(*id))
        .collect::<Vec<_>>();
    let names = chosen
        .iter()
        .map(|instance| instance.display_name().to_owned())
        .collect::<Vec<_>>();
    let drafts = chosen
        .iter()
        .map(|instance| instance.draft().clone())
        .collect::<Vec<_>>();
    let matrix = resolved.space_keys.len();
    let run_at = SharedValue(
        ids.iter()
            .filter_map(|id| resolved.for_instance(*id))
            .map(|entry| participation::run_at_value(entry, matrix))
            .collect(),
    );
    let mut ask = None;
    let t = Tokens::get(ui.ctx());
    egui::Frame::new().fill(t.color.bg_app).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        panel_body(ui, |ui| {
            section_header(
                ui,
                &format!("{} analyses", names.len()),
                Some(&names.join(", ")),
            );
            if let Some(band) = shared_band(&drafts) {
                let spacing = band
                    .iter()
                    .find(|(field, _)| *field == SharedField::Spacing)
                    .and_then(|(_, value)| value.common())
                    .and_then(|common| {
                        analysis_form::SWEEP_KINDS
                            .iter()
                            .position(|choice| *choice == common)
                    });
                for (field, value) in &band {
                    let asked = match field {
                        SharedField::Spacing => spacing_row(ui, value),
                        _ => text_row(ui, ids, *field, field_label(*field, spacing), value),
                    };
                    if let Some(text) = asked {
                        ask = Some(SharedAsk::Write(*field, text));
                    }
                }
            }
            if resolved.has_axes && !run_at.0.is_empty() {
                section_header(ui, "Run at", None);
                if let Some(picked) = run_at_row(ui, &run_at) {
                    ask = Some(SharedAsk::RunAt(picked));
                }
                if let Some(refused) = participation::run_at_refusal(ui.ctx(), ids) {
                    problem_line(ui, Problem::Failure, &refused);
                }
            }
        });
    });
    match ask {
        Some(SharedAsk::Write(field, text)) => {
            let key = field_key(ids, field);
            match write_shared_field(cx, ids, field, &text) {
                Ok(()) => ui.data_mut(|data| data.remove::<(String, String)>(key.with(REFUSED))),
                Err(reason) => {
                    ui.data_mut(|data| data.insert_temp(key.with(REFUSED), (text, reason)));
                }
            }
            ui.ctx().request_repaint();
        }
        Some(SharedAsk::RunAt(run_at)) => {
            let outcome = participation::set_runs_at(cx, ids, &run_at);
            if let Err(error) = &outcome {
                record_failure(cx, error);
            }
            participation::keep_run_at_outcome(ui.ctx(), ids, outcome);
            ui.ctx().request_repaint();
        }
        None => {}
    }
}

/// Where a shared text field keeps what it was refused, beside its typed
/// text.
const REFUSED: &str = "refused";

/// The identity of the shared field `field` over the selection `ids`: what
/// is typed there is held under it, and its row is drawn under it, so a
/// refusal appearing above cannot move the field that has the keyboard.
fn field_key(ids: &[AnalysisInstanceId], field: SharedField) -> egui::Id {
    egui::Id::new("shared-analysis-field").with(ids).with(field)
}

/// The label a shared field's row reads. The points field names what a
/// point is in the spacing every analysis holds, as the single form does.
fn field_label(field: SharedField, spacing: Option<usize>) -> &'static str {
    match field {
        SharedField::Start => "Start",
        SharedField::Stop => "Stop",
        SharedField::Points => spacing.map_or(
            analysis_form::SWEEP_POINT_NEUTRAL_LABEL,
            analysis_form::sweep_point_field_label,
        ),
        SharedField::Spacing => "Spacing",
    }
}

/// A shared text field: the common value, or empty and saying that the
/// analyses differ. What is typed is held while the field has the keyboard
/// and answered when it lets go, unless nothing new was typed. Text the
/// analyses refused stays in the field, outlined, with the reason under it,
/// until it is changed. Escape gives up either, and shows the value again.
fn text_row(
    ui: &mut Ui,
    ids: &[AnalysisInstanceId],
    field: SharedField,
    label: &str,
    value: &SharedValue,
) -> Option<String> {
    let key = field_key(ids, field);
    let refused = ui.data_mut(|data| data.get_temp::<(String, String)>(key.with(REFUSED)));
    let common = value.common().unwrap_or_default().to_owned();
    let mut text = ui
        .data_mut(|data| data.get_temp::<String>(key))
        .or_else(|| refused.as_ref().map(|(text, _)| text.clone()))
        .unwrap_or_else(|| common.clone());
    let hint = if value.common().is_some() {
        String::new()
    } else {
        value.differs()
    };
    let still_refused = refused.as_ref().is_some_and(|(held, _)| *held == text);
    let response = ui
        .scope_builder(egui::UiBuilder::new().id(key.with("row")), |ui| {
            property_row_input_with_hint(ui, label, &mut text, &hint, still_refused)
        })
        .inner;
    match &refused {
        Some((held, reason)) if *held == text => {
            problem_line(ui, Problem::Failure, reason);
        }
        Some(_) => ui.data_mut(|data| data.remove::<(String, String)>(key.with(REFUSED))),
        None => {}
    }
    if response.has_focus() {
        ui.data_mut(|data| data.insert_temp(key, text));
        return None;
    }
    ui.data_mut(|data| data.remove::<String>(key));
    if response.lost_focus() && escape_pressed(ui) {
        ui.data_mut(|data| data.remove::<(String, String)>(key.with(REFUSED)));
        return None;
    }
    let typed = text.trim();
    let answered = response.lost_focus() && !typed.is_empty() && typed != common;
    answered.then(|| typed.to_owned())
}

/// The shared spacing: the choice every analysis holds, or what each of
/// them holds while they differ.
fn spacing_row(ui: &mut Ui, value: &SharedValue) -> Option<String> {
    let options = analysis_form::SWEEP_KINDS
        .iter()
        .map(|choice| (*choice).to_owned())
        .collect::<Vec<_>>();
    let shown = value
        .common()
        .map_or_else(|| value.differs(), str::to_owned);
    property_row_control(ui, "Spacing", |ui| {
        select(
            ui,
            "shared-analysis-spacing",
            "Spacing",
            &shown,
            &options,
            ui.available_width(),
        )
    })
    .and_then(|picked| options.get(picked).cloned())
}

/// The shared Points row: All points or Nominal for every analysis at once.
/// Chosen points are a list of one run set's points per analysis, so they
/// are chosen one analysis at a time.
fn run_at_row(ui: &mut Ui, value: &SharedValue) -> Option<AnalysisRunAt> {
    let shown = value
        .common()
        .map_or_else(|| value.differs(), str::to_owned);
    let options = participation::RUN_AT_CHOICES[..2]
        .iter()
        .map(|choice| (*choice).to_owned())
        .collect::<Vec<_>>();
    property_row_control(ui, "Points", |ui| {
        select(
            ui,
            "shared-analysis-run-at",
            "Points",
            &shown,
            &options,
            ui.available_width(),
        )
    })
    .map(|picked| {
        if picked == 0 {
            AnalysisRunAt::AllPoints
        } else {
            AnalysisRunAt::NominalPoint
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::simulate::test_host::SimulateTestHost;

    /// Three analyses of the frequency family, their stops 10G, 10G and
    /// 100M.
    fn three_bands(model: &mut Model) -> Vec<AnalysisInstanceId> {
        let plan = model
            .sim_setup
            .stable_analysis_plan_mut()
            .expect("stable plan");
        let mut ids = Vec::new();
        for (kind, stop) in [
            (AnalysisKind::Ac, "10G"),
            (AnalysisKind::Noise, "10G"),
            (AnalysisKind::Stb, "100M"),
        ] {
            let (id, _) = plan.insert(kind).expect("the kind inserts");
            plan.edit(id, |draft| {
                let mut band = band(draft).expect("the kind sweeps a band");
                "1k".clone_into(band.start);
                stop.clone_into(band.stop);
                "20".clone_into(band.points);
                band.spacing.set(0);
            })
            .expect("the band edits");
            ids.push(id);
        }
        ids
    }

    fn drafts_of(model: &Model, ids: &[AnalysisInstanceId]) -> Vec<AnalysisDraft> {
        ids.iter()
            .map(|id| drafts::committed_draft(model, *id).expect("the analysis"))
            .collect()
    }

    fn value(model: &Model, ids: &[AnalysisInstanceId], field: SharedField) -> SharedValue {
        shared_band(&drafts_of(model, ids))
            .expect("every one sweeps a band")
            .into_iter()
            .find(|(held, _)| *held == field)
            .map(|(_, value)| value)
            .expect("the field is shared")
    }

    /// A field the analyses hold alike shows that value; one they hold
    /// differently shows none and names theirs.
    #[test]
    fn a_shared_field_shows_the_common_value_or_says_it_differs() {
        let mut harness = SimulateTestHost::harness();
        let ids = three_bands(&mut harness.model);

        let start = value(&harness.model, &ids, SharedField::Start);
        assert_eq!(start.common(), Some("1k"));
        let stop = value(&harness.model, &ids, SharedField::Stop);
        assert_eq!(stop.common(), None);
        assert_eq!(stop.differs(), "Differs: 10G, 10G, 100M");
        let spacing = value(&harness.model, &ids, SharedField::Spacing);
        assert_eq!(spacing.common(), Some("Per decade"));
    }

    /// A value typed in a shared field is written to every analysis, as
    /// one step of the setup's Undo.
    #[test]
    fn a_value_typed_in_a_shared_field_is_written_to_every_analysis_in_one_step() {
        let mut harness = SimulateTestHost::harness();
        let ids = three_bands(&mut harness.model);
        let before = value(&harness.model, &ids, SharedField::Stop);

        write_shared_field(&mut harness.cx(), &ids, SharedField::Stop, "1G")
            .expect("every analysis takes the stop");
        write_shared_field(&mut harness.cx(), &ids, SharedField::Spacing, "Linear")
            .expect("every analysis takes the spacing");

        let stop = value(&harness.model, &ids, SharedField::Stop);
        assert_eq!(stop.common(), Some("1G"));
        let spacing = value(&harness.model, &ids, SharedField::Spacing);
        assert_eq!(spacing.common(), Some("Linear"));

        let undone = |model: &mut Model| {
            model
                .undo_simulation_setup()
                .expect("a step to undo")
                .expect("the step undoes");
        };
        undone(&mut harness.model);
        assert_eq!(
            value(&harness.model, &ids, SharedField::Spacing).common(),
            Some("Per decade"),
            "one Undo takes the spacing back from every analysis"
        );
        assert_eq!(
            value(&harness.model, &ids, SharedField::Stop).common(),
            Some("1G")
        );
        undone(&mut harness.model);
        assert_eq!(
            value(&harness.model, &ids, SharedField::Stop),
            before,
            "and the next takes the stop back from every one"
        );
    }

    /// What is typed in a shared field is answered when Enter ends the
    /// typing, and given up when Escape does.
    #[test]
    fn a_shared_field_answers_what_enter_ends_and_drops_what_escape_does() {
        use egui::{Event, Key};
        use rspice_ui_kit::raster::HeadlessContext as _;
        let mut harness = SimulateTestHost::harness();
        let ids = three_bands(&mut harness.model);
        let stop = value(&harness.model, &ids, SharedField::Stop);
        let typed_and_ended_by = |ending: Key| {
            let ctx = egui::Context::default();
            crate::ui::Theme::default().apply(&ctx);
            let key = |key| Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            let frames = [
                Vec::new(),
                vec![key(Key::Tab)],
                vec![Event::Text("1G".to_owned())],
                vec![key(ending)],
                Vec::new(),
            ];
            let mut answers = Vec::new();
            for events in frames {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 200.0),
                    )),
                    events,
                    ..Default::default()
                };
                let _ = ctx.run_headless(input, |ui| {
                    answers.extend(text_row(ui, &ids, SharedField::Stop, "Stop", &stop));
                });
            }
            answers
        };
        assert_eq!(typed_and_ended_by(Key::Enter), ["1G"]);
        assert!(typed_and_ended_by(Key::Escape).is_empty());
    }

    /// Text one analysis refuses is written to none of them, and the
    /// reason names the field.
    #[test]
    fn text_one_analysis_refuses_is_written_to_none() {
        let mut harness = SimulateTestHost::harness();
        let ids = three_bands(&mut harness.model);
        let before = value(&harness.model, &ids, SharedField::Stop);

        let refused = write_shared_field(&mut harness.cx(), &ids, SharedField::Stop, "1G or so")
            .expect_err("a stop that is not a frequency is refused");

        assert!(refused.contains("Stop"), "{refused}");
        assert_eq!(value(&harness.model, &ids, SharedField::Stop), before);
    }
}
