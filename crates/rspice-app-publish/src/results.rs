//! Results as the page shows them. Each converter takes what a result window
//! draws and writes the same curves, names, units and values.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rspice_app_state::state::AnalysisResult;
use rspice_publication::Packer;
use rspice_publication::format::{Colour, Content, InfoList, InfoRow, OnCircuit, PictureLine};
use rspice_results::result_presentation::ResultViewer;
use rspice_results_ui::sheet_view::{SheetContent, SheetView};
use rspice_ui_kit::tokens::Tokens;
use rspice_vocabulary::quantity::QuantityPresentationPolicy;

use crate::BuildError;
use crate::badges::Sheets;
use crate::circuit::Circuit;

mod curves;
pub(crate) mod listed;
mod operating_point;
mod planes;
mod roots;
mod spectra;
mod strips;
mod tables;
mod transfer;
pub(crate) mod values;

/// How far the work is, and whether it is still wanted. The window that
/// started it holds the other end.
#[derive(Debug, Default)]
pub struct Progress {
    cancelled: AtomicBool,
    done: AtomicU64,
    total: AtomicU64,
}

impl Progress {
    /// Stops the work at its next step.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// How much is done, from 0 to 1.
    #[must_use]
    pub fn fraction(&self) -> f32 {
        let total = self.total.load(Ordering::Relaxed).max(1);
        (self.done.load(Ordering::Relaxed) as f32 / total as f32).min(1.0)
    }

    pub(crate) fn expect(&self, work: u64) {
        self.total.fetch_add(work, Ordering::Relaxed);
    }

    pub(crate) fn advance(&self, work: u64) {
        self.done.fetch_add(work, Ordering::Relaxed);
    }

    pub(crate) fn done(&self) -> u64 {
        self.done.load(Ordering::Relaxed)
    }

    /// Counts up to `done`: a figure can read less than its result holds.
    pub(crate) fn reach(&self, done: u64) {
        self.done.fetch_max(done, Ordering::Relaxed);
    }

    pub(crate) fn check(&self) -> Result<(), BuildError> {
        if self.is_cancelled() {
            return Err(BuildError::Cancelled);
        }
        Ok(())
    }
}

/// Where the parts of a page go as they are made.
pub(crate) struct Writer<'a> {
    pub packer: Packer,
    pub progress: &'a Progress,
    pub circuit: &'a Circuit,
}

impl Writer<'_> {
    /// What the page calls the net whose voltage the curve `name` is, or
    /// nothing for a curve that is not a net's voltage.
    fn net_of(&self, name: &str) -> String {
        let name = name.trim().trim_matches('|');
        rspice_schematic_editor::view::cross_probe::wrapped_signal_name(name, 'V')
            .map(|net| self.net_named(net))
            .unwrap_or_default()
    }

    /// What the page calls the net `engine`, or nothing for one that is not
    /// in the circuit.
    fn net_named(&self, engine: &str) -> String {
        self.circuit.net(engine).unwrap_or_default().to_owned()
    }
}

/// How numbers are written, as the author has it set up.
#[derive(Clone)]
pub(crate) struct Spelling {
    pub digits: usize,
    pub quantities: QuantityPresentationPolicy,
}

/// One figure before it has its name.
pub(crate) struct Drawn {
    /// What it adds to the name of its view, when the view has more figures.
    pub part: &'static str,
    pub content: Content,
    pub picture: Vec<PictureLine>,
    pub lists: Vec<InfoList>,
    pub on_circuit: OnCircuit,
}

impl Drawn {
    fn new(content: Content) -> Self {
        Self {
            part: "",
            content,
            picture: Vec::new(),
            lists: Vec::new(),
            on_circuit: OnCircuit::default(),
        }
    }
}

/// The figures of one sheet.
pub(crate) fn figures(
    view: &SheetView,
    analysis: &AnalysisResult,
    spelling: &Spelling,
    sheets: &Sheets<'_>,
    out: &mut Writer<'_>,
) -> Result<Vec<Drawn>, BuildError> {
    let one = |drawn: Drawn| vec![drawn];
    let mut figures = match &view.content {
        SheetContent::Strips {
            models,
            expressions,
        } => match view.viewer {
            ResultViewer::Table if analysis.waveforms.is_empty() => {
                one(tables::operating_point(analysis, out)?)
            }
            ResultViewer::Table => tables::samples(view, models, out)?,
            ResultViewer::NoiseContrib => {
                let mut figures = one(strips::strips(view, models, expressions, out)?);
                figures.extend(tables::noise(analysis, spelling, out)?);
                figures
            }
            ResultViewer::SParameters => {
                let drawn = strips::strips(view, models, expressions, out)?;
                one(strips::with_network(drawn, analysis, out)?)
            }
            _ => one(strips::strips(view, models, expressions, out)?),
        },
        SheetContent::Spectrum(fft) => one(spectra::spectrum(view, fft, spelling, out)?),
        SheetContent::Coefficients(model, settings) => {
            spectra::coefficients(view, model, settings, out)?
        }
        SheetContent::PhaseNoise(curves, settings) => {
            one(spectra::phase_noise(view, curves, settings, spelling, out)?)
        }
        SheetContent::Histogram(sheet) => one(spectra::histogram(view, sheet, spelling, out)?),
        SheetContent::Sweep(table, values) => spectra::sweep(view, table, values, out)?,
        SheetContent::Eye(eye) => planes::eye(view, eye, spelling, out)?,
        SheetContent::Population(plan) => match view.viewer {
            ResultViewer::BoxViolin => one(planes::boxes(view, plan)?),
            _ => one(planes::cloud(view, plan, out)?),
        },
        SheetContent::Nyquist(data, stability) => {
            one(planes::nyquist(view, data, *stability, spelling, out)?)
        }
        SheetContent::Loci(loci) => one(planes::loci(view, loci, analysis, out)?),
        SheetContent::PoleZero(data) => one(roots::pole_zero(data, spelling)?),
        SheetContent::Floquet(data) => one(roots::floquet(data, spelling)?),
        SheetContent::Listed => match view.viewer {
            ResultViewer::Op => one(operating_point::table(analysis, spelling, sheets, out)?),
            ResultViewer::TransferFunction => {
                one(transfer::on_circuit(analysis, spelling, sheets)?)
            }
            ResultViewer::Contribution => tables::contributions(analysis, spelling, out)?,
            ResultViewer::Events => one(tables::events(analysis, out)?),
            ResultViewer::Optimization => spectra::optimization(analysis, out)?,
            _ => tables::printed(&view.tables, out)?,
        },
    };
    if let Some(first) = figures.first_mut()
        && !view.figures.is_empty()
    {
        let rows = view.figures.iter();
        first.lists.push(list(
            "",
            rows.map(|(name, value)| row(name, value)).collect(),
        ));
    }
    Ok(figures)
}

pub(crate) fn list(name: &str, rows: Vec<InfoRow>) -> InfoList {
    InfoList {
        name: name.to_owned(),
        about: String::new(),
        rows,
    }
}

pub(crate) fn row(name: impl Into<String>, value: impl Into<String>) -> InfoRow {
    InfoRow {
        name: name.into(),
        value: value.into(),
        about: String::new(),
        part: String::new(),
        net: String::new(),
    }
}

/// The colour of the curve at `index`, as every result window draws it.
fn ink(index: usize) -> Colour {
    let traces = Tokens::default().color.traces;
    curves::colour(traces[index % traces.len()])
}
