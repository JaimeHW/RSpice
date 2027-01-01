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
pub(crate) mod shown;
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
    /// When the window could draw last, in milliseconds.
    #[cfg(target_arch = "wasm32")]
    drawn: AtomicU64,
}

/// How long the browser has for one read of samples, in milliseconds.
#[cfg(target_arch = "wasm32")]
const MOST_FOR_A_READ: f64 = 20_000.0;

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

    /// A place where the work can stop. In a browser it shares its thread with
    /// the window, so it also lets the window draw there.
    pub(crate) async fn pause(&self) -> Result<(), BuildError> {
        #[cfg(target_arch = "wasm32")]
        self.let_draw().await;
        self.check()
    }

    /// Reads samples with `read`, which gives the cause when it cannot. A
    /// browser keeps the samples of a long run outside the memory of the page,
    /// so there the read is made again until they are here.
    pub async fn read<T>(
        &self,
        mut read: impl FnMut() -> Result<T, String>,
    ) -> Result<T, BuildError> {
        self.pause().await?;
        #[cfg(not(target_arch = "wasm32"))]
        let samples = read();
        #[cfg(target_arch = "wasm32")]
        let samples = {
            let began = js_sys::Date::now();
            let mut samples = read();
            while let Err(cause) = &samples
                && rspice_results::waveform::is_pending_read(cause)
                && js_sys::Date::now() - began < MOST_FOR_A_READ
            {
                gloo_timers::future::TimeoutFuture::new(4).await;
                self.check()?;
                samples = read();
            }
            samples
        };
        samples.map_err(BuildError::Samples)
    }

    #[cfg(target_arch = "wasm32")]
    async fn let_draw(&self) {
        // A browser holds up the timers of a tab that nobody looks at, so
        // there the work goes on for longer at a time.
        let is_hidden = web_sys::window()
            .and_then(|window| window.document())
            .is_some_and(|document| document.hidden());
        let at_a_time = if is_hidden { 1_000 } else { 20 };
        let now = || js_sys::Date::now() as u64;
        if now().saturating_sub(self.drawn.load(Ordering::Relaxed)) >= at_a_time {
            gloo_timers::future::TimeoutFuture::new(0).await;
            self.drawn.store(now(), Ordering::Relaxed);
        }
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
    /// The bytes of the curves that are not written, because the page cannot
    /// hold them.
    pub beyond: u64,
    pub progress: &'a Progress,
    pub circuit: &'a Circuit,
}

impl Writer<'_> {
    /// How large the page is so far, or would be.
    pub fn size(&self) -> u64 {
        self.packer.size() + self.beyond
    }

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
pub(crate) async fn figures(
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
            ResultViewer::Table => tables::samples(view, models, out).await?,
            ResultViewer::NoiseContrib => {
                let mut figures = one(strips::strips(view, models, expressions, out).await?);
                figures.extend(tables::noise(analysis, spelling, out)?);
                figures
            }
            ResultViewer::SParameters => {
                let drawn = strips::strips(view, models, expressions, out).await?;
                one(strips::with_network(drawn, analysis, out).await?)
            }
            _ => one(strips::strips(view, models, expressions, out).await?),
        },
        SheetContent::Spectrum(fft) => one(spectra::spectrum(view, fft, spelling, out).await?),
        SheetContent::Coefficients(model, settings) => {
            spectra::coefficients(view, model, settings, out).await?
        }
        SheetContent::PhaseNoise(curves, settings) => {
            one(spectra::phase_noise(view, curves, settings, spelling, out).await?)
        }
        SheetContent::Histogram(sheet) => {
            one(spectra::histogram(view, sheet, spelling, out).await?)
        }
        SheetContent::Sweep(table, values) => spectra::sweep(view, table, values, out).await?,
        SheetContent::Eye(eye, folded, _) => {
            planes::eye(view, eye, &folded.unit, spelling, out).await?
        }
        SheetContent::Population(plan) => match view.viewer {
            ResultViewer::BoxViolin => one(planes::boxes(view, plan)?),
            _ => one(planes::cloud(view, plan, out).await?),
        },
        SheetContent::Nyquist(data, stability) => {
            one(planes::nyquist(view, data, *stability, spelling, out).await?)
        }
        SheetContent::Loci(loci) => one(planes::loci(view, loci, analysis, out).await?),
        SheetContent::PoleZero(data) => one(roots::pole_zero(data, spelling)?),
        SheetContent::Floquet(data) => one(roots::floquet(data, spelling)?),
        SheetContent::Listed => match view.viewer {
            ResultViewer::Op => one(operating_point::table(analysis, spelling, sheets, out)?),
            ResultViewer::TransferFunction => {
                one(transfer::on_circuit(analysis, spelling, sheets)?)
            }
            ResultViewer::Contribution => tables::contributions(analysis, spelling, out).await?,
            ResultViewer::Events => one(tables::events(analysis, out)?),
            ResultViewer::Optimization => spectra::optimization(analysis, out).await?,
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
