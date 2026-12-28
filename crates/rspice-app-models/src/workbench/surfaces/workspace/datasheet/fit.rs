//! Fit: the parameters a fit of the model to its datasheet points may
//! change, ticked in a list beside the Fit button; the fit itself, run off
//! the page thread while the curve beside the tab follows it; and what it
//! came to, written into the model's text as one step Undo takes back.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use egui::{Context, Rect, Stroke, Ui, UiBuilder, pos2, vec2};
use rspice_model_library::DatasheetCurve;
use rspice_simulation::model_curves::{
    CurveDevice, CurveModel, CurveRunError, DatasheetPoints, FitAnswer, FitOutcome, FitParameter,
    FitRequest, FitTask, Fixture, four_figures, text_at,
};
use rspice_ui_kit::arranged::Noted as _;

use crate::ui::tokens::{MENU_ROW_HEIGHT, Tokens};
use crate::ui::widgets::{
    Button, MenuRow, PAGE_BAR_GAP, compact_height, figure_end, select_panel, select_width,
};

use super::super::super::model_curves::fitting::Fitting;
use super::super::card::ParameterRow;
use super::super::editor::{ModelEdit, set_parameter};

const FIT: &str = "Fit";
const STOP: &str = "Stop";

/// How wide Fit's button stands, as wide where it reads Stop.
fn fit_width(ui: &Ui) -> f32 {
    Button::new(FIT)
        .measured_width(ui)
        .max(Button::new(STOP).measured_width(ui))
}

/// What the select says where it counts the parameters it holds.
fn counted(count: usize) -> String {
    match count {
        0 => "No parameters".to_owned(),
        1 => "1 parameter".to_owned(),
        count => format!("{count} parameters"),
    }
}

/// The least the select stands at: wide enough to count what is `offered`.
fn counted_width(ui: &Ui, offered: usize) -> f32 {
    select_width(ui, &[counted(offered.max(2)), counted(0)])
}
const SELECT_ID: &str = "workbench.models.datasheet.fit.parameters";

/// The devices whose parameters Fit knows which benches decide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Diode,
    GummelPoon,
    Mos,
    Vdmos,
    Jfet,
}

impl Family {
    /// The family of a card of `spice_type` at `level`; none for one Fit
    /// has no table of, as a BSIM card.
    fn of(spice_type: Option<&str>, level: Option<u32>) -> Option<Self> {
        let kind = spice_type?.to_ascii_uppercase();
        match (kind.as_str(), level.unwrap_or(1)) {
            ("D", 1 | 3) => Some(Self::Diode),
            ("NPN" | "PNP", 1) => Some(Self::GummelPoon),
            ("NMOS" | "PMOS", 1..=3) => Some(Self::Mos),
            ("VDMOS" | "NVDMOS" | "PVDMOS", _) => Some(Self::Vdmos),
            ("NJF" | "PJF", 1) => Some(Self::Jfet),
            _ => None,
        }
    }
}

/// What a bench's points can decide of a family's parameters: those the
/// list beside Fit offers, those of them ticked to start with, and those
/// ticked only where the points were taken at two temperatures or more.
struct Decides {
    listed: &'static [&'static str],
    ticked: &'static [&'static str],
    warm: &'static [&'static str],
}

const fn decides(
    listed: &'static [&'static str],
    ticked: &'static [&'static str],
    warm: &'static [&'static str],
) -> Decides {
    Decides {
        listed,
        ticked,
        warm,
    }
}

/// What `fixture`'s points decide of `family`'s parameters.
const fn decided_by(family: Family, fixture: Fixture) -> Option<Decides> {
    use Family::{Diode, GummelPoon, Jfet, Mos, Vdmos};
    use Fixture as F;
    Some(match (family, fixture) {
        (Diode, F::DiodeForward) => decides(
            &["IS", "N", "RS", "IKF", "XTI", "EG"],
            &["IS", "N", "RS"],
            &["XTI"],
        ),
        (Diode, F::DiodeReverse) => decides(&["BV", "IBV", "IS"], &["BV", "IBV"], &[]),
        (Diode, F::DiodeCapacitance) => {
            decides(&["CJO", "VJ", "M", "FC"], &["CJO", "VJ", "M"], &[])
        }
        (Diode, F::DiodeRecovery) => decides(&["TT", "CJO"], &["TT"], &[]),
        (GummelPoon, F::BipolarGain) => decides(
            &["BF", "IKF", "ISE", "NE", "IS", "VAF", "XTB"],
            &["BF", "IKF", "ISE", "NE"],
            &["XTB"],
        ),
        (GummelPoon, F::BipolarOutput) => decides(
            &["BF", "VAF", "IKF", "RC", "IS", "XTB"],
            &["BF", "VAF", "IKF"],
            &["XTB"],
        ),
        (GummelPoon, F::BipolarGummel) => decides(
            &["IS", "NF", "BF", "ISE", "NE", "IKF", "RB", "RE", "XTI"],
            &["IS", "NF", "BF", "ISE", "NE"],
            &["XTI"],
        ),
        (Mos, F::MosTransfer) => decides(&["VTO", "KP", "LAMBDA", "RS", "RD"], &["VTO", "KP"], &[]),
        (Mos, F::MosOutput) => decides(
            &["VTO", "KP", "LAMBDA", "RS", "RD"],
            &["VTO", "KP", "LAMBDA"],
            &[],
        ),
        (Mos | Vdmos, F::MosOnResistance) => {
            decides(&["RD", "RS", "KP", "VTO"], &["RD", "KP", "VTO"], &[])
        }
        (Mos, F::MosOnResistanceTemperature) => {
            decides(&["RD", "RS", "KP", "VTO"], &["RD", "KP"], &[])
        }
        (Mos, F::MosCapacitance) => decides(
            &["CGSO", "CGDO", "CBD", "CBS", "PB", "MJ"],
            &["CGSO", "CGDO", "CBD"],
            &[],
        ),
        (Mos, F::MosGateCharge) => decides(&["CGSO", "CGDO", "VTO"], &["CGSO", "CGDO"], &[]),
        (Vdmos, F::MosTransfer) => decides(
            &[
                "VTO",
                "KP",
                "RS",
                "LAMBDA",
                "KSUBTHRES",
                "MTRIODE",
                "TCV",
                "BEX",
            ],
            &["VTO", "KP"],
            &["TCV", "BEX"],
        ),
        (Vdmos, F::MosOutput) => decides(
            &["VTO", "KP", "LAMBDA", "MTRIODE", "RS", "RD"],
            &["VTO", "KP", "LAMBDA"],
            &[],
        ),
        (Vdmos, F::MosOnResistanceTemperature) => {
            decides(&["RD", "BEX", "TCV", "KP", "VTO"], &["RD", "BEX"], &[])
        }
        (Vdmos, F::MosCapacitance) => decides(
            &["CGDMAX", "CGDMIN", "CGS", "CJO", "A", "M", "VJ"],
            &["CGDMAX", "CGDMIN", "CGS", "CJO"],
            &[],
        ),
        (Vdmos, F::MosGateCharge) => decides(
            &["CGDMAX", "CGDMIN", "CGS", "A", "VTO", "KP"],
            &["CGDMAX", "CGDMIN", "CGS"],
            &[],
        ),
        (Jfet, F::FetTransfer) => decides(
            &["VTO", "BETA", "LAMBDA", "RS", "RD"],
            &["VTO", "BETA"],
            &[],
        ),
        (Jfet, F::FetOutput) => decides(
            &["VTO", "BETA", "LAMBDA", "RS", "RD"],
            &["VTO", "BETA", "LAMBDA"],
            &[],
        ),
        _ => return None,
    })
}

/// The physical range a parameter is held to while it is fitted: by its
/// name where it is a known one, else a thousandth to a thousand times
/// the value it has.
fn range(name: &str, value: f64) -> (f64, f64) {
    match name.to_ascii_uppercase().as_str() {
        "BF" => (1.0, 1.0e5),
        "BR" => (1.0e-3, 1.0e4),
        "IS" | "ISE" | "ISC" | "IBV" | "ISR" => (1.0e-30, 1.0),
        "N" | "NF" | "NR" | "NE" | "NC" | "NBV" => (0.5, 10.0),
        "IKF" | "IKR" => (1.0e-9, 1.0e4),
        "VAF" | "VAR" => (0.1, 1.0e4),
        "RS" | "RB" | "RC" | "RE" | "RD" | "RG" | "RBM" => (1.0e-6, 1.0e6),
        "BV" => (0.1, 1.0e5),
        "CJO" | "CJE" | "CJC" | "CGS" | "CGDMAX" | "CGDMIN" | "CGSO" | "CGDO" | "CBD" | "CBS" => {
            (1.0e-18, 1.0e-3)
        }
        "VJ" | "VJE" | "VJC" | "PB" => (0.05, 5.0),
        "M" | "MJE" | "MJC" | "MJ" => (0.01, 0.99),
        "FC" => (0.01, 0.95),
        "TT" | "TF" | "TR" => (1.0e-15, 1.0e-2),
        "XTB" | "BEX" => (-10.0, 10.0),
        "XTI" => (0.0, 50.0),
        "EG" => (0.1, 5.0),
        "VTO" => (-100.0, 100.0),
        "KP" | "BETA" => (1.0e-12, 1.0e4),
        "LAMBDA" => (0.0, 10.0),
        "KSUBTHRES" => (1.0e-4, 10.0),
        "MTRIODE" => (0.05, 20.0),
        "TCV" => (-0.1, 0.1),
        "A" => (0.01, 100.0),
        _ if value > 0.0 => (value / 1.0e3, value * 1.0e3),
        _ if value < 0.0 => (value * 1.0e3, value / 1.0e3),
        _ => (-1.0, 1.0),
    }
}

/// `value` as a fit writes it: four significant figures and SPICE's scale
/// letters.
pub(super) fn written(value: f64) -> String {
    const SCALES: [(f64, &str); 10] = [
        (1.0e12, "t"),
        (1.0e9, "g"),
        (1.0e6, "meg"),
        (1.0e3, "k"),
        (1.0, ""),
        (1.0e-3, "m"),
        (1.0e-6, "u"),
        (1.0e-9, "n"),
        (1.0e-12, "p"),
        (1.0e-15, "f"),
    ];
    let value = four_figures(value);
    let trimmed = |text: String| {
        if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').to_owned()
        } else {
            text
        }
    };
    if value == 0.0 || !value.is_finite() {
        return format!("{value}");
    }
    let magnitude = value.abs();
    let Some((scale, letter)) = SCALES
        .iter()
        .copied()
        .find(|(scale, _)| magnitude >= scale * (1.0 - 1.0e-9))
        .filter(|(scale, _)| magnitude < scale * 1.0e3 * (1.0 - 1.0e-9) || *scale == 1.0e12)
    else {
        let text = format!("{value:.3e}");
        let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
        return format!("{}e{exponent}", trimmed(mantissa.to_owned()));
    };
    let mantissa = value / scale;
    let whole = mantissa.abs().log10().floor() as i32 + 1;
    let decimals = usize::try_from((4 - whole).max(0)).unwrap_or(0);
    format!("{}{letter}", trimmed(format!("{mantissa:.decimals$}")))
}

/// The marker that stands for parameter `at`'s value while it is fitted.
fn marker(at: usize) -> String {
    format!("\u{1}fit{at}\u{1}")
}

/// What Fit reads of the model: its parameters as the text writes them,
/// its type and level, and why Fit cannot change it now, if it cannot.
pub(crate) struct FitCard<'a> {
    pub rows: &'a [ParameterRow],
    pub spice_type: Option<&'a str>,
    pub level: Option<u32>,
    pub subcircuit: bool,
    pub refusal: Option<&'static str>,
}

/// A parameter the list beside Fit offers: its row, its value, and whether
/// it is ticked.
pub(super) struct Offered<'a> {
    row: &'a ParameterRow,
    shown: &'a str,
    value: f64,
    ticked: bool,
}

/// What a press beside the table asks of Fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Asked {
    Start,
    Stop,
}

/// A fit under way: the job, what it was started from, and how it stands.
#[derive(Debug, Clone)]
struct Running {
    job: Arc<Fitting>,
    /// The text and points the fit started from: a change to either stops
    /// it.
    text: String,
    points: Arc<[DatasheetCurve]>,
    /// The text with each parameter's marker in place of its value, and the
    /// parameters as the job was asked.
    marked: String,
    parameters: Vec<FitParameter>,
    /// The model as the fit last stood, which the curve beside the tab draws.
    shown: Option<String>,
}

/// What the tab keeps of Fit between frames.
#[derive(Debug, Clone, Default)]
pub(super) struct FitView {
    /// The parameters the reader ticked, by name; none until they tick or
    /// untick one, while those the table starts ticked stand.
    chosen: Option<Vec<String>>,
    /// Those the table starts ticked that the points decide, with what that
    /// was measured of and the ticks it started from. They stand while the
    /// model is measured again from the same ticks, as after a fit.
    measured: Option<(u64, Vec<&'static str>, Vec<String>)>,
    /// The measure under way: what it is of, the parameters it measures
    /// and its job.
    measuring: Option<(u64, Vec<String>, Arc<Fitting>)>,
    running: Option<Running>,
    asked: Option<Asked>,
}

impl FitView {
    /// The text the curve beside the tab draws while a fit runs: the model
    /// as the fit last stood.
    pub(super) fn shown(&self) -> Option<&str> {
        self.running.as_ref()?.shown.as_deref()
    }

    /// The parameters the list beside Fit offers for `points` with the
    /// bench `shown` beside the tab, in order, each ticked or not.
    pub(super) fn offered<'a>(
        &self,
        card: &FitCard<'a>,
        text: &str,
        points: &[DatasheetCurve],
        device: CurveDevice,
        shown: Fixture,
    ) -> Vec<Offered<'a>> {
        let family = Family::of(card.spice_type, card.level);
        let benches = benches_of(device, points);
        let names: Vec<&str> = match family {
            Some(family) => {
                let mut names = Vec::new();
                for &fixture in device.fixtures() {
                    let given = benches.iter().any(|(bench, _)| *bench == fixture);
                    if !(given || fixture == shown) {
                        continue;
                    }
                    for name in decided_by(family, fixture).map_or(&[][..], |table| table.listed) {
                        if !names
                            .iter()
                            .any(|held: &&str| held.eq_ignore_ascii_case(name))
                        {
                            names.push(name);
                        }
                    }
                }
                names
            }
            None => card
                .rows
                .iter()
                .filter(|row| row.written.is_some())
                .map(|row| row.name.as_str())
                .collect(),
        };
        let starting = starting_ticks(family, &benches, shown);
        let ticked = match (&self.chosen, &self.measured) {
            (Some(chosen), _) => chosen.clone(),
            (None, Some((key, from, decided)))
                if *key == measure_key(text, points, &starting)
                    || (self.measuring.is_some() && *from == starting) =>
            {
                decided.clone()
            }
            (None, _) => starting.iter().map(|name| (*name).to_owned()).collect(),
        };
        names
            .iter()
            .filter_map(|name| {
                let row = card.rows.iter().find(|row| {
                    row.name.eq_ignore_ascii_case(name) && !row.unread && row.problem.is_none()
                })?;
                let shown = row.value.as_deref().or(row.default.as_deref())?;
                let value = number(shown)?;
                Some(Offered {
                    row,
                    shown,
                    value,
                    ticked: ticked
                        .iter()
                        .any(|tick| tick.eq_ignore_ascii_case(&row.name)),
                })
            })
            .collect()
    }

    /// Tick or untick the parameter `name` of `offered`.
    fn toggle(&mut self, offered: &[Offered<'_>], name: &str) {
        let mut ticked = offered
            .iter()
            .filter(|offer| offer.ticked)
            .map(|offer| offer.row.name.clone())
            .collect::<Vec<_>>();
        match ticked.iter().position(|tick| tick == name) {
            Some(at) => {
                ticked.remove(at);
            }
            None => ticked.push(name.to_owned()),
        }
        self.chosen = Some(ticked);
    }

    /// The parameters ticked to start with for `points`, with the bench
    /// `shown` beside the tab: those the select is made wide enough to name.
    pub(super) fn usual(
        card: &FitCard<'_>,
        points: &[DatasheetCurve],
        device: CurveDevice,
        shown: Fixture,
    ) -> Vec<&'static str> {
        let family = Family::of(card.spice_type, card.level);
        starting_ticks(family, &benches_of(device, points), shown)
    }

    /// Draw Fit's end of the bar, centred on `centre` with its right edge at
    /// the end of `span`: a rule, the select of the parameters it may change
    /// and the Fit button, which reads Stop while a fit runs. The select is
    /// wide enough to name the parameters `usual` and narrows to their count
    /// where what stands before it needs the bar up to the start of `span`.
    /// Returns where the bar has room up to before it.
    pub(super) fn bar_end(
        &mut self,
        ui: &mut Ui,
        span: egui::Rangef,
        centre: f32,
        usual: &[&str],
        offered: &[Offered<'_>],
        refusal: Option<&str>,
    ) -> f32 {
        let t = Tokens::get(ui.ctx());
        let height = compact_height(&t.metrics);
        let running = self.running.is_some();
        let button = fit_width(ui);
        let ticked = offered
            .iter()
            .filter(|offer| offer.ticked)
            .map(|offer| offer.row.name.as_str())
            .collect::<Vec<_>>();
        // The well holds the names of the parameters the bench usually
        // takes, where the bar has room for them; more than fit there are
        // counted.
        let least = counted_width(ui, offered.len());
        let named = select_width(ui, &[usual.join(", ")]);
        let fit_left = span.max - button;
        // The select, a gap, the rule and a gap stand after what is before.
        let room = fit_left - PAGE_BAR_GAP - (span.min + PAGE_BAR_GAP * 2.0 + 1.0);
        let well = named.min(room).max(least);
        let joined = ticked.join(", ");
        let label = if ticked.is_empty() || select_width(ui, std::slice::from_ref(&joined)) > well {
            counted(ticked.len())
        } else {
            joined
        };
        let select_left = fit_left - PAGE_BAR_GAP - well;
        let rule = select_left - PAGE_BAR_GAP - 0.5;
        ui.painter().vline(
            rule,
            (centre - height * 0.5)..=(centre + height * 0.5),
            Stroke::new(1.0, t.color.border),
        );
        let slot = |left: f32, width: f32| {
            Rect::from_min_size(pos2(left, centre - height * 0.5), vec2(width, height))
        };
        let mut select_ui = ui.new_child(UiBuilder::new().max_rect(slot(select_left, well)));
        select_ui.spacing_mut().interact_size.y = height;
        if running {
            select_ui.disable();
        }
        let figures = figure_end(
            ui,
            offered
                .iter()
                .map(|offer| (offer.row.name.as_str(), offer.shown)),
        );
        let list_width = offered
            .iter()
            .map(|offer| {
                MenuRow::check(&offer.row.name, offer.ticked)
                    .figure(offer.shown, figures, &offer.row.meaning)
                    .width(ui)
            })
            .fold(well, f32::max);
        let mut pressed = None;
        let _ = select_panel(
            &mut select_ui,
            SELECT_ID,
            "Parameters Fit may change",
            &label,
            well,
            |_| egui::Rangef::new(select_left + well - list_width, select_left + well),
            |ui, room| {
                let rows = offered.len() as f32 * MENU_ROW_HEIGHT;
                egui::ScrollArea::vertical()
                    .max_height(room.min(rows))
                    .show(ui, |ui| {
                        for offer in offered {
                            let row = MenuRow::check(&offer.row.name, offer.ticked)
                                .figure(offer.shown, figures, &offer.row.meaning)
                                .stays_open()
                                .show(ui);
                            if row.clicked() {
                                pressed = Some(offer.row.name.clone());
                            }
                        }
                    })
                    .noted(ui.ctx());
            },
        );
        if let Some(name) = pressed {
            self.toggle(offered, &name);
        }
        let mut button_ui = ui.new_child(UiBuilder::new().max_rect(slot(fit_left, button)));
        button_ui.spacing_mut().interact_size.y = height;
        let (label, unavailable) = if running {
            (STOP, None)
        } else {
            (FIT, refusal)
        };
        if Button::new(label)
            .width(button)
            .unavailable(unavailable)
            .show(&mut button_ui)
            .clicked()
        {
            self.asked = Some(if running { Asked::Stop } else { Asked::Start });
        }
        rule - PAGE_BAR_GAP
    }

    /// How wide [`Self::bar_end`] stands where the bar has room for the
    /// names of the parameters the bench usually takes: the rule, the
    /// select and Fit, with the air between them.
    pub(super) fn bar_end_width(ui: &Ui, usual: &[&str], offered: usize) -> f32 {
        let named = select_width(ui, &[usual.join(", ")]);
        PAGE_BAR_GAP * 3.0 + 0.5 + named.max(counted_width(ui, offered)) + fit_width(ui)
    }

    /// Why Fit cannot run now: the card's own reason, or the points'.
    pub(super) fn refusal(card: &FitCard<'_>, points: &[DatasheetCurve]) -> Option<&'static str> {
        card.refusal.or_else(|| {
            points.is_empty().then_some(
                "Fit needs datasheet points to fit the model to. Type or paste them into the \
                 table first.",
            )
        })
    }

    /// Follow Fit for a frame: start or stop what the bar asked, see which
    /// parameters the points decide, and take in how a fit stands and what
    /// it came to. `make` builds the model a text writes. Returns what the
    /// status line says.
    pub(super) fn follow(
        &mut self,
        ctx: &Context,
        edit: &mut ModelEdit,
        card: &FitCard<'_>,
        bench: Option<(CurveDevice, Fixture)>,
        make: &dyn Fn(&str) -> Result<CurveModel, String>,
    ) -> Option<String> {
        let text = edit.text.to_string();
        let offered = bench.map(|(device, shown)| {
            self.offered(card, &text, &edit.points, device, shown)
                .into_iter()
                .map(|offer| (offer.row.clone(), offer.value, offer.ticked))
                .collect::<Vec<_>>()
        });
        let mut said = None;
        match self.asked.take() {
            Some(Asked::Stop) => {
                if let Some(running) = self.running.take() {
                    running.job.cancel();
                    said = Some("Fit was stopped, and the model is as it was.".to_owned());
                }
            }
            Some(Asked::Start) if self.running.is_none() => {
                let ticked = offered
                    .iter()
                    .flatten()
                    .filter(|(_, _, ticked)| *ticked)
                    .map(|(row, value, _)| (row, *value))
                    .collect::<Vec<_>>();
                said = self.start(ctx, edit, &text, &ticked, make);
            }
            _ => {}
        }
        if let Some(running) = &self.running
            && (!edit.text.equals_str(&running.text) || *edit.points != *running.points)
        {
            running.job.cancel();
            self.running = None;
            said = Some("Fit stopped, as the model changed while it ran.".to_owned());
        }
        let answer = self.running.as_mut().and_then(|running| {
            if let Some(step) = running.job.step() {
                running.shown = Some(text_at(&running.marked, &running.parameters, &step.values));
            }
            running.job.take()
        });
        if let Some(answer) = answer
            && let Some(running) = self.running.take()
        {
            said = answer_of(edit, card.subcircuit, &running, answer);
        }
        if let (Some(offered), Some((device, shown))) = (&offered, bench) {
            self.measure(ctx, card, &text, &edit.points, device, shown, offered, make);
        }
        said
    }

    /// Start a fit of the parameters `ticked` to `edit`'s points.
    fn start(
        &mut self,
        ctx: &Context,
        edit: &ModelEdit,
        text: &str,
        ticked: &[(&ParameterRow, f64)],
        make: &dyn Fn(&str) -> Result<CurveModel, String>,
    ) -> Option<String> {
        if ticked.is_empty() {
            return Some("Tick the parameters Fit may change in the list beside it.".to_owned());
        }
        let (marked, parameters) = marked(text, edit.subcircuit, ticked);
        let model = match make(&marked) {
            Ok(model) => model,
            Err(why) => return Some(format!("Fit could not measure the model. {why}")),
        };
        let request = FitRequest {
            task: FitTask::Fit,
            model,
            parameters: parameters.clone(),
            points: edit.points.to_vec(),
        };
        // The line says what is under way, in place of what an earlier fit
        // came to.
        let names = parameters
            .iter()
            .map(|parameter| parameter.name.as_str())
            .collect::<Vec<_>>();
        let names = listed(&names);
        let count = edit
            .points
            .iter()
            .map(|curve| curve.points.len())
            .sum::<usize>();
        let said = if count == 1 {
            format!("Fit is adjusting {names} to the one datasheet point\u{2026}")
        } else {
            format!("Fit is adjusting {names} to the {count} datasheet points\u{2026}")
        };
        self.running = Some(Running {
            job: Arc::new(Fitting::start(request, ctx)),
            text: text.to_owned(),
            points: Arc::clone(&edit.points),
            marked,
            parameters,
            shown: None,
        });
        Some(said)
    }

    /// See which of the parameters the table starts ticked the points
    /// decide, once for each text and points: the ones they do not are
    /// left unticked.
    #[expect(
        clippy::too_many_arguments,
        reason = "the model, its points and the bench are each what the measure is of"
    )]
    fn measure(
        &mut self,
        ctx: &Context,
        card: &FitCard<'_>,
        text: &str,
        points: &[DatasheetCurve],
        device: CurveDevice,
        shown: Fixture,
        offered: &[(ParameterRow, f64, bool)],
        make: &dyn Fn(&str) -> Result<CurveModel, String>,
    ) {
        let family = Family::of(card.spice_type, card.level);
        let starting = starting_ticks(family, &benches_of(device, points), shown);
        let key = measure_key(text, points, &starting);
        if let Some((held, names, job)) = &self.measuring {
            if *held != key {
                job.cancel();
                self.measuring = None;
            } else if let Some(answer) = job.take() {
                // A measure that fails leaves every one ticked: the fit says
                // what it cannot decide.
                let decided = match answer {
                    Ok(FitOutcome::Measured(decided)) => decided,
                    _ => vec![true; names.len()],
                };
                let names = names
                    .iter()
                    .zip(decided)
                    .filter(|(_, decided)| *decided)
                    .map(|(name, _)| name.clone())
                    .collect();
                self.measured = Some((key, starting, names));
                self.measuring = None;
                return;
            }
        }
        let wanted = self.chosen.is_none()
            && self.running.is_none()
            && self.measuring.is_none()
            && family.is_some()
            && !points.is_empty()
            && self.measured.as_ref().is_none_or(|(held, ..)| *held != key);
        if !wanted {
            return;
        }
        let candidates = offered
            .iter()
            .filter(|(row, ..)| {
                starting
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&row.name))
            })
            .map(|(row, value, _)| (row, *value))
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return;
        }
        let names = candidates.iter().map(|(row, _)| row.name.clone()).collect();
        let (marked, parameters) = marked(text, card.subcircuit, &candidates);
        let Ok(model) = make(&marked) else {
            return;
        };
        let request = FitRequest {
            task: FitTask::Measure,
            model,
            parameters,
            points: points.to_vec(),
        };
        self.measuring = Some((key, names, Arc::new(Fitting::start(request, ctx))));
    }
}

/// The benches the points were taken on, each with how many temperatures.
fn benches_of(device: CurveDevice, points: &[DatasheetCurve]) -> Vec<(Fixture, usize)> {
    let mut benches: Vec<(Fixture, Vec<f64>)> = Vec::new();
    for curve in points {
        let Some(read) = DatasheetPoints::of(device, curve) else {
            continue;
        };
        let temperature = read.temperature.unwrap_or(f64::NAN);
        match benches
            .iter_mut()
            .find(|(fixture, _)| *fixture == read.fixture)
        {
            Some((_, temperatures)) => {
                if !temperatures
                    .iter()
                    .any(|held| held.to_bits() == temperature.to_bits())
                {
                    temperatures.push(temperature);
                }
            }
            None => benches.push((read.fixture, vec![temperature])),
        }
    }
    benches
        .into_iter()
        .map(|(fixture, temperatures)| (fixture, temperatures.len()))
        .collect()
}

/// The parameters ticked to start with: those of each bench with points,
/// or of the bench shown where none has any.
fn starting_ticks(
    family: Option<Family>,
    benches: &[(Fixture, usize)],
    shown: Fixture,
) -> Vec<&'static str> {
    let Some(family) = family else {
        return Vec::new();
    };
    let shown = [(shown, 1)];
    let benches = if benches.is_empty() {
        &shown[..]
    } else {
        benches
    };
    let mut names: Vec<&'static str> = Vec::new();
    for (fixture, temperatures) in benches {
        let Some(table) = decided_by(family, *fixture) else {
            continue;
        };
        let warm = if *temperatures > 1 { table.warm } else { &[] };
        for &name in table.ticked.iter().chain(warm) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

fn measure_key(text: &str, points: &[DatasheetCurve], starting: &[&str]) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    for curve in points {
        format!("{curve:?}").hash(&mut hasher);
    }
    starting.hash(&mut hasher);
    hasher.finish()
}

fn number(text: &str) -> Option<f64> {
    rspice_vocabulary::quantity::engineering::parse_engineering_value(text.trim())
        .ok()
        .filter(|value| value.is_finite())
}

/// `text` with each of `ticked`'s values written as its marker, and the
/// parameters as a fit is asked of them. The written ones are set from the
/// last back, so none moves another; those the card leaves out are added
/// after them.
fn marked(
    text: &str,
    subcircuit: bool,
    ticked: &[(&ParameterRow, f64)],
) -> (String, Vec<FitParameter>) {
    let mut order = (0..ticked.len()).collect::<Vec<_>>();
    order.sort_by_key(|at| {
        std::cmp::Reverse(
            ticked[*at]
                .0
                .written
                .as_ref()
                .map(|written| written.span.start),
        )
    });
    let mut marked = text.to_owned();
    for at in order {
        marked = set_parameter(&marked, subcircuit, ticked[at].0, &marker(at));
    }
    let parameters = ticked
        .iter()
        .enumerate()
        .map(|(at, (row, value))| {
            let (low, high) = range(&row.name, *value);
            FitParameter {
                name: row.name.clone(),
                marker: marker(at),
                value: *value,
                low,
                high,
            }
        })
        .collect();
    (marked, parameters)
}

/// What a fit came to: the values written into the text as one step, and
/// what the status line says of it.
fn answer_of(
    edit: &mut ModelEdit,
    subcircuit: bool,
    running: &Running,
    answer: Result<FitOutcome, CurveRunError>,
) -> Option<String> {
    let answer = match answer {
        Ok(FitOutcome::Fitted(answer)) => answer,
        Ok(FitOutcome::Measured(_)) | Err(CurveRunError::Cancelled) => return None,
        Err(CurveRunError::Request(why)) => return Some(format!("Fit could not run. {why}")),
    };
    let names = |of: &[usize]| {
        listed(
            &of.iter()
                .map(|at| running.parameters[*at].name.as_str())
                .collect::<Vec<_>>(),
        )
    };
    let percent = |error: Option<f64>| error.map(|error| format!("{error:.1} %"));
    let mut said = if answer.improved {
        let changed = (0..running.parameters.len())
            .filter(|at| answer.values[*at] != running.parameters[*at].value)
            .collect::<Vec<_>>();
        edit.replace_text(written_text(
            &running.text,
            subcircuit,
            running,
            &answer,
            &changed,
        ));
        let fell = match (percent(answer.before), percent(answer.after)) {
            (Some(before), Some(after)) => {
                format!(", and the error fell from {before} to {after}.")
            }
            (None, Some(after)) => format!(", and the error is now {after}."),
            _ => ".".to_owned(),
        };
        format!("Fit changed {}{fell}", names(&changed))
    } else {
        let stays = percent(answer.before).map_or_else(String::new, |before| {
            format!(" The error stays at {before}.")
        });
        format!("Fit could not improve the model, so nothing was changed.{stays}")
    };
    match answer.on_limit.len() {
        0 => {}
        1 => said.push_str(&format!(
            " {} ended on a limit of its range.",
            names(&answer.on_limit)
        )),
        _ => said.push_str(&format!(
            " {} ended on limits of their ranges.",
            names(&answer.on_limit)
        )),
    }
    match answer.undecided.len() {
        0 => {}
        1 => said.push_str(&format!(
            " The points cannot decide {}, so it was left as it was.",
            names(&answer.undecided)
        )),
        _ => said.push_str(&format!(
            " The points cannot decide {}, so they were left as they were.",
            names(&answer.undecided)
        )),
    }
    Some(said)
}

/// `text` with each of `changed` set to the value `answer` gives it.
fn written_text(
    text: &str,
    subcircuit: bool,
    running: &Running,
    answer: &FitAnswer,
    changed: &[usize],
) -> String {
    let card = super::super::card::written_definition(text, subcircuit);
    let rows = super::super::card::parameter_rows(&card, subcircuit);
    let ticked = changed
        .iter()
        .filter_map(|at| {
            let name = &running.parameters[*at].name;
            let row = rows.iter().find(|row| row.name == *name)?;
            Some((row, written(answer.values[*at])))
        })
        .collect::<Vec<_>>();
    let mut order = (0..ticked.len()).collect::<Vec<_>>();
    order.sort_by_key(|at| {
        std::cmp::Reverse(
            ticked[*at]
                .0
                .written
                .as_ref()
                .map(|written| written.span.start),
        )
    });
    let mut text = text.to_owned();
    for at in order {
        text = set_parameter(&text, subcircuit, ticked[at].0, &ticked[at].1);
    }
    text
}

/// Names as a sentence lists them: `BF`, `BF and IKF`, `BF, IKF and NE`.
fn listed(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::{listed, written};

    #[test]
    fn a_fitted_value_is_written_to_four_figures_with_a_scale_letter() {
        assert_eq!(written(416.4123), "416.4");
        assert_eq!(written(0.066_781_2), "66.78m");
        assert_eq!(written(6.734_49e-15), "6.734f");
        assert_eq!(written(1.259_01), "1.259");
        assert_eq!(written(2.0), "2");
        assert_eq!(written(1.0e-18), "1e-18");
        assert_eq!(written(-3.2), "-3.2");
        assert_eq!(written(74_030.0), "74.03k");
    }

    #[test]
    fn names_are_listed_as_a_sentence_lists_them() {
        assert_eq!(listed(&["BF"]), "BF");
        assert_eq!(listed(&["BF", "IKF"]), "BF and IKF");
        assert_eq!(listed(&["BF", "IKF", "NE"]), "BF, IKF and NE");
    }
}
