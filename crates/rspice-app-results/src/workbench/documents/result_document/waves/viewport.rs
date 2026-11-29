//! The viewport a wave strip is being read through, and the gestures that
//! move it.
//!
//! Every pane of one analysis shares a single abscissa, so the X window is a
//! property of the strip rather than of any pane in it: a zoom taken from the
//! phase pane of a Bode pair has to move the magnitude pane with it, or the
//! two stop describing the same sweep. Y is the pane's own, because each pane
//! carries its own unit.
//!
//! The fraction arithmetic below is all done in the axis' own space —
//! logarithmic strips normalize through decades — so a window keeps its
//! geometric centre where a reader put it.

use super::*;
use crate::ui::plot::floored_span;
pub(crate) use rspice_results_ui::waves::stack::StripSurface;

pub(super) fn scaled_range(
    range: (f64, f64),
    factor: f64,
    logarithmic: bool,
) -> Option<(f64, f64)> {
    if !factor.is_finite() || factor <= 0.0 || !range.0.is_finite() || !range.1.is_finite() {
        return None;
    }
    if logarithmic {
        if range.0 <= 0.0 || range.1 <= range.0 {
            return None;
        }
        let low = range.0.log10();
        let high = range.1.log10();
        let center = (low + high) * 0.5;
        let half_span = (high - low) * 0.5 * factor;
        return Some((
            10.0_f64.powf(center - half_span),
            10.0_f64.powf(center + half_span),
        ));
    }
    if range.1 <= range.0 {
        return None;
    }
    let center = (range.0 + range.1) * 0.5;
    let half_span = (range.1 - range.0) * 0.5 * factor;
    Some((center - half_span, center + half_span))
}

/// Magnify the active pane about the centre of what it is showing.
///
/// X is written through [`set_shared_x_view`], the same way the axis editor
/// and the shared strip's own gestures write it: the panes of one analysis
/// draw a single sweep, so a zoom taken from the phase pane of a Bode pair
/// that moved only that pane's ordinal left the magnitude pane describing a
/// different window — and the pinned ordinal it left behind kept reporting
/// the strip as zoomed after a fit.
///
/// Y is the pane's own, and a pane drawing decades has to be scaled in
/// decades: scaling a logarithmic pane's endpoints linearly moves its
/// geometric centre, so a zoom in and a zoom back out did not return.
/// The strip drawn against a signal the bar's tools act on, while `surface`
/// draws it: its place among the session's strips, its analysis' model and
/// the pane it plots. A fitted stack draws none.
pub(super) fn active_xy<'a>(
    models: &'a [StripModel],
    session: &rspice_results_ui::session::ResultViewerState,
    surface: StripSurface,
) -> Option<(usize, &'a StripModel, UnitPane<'a>)> {
    if surface != StripSurface::Sheet {
        return None;
    }
    let index = focused_xy(session)?;
    let strip = session.xy_strips.get(index)?;
    let model = models
        .iter()
        .find(|model| model.analysis_key == strip.analysis)
        .filter(|model| surface.draws(model, models, session))?;
    let pane = model
        .unit_panes()
        .into_iter()
        .find(|pane| pane.axis == strip.unit)?;
    Some((index, model, pane))
}

/// The strip drawn against a signal the reader works in, by its place among
/// the session's strips, unless another stands maximized in its place: what
/// [`active_xy`] finds before it asks whether the sheet draws it.
pub(super) fn focused_xy(session: &rspice_results_ui::session::ResultViewerState) -> Option<usize> {
    let index = session.active_xy_strip()?;
    session
        .maximized_xy_strip()
        .is_none_or(|maximized| maximized == index)
        .then_some(index)
}

/// What the details panel's Active pane section states while the reader
/// works in a strip drawn against a signal the sheet draws: that strip's
/// curves against their abscissa, its units, its two scales and the window
/// it draws, which its X and Y range fields read. `analysis` names the
/// analysis it plots; `limit_mask` is the sheet's.
pub(super) fn active_xy_pane_facts(
    tokens: &Tokens,
    state: &mut ResultsParts<'_>,
    analysis: Option<String>,
    limit_mask: &'static str,
) -> Option<ActivePaneFacts> {
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        tokens,
    );
    let session = &state.results.session;
    let (index, model, pane) = active_xy(&models, session, StripSurface::Sheet)?;
    let strip = &session.xy_strips[index];
    let drawn = session.xy_focus.drawn.get(&strip.key());
    let log_x = strip.log_x
        && drawn
            .and_then(|drawn| drawn.log_x_refusal.as_ref())
            .is_none();
    let log_y = drawn.map_or_else(|| pane_log_y(session, model, &pane), |drawn| drawn.log_y);
    // The window it is held to, as it draws it, else the one it fitted.
    let held = |view: Option<(f64, f64)>, log: bool| {
        view.filter(|(low, high)| !log || (*low > 0.0 && *high > 0.0))
    };
    Some(ActivePaneFacts {
        unit: Some(pane.axis_unit().to_owned()).filter(|unit| !unit.is_empty()),
        x_unit: drawn.map(|drawn| drawn.x_unit.clone()),
        analysis,
        scale: Some(scale_name(log_y)),
        limit_mask,
        x_extent: held(strip.x_view, log_x).or(drawn.map(|drawn| drawn.x)),
        y_extent: held(strip.y_view, log_y).or(drawn.map(|drawn| drawn.y)),
        xy: Some(XyPaneFacts {
            name: rspice_results_ui::waves::xy::strip_name(model, &pane, &strip.abscissa),
            x_scale: scale_name(log_x),
        }),
    })
}

/// The name of the strip the active pane belongs to, as the instrument bar's
/// zoom and fit tooltips give it: a strip drawn against a signal, while the
/// reader works in one, is named by its curves and what they are drawn
/// against.
pub(crate) fn active_strip_name(
    state: &mut ResultsParts<'_>,
    t: &Tokens,
    surface: StripSurface,
) -> Option<String> {
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        t,
    );
    let session = &state.results.session;
    if let Some((index, model, pane)) = active_xy(&models, session, surface) {
        let abscissa = &session.xy_strips[index].abscissa;
        return Some(rspice_results_ui::waves::xy::strip_name(
            model, &pane, abscissa,
        ));
    }
    let (model, _, pane) = active_pane(&models, session, surface)?;
    pane_name(model, &pane)
}

/// The width of the bar's span box: an interval as the details panel's
/// range fields write it, `0 … 1 ms` or `250 … 750 µs`, whole at the field
/// size; a longer one shows to fewer digits at rest.
const SPAN_BOX_WIDTH: f32 = 112.0;

/// What the bar's span box is published as.
pub(crate) const SPAN_BOX_NAME: &str = "Span drawn";

/// The gap between the parts of the bar's span field: the bar's gap
/// between two controls.
const SPAN_FIELD_GAP: f32 = 4.0;

/// The width the bar gives the active strip's own field, when it has one:
/// a strip drawn against a signal carries the span of the sweep it draws,
/// named by its quantity, and the toggle that has it follow its analysis'
/// strip.
pub(crate) fn active_strip_field_width(
    state: &mut ResultsParts<'_>,
    ui: &Ui,
    t: &Tokens,
) -> Option<f32> {
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        t,
    );
    let (_, model, _) = active_xy(&models, &state.results.session, StripSurface::Sheet)?;
    model.x_range?;
    let words = ui.fonts_mut(|fonts| {
        fonts
            .layout_no_wrap(
                rspice_results_ui::waves::xy::sweep_name(model).to_owned(),
                rspice_results_ui::strip::header_font(),
                egui::Color32::WHITE,
            )
            .size()
            .x
    });
    let follow = rspice_ui_kit::widgets::Button::new(rspice_results_ui::waves::xy::FOLLOW)
        .measured_width(ui);
    Some(words + SPAN_BOX_WIDTH + follow + 2.0 * SPAN_FIELD_GAP)
}

/// The span typed into the bar's span box, held within the record `domain`:
/// empty text and the whole record are no span. `None` when the text does
/// not read as an interval, `min … max`, as the details panel's range fields
/// read one.
pub(crate) fn typed_span(text: &str, unit: &str, domain: (f64, f64)) -> Option<Option<(f64, f64)>> {
    if text.trim().is_empty() {
        return Some(None);
    }
    let (start, stop) = super::super::axis_range::parse_axis_range(text, unit)?;
    let (start, stop) = (start.max(domain.0), stop.min(domain.1));
    (start < stop).then_some(((start, stop) != domain).then_some((start, stop)))
}

/// Draw the active strip's own field on the bar: the span of the sweep the
/// strip drawn against a signal draws, in one box that writes and reads an
/// interval as the details panel's range fields do, and the toggle that has
/// it follow its analysis' strip. The box applies what was typed when the
/// reader presses Enter or leaves it; text that does not read reverts.
pub(crate) fn active_strip_field(ui: &mut Ui, state: &mut ResultsParts<'_>, t: &Tokens) {
    use super::super::axis_range::{format_axis_range, shorter_axis_ranges};
    use rspice_results_ui::waves::xy::{self, SpanEdit};
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        t,
    );
    let Some((index, model, _)) = active_xy(&models, &state.results.session, StripSurface::Sheet)
    else {
        return;
    };
    let Some(domain) = model.x_range else {
        return;
    };
    let session = &mut state.results.session;
    let strip = session.xy_strips[index].clone();
    let span = xy::drawn_span(session, &strip, domain);
    let unit = model.x_unit.as_str();
    let sweep = xy::sweep_name(model);
    let height = rspice_results_ui::chrome::ResultBarMetrics::of(ui).instrument_control;
    let id = egui::Id::new(("xy-span-draft", strip.key()));
    let committed = format_axis_range(span, unit);
    let draft = ui.data_mut(|data| data.get_temp::<String>(id));
    // At rest a box too narrow for the interval shows it to fewer digits,
    // never cut through its own ellipsis.
    let font = rspice_ui_kit::theme::field_mono();
    let inset = rspice_ui_kit::tokens::FIELD_TEXT_INSET;
    let room = SPAN_BOX_WIDTH - 2.0 * inset;
    let fits = |text: &str| {
        ui.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::WHITE)
                .size()
                .x
        }) <= room
    };
    let resting = std::iter::once(committed.clone())
        .chain(shorter_axis_ranges(span, unit))
        .find(|text| fits(text))
        .unwrap_or_else(|| committed.clone());
    let mut text = draft.clone().unwrap_or_else(|| resting.clone());
    ui.spacing_mut().item_spacing.x = SPAN_FIELD_GAP;
    ui.label(rspice_results_ui::strip::header_words(sweep, t));
    let response = ui
        .add_sized(
            egui::vec2(SPAN_BOX_WIDTH, height),
            egui::TextEdit::singleline(&mut text)
                .id(id.with("edit"))
                .font(font)
                .margin(egui::Margin::symmetric(inset as i8, 2))
                .vertical_align(egui::Align::Center),
        )
        .on_hover_text(format!(
            "The span of {sweep} the curves are drawn over: {committed}. Enter applies; \
             empty is the whole record. Typing a span stops following."
        ));
    rspice_ui_kit::widgets::name_control(ui, &response, SPAN_BOX_NAME);
    let mut edit = None;
    if response.has_focus() {
        // Editing starts from the interval in full, not the shorter
        // spelling shown at rest.
        if draft.is_none() && text == resting {
            text.clone_from(&committed);
        }
        ui.data_mut(|data| data.insert_temp(id, text.clone()));
    } else if response.lost_focus() {
        ui.data_mut(|data| data.remove::<String>(id));
        if text != committed
            && let Some(range) = typed_span(&text, unit, domain)
            && (strip.follow_view || range != strip.sweep_range)
        {
            edit = Some(SpanEdit::Typed(range));
        }
    } else if draft.is_some() {
        ui.data_mut(|data| data.remove::<String>(id));
    }
    if rspice_ui_kit::widgets::Button::new(xy::FOLLOW)
        .selected(strip.follow_view)
        .show(ui)
        .on_hover_text(format!(
            "Follow the {sweep} window the analysis' strip shows: zooming that strip \
             chooses the span drawn here."
        ))
        .clicked()
    {
        edit = Some(SpanEdit::Follow(!strip.follow_view));
    }
    if let Some(edit) = edit {
        xy::apply_span_edit(session, index, (span, domain), edit);
    }
}

/// What the bar's strip tools read: whether a strip `surface` draws is
/// active for them, its X scale and why it cannot be logarithmic, whether a
/// strip stands maximized and whether the sheet stands more than one.
pub(crate) fn active_strip_tools(
    state: &mut ResultsParts<'_>,
    t: &Tokens,
    surface: StripSurface,
) -> rspice_results_ui::chrome::instrument::StripTools {
    let maximized = state.results.session.maximized_strip.is_some();
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        t,
    );
    let session = &state.results.session;
    let several_strips = rspice_results_ui::waves::stack::sheet_strip_count(&models, session) > 1;
    if let Some((index, _, _)) = active_xy(&models, session, surface) {
        let strip = &session.xy_strips[index];
        let drawn = session.xy_focus.drawn.get(&strip.key());
        let log_x_refusal = drawn.and_then(|drawn| drawn.log_x_refusal.clone());
        return rspice_results_ui::chrome::instrument::StripTools {
            active: true,
            log_x: strip.log_x && log_x_refusal.is_none(),
            log_x_refusal,
            maximized,
            several_strips,
        };
    }
    match active_pane(&models, session, surface) {
        Some((model, _, _)) => rspice_results_ui::chrome::instrument::StripTools {
            active: true,
            log_x: model.x_scale == XScale::Log10,
            log_x_refusal: rspice_results_ui::waves::stack::log_x_refusal(model),
            maximized,
            several_strips,
        },
        None => rspice_results_ui::chrome::instrument::StripTools {
            maximized,
            several_strips,
            ..Default::default()
        },
    }
}

/// One of the bar's strip tools, which act on the active strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StripTool {
    /// Open the expression editor over it.
    AddExpression,
    /// Turn its X axis between linear and logarithmic.
    LogX,
    /// Maximize it, or restore every strip.
    Maximize,
}

/// Carry out `tool` on the active strip, while `surface` draws it.
/// Restoring needs none: with a strip maximized, maximize restores every
/// strip whichever is active.
pub(crate) fn act_on_active_strip(
    state: &mut ResultsParts<'_>,
    t: &Tokens,
    tool: StripTool,
    surface: StripSurface,
) {
    use rspice_results_ui::waves::stack;
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        t,
    );
    let session = &mut state.results.session;
    if let Some((index, model, _)) = active_xy(&models, session, surface) {
        match tool {
            StripTool::Maximize => stack::toggle_maximized_xy_strip(session, index),
            StripTool::AddExpression => {
                stack::open_expression_editor(session, model.analysis_key);
            }
            StripTool::LogX => {
                let key = session.xy_strips[index].key();
                let refused = session
                    .xy_focus
                    .drawn
                    .get(&key)
                    .is_some_and(|drawn| drawn.log_x_refusal.is_some());
                if !refused {
                    let held = &mut session.xy_strips[index];
                    held.log_x = !held.log_x;
                    // A range read on one scale is no view on the other.
                    held.x_view = None;
                }
            }
        }
        return;
    }
    let active = active_pane(&models, session, surface).map(|(model, _, _)| model);
    match (tool, active) {
        (StripTool::Maximize, _) if session.maximized_strip.is_some() => {
            session.maximized_strip = None;
            session.xy_focus.maximized = None;
        }
        (StripTool::Maximize, Some(model)) => {
            stack::toggle_maximized_strip(session, model.analysis_key);
        }
        (StripTool::AddExpression, Some(model)) => {
            stack::open_expression_editor(session, model.analysis_key);
        }
        (StripTool::LogX, Some(model)) if stack::log_x_refusal(model).is_none() => {
            stack::toggle_x_scale(session, model);
        }
        _ => {}
    }
}

pub(crate) fn zoom_active_pane(
    state: &mut ResultsParts<'_>,
    t: &Tokens,
    factor: f64,
    surface: StripSurface,
) {
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        t,
    );
    if let Some((index, _, _)) = active_xy(&models, &state.results.session, surface) {
        zoom_xy_strip(&mut state.results.session, index, factor);
        return;
    }
    let Some((model, ordinal, pane)) = active_pane(&models, &state.results.session, surface) else {
        return;
    };
    let logarithmic_y = pane_log_y(&state.results.session, model, &pane);
    let current = state.results.session.analysis_plot_view_pane(
        super::super::ResultViewer::Waves,
        model.analysis_key,
        pane.slot,
    );
    let x = shared_x_view(&state.results.session, model.analysis_key)
        .or(model.x_range)
        .and_then(|range| scaled_range(range, factor, model.x_scale == XScale::Log10))
        .and_then(|range| floored_span(range, model.x_scale));
    let y = match current.y {
        Some(range) => Some(range),
        None => displayed_pane_auto_y(state, model, &pane, ordinal, t),
    }
    .and_then(|range| scaled_range(range, factor, logarithmic_y))
    .and_then(|range| {
        floored_span(
            range,
            if logarithmic_y {
                XScale::Log10
            } else {
                XScale::Linear
            },
        )
    });
    if let Some(x) = x {
        set_shared_x_view(&mut state.results.session, model.analysis_key, Some(x));
    }
    if let Some(y) = y {
        state
            .results
            .session
            .analysis_plot_view_pane_mut(
                super::super::ResultViewer::Waves,
                model.analysis_key,
                pane.slot,
            )
            .y = Some(y);
    }
}

/// Magnify the strip drawn against a signal at `index` about the centre of
/// the window it last drew, each axis in its own space.
fn zoom_xy_strip(
    session: &mut rspice_results_ui::session::ResultViewerState,
    index: usize,
    factor: f64,
) {
    let Some(strip) = session.xy_strips.get(index) else {
        return;
    };
    let Some(drawn) = session.xy_focus.drawn.get(&strip.key()).cloned() else {
        return;
    };
    let scale = |logarithmic: bool| {
        if logarithmic {
            XScale::Log10
        } else {
            XScale::Linear
        }
    };
    let log_x = strip.log_x && drawn.log_x_refusal.is_none();
    let zoomed = |range, logarithmic| {
        scaled_range(range, factor, logarithmic)
            .and_then(|range| floored_span(range, scale(logarithmic)))
    };
    let x = zoomed(drawn.x, log_x);
    let y = zoomed(drawn.y, drawn.log_y);
    let held = &mut session.xy_strips[index];
    if x.is_some() {
        held.x_view = x;
    }
    if y.is_some() {
        held.y_view = y;
    }
}

/// Fit the active pane, while `surface` draws it: its own Y returns to the
/// data, and the strip's shared abscissa returns with it.
///
/// The X window belongs to the strip rather than to this pane, so dropping it
/// on one ordinal alone left every sibling pane pinned to a window the reader
/// had just asked to leave — and any ordinal the strip no longer draws kept
/// the whole strip reading as zoomed, with no pane left to fit it from.
pub(crate) fn fit_active_pane(state: &mut ResultsParts<'_>, t: &Tokens, surface: StripSurface) {
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        t,
    );
    if let Some((index, _, _)) = active_xy(&models, &state.results.session, surface) {
        let held = &mut state.results.session.xy_strips[index];
        held.x_view = None;
        held.y_view = None;
        return;
    }
    let Some((model, _, pane)) = active_pane(&models, &state.results.session, surface) else {
        return;
    };
    state.results.session.clear_analysis_plot_view_axis(
        super::super::ResultViewer::Waves,
        model.analysis_key,
        super::super::PaneAxis::X,
    );
    state
        .results
        .session
        .analysis_plot_view_pane_mut(
            super::super::ResultViewer::Waves,
            model.analysis_key,
            pane.slot,
        )
        .y = None;
}

/// Drop every pinned viewport on the strip the active pane belongs to.
///
/// The instrument bar's fit button fits one pane; the workspace-level Fit
/// gesture fits the whole strip, because the panes of a strip share one X
/// domain and leaving the others pinned would make them disagree about the
/// window they show. With no active pane — nothing has been clicked yet —
/// every strip of the sheet fits, which is what "fit" means before the user
/// has singled one out.
pub(crate) fn fit_active_strip(state: &mut ResultsParts<'_>) {
    let viewer = super::super::ResultViewer::Waves;
    if let Some(index) = state.results.session.active_xy_strip() {
        let held = &mut state.results.session.xy_strips[index];
        held.x_view = None;
        held.y_view = None;
        return;
    }
    match state.results.session.active_wave_pane.as_ref() {
        Some(key) => {
            let analysis = key.analysis;
            state
                .results
                .session
                .reset_analysis_plot_view(viewer, analysis);
        }
        None => state.results.session.reset_all_analysis_plot_views(viewer),
    }
}

/// Fit Y to the window in view. Every pane of the active pane's strip lets go
/// of the Y range it was pinned to, so each refits to what the X window
/// shows, and the window itself stays where the reader put it. With no
/// active pane every strip of the sheet fits, the XY strips with them.
pub(crate) fn fit_y_to_visible_x(state: &mut ResultsParts<'_>) {
    let viewer = super::super::ResultViewer::Waves;
    let session = &mut state.results.session;
    if let Some(index) = session.active_xy_strip() {
        session.xy_strips[index].y_view = None;
        return;
    }
    match session.active_wave_pane.as_ref().map(|key| key.analysis) {
        Some(analysis) => {
            session.clear_analysis_plot_view_axis(viewer, analysis, super::super::PaneAxis::Y);
        }
        None => {
            session.clear_every_analysis_plot_view_axis(viewer, super::super::PaneAxis::Y);
            for strip in session.xy_strips.iter_mut() {
                strip.y_view = None;
            }
        }
    }
}

/// A cursor jump whose search walks a stored trace on a Results job; the cursor moves when it
/// answers.
#[derive(Debug, Clone)]
pub(crate) struct PendingJump {
    pub(crate) search: rspice_results_ui::waves::navigation::JumpSearch,
    pub(crate) job: crate::workbench::results_job::ResultsJob<Result<f64, String>>,
}

/// Move the stepping cursor to `jump` on the trace it reads: the selected
/// trace, else the one cursor A was anchored to, else the active pane's.
///
/// The arrow keys step it sample by sample, Shift+arrow from peak to peak
/// and Alt+arrow from crossing to crossing; the Results commands move it to
/// the maximum, the minimum, a peak or a crossing.
///
/// A step to a neighbouring sample, and any jump on a trace in memory, lands now: `Some` of
/// where. A peak, crossing or extreme of a stored trace is searched on a Results job, since the
/// search reads the trace from its start; `None`, and [`poll_cursor_jump`] moves the cursor
/// when the job answers. A search that has answered by the time it is started (the browser's
/// run as they start) lands now, as `Some`. A jump asked while another searches replaces it.
pub(crate) fn jump_cursor(
    state: &mut ResultsParts<'_>,
    tokens: &Tokens,
    jump: rspice_results_ui::waves::navigation::CursorJump,
) -> Result<Option<f64>, String> {
    use rspice_results_ui::waves::navigation::{land_jump, prepare_jump};
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        tokens,
    );
    if let Some(running) = state.results.cursor_jump.take() {
        running.job.cancel();
    }
    let search = prepare_jump(&state.results.session, &models, jump)?;
    if !search.walks_store() {
        let x = search.run()?;
        land_jump(&mut state.results.session, &models, &search, x);
        return Ok(Some(x));
    }
    let work = search.clone();
    let job = crate::workbench::results_job::ResultsJob::start("cursor-jump", move |job| {
        job.step(&format!("Searching {}", work.trace_name()), 0);
        Ok(work.run())
    });
    let pending = PendingJump { search, job };
    if pending.job.is_finished() {
        return land_answered_jump(state, tokens, pending);
    }
    state.results.cursor_jump = Some(pending);
    Ok(None)
}

/// Move the cursor a jump's search found, once its job has answered, or say on the status bar
/// why it found nothing. Whether a search is still running.
pub(crate) fn poll_cursor_jump(state: &mut ResultsParts<'_>, tokens: &Tokens) -> bool {
    let Some(pending) = state.results.cursor_jump.as_ref() else {
        return false;
    };
    if !pending.job.is_finished() {
        return true;
    }
    let Some(pending) = state.results.cursor_jump.take() else {
        return false;
    };
    if let Err(refusal) = land_answered_jump(state, tokens, pending) {
        state.prompt(format!("{refusal}."));
    }
    false
}

/// Move the cursor to where a finished search found its place: `Some` of where, why it found
/// nothing, or `None` when the search was cancelled.
fn land_answered_jump(
    state: &mut ResultsParts<'_>,
    tokens: &Tokens,
    pending: PendingJump,
) -> Result<Option<f64>, String> {
    use crate::workbench::results_job::JobOutcome;
    match pending.job.take_outcome() {
        Some(JobOutcome::Done(Ok(x))) => {
            let presentation = state.results_reads().presentation_policy();
            let models = cached_models(
                &state.model.simulation,
                state.results,
                presentation.complex_number_display(),
                tokens,
            );
            rspice_results_ui::waves::navigation::land_jump(
                &mut state.results.session,
                &models,
                &pending.search,
                x,
            );
            Ok(Some(x))
        }
        Some(JobOutcome::Done(Err(refusal))) => Err(refusal),
        Some(JobOutcome::Failed(reason)) => Err(format!(
            "{} could not be searched: {reason}",
            pending.search.trace_name()
        )),
        Some(JobOutcome::Cancelled) | None => Ok(None),
    }
}

/// Wait for a cursor jump's search and land it as [`poll_cursor_jump`] does: the search's
/// answer, or `None` when none was running.
#[cfg(test)]
pub(crate) fn settle_cursor_jump(
    state: &mut ResultsParts<'_>,
    tokens: &Tokens,
) -> Option<Result<f64, String>> {
    use crate::workbench::results_job::JobOutcome;
    let pending = state.results.cursor_jump.take()?;
    assert!(
        pending.job.wait(std::time::Duration::from_secs(60)),
        "the search answers"
    );
    let answer = match pending.job.take_outcome() {
        Some(JobOutcome::Done(answer)) => answer,
        outcome => panic!("the search ended {outcome:?}"),
    };
    if let Ok(x) = answer {
        let presentation = state.results_reads().presentation_policy();
        let models = cached_models(
            &state.model.simulation,
            state.results,
            presentation.complex_number_display(),
            tokens,
        );
        rspice_results_ui::waves::navigation::land_jump(
            &mut state.results.session,
            &models,
            &pending.search,
            x,
        );
    }
    Some(answer)
}

/// Whether a cursor jump has a waveform sheet to work on, or why not.
pub(crate) fn cursor_jump_availability(
    state: super::super::ResultsReads<'_>,
) -> Result<(), &'static str> {
    if !state.model.simulation.retained.has_results() {
        return Err("no result dataset is available");
    }
    if !rspice_results::result_presentation::viewer_uses_wave_stack(state.results.session.viewer) {
        return Err("open a waveform sheet in Results");
    }
    Ok(())
}
