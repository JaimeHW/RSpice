//! Waveform pane legend rows and their visibility controls.

use super::pane::SwatchStyle;
use super::{
    ReadoutPolicy, StripModel, StripTrace, TraceKind, UnitPane, cursor_interpolation, no_level,
};
use crate::strip::{self, HEADER_PADDING_X};
use egui::Ui;
use rspice_results::calculator::signal_name::signal_formula;
use rspice_results::family_projection::FamilyPart;
use rspice_results::visualization_document::{Abscissa, Strip};
use rspice_ui_kit::{plot::paint_trace_swatch, theme, tokens::Tokens};
use rspice_vocabulary::quantity::QuantityPresentationPolicy;
use std::borrow::Cow;

mod trace_list;

/// A pane header row, its bottom rule included: the band above the rule is
/// the compact button's height and two points either side of it, so every
/// control stands centred on whole pixels.
pub const WAVE_PANE_HEADER_HEIGHT: f32 = 26.0;

/// The air between the strip's analysis tag and the legend after it.
const TAG_GAP: f32 = 8.0;

/// Write `model`'s analysis tag at the start of `within`, on the row that
/// spans `row`, and after it what a strip drawn against a signal plots its
/// curves `against`; the width they take. On a page of panes the tag of the
/// pane a reader works in reads in full ink and reports itself selected, the
/// others' dim; its hover follows it with what the strip shows of the run.
fn strip_tag(
    ui: &mut Ui,
    model: &StripModel,
    row: egui::Rect,
    within: egui::Rect,
    against: Option<&str>,
) -> f32 {
    let mark = strip::header_row_mark(ui.ctx(), row);
    let kind = strip::KindTag::new(ui, &model.kind_tag, model.incomplete, mark)
        .described(super::stack::strip_subtitle(model));
    let width = kind.width().min(within.width());
    if let Some(written) = kind.show(ui, within.with_max_x(within.left() + width))
        && mark == Some(true)
    {
        ui.ctx()
            .accesskit_node_builder(written.id, |node| node.set_selected(true));
    }
    let Some(against) = against else {
        return width;
    };
    // In the header's words, as the strip's subtitle was, cut where the row
    // is narrower.
    let words = format!("vs {against}");
    let left = (within.left() + width + TAG_GAP).min(within.right());
    let natural = ui.fonts_mut(|fonts| {
        fonts
            .layout_no_wrap(words.clone(), strip::header_font(), egui::Color32::WHITE)
            .size()
            .x
    });
    let room = egui::Rect::from_min_max(
        egui::pos2(left, within.top()),
        egui::pos2((left + natural).min(within.right()), within.bottom()),
    );
    if room.width() > 0.0 {
        let t = Tokens::get(ui.ctx());
        let mut slot = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(room)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        slot.set_clip_rect(room);
        slot.add(
            egui::Label::new(strip::header_words(&words, &t))
                .truncate()
                .selectable(false),
        );
    }
    room.right() - within.left()
}

/// The row a strip with no pane to draw stands its analysis tag on, where a
/// pane's legend row would start with it: nothing would name the analysis
/// otherwise. It is a strip header row, so whatever holds the strip, a
/// document's pane, gives it its menu.
pub(crate) fn tag_row(ui: &mut Ui, model: &StripModel) {
    let row = bare_tag_row(ui, model, None);
    strip::note_header_row(ui.ctx(), row.id, row.rect);
}

/// The row a strip drawn against a signal stands its analysis tag and what
/// it is drawn `against` on when it has no pane to draw, whose menu closes
/// it while it is `closable`. True when the reader closed it. Its analysis'
/// strip above carries the document pane's menu.
pub(crate) fn against_tag_row(
    ui: &mut Ui,
    model: &StripModel,
    against: &str,
    closable: bool,
) -> bool {
    let row = bare_tag_row(ui, model, Some(against));
    let mut closed = false;
    if closable {
        crate::context_menu::context_menu(&row, |ui| {
            closed = close_item(ui, true);
        });
    }
    closed
}

/// A pane header row with nothing on it but the strip's tag, and what the
/// strip is drawn `against` after it.
fn bare_tag_row(ui: &mut Ui, model: &StripModel, against: Option<&str>) -> egui::Response {
    let c = Tokens::get(ui.ctx()).color;
    let height = WAVE_PANE_HEADER_HEIGHT.min(ui.available_height());
    let (rect, row) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::click(),
    );
    ui.painter().rect_filled(rect, 0.0, c.bg_panel);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, c.border),
    );
    strip_tag(
        ui,
        model,
        rect,
        legend_region(strip::header_band(rect), 0.0),
        against,
    );
    row
}

/// The rows' menu's "Close strip", in a menu already open: a strip drawn
/// `against` a signal is taken away, which its pane's menu makes again; any
/// other is hidden, which the bar's "N hidden" brings back. Whether it was
/// chosen.
fn close_item(ui: &mut Ui, against: bool) -> bool {
    let hover = if against {
        "Take the strip away; the pane's menu plots its curves against the signal again"
    } else {
        "Close the strip; the bar's \"hidden\" brings it back"
    };
    let close = ui.button("Close strip").on_hover_text(hover).clicked();
    if close {
        ui.close();
    }
    close
}

/// Source-qualified actions applied immediately in legend order.
///
/// Selection is queried for each chip, including after an earlier chip changes it.
pub trait PaneHeaderHost {
    fn trace_selected(&self, trace: &StripTrace) -> bool;
    fn toggle_trace_visibility(&mut self, trace: &StripTrace);
    /// Take `traces` off the plot until [`Self::put_back`]. A signal that is
    /// off the plot has no row in the list to show it from again.
    fn set_aside(&mut self, traces: &[&StripTrace]) {
        for trace in traces {
            self.toggle_trace_visibility(trace);
        }
    }
    /// How many signals [`Self::put_back`] draws again.
    fn count_set_aside(&self) -> usize {
        0
    }
    /// Draw the signals set aside on this pane again.
    fn put_back(&mut self) {}
    fn select_trace(&mut self, trace: &StripTrace);
    /// Add `trace` to the traces selected, or take it out, as a Ctrl-click
    /// on its legend entry asks: the selected traces are styled together.
    fn extend_selection(&mut self, trace: &StripTrace) {
        self.select_trace(trace);
    }
    fn activate_pane(&mut self);
    /// Add an expression to the strip, as a trace's menu asks.
    fn add_expression(&mut self, _text: String) {}
    /// Whether the host runs a trace's menu's style, measure, spectrum and
    /// calculator entries, which the menu then offers.
    fn offers_trace_commands(&self) -> bool {
        false
    }
    /// Run `command` on `trace`, as its menu asks.
    fn trace_command(&mut self, _trace: &StripTrace, _command: TraceCommand) {}
    /// Why `trace` keeps the style it is drawn in, which greys its menu's
    /// Style row with this sentence; `None` when a style would be kept.
    fn trace_style_refusal(&self, _trace: &StripTrace) -> Option<String> {
        None
    }
    /// Whether the row's menu leads with the menu of the document pane the
    /// strip stands in, which [`Self::pane_menu`] draws.
    fn offers_pane_menu(&self) -> bool {
        false
    }
    /// Draw the document pane's entries at the head of the row's menu, and
    /// keep what the reader chose for the page to carry out.
    fn pane_menu(&mut self, _ui: &mut Ui) {}
    /// Where a trace's or an expression's Add to outputs adds it: `Ok` with
    /// the test that made the strip's run, `Err` with why that run is no
    /// test's to add to, which greys the entry; `None` offers no entry.
    fn outputs_target(&self) -> Option<Result<String, String>> {
        None
    }
    /// Add `expression` to the outputs of the test
    /// [`Self::outputs_target`] names.
    fn add_to_outputs(&mut self, _expression: String) {}
}

/// What a trace's menu hands the host to do with the trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceCommand {
    /// Draw the trace, and the traces selected with it, in this style.
    Style(rspice_results::visualization_document::TraceStyle),
    /// Measure the trace.
    Measure,
    /// Take the trace's spectrum.
    Spectrum,
    /// Hand the trace to the waveform calculator.
    SendToCalculator,
}

/// One of the strip's expressions on this pane, as its legend entry states
/// it: a pane names every curve it draws, an expression's as a signal's.
pub struct PaneExpression {
    /// Its place in the strip's expression list.
    pub slot: usize,
    /// The expression as typed, which a conversion of it reads.
    pub text: String,
    /// The name its entry gives it.
    pub label: String,
    pub color: egui::Color32,
    /// Its dash and marker, as the pane draws its curve.
    pub swatch: SwatchStyle,
    /// Whether it is drawn. A hidden one waits in the pane's trace list,
    /// as a hidden signal does.
    pub visible: bool,
    /// What it reads at cursor A, in the pane's unit, when A is placed.
    pub at_cursor: Option<String>,
    /// How many curves it draws: one for each member of a family.
    pub curves: usize,
    /// Its values, where Digital's threshold starts.
    pub values: rspice_results::waveform::SharedWaveformValues,
    /// Why it draws nothing, given on hover after the expression: the
    /// evaluator's message for one that failed.
    pub note: Option<String>,
}

impl PaneExpression {
    /// Whether it is shown but draws no curve: still being evaluated, or
    /// failed.
    pub fn is_pending(&self) -> bool {
        self.visible && self.curves == 0
    }
}

/// Display state qualified by the host for this pane and its own cursor domain.
///
/// The row is the pane's legend alone, the row's whole width: the pane's Y
/// scale and fit are on its plot's menu, and the strip's own tools stand on
/// the sheet's bar, where they act on the active strip.
pub struct PaneHeader {
    pub height: f32,
    pub active: bool,
    /// Whether the legend reads in the dim text colour: on a sheet of
    /// several strips, every strip but the active one, so the strip the
    /// instrument bar acts on is the one whose names read at full contrast.
    pub dimmed: bool,
    pub cursor_a: Option<(f64, ReadoutPolicy, QuantityPresentationPolicy)>,
    /// The strip's expressions on this pane, drawn ones first.
    pub expressions: Vec<PaneExpression>,
    /// What the pane's curves may be plotted against, when the host offers
    /// a choice.
    pub abscissa: Option<AbscissaMenu>,
    /// Whether the row arranges the stack: its band drags the strip up or
    /// down and its menu splits and merges strips; a legend entry drags onto
    /// another strip and its menu moves the curve.
    pub arrange: bool,
    /// The strip's axes there is no room to draw beside its plot, each
    /// named by its unit and its curves: the trace list names them.
    pub folded_axes: Vec<String>,
    /// Whether the row starts with the strip's analysis tag: the strip's top
    /// pane's row, as no row of the strip's own stands over its panes.
    pub tag: bool,
    /// What a strip drawn against a signal or an expression plots its
    /// curves against, which its row names after the tag ("vs V(in)").
    pub against: Option<String>,
    /// Whether the row's menu offers to close the strip: while several
    /// strips are shown and none is maximized, or, drawn against a signal,
    /// on the Results sheet.
    pub closable: bool,
}

/// What a unit pane's curves may be plotted against: one of the strip's
/// signals, one of its expressions, or an expression typed here.
#[derive(Debug, Clone, Default)]
pub struct AbscissaMenu {
    /// What the curves are plotted against already, in a strip drawn against
    /// a signal or an expression.
    pub current: Option<Abscissa>,
    /// The strip's signals, by source name: the pane's own first.
    pub signals: std::sync::Arc<[String]>,
    /// The strip's expressions.
    pub expressions: Vec<String>,
}

/// The choices of an [`AbscissaMenu`] under a heading naming the pane's
/// curves, with a field to type an expression. The pane header's context
/// menu and the X axis of a strip drawn against a signal both open this.
pub(crate) fn abscissa_choices(
    ui: &mut Ui,
    unit: &str,
    menu: &AbscissaMenu,
    display_name: &dyn Fn(&str) -> String,
    draft_id: egui::Id,
) -> Option<Abscissa> {
    let mut chosen = None;
    let heading = if unit.is_empty() {
        "Plot the curves against".to_owned()
    } else {
        format!("Plot the {unit} curves against")
    };
    ui.label(egui::RichText::new(heading).weak());
    // A strip can hold a hundred thousand signals: only the rows in view are
    // laid out.
    let signals = menu.signals.len();
    let option = |row: usize| match menu.signals.get(row) {
        Some(name) => Abscissa::Signal { name: name.clone() },
        None => Abscissa::Expression {
            text: menu.expressions[row - signals].clone(),
        },
    };
    let row_height = ui.spacing().interact_size.y;
    let listed = signals + menu.expressions.len();
    rspice_ui_kit::widgets::menu_scroll_area(listed as f32 * row_height, 240.0).show_rows(
        ui,
        row_height,
        listed,
        |ui, rows| {
            for row in rows {
                let option = option(row);
                let label = match &option {
                    Abscissa::Signal { name } => display_name(name),
                    Abscissa::Expression { text } => text.clone(),
                };
                if ui
                    .selectable_label(menu.current.as_ref() == Some(&option), label)
                    .clicked()
                {
                    chosen = Some(option);
                }
            }
        },
    );
    ui.separator();
    let mut draft = ui.data_mut(|data| data.get_temp::<String>(draft_id).unwrap_or_default());
    let field = ui.add(
        egui::TextEdit::singleline(&mut draft)
            .hint_text("Expression, e.g. V(a)-V(b)")
            .desired_width(200.0),
    );
    let entered = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
    if entered && !draft.trim().is_empty() {
        chosen = Some(Abscissa::Expression {
            text: draft.trim().to_owned(),
        });
        draft.clear();
    }
    ui.data_mut(|data| data.insert_temp(draft_id, draft));
    if chosen.is_some() {
        ui.close();
    }
    chosen
}

pub use rspice_ui_kit::panels::elide_chars as elide;

#[derive(Default)]
pub struct UnitPaneHeaderResponse {
    /// The expressions, by their places in the strip's list, whose entries
    /// were hidden or shown, each once.
    pub toggle_expression: Vec<usize>,
    /// The expression whose entry's Remove was chosen.
    pub remove_expression: Option<usize>,
    /// What the reader chose to plot the pane's curves against.
    pub abscissa: Option<Abscissa>,
    /// The strips a strip or curve menu entry the reader chose arranges the
    /// stack into.
    pub arrange: Option<Vec<Strip>>,
    /// Whether the row's "Close strip" was chosen.
    pub close_strip: bool,
}

/// Where the legend runs in a pane header spanning `rect` whose trailing
/// controls take `action_width` from its right inset.
///
/// Arithmetic rather than inline layout because the edges are the whole
/// point: this row and the strip header above it are two rows of chrome in
/// one card, and both start and stop [`HEADER_PADDING_X`] in from the pane's
/// edges. A function can be asserted about without standing up a strip, a
/// host and a projection.
fn legend_region(rect: egui::Rect, action_width: f32) -> egui::Rect {
    let start = rect.left() + HEADER_PADDING_X;
    // The inset is a floor as well as a start: a pane narrower than its two
    // insets must not hand the legend a rectangle whose right edge is left
    // of its left one, which clips to nothing and reads as a widget that
    // vanished rather than one that had no room.
    let left = start.min(rect.right());
    let actions_left = ((rect.right() - HEADER_PADDING_X).max(left) - action_width).max(left);
    egui::Rect::from_min_max(
        egui::pos2(left, rect.top()),
        egui::pos2((actions_left - 3.0).max(left), rect.bottom()),
    )
}

/// Draw the legend using design-aware names while keeping source identities intact.
pub fn show_header(
    ui: &mut Ui,
    model: &StripModel,
    pane: &UnitPane,
    input: PaneHeader,
    display_name: impl for<'a> Fn(&'a str) -> Cow<'a, str>,
    host: &mut impl PaneHeaderHost,
) -> UnitPaneHeaderResponse {
    let PaneHeader {
        height,
        active,
        dimmed,
        cursor_a: cursor_a_value,
        expressions,
        abscissa,
        arrange,
        folded_axes,
        tag,
        against,
        closable,
    } = input;
    let t = Tokens::get(ui.ctx());
    let c = t.color;
    let height = height.clamp(0.0, WAVE_PANE_HEADER_HEIGHT);
    // The band is the pane's as much as its plot is: a click anywhere on it
    // that no control of the row takes makes the pane the active one, as a
    // click on the plot does, and its context menu is where the pane is
    // drawn against another signal. The row's own controls are laid out over
    // it and take their clicks first.
    let (rect, band) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        if arrange {
            egui::Sense::click_and_drag()
        } else {
            egui::Sense::click()
        },
    );
    if arrange {
        // Dragged, the band carries its strip to another place in the stack.
        band.dnd_set_drag_payload(super::strip_drag::HeaderDrag {
            analysis: model.analysis_key,
            identity: pane.unit.to_owned(),
        });
    }
    band.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Button,
            true,
            active,
            format!("{} pane", pane_name(pane)),
        )
    });
    if band.clicked() || band.secondary_clicked() {
        host.activate_pane();
    }
    ui.painter().rect_filled(rect, 0.0, c.bg_panel);
    if height < 18.0 {
        ui.painter().hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            egui::Stroke::new(1.0, c.border),
        );
        return UnitPaneHeaderResponse::default();
    }

    // In a strip drawn against a signal, that signal is the X axis, not a
    // curve of the legend.
    let display = |name: &str| display_name(name).into_owned();
    let drawn_against = match abscissa.as_ref().and_then(|menu| menu.current.as_ref()) {
        Some(Abscissa::Signal { name }) => Some(name.as_str()),
        _ => None,
    };
    // The pane's unit is its Y axis' caption, not a tag repeated here: the
    // row starts with the legend.
    let mut output = UnitPaneHeaderResponse::default();
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, c.border),
    );
    // The row names exactly what the pane draws, the same traces its fit
    // and its curves read, and offers the hidden signals of its unit. A
    // magnitude's phase is drawn in the phase pane, so it is named there,
    // and the signal a pane is drawn against is its X, not a curve.
    let order = legend_order(ui, model, pane, drawn_against);
    let (drawn_expressions, hidden_expressions): (Vec<_>, Vec<_>) = expressions
        .iter()
        .partition(|expression| expression.visible);
    // A family whose members the plot found coinciding is one curve, named
    // once by its first member: "V(vdd) · same at all 6 corners".
    let coincidence = coincidence(ui.ctx(), model, pane, &order, &display_name);
    let plotted: Vec<usize> = order
        .plotted
        .iter()
        .copied()
        .filter(|index| !coincidence.folded.contains(index))
        .collect();
    // The row names a signal's trials once, by how many they are, beside
    // its nominal; the trace list names each.
    let row_names: Vec<usize> = order
        .named
        .iter()
        .copied()
        .filter(|index| !coincidence.folded.contains(index))
        .collect();
    let trials_at = |at: usize| -> Option<&[usize]> {
        let lead = row_names.get(at)?;
        if coincidence.leads.contains_key(lead) {
            return None;
        }
        order.trials.get(lead).map(Vec::as_slice)
    };
    // A pane whose row cannot show every curve it has ends the row with its
    // trace list's control, in one place, so the row's entries run up to it
    // and stop there.
    let hidden_count = order.hidden.len() + hidden_expressions.len() + host.count_set_aside();
    let mut counts = trace_list::Counts {
        total: plotted.len() + drawn_expressions.len() + hidden_count,
        hidden: hidden_count,
        unnamed: 0,
        folded: folded_axes.len(),
    };
    // The control is a section of the row: the band's full height at the
    // pane's right edge, the legend stopping a gap short of it.
    let row = strip::header_band(rect);
    let section = (counts.total > 0 || counts.folded > 0).then(|| {
        let width = trace_list::section_width(ui, &counts);
        row.with_min_x((row.right() - width).max(row.left()))
    });

    // The legend starts at the row's inset and runs to the control, or to
    // the row's end when the row has no control; on the strip's top pane,
    // after the strip's analysis tag, which its hover follows with what the
    // strip shows of the run, and after what a strip drawn against a signal
    // plots its curves against.
    let whole_row = legend_region(row, 0.0);
    let short_of_control = match section {
        Some(section) => whole_row
            .with_max_x((section.left() - CONTROL_GAP).clamp(whole_row.left(), whole_row.right())),
        None => whole_row,
    };
    let (whole_row, short_of_control) = if tag {
        let width = strip_tag(ui, model, rect, short_of_control, against.as_deref());
        let after_tag = |legend: egui::Rect| {
            legend.with_min_x((legend.left() + width + TAG_GAP).min(legend.right()))
        };
        (after_tag(whole_row), after_tag(short_of_control))
    } else {
        (whole_row, short_of_control)
    };
    // The pane names every curve it draws: its signals, then the strip's
    // expressions routed to it. Only the entries the row has room for are
    // looked at on a frame; the whole list only when the reader opens it.
    let entry_count = row_names.len() + drawn_expressions.len();
    let entry = |at: usize| match row_names.get(at) {
        Some(index) => Entry::Signal(&model.traces[*index]),
        None => Entry::Expression(drawn_expressions[at - row_names.len()]),
    };
    // The curves an entry stands for besides its own: a coincident family's
    // members, or a signal's trials.
    let also = |at: usize| -> Cow<'_, [&StripTrace]> {
        if let Some(trials) = trials_at(at) {
            return trials[1..]
                .iter()
                .map(|index| &model.traces[*index])
                .collect();
        }
        row_names
            .get(at)
            .and_then(|index| coincidence.leads.get(index))
            .map_or(Cow::Borrowed(&[]), |merged| {
                Cow::Borrowed(merged.also.as_slice())
            })
    };
    // A name gives way only past a share of the row: hierarchical names keep
    // their leaf, cut from the middle as ViVA cuts them. The share is of
    // the row short of the control, so a name reads the same whether the
    // control stands or not.
    let name_budget = (short_of_control.width() * 0.4).max(72.0);
    // The row names the entries that fit and counts the rest, so the entries
    // are measured in order only until the measured ones fill it: a pane of a
    // million curves measures the handful of names its row can hold.
    // Every entry names its curve in full, `vout \u{b7} temp=-40 °C, rload=1k`,
    // so no swatch reads as another entry's; a family's members stand closer
    // together than the groups around them, and a family the same at every
    // member is one entry: `V(vdd) \u{b7} same at all 6 corners`.
    let mut chips: Vec<LegendEntry> = Vec::new();
    let mut measured = 0.0;
    let mut family: Option<(String, Option<String>)> = None;
    for at in 0..entry_count {
        if measured > whole_row.width() {
            break;
        }
        let mut member = false;
        let mut chip = match entry(at) {
            Entry::Signal(trace) => {
                let shown = shown_name(trace, &display_name);
                let merged = row_names
                    .get(at)
                    .and_then(|index| coincidence.leads.get(index));
                let trials = trials_at(at);
                let name = match merged {
                    Some(merged) => {
                        family = None;
                        merged.words.clone()
                    }
                    None => {
                        let group = family_member(trace, &shown)
                            .map(|(title, quantity, _)| (title, quantity));
                        member = group.is_some() && group == family;
                        let words = match (trials, &group) {
                            (Some(trials), Some((title, _))) => {
                                format!("{title} \u{b7} {} trials", trials.len())
                            }
                            _ => shown,
                        };
                        family = group;
                        words
                    }
                };
                // Trials have as many values at the cursor as they are.
                let cursor = match trials {
                    Some(_) => &None,
                    None => &cursor_a_value,
                };
                legend_entry(ui, model, trace, cursor, name_budget, &name)
            }
            Entry::Expression(expression) => {
                family = None;
                expression_entry(ui, expression, name_budget)
            }
        };
        chip.gap = match (chips.is_empty(), member) {
            (true, _) => 0.0,
            (false, true) => MEMBER_GAP,
            (false, false) => GROUP_GAP,
        };
        chip.width += chip.gap;
        measured += chip.width;
        chips.push(chip);
    }
    // A row that names every curve of the pane, with none hidden and every
    // axis drawn, has nothing behind a control: it runs to the row's end.
    // An open list keeps its control until it closes, so a toggle in it
    // that brings the last curve back onto the row does not shut it. One
    // whose row names trials by their number keeps the list that names each.
    let list_open_id = ui
        .id()
        .with(("pane-trace-list-open", model.analysis_key, pane.unit));
    let list_open = ui
        .ctx()
        .data(|data| data.get_temp::<bool>(list_open_id))
        .unwrap_or(false);
    let names_all = !list_open
        && counts.hidden == 0
        && counts.folded == 0
        && !(0..row_names.len().min(chips.len())).any(|at| trials_at(at).is_some())
        && fitted_chips(&chips, whole_row.width()) == entry_count;
    let section = section.filter(|_| !names_all);
    let legend_rect = if section.is_some() {
        short_of_control
    } else {
        whole_row
    };

    // The row names the entries that fit whole; the rest wait in the trace
    // list behind the control.
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(legend_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            ui.set_clip_rect(legend_rect);
            entry_spacing(ui);
            let fitted = fitted_chips(&chips, legend_rect.width());
            counts.unnamed = if order.trials.is_empty() {
                entry_count - fitted
            } else {
                (fitted..entry_count)
                    .map(|at| trials_at(at).map_or(1, <[usize]>::len))
                    .sum()
            };
            for (at, chip) in chips.iter().enumerate().take(fitted) {
                ui.add_space(chip.gap);
                entry(at).show(
                    ui,
                    (chip, &also(at)),
                    (model, arrange, dimmed),
                    &display_name,
                    host,
                    &mut output,
                );
            }
        },
    );
    if let Some(section) = section {
        // Under its own id, so the list stays open while a toggle in it
        // moves an entry onto or off the row in front of it.
        let list = ui
            .scope_builder(
                egui::UiBuilder::new()
                    .max_rect(section)
                    .id_salt("pane-trace-list"),
                |ui| {
                    ui.set_clip_rect(section.intersect(ui.clip_rect()));
                    let name = format!("Curves of the {} pane", pane_name(pane));
                    trace_list::show_section(ui, section, &counts, &name)
                },
            )
            .inner
            .on_hover_text(format!(
                "Every curve of the {} pane: {}",
                pane_name(pane),
                counts.words()
            ));
        // Every curve of the pane, in an order its toggles do not change:
        // the signals as the strip holds them, a sweep's members by value,
        // then the strip's expressions.
        let mut signals: Vec<usize> = plotted.iter().chain(&order.hidden).copied().collect();
        signals.sort_unstable();
        signals.dedup();
        sweep_members_in_value_order(&mut signals, |index| {
            model.traces[*index].source_waveform_name.as_str()
        });
        let mut listed: Vec<&PaneExpression> = expressions.iter().collect();
        listed.sort_by_key(|expression| expression.slot);
        let entries: Vec<Entry<'_>> = signals
            .iter()
            .map(|index| Entry::Signal(&model.traces[*index]))
            .chain(listed.into_iter().map(Entry::Expression))
            .collect();
        let max_height = trace_list::max_height(ui.ctx(), list.rect);
        let open = rspice_ui_kit::widgets::menu_popup(&list)
            .align(egui::RectAlign::BOTTOM_END)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                trace_list::show_list(
                    ui,
                    trace_list::ListInput {
                        model,
                        entries: &entries,
                        indices: &signals,
                        coincidence: &coincidence,
                        cursor_a: &cursor_a_value,
                        folded_axes: &folded_axes,
                        counts,
                        id: list.id,
                        max_height,
                    },
                    &display_name,
                    host,
                    &mut output,
                );
            })
            .is_some();
        ui.ctx()
            .data_mut(|data| data.insert_temp(list_open_id, open));
    } else {
        ui.ctx().data_mut(|data| data.remove::<bool>(list_open_id));
    }
    let pane_entries = host.offers_pane_menu();
    if abscissa.is_some() || arrange || pane_entries || closable {
        let draft_id = ui
            .id()
            .with(("abscissa-menu-draft", model.analysis_key, pane.unit));
        let strip = model
            .unit_panes()
            .iter()
            .position(|held| held.unit == pane.unit);
        if let Some((strips, chosen, close)) = crate::context_menu::context_menu(&band, |ui| {
            // A document pane's own entries lead: moving, linking and
            // removing the pane the strip stands in.
            if pane_entries {
                host.pane_menu(ui);
                if arrange || abscissa.is_some() {
                    ui.separator();
                }
            }
            let strips = strip
                .filter(|_| arrange)
                .and_then(|index| super::strip_drag::strip_menu(ui, model, index));
            let chosen = abscissa.as_ref().and_then(|menu| {
                if arrange {
                    ui.separator();
                }
                abscissa_choices(ui, pane.quantity_unit(), menu, &display, draft_id)
            });
            // The strip closes from its rows: the bar's "N hidden" brings
            // it back.
            let close = closable && {
                if arrange || abscissa.is_some() || pane_entries {
                    ui.separator();
                }
                close_item(ui, against.is_some())
            };
            (strips, chosen, close)
        })
        .map(|inner| inner.inner)
        {
            output.arrange = strips;
            output.abscissa = chosen;
            output.close_strip = close;
        }
    }
    output
}

/// How the row names its pane to a reader: by its unit, or as the pane of an
/// expression whose unit cannot be stated, or of plain numbers.
fn pane_name<'a>(pane: &UnitPane<'a>) -> &'a str {
    if pane.unlabeled {
        crate::waves::pane::UNKNOWN_UNIT
    } else if pane.axis.is_empty() {
        crate::waves::pane::NO_UNIT
    } else {
        pane.axis
    }
}

/// One plotted trace's legend chip, measured before it is laid out so the
/// row can tell how many fit.
struct LegendEntry {
    label: String,
    /// The space before the entry: wider before a new group than between
    /// a family's members, none before the row's first.
    gap: f32,
    width: f32,
}

const LEGEND_SWATCH: egui::Vec2 = egui::vec2(18.0, 19.0);

/// The gap between two items of the legend row.
const LEGEND_GAP: f32 = 3.0;
/// The space between a family's members, and before anything else the row
/// names: another signal or an expression. With the gap inside an entry,
/// three widths, so the row reads as its groups: a swatch beside its words,
/// members apart, groups further apart.
const MEMBER_GAP: f32 = 12.0;
const GROUP_GAP: f32 = 24.0;
/// An entry's words' side padding. The theme's button padding stood its
/// words 16 px from their own swatch and 4 px from the entry before it, so
/// a swatch read as the earlier entry's, not its words'.
const WORDS_PAD: f32 = 3.0;

/// The air between the legend's last entry and the trace list's control.
const CONTROL_GAP: f32 = 8.0;

/// A curve's name as the legend reads it: a form the run names as a
/// function, `phase(V(out))`, `groupDelay(S21)`, in words after the signal,
/// `V(out) phase`, and a noise spectrum by the density it is drawn as,
/// `onoise density`, `onoise power density`, so the two read apart without
/// the axis. A member keeps its point after the name.
pub(crate) fn curve_words(name: &str, kind: TraceKind) -> Cow<'_, str> {
    let (base, member) = match name.split_once(" \u{b7} ") {
        Some((base, member)) => (base, Some(member)),
        None => (name, None),
    };
    let words = match signal_words(base) {
        Cow::Owned(words) => words,
        Cow::Borrowed(_) => match kind {
            TraceKind::NoiseDensity if !base.ends_with("density") => format!("{base} density"),
            TraceKind::NoisePower if !base.ends_with("power density") => {
                format!("{base} power density")
            }
            _ => return Cow::Borrowed(name),
        },
    };
    Cow::Owned(match member {
        Some(member) => format!("{words} \u{b7} {member}"),
        None => words,
    })
}

/// A signal's name as a reader says it: a form the run names as a function
/// of a signal, `phase(V(out))`, `groupDelay(S21)`, `Re(Loop Gain)`, in
/// words after the signal, `V(out) phase`, `S21 group delay`, `Loop Gain
/// real part`. Any other name, an expression of several signals among
/// them, stands as it is.
pub fn signal_words(name: &str) -> Cow<'_, str> {
    const FORMS: [(&str, &str); 4] = [
        ("phase", "phase"),
        ("groupDelay", "group delay"),
        ("Re", "real part"),
        ("Im", "imaginary part"),
    ];
    // The argument is the whole of what is inside the brackets: no bracket
    // in it closes before its end, as one in `phase(a)-phase(b)` would.
    let whole = |inside: &str| {
        inside.chars().try_fold(0_usize, |depth, c| match c {
            '(' => Some(depth + 1),
            ')' => depth.checked_sub(1),
            _ => Some(depth),
        }) == Some(0)
    };
    FORMS
        .iter()
        .find_map(|(function, words)| {
            let signal = name
                .strip_prefix(function)?
                .strip_prefix('(')?
                .strip_suffix(')')
                .filter(|signal| !signal.is_empty() && whole(signal))?;
            Some(Cow::Owned(format!("{signal} {words}")))
        })
        .unwrap_or(Cow::Borrowed(name))
}

/// The name of a family's member, parted from its label. None for a curve of
/// no family.
fn family_member_split<'n>(trace: &StripTrace, shown: &'n str) -> Option<(&'n str, &'n str)> {
    trace.family_group_ordinal?;
    shown.rsplit_once(" \u{b7} ")
}

/// A family member's entry, from the name the legend reads it by: the
/// family's name, the quantity its members step when one does, and the
/// member's value there, `("V(out) group delay", Some("C1"), "1n")`, or its
/// label when no one quantity names it. None for a curve of no family.
fn family_member(trace: &StripTrace, shown: &str) -> Option<(String, Option<String>, String)> {
    let (title, label) = family_member_split(trace, shown)?;
    Some(match super::projection::member_value(label) {
        Some((quantity, value)) => (title.to_owned(), Some(quantity.to_owned()), value),
        None => (title.to_owned(), None, label.to_owned()),
    })
}

/// The name of `trace` as the legend and the trace list give it: a signal of
/// another run drawn by itself is named with its run, `V(out) · Run 3`.
fn shown_name(
    trace: &StripTrace,
    display_name: &impl for<'n> Fn(&'n str) -> Cow<'n, str>,
) -> String {
    let shown = curve_words(&display_name(&trace.name), trace.kind).into_owned();
    if trace.picked.is_none() {
        return shown;
    }
    let run = trace.run_id;
    match family_member_split(trace, &shown) {
        Some((title, member)) => format!("{title} \u{b7} Run {run} \u{b7} {member}"),
        None => format!("{shown} \u{b7} Run {run}"),
    }
}

/// The ink `trace` is drawn in where nothing is highlighted: another run's
/// curve steps back from the shown run's.
fn drawn_ink(trace: &StripTrace) -> egui::Color32 {
    if trace.overlay {
        super::pane::full_ink(trace).gamma_multiply(super::pane::OVERLAY_ALPHA)
    } else {
        trace.color
    }
}

fn legend_entry(
    ui: &Ui,
    model: &StripModel,
    trace: &StripTrace,
    cursor_a: &Option<(f64, ReadoutPolicy, QuantityPresentationPolicy)>,
    name_budget: f32,
    shown: &str,
) -> LegendEntry {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let name = rspice_ui_kit::panels::elide_middle(ui, shown, &font, name_budget);
    // The instrument idiom: a trace states its own value at cursor A right
    // where its name is, so reading one curve never costs a trip to the
    // readout register.
    let label = match cursor_a {
        Some((x, presentation, policy)) => {
            let digits = usize::from(presentation.displayed_significant_digits().get());
            let value = model.trace_value(
                trace,
                *x,
                cursor_interpolation(presentation.cursor_interpolation()),
            );
            format!(
                "{name}  {}",
                model.format_trace_value(trace, value, digits, *policy)
            )
        }
        None => name,
    };
    let width = LEGEND_SWATCH.x + LEGEND_GAP + control_width(ui, &label) + LEGEND_GAP;
    LegendEntry {
        label,
        gap: 0.0,
        width,
    }
}

/// A pane's families whose members coincide in its window, as the legend
/// and the trace list name them.
#[derive(Default)]
struct Coincidence<'a> {
    /// Each such family's first member, by its place among the strip's
    /// traces, with the members drawn as it and the words it is named by.
    leads: std::collections::HashMap<usize, Merged<'a>>,
    /// The members named by their family's first.
    folded: std::collections::HashSet<usize>,
}

/// A coincident family's entry: the members besides its first, and its name.
struct Merged<'a> {
    also: Vec<&'a StripTrace>,
    words: String,
}

/// The families the pane's plot last found coinciding that the pane still
/// draws whole, each named "V(vdd) · same at all 6 corners", or "same at 4
/// corners" while some members are hidden.
fn coincidence<'a>(
    ctx: &egui::Context,
    model: &'a StripModel,
    pane: &UnitPane,
    order: &LegendOrder,
    display_name: &impl for<'n> Fn(&'n str) -> Cow<'n, str>,
) -> Coincidence<'a> {
    let families = super::pane::coincident_members(ctx, model.analysis_key, pane.unit);
    let mut found = Coincidence::default();
    if families.is_empty() {
        return found;
    }
    let drawn: std::collections::HashSet<usize> = order.plotted.iter().copied().collect();
    for family in families.iter() {
        let Some((&lead, rest)) = family.split_first() else {
            continue;
        };
        if !family.iter().all(|index| drawn.contains(index)) {
            continue;
        }
        let words = coincident_name(model, family, display_name);
        found.folded.extend(rest.iter().copied());
        found.leads.insert(
            lead,
            Merged {
                also: rest.iter().map(|index| &model.traces[*index]).collect(),
                words,
            },
        );
    }
    found
}

/// The name a coincident family is given where it reads as one curve, its
/// members by their places among the strip's traces: "V(vdd) · same at all
/// 6 corners", or "same at 4 corners" while some of its members are hidden.
pub(crate) fn coincident_name(
    model: &StripModel,
    family: &[usize],
    display_name: &impl for<'n> Fn(&'n str) -> Cow<'n, str>,
) -> String {
    let trace = &model.traces[family[0]];
    let shown = curve_words(&display_name(&trace.name), trace.kind).into_owned();
    let (title, quantity) = family_member(trace, &shown)
        .map_or((shown, None), |(title, quantity, _)| (title, quantity));
    let members = model
        .traces
        .iter()
        .filter(|member| {
            !member.overlay
                && member.family_group_ordinal.is_some()
                && super::pane::same_family(member, trace)
        })
        .count();
    // A swept parameter's members are its values; corners, trials and
    // points are named as the strip names them.
    let noun = quantity.map_or_else(
        || family_noun(model).to_owned(),
        |quantity| format!("values of {quantity}"),
    );
    let all = if family.len() >= members { "all " } else { "" };
    // A Monte Carlo run's nominal point is no trial: it is named beside the
    // trials it coincides with.
    let nominal = noun == "trials"
        && family.iter().any(|&index| {
            let member = &model.traces[index];
            family_member(
                member,
                &curve_words(&display_name(&member.name), member.kind),
            )
            .is_some_and(|(_, _, label)| label == rspice_results::sweep_table::NOMINAL_POINT)
        });
    if nominal {
        let trials = family.len() - 1;
        let (all, noun) = if trials == 1 {
            ("", "trial")
        } else {
            (all, "trials")
        };
        format!("{title} \u{b7} same at the nominal and {all}{trials} {noun}")
    } else {
        format!("{title} \u{b7} same at {all}{} {noun}", family.len())
    }
}

/// What a strip's family members are, in the plural, as its subtitle names
/// them: corners, trials or sweep points.
fn family_noun(model: &StripModel) -> &'static str {
    let subtitle = model.subtitle.to_lowercase();
    if subtitle.contains("corner") {
        "corners"
    } else if subtitle.contains("trial") {
        "trials"
    } else if subtitle.contains("point") {
        "points"
    } else {
        "members"
    }
}

/// One entry of a pane's legend: a signal, or one of the strip's expressions.
enum Entry<'a> {
    Signal(&'a StripTrace),
    Expression(&'a PaneExpression),
}

impl Entry<'_> {
    fn show(
        &self,
        ui: &mut Ui,
        (chip, also): (&LegendEntry, &[&StripTrace]),
        (model, arrange, dimmed): (&StripModel, bool, bool),
        display_name: &impl for<'a> Fn(&'a str) -> Cow<'a, str>,
        host: &mut impl PaneHeaderHost,
        output: &mut UnitPaneHeaderResponse,
    ) {
        // The curve the entry stands for, when the row arranges the stack.
        let curve = arrange
            .then(|| match self {
                Self::Signal(trace) => model
                    .traces
                    .iter()
                    .position(|held| std::ptr::eq(held, *trace))
                    .map(super::strip_layout::Curve::Trace),
                Self::Expression(expression) => {
                    Some(super::strip_layout::Curve::Expression(expression.slot))
                }
            })
            .flatten()
            .map(|curve| (model, curve));
        match self {
            Self::Signal(trace) => legend_chip(
                ui,
                (model, trace, also, chip, dimmed),
                curve,
                display_name,
                host,
                output,
            ),
            Self::Expression(expression) => {
                expression_chip(ui, (expression, chip, dimmed), curve, host, output);
            }
        }
    }
}

/// A nested sweep's member, as its columns name it: `I(VD) [VG=1.5; point
/// 2]` is the member of `I(VD)` at VG = 1.5. `None` for any other name.
fn sweep_member(name: &str) -> Option<(&str, &str, f64)> {
    let (base, rest) = name.split_once(" [")?;
    let (assignment, point) = rest.strip_suffix(']')?.split_once("; point ")?;
    point.parse::<usize>().ok()?;
    let (source, value) = assignment.split_once('=')?;
    Some((base, source, value.parse::<f64>().ok()?))
}

/// The curves a pane's legend names, in the order it names them, and the
/// hidden signals of its unit it offers, by their places among the strip's
/// traces.
#[derive(Debug, Default)]
struct LegendOrder {
    plotted: Vec<usize>,
    hidden: Vec<usize>,
    /// The plotted curves the row names one by one: each signal's trials by
    /// the first of them.
    named: Vec<usize>,
    /// The plotted trials of each signal that has several, the first of
    /// them, which is their place in `named`, leading.
    trials: std::collections::HashMap<usize, Vec<usize>>,
}

/// The curves of `plotted` a legend row names, and the trials it names by
/// the first of them, by that one.
pub(crate) fn trials_as_one(
    model: &StripModel,
    plotted: &[usize],
) -> (Vec<usize>, std::collections::HashMap<usize, Vec<usize>>) {
    let mut named = Vec::with_capacity(plotted.len());
    let mut lead_of = std::collections::HashMap::new();
    let mut trials: std::collections::HashMap<usize, Vec<usize>> = std::collections::HashMap::new();
    for &index in plotted {
        let trace = &model.traces[index];
        if !matches!(super::pane::family_part(trace), FamilyPart::Trial { .. }) {
            named.push(index);
            continue;
        }
        let signal = (
            trace.run_id,
            trace.overlay,
            trace.kind,
            trace.source_waveform_name.as_str(),
        );
        let lead = *lead_of.entry(signal).or_insert_with(|| {
            named.push(index);
            index
        });
        trials.entry(lead).or_default().push(index);
    }
    trials.retain(|_, trials| trials.len() > 1);
    (named, trials)
}

/// The legend order of `pane`, kept while its strip, its curves and the
/// signal it is drawn against are what they were: putting a hundred
/// thousand curves in order on every frame cost the frame tens of
/// milliseconds.
fn legend_order(
    ui: &Ui,
    model: &StripModel,
    pane: &UnitPane,
    drawn_against: Option<&str>,
) -> std::sync::Arc<LegendOrder> {
    use std::hash::{Hash, Hasher};
    let key = {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (
            model.revision(),
            pane.unit,
            pane.quantity_unit(),
            pane.unlabeled,
            drawn_against,
            super::indices_digest(pane.all_traces()),
        )
            .hash(&mut hasher);
        hasher.finish()
    };
    let id = egui::Id::new(("pane legend order", model.analysis_key, pane.unit));
    if let Some((held, order)) =
        ui.data(|data| data.get_temp::<(u64, std::sync::Arc<LegendOrder>)>(id))
        && held == key
    {
        return order;
    }
    super::extent::note_pane_summary();
    // A magnitude's phase is drawn in the phase pane, so it is named there,
    // and the signal a pane is drawn against is its X, not a curve.
    let curve = |trace: &StripTrace| {
        !drawn_against
            .is_some_and(|name| super::xy::is_own_abscissa(&trace.source_waveform_name, name))
    };
    let signals = model.signal_trace_count.min(model.traces.len());
    let mut plotted: Vec<usize> = pane
        .all_traces()
        .filter(|index| {
            let trace = &model.traces[*index];
            (*index < signals || trace.picked.is_some()) && curve(trace)
        })
        .collect();
    let mut hidden: Vec<usize> = (0..signals)
        .filter(|index| {
            let trace = &model.traces[*index];
            !trace.visible
                && !pane.unlabeled
                && model.trace_unit(trace) == pane.quantity_unit()
                && curve(trace)
        })
        .collect();
    let name = |index: &usize| model.traces[*index].source_waveform_name.as_str();
    sweep_members_in_value_order(&mut plotted, name);
    sweep_members_in_value_order(&mut hidden, name);
    let (named, trials) = trials_as_one(model, &plotted);
    let order = std::sync::Arc::new(LegendOrder {
        plotted,
        hidden,
        named,
        trials,
    });
    ui.data_mut(|data| data.insert_temp(id, (key, std::sync::Arc::clone(&order))));
    order
}

/// Put the members of each nested sweep in `items` in the order of their
/// parameter value, numerically, in the places the members already hold:
/// VG = 1, 1.5, 2 rather than the 1.5, 1, 2 their names sort to. Every
/// other item keeps its place.
pub(crate) fn sweep_members_in_value_order<'n, T: Copy>(
    items: &mut [T],
    name: impl Fn(&T) -> &'n str,
) {
    // Each item's family (its base name and swept source) and value, owned:
    // the items move while these are read.
    let members: Vec<Option<(String, f64)>> = items
        .iter()
        .map(|item| {
            sweep_member(name(item))
                .map(|(base, source, value)| (format!("{base}\0{source}"), value))
        })
        .collect();
    let mut placed = vec![false; items.len()];
    for first in 0..items.len() {
        let Some((family, _)) = &members[first] else {
            continue;
        };
        if placed[first] {
            continue;
        }
        let places: Vec<usize> = (first..items.len())
            .filter(|index| {
                members[*index]
                    .as_ref()
                    .is_some_and(|(other, _)| other == family)
            })
            .collect();
        let value = |index: usize| members[index].as_ref().map_or(0.0, |member| member.1);
        let mut order = places.clone();
        order.sort_by(|a, b| value(*a).total_cmp(&value(*b)).then(a.cmp(b)));
        let sorted: Vec<T> = order.iter().map(|index| items[*index]).collect();
        for (place, item) in places.iter().zip(sorted) {
            items[*place] = item;
            placed[*place] = true;
        }
    }
}

/// An expression's entry, measured as a signal's is: its name, its value at
/// cursor A, and how many curves it stands for when it draws a family.
fn expression_entry(ui: &Ui, expression: &PaneExpression, name_budget: f32) -> LegendEntry {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let name = rspice_ui_kit::panels::elide_middle(ui, &expression.label, &font, name_budget);
    let label = match &expression.at_cursor {
        Some(value) => format!("{name}  {value}"),
        None => name,
    };
    let label = if expression.curves > 1 {
        format!("{label}  ×{}", expression.curves)
    } else {
        label
    };
    let width = LEGEND_SWATCH.x + LEGEND_GAP + control_width(ui, &label) + LEGEND_GAP;
    LegendEntry {
        label,
        gap: 0.0,
        width,
    }
}

/// An expression's chip, as a signal's: its swatch hides it, its name
/// activates the pane, and its menu offers Digital, as a trace's does, and
/// Remove. The expression as typed is on hover.
fn expression_chip(
    ui: &mut Ui,
    (expression, entry, dimmed): (&PaneExpression, &LegendEntry, bool),
    curve: Option<(&StripModel, super::strip_layout::Curve)>,
    host: &mut impl PaneHeaderHost,
    output: &mut UnitPaneHeaderResponse,
) {
    let t = Tokens::get(ui.ctx());
    let (swatch, swatch_response) = ui.allocate_exact_size(LEGEND_SWATCH, egui::Sense::click());
    // One still being evaluated, or failed, draws no curve, so its swatch is
    // hollow.
    if expression.is_pending() {
        crate::strip::paint_pending_swatch(ui.painter(), swatch.center(), expression.color);
    } else {
        paint_trace_swatch(
            ui.painter(),
            swatch,
            expression.color,
            expression.swatch.look(t.color_safe_traces),
            t.color.bg_panel,
        );
    }
    swatch_response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Button,
            true,
            true,
            format!("Toggle {} visibility", expression.text),
        )
    });
    theme::paint_focus_ring(ui, &swatch_response, swatch);
    if swatch_response
        .on_hover_text(format!("Hide {}", expression.text))
        .clicked()
    {
        output.toggle_expression.push(expression.slot);
    }
    let label = ui
        .selectable_label(false, legend_text(ui, &entry.label, dimmed))
        .on_hover_text(match &expression.note {
            Some(note) => format!("{}\n{note}", expression.text),
            None => expression.text.clone(),
        });
    let label = drag_curve(label, curve);
    if label.clicked() {
        host.activate_pane();
    }
    crate::context_menu::context_menu(&label, |ui| {
        if let Some((model, curve)) = curve {
            output.arrange = output
                .arrange
                .take()
                .or_else(|| super::strip_drag::curve_menu(ui, model, curve));
            ui.separator();
        }
        rspice_ui_kit::widgets::menu_button(ui, "Digital", |ui| {
            if let Some(text) = super::logic::convert::digital_form_of(ui, &expression.text, || {
                expression
                    .values
                    .fetch_whole()
                    .ready()
                    .and_then(|values| super::logic::convert::mid_range(&values))
            }) {
                host.add_expression(text);
            }
        });
        outputs_entry(ui, host, &expression.text);
        ui.separator();
        if ui.button("Remove trace").clicked() {
            output.remove_expression = Some(expression.slot);
            ui.close();
        }
    });
}

/// Set `ui` for a row of legend entries. The entries take the header
/// controls' height, centred on the band as they are. The theme's control
/// height is taller than the band, and a row of them grew past it and sat a
/// pixel and a half below its centre.
fn entry_spacing(ui: &mut Ui) {
    let side = strip::header_control_side(ui);
    let spacing = ui.spacing_mut();
    spacing.item_spacing.x = 3.0;
    spacing.interact_size.y = side;
    spacing.button_padding.y = spacing.button_padding.y.min(2.0);
    spacing.button_padding.x = WORDS_PAD;
}

/// A legend entry's swatch, `color` drawn as its curve is, `look`: the
/// stroke and the marker on the row's ground. Pressed, it hides or shows
/// the curve.
fn curve_swatch(
    ui: &mut Ui,
    color: egui::Color32,
    look: rspice_ui_kit::plot::TraceLook,
) -> (egui::Rect, egui::Response) {
    let (swatch, response) = ui.allocate_exact_size(LEGEND_SWATCH, egui::Sense::click());
    paint_trace_swatch(
        ui.painter(),
        swatch,
        color,
        look,
        Tokens::get(ui.ctx()).color.bg_panel,
    );
    (swatch, response)
}

/// A legend entry's swatch for a curve drawn as markers alone: one
/// `marker` in `color` on the row's ground. Pressed, it hides or shows the
/// curve.
fn marker_swatch(
    ui: &mut Ui,
    color: egui::Color32,
    marker: rspice_ui_kit::plot::TraceMarkerShape,
) -> (egui::Rect, egui::Response) {
    let (swatch, response) = ui.allocate_exact_size(LEGEND_SWATCH, egui::Sense::click());
    rspice_ui_kit::plot::paint_marker_swatch(
        ui.painter(),
        swatch,
        color,
        marker,
        Tokens::get(ui.ctx()).color.bg_panel,
    );
    (swatch, response)
}

/// A curve a legend row names that no run's strip holds, such as one a
/// model's bench draws: its name, its ink and how it is drawn, so its swatch
/// is the curve.
pub struct LegendCurve<'a> {
    pub name: &'a str,
    pub color: egui::Color32,
    pub look: rspice_ui_kit::plot::TraceLook,
    /// Whether it is a member of the family the curve before it is of:
    /// members stand closer together than the groups around them.
    pub member: bool,
    /// Whether the plot draws it. A hidden curve keeps its entry, dimmed,
    /// where the reader shows it again.
    pub visible: bool,
    /// Whether the plot draws it as its markers alone, with no line between
    /// them: its swatch is then one marker.
    pub markers_only: bool,
    /// Whether the row names it before the curves that are not: where some
    /// entries do not fit, those fold into the list first.
    pub kept: bool,
}

/// How much of its ink a hidden curve's swatch keeps.
const HIDDEN_INK: f32 = 0.38;

/// The legend row of a waves pane, for curves no run's strip holds: the
/// analysis `tag`, on the first pane of its analysis, then each curve's
/// swatch and name, as a pane of a run names its curves. Pressing a curve's
/// swatch or its name hides or shows it: the curve pressed, if one was. The
/// row names the entries that fit whole, the kept ones first to be given
/// room; where some do not, it ends in the control a run's row ends in,
/// whose list names every curve. On a row grid it is one row of the grid.
pub fn curve_legend_row(
    ui: &mut Ui,
    tag: Option<&str>,
    curves: &[LegendCurve<'_>],
) -> Option<usize> {
    let c = Tokens::get(ui.ctx()).color;
    let height = rspice_ui_kit::panels::grid_row(ui).unwrap_or(WAVE_PANE_HEADER_HEIGHT);
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::hover(),
    );
    ui.painter().rect_filled(rect, 0.0, c.bg_panel);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, c.border),
    );
    let gap_before = |curve: &LegendCurve<'_>| {
        if curve.member { MEMBER_GAP } else { GROUP_GAP }
    };
    // Each entry as wide as a run's chip, with the gap before it.
    let widths = curves
        .iter()
        .map(|curve| {
            gap_before(curve)
                + LEGEND_SWATCH.x
                + LEGEND_GAP
                + control_width(ui, curve.name)
                + LEGEND_GAP
        })
        .collect::<Vec<_>>();
    // Whether each entry is named in `width`. The first one named stands at
    // the start of the row, with no gap before it.
    let fitting = |width: f32| {
        let mut used = 0.0;
        let mut first = curves.len();
        let mut named = vec![false; curves.len()];
        for kept in [true, false] {
            for (at, entry) in widths.iter().enumerate() {
                if curves[at].kept == kept {
                    used += entry;
                    first = first.min(at);
                    named[at] = used - gap_before(&curves[first]) <= width;
                }
            }
        }
        named
    };
    let row = strip::header_band(rect);
    let whole_row = legend_region(row, 0.0);
    let kind = tag.map(|tag| strip::KindTag::new(ui, tag, None, None));
    let after_tag = |legend: egui::Rect| match &kind {
        Some(kind) => legend.with_min_x(
            (legend.left() + kind.width().min(legend.width()) + TAG_GAP).min(legend.right()),
        ),
        None => legend,
    };
    let mut counts = trace_list::Counts {
        total: curves.len(),
        hidden: 0,
        unnamed: 0,
        folded: 0,
    };
    let all_fit = !fitting(after_tag(whole_row).width()).contains(&false);
    let section = (!all_fit).then(|| {
        let width = trace_list::section_width(ui, &counts);
        row.with_min_x((row.right() - width).max(row.left()))
    });
    let legend = match section {
        Some(section) => whole_row
            .with_max_x((section.left() - CONTROL_GAP).clamp(whole_row.left(), whole_row.right())),
        None => whole_row,
    };
    let after = after_tag(legend);
    if let Some(kind) = kind {
        let width = kind.width().min(legend.width());
        let _ = kind.show(ui, legend.with_max_x(legend.left() + width));
    }
    let legend = after;
    let named = fitting(legend.width());
    counts.unnamed = named.iter().filter(|named| !**named).count();
    let mut pressed = None;
    let mut entries = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("curve-legend")
            .max_rect(legend)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    entries.set_clip_rect(legend.intersect(ui.clip_rect()));
    // A horizontal row is as tall as the interact height and centres what it
    // holds in it: the band's, so the entries stand centred.
    entries.spacing_mut().interact_size.y = legend.height();
    entries.horizontal(|ui| {
        entry_spacing(ui);
        let mut first = true;
        for (at, curve) in curves.iter().enumerate().filter(|(at, _)| named[*at]) {
            if !std::mem::take(&mut first) {
                ui.add_space(gap_before(curve));
            }
            if curve_entry(ui, curve) {
                pressed = Some(at);
            }
        }
    });
    if let Some(section) = section {
        let mut control = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("curve-legend-list")
                .max_rect(section),
        );
        control.set_clip_rect(section.intersect(ui.clip_rect()));
        let list = trace_list::show_section(&mut control, section, &counts, "Curves of the plot")
            .on_hover_text(format!("Every curve of the plot: {}", counts.words()));
        let _ = rspice_ui_kit::widgets::menu_popup(&list)
            .align(egui::RectAlign::BOTTOM_END)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                for (at, curve) in curves.iter().enumerate() {
                    ui.horizontal(|ui| {
                        entry_spacing(ui);
                        if curve_entry(ui, curve) {
                            pressed = Some(at);
                        }
                    });
                }
            });
    }
    pressed
}

/// One curve's entry: its swatch, then its name, both dimmed while the
/// curve is hidden. Whether either was pressed.
fn curve_entry(ui: &mut Ui, curve: &LegendCurve<'_>) -> bool {
    let ink = if curve.visible {
        curve.color
    } else {
        curve.color.gamma_multiply(HIDDEN_INK)
    };
    let (swatch, toggle) = match curve.look.marker {
        Some(marker) if curve.markers_only => marker_swatch(ui, ink, marker),
        _ => curve_swatch(ui, ink, curve.look),
    };
    toggle.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Button,
            true,
            curve.visible,
            format!("Toggle {} visibility", curve.name),
        )
    });
    theme::paint_focus_ring(ui, &toggle, swatch);
    let toggle = toggle.on_hover_text(if curve.visible {
        format!("Hide {}", curve.name)
    } else {
        format!("Show {}", curve.name)
    });
    let words = ui
        .selectable_label(false, legend_text(ui, curve.name, !curve.visible))
        .on_hover_text(curve.name);
    toggle.clicked() || words.clicked()
}

/// The width a button-like control labelled `label` takes.
fn control_width(ui: &Ui, label: &str) -> f32 {
    // Measured as egui lays a button out: its label in the widget text font
    // (the body face unless the style overrides it, not the `Button` text
    // style) inside its frame's margins, at the widest of its states. The
    // `Button` style measured every chip a twelfth narrow, so a crowded row
    // ran past its end and cut the control after it short.
    use egui::widget_style::{Classes, WidgetState};
    let style = ui.style();
    let classes = Classes::default();
    // The row's labels stand at the legend's own side padding, not the
    // theme's: the margin is measured at it.
    let padding = 2.0 * (WORDS_PAD - style.spacing.button_padding.x);
    let margin = [
        WidgetState::Inactive,
        WidgetState::Hovered,
        WidgetState::Active,
    ]
    .into_iter()
    .map(|state| {
        let margin = style.button_style(&classes, state).frame.inner_margin;
        f32::from(margin.left) + f32::from(margin.right) + padding
    })
    .fold(0.0, f32::max);
    let font = style
        .button_style(&classes, WidgetState::Inactive)
        .text_style
        .font_id;
    ui.painter()
        .layout_no_wrap(label.to_owned(), font, egui::Color32::WHITE)
        .size()
        .x
        + margin
}

/// How many of `chips`, the measured first of the row's entries, fit whole
/// in `width`.
fn fitted_chips(chips: &[LegendEntry], width: f32) -> usize {
    let mut used = 0.0;
    for (index, chip) in chips.iter().enumerate() {
        if used + chip.width > width {
            return index;
        }
        used += chip.width;
    }
    chips.len()
}

/// A legend entry's name: in the dim text colour on a strip that is not the
/// active one, as the row's own ink otherwise.
fn legend_text(ui: &Ui, label: &str, dimmed: bool) -> egui::RichText {
    let text = egui::RichText::new(label);
    if dimmed {
        text.color(Tokens::get(ui.ctx()).color.text_dim)
    } else {
        text
    }
}

/// A plotted trace's chip: its swatch, which hides it, then its name and
/// value, which select it. The full name is on hover, with why the plot draws
/// nothing of a curve that has no level.
fn legend_chip(
    ui: &mut Ui,
    (model, trace, also, entry, dimmed): (
        &StripModel,
        &StripTrace,
        &[&StripTrace],
        &LegendEntry,
        bool,
    ),
    curve: Option<(&StripModel, super::strip_layout::Curve)>,
    display_name: &impl for<'a> Fn(&'a str) -> Cow<'a, str>,
    host: &mut impl PaneHeaderHost,
    output: &mut UnitPaneHeaderResponse,
) {
    let t = Tokens::get(ui.ctx());
    let trials =
        !also.is_empty() && matches!(super::pane::family_part(trace), FamilyPart::Trial { .. });
    let shown = if trials {
        entry.label.clone()
    } else {
        shown_name(trace, display_name)
    };
    let (swatch, swatch_response) = curve_swatch(
        ui,
        drawn_ink(trace),
        SwatchStyle::of(trace).look(t.color_safe_traces),
    );
    swatch_response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Button,
            true,
            trace.visible,
            format!("Toggle {shown} visibility"),
        )
    });
    theme::paint_focus_ring(ui, &swatch_response, swatch);
    // A coincident family's entry hides and shows every member it stands
    // for.
    let named = if also.is_empty() {
        shown.clone()
    } else {
        entry.label.clone()
    };
    if swatch_response
        .on_hover_text(format!("Hide {named}"))
        .clicked()
    {
        host.toggle_trace_visibility(trace);
        for member in also {
            host.toggle_trace_visibility(member);
        }
    }
    // The strip selects among the shown run's signals.
    let selected = trace.picked.is_none() && host.trace_selected(trace);
    let label = ui.selectable_label(selected, legend_text(ui, &entry.label, dimmed));
    let no_level = label
        .contains_pointer()
        .then(|| no_level::of_trace(model, trace, &shown))
        .flatten();
    let label = label.on_hover_text(match (no_level, also.is_empty()) {
        (Some(why), true) => why,
        (Some(why), false) => format!("{named}\n{why}"),
        (None, _) => named,
    });
    // Another run's curve is dragged only where the strips can move it by
    // itself, which is asked while the pointer is on its name.
    let held = trace.picked.is_some()
        && (label.contains_pointer() || ui.ctx().is_being_dragged(label.id))
        && curve
            .is_some_and(|(model, _)| super::strip_layout::kept_together(model, trace).is_some());
    let label = drag_curve(label, curve.filter(|_| !held));
    if label.clicked() {
        if trace.picked.is_some() {
            host.activate_pane();
        } else if ui.input(|input| input.modifiers.command) {
            host.extend_selection(trace);
        } else {
            host.select_trace(trace);
        }
    }
    crate::context_menu::context_menu(&label, |ui| {
        if trace.picked.is_some() {
            picked_menu(ui, trace, curve, host, output);
        } else {
            trace_menu(ui, (trace, also), curve, host, output);
        }
    });
}

/// The menu of a signal of another run drawn by itself: move it to another
/// strip or axis, or take it off the plot whole, every member of its family
/// with it. The view keeps a style for the signals of the run it shows alone,
/// and measures those.
fn picked_menu(
    ui: &mut Ui,
    trace: &StripTrace,
    curve: Option<(&StripModel, super::strip_layout::Curve)>,
    host: &mut impl PaneHeaderHost,
    output: &mut UnitPaneHeaderResponse,
) {
    use rspice_ui_kit::widgets::MenuRowReason;
    if host.offers_trace_commands() {
        let _ = ui
            .add_enabled(false, egui::Button::new("Style"))
            .menu_row_reason(
                "A style is kept for the signals of the run shown, not for another run's curve.",
            );
    }
    let mut moves = None;
    if let Some((model, curve)) = curve {
        if let Some(reason) = super::strip_layout::kept_together(model, trace) {
            let _ = ui
                .add_enabled(false, egui::Button::new("Move to new strip"))
                .menu_row_reason(reason);
        } else {
            moves = Some((model, curve));
            output.arrange = output
                .arrange
                .take()
                .or_else(|| super::strip_drag::curve_menu(ui, model, curve));
        }
        ui.separator();
    }
    let remove = ui
        .button("Remove")
        .on_hover_text("Take the curve off the plot. The data browser plots it again.");
    if remove.clicked() {
        // Plotted again, it goes to its unit's strip.
        if let Some((model, curve)) = moves.filter(|(model, _)| !model.arrangement.is_empty())
            && let Ok(strips) = super::strip_layout::remove(model, curve)
        {
            output.arrange = Some(strips);
        }
        host.toggle_trace_visibility(trace);
        ui.close();
    }
}

/// A plotted trace's menu: hide it, move it to another strip or axis,
/// measure it, take its spectrum, hand it to the calculator, read it as a
/// logic signal, or take it off the plot, as ViVA's trace menu offers.
fn trace_menu(
    ui: &mut Ui,
    (trace, also): (&StripTrace, &[&StripTrace]),
    curve: Option<(&StripModel, super::strip_layout::Curve)>,
    host: &mut impl PaneHeaderHost,
    output: &mut UnitPaneHeaderResponse,
) {
    if ui.button("Hide").clicked() {
        host.toggle_trace_visibility(trace);
        for member in also {
            host.toggle_trace_visibility(member);
        }
        ui.close();
    }
    if host.offers_trace_commands() {
        if let Some(reason) = host.trace_style_refusal(trace) {
            use rspice_ui_kit::widgets::MenuRowReason;
            let _ = ui
                .add_enabled(false, egui::Button::new("Style"))
                .menu_row_reason(reason);
        } else {
            let mut style = None;
            rspice_ui_kit::widgets::menu_button(ui, "Style", |ui| {
                style = super::style_menu::style_menu(ui, trace.style);
            });
            if let Some(style) = style {
                host.trace_command(trace, TraceCommand::Style(style));
            }
        }
    }
    if let Some((model, curve)) = curve {
        output.arrange = output
            .arrange
            .take()
            .or_else(|| super::strip_drag::curve_menu(ui, model, curve));
    }
    ui.separator();
    if host.offers_trace_commands() {
        let mut command = None;
        if ui.button("Measure\u{2026}").clicked() {
            command = Some(TraceCommand::Measure);
        }
        // A spectrum is taken of a waveform over time.
        let over_time = curve.is_some_and(|(model, _)| {
            model.analysis_type == rspice_results::analysis_type::AnalysisType::Transient
        });
        if over_time && ui.button("Spectrum").clicked() {
            command = Some(TraceCommand::Spectrum);
        }
        if ui.button("Send to calculator").clicked() {
            command = Some(TraceCommand::SendToCalculator);
        }
        if let Some(command) = command {
            host.trace_command(trace, command);
            ui.close();
        }
        outputs_entry(ui, host, &signal_formula(&trace.source_waveform_name));
    }
    rspice_ui_kit::widgets::menu_button(ui, "Digital", |ui| {
        if let Some(text) =
            super::logic::convert::digital_form(ui, &trace.source_waveform_name, || {
                trace_middle(trace)
            })
        {
            host.add_expression(text);
        }
    });
    if let Some((model, curve)) = curve {
        ui.separator();
        let remove = ui.button("Remove").on_hover_text(
            "Take the curve off the plot; plotted again from the trace list, it goes back to its unit's strip",
        );
        if remove.clicked() {
            if let Ok(strips) = super::strip_layout::remove(model, curve) {
                output.arrange = Some(strips);
            }
            host.toggle_trace_visibility(trace);
            for member in also {
                host.toggle_trace_visibility(member);
            }
            ui.close();
        }
    }
}

/// A menu's Add to outputs for `expression`, where the host offers it:
/// greyed, saying why, over a run no test made.
fn outputs_entry(ui: &mut Ui, host: &mut impl PaneHeaderHost, expression: &str) {
    let Some(target) = host.outputs_target() else {
        return;
    };
    let entry = ui.add_enabled(target.is_ok(), egui::Button::new("Add to outputs"));
    match target {
        Ok(test) => {
            if entry
                .on_hover_text(format!("Add {expression} to the outputs of {test}"))
                .clicked()
            {
                host.add_to_outputs(expression.to_owned());
                ui.close();
            }
        }
        Err(reason) => {
            entry.on_disabled_hover_text(reason);
        }
    }
}

/// A legend entry's name, which a drag carries onto another strip or
/// between two when the row arranges the stack.
fn drag_curve(
    label: egui::Response,
    curve: Option<(&StripModel, super::strip_layout::Curve)>,
) -> egui::Response {
    let Some((model, curve)) = curve else {
        return label;
    };
    let label = label.interact(egui::Sense::click_and_drag());
    label.dnd_set_drag_payload(super::strip_drag::CurveDrag {
        analysis: model.analysis_key,
        curve,
    });
    if label.dragged() {
        label.ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
    }
    label
}

/// The middle of `trace`'s range, where its `digital()` threshold starts. A
/// stored trace's comes from the store's summaries, without reading its column.
pub(super) fn trace_middle(trace: &StripTrace) -> Option<f64> {
    match trace.y.extent_over(&trace.x, None) {
        Some(extent) if extent.min <= extent.max => Some(0.5 * (extent.min + extent.max)),
        Some(_) => None,
        None => trace
            .y
            .fetch_whole()
            .ready()
            .and_then(|values| super::logic::convert::mid_range(&values)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A nested sweep's members read in the order of their parameter value,
    /// not of their names, in the places they held; the other quantity's
    /// members and a plain signal keep theirs.
    #[test]
    fn a_sweeps_members_read_in_the_order_of_their_value() {
        let mut names = [
            "I(VD) [VG=1.5; point 2]",
            "I(VD) [VG=10; point 4]",
            "V(D)",
            "I(VD) [VG=1; point 1]",
            "I(VD) [VG=2; point 3]",
            "V(G) [VG=1.5; point 2]",
            "V(G) [VG=1; point 1]",
        ];
        sweep_members_in_value_order(&mut names, |name| name);
        assert_eq!(
            names,
            [
                "I(VD) [VG=1; point 1]",
                "I(VD) [VG=1.5; point 2]",
                "V(D)",
                "I(VD) [VG=2; point 3]",
                "I(VD) [VG=10; point 4]",
                "V(G) [VG=1; point 1]",
                "V(G) [VG=1.5; point 2]",
            ]
        );
    }

    /// A form the run names as a function reads in words after its signal,
    /// a member keeping its point, and a noise spectrum names the density
    /// it is drawn as.
    #[test]
    fn a_curve_reads_its_form_in_words() {
        let cases = [
            ("phase(V(out))", TraceKind::PhaseDeg, "V(out) phase"),
            (
                "groupDelay(V(out)) \u{b7} C1=1nF",
                TraceKind::GroupDelay,
                "V(out) group delay \u{b7} C1=1nF",
            ),
            ("onoise", TraceKind::NoiseDensity, "onoise density"),
            ("onoise", TraceKind::NoisePower, "onoise power density"),
            (
                "onoise power density",
                TraceKind::NoisePower,
                "onoise power density",
            ),
            ("|V(out)|", TraceKind::MagnitudeDb, "|V(out)|"),
            ("Re(Loop Gain)", TraceKind::Value, "Loop Gain real part"),
            (
                "Im(Loop Gain)",
                TraceKind::Value,
                "Loop Gain imaginary part",
            ),
            // An expression of two forms is not one form of a signal.
            (
                "phase(V(a))-phase(V(b))",
                TraceKind::Value,
                "phase(V(a))-phase(V(b))",
            ),
            (
                "V(out) group delay",
                TraceKind::GroupDelay,
                "V(out) group delay",
            ),
        ];
        for (name, kind, words) in cases {
            assert_eq!(curve_words(name, kind), words, "{name}");
        }
    }

    /// A member is named by its value in the one quantity its family
    /// steps, the unit the quantity implies left off; a trial or a corner
    /// keeps its own name.
    #[test]
    fn a_member_is_named_by_its_value() {
        use super::super::projection::member_value;
        assert_eq!(member_value("C1=1nF"), Some(("C1", "1n".to_owned())));
        assert_eq!(member_value("r=2k"), Some(("r", "2k".to_owned())));
        assert_eq!(
            member_value("temp=125 \u{b0}C"),
            Some(("temp", "125".to_owned()))
        );
        assert_eq!(member_value("VG=1.5"), Some(("VG", "1.5".to_owned())));
        assert_eq!(member_value("trial 3"), None);
        assert_eq!(member_value("ff, temp=125 \u{b0}C"), None);
    }

    /// A pane too narrow for both regions gives up the legend, and never
    /// hands anything a negative rectangle.
    #[test]
    fn a_narrow_pane_header_collapses_without_inverting_a_region() {
        for width in [0.0_f32, 12.0, 46.0, 60.0, 120.0] {
            let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(width, 25.0));
            let legend = legend_region(rect, 58.0);
            assert!(legend.width() >= 0.0, "{width}: inverted {legend:?}");
            assert!(legend.right() <= rect.right().max(HEADER_PADDING_X));
        }
    }
}
