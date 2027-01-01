//! A result as its sheet shows it, read without drawing it.
//!
//! What a sheet shows is settled in two places: the project's view of the
//! run, and what the reader set in the session. A reader that writes a
//! result out, rather than on the screen, asks for both already applied, so
//! it never works out a second time which traces show, in which colours and
//! on which axes.

use std::sync::Arc;

use rspice_results::harmonic_spectrum::settings::CoefficientSettings;
use rspice_results::histogram::display::HistogramDisplay;
use rspice_results::histogram::{Histogram, SampleMoments};
use rspice_results::nyquist::NyquistData;
use rspice_results::pole_zero::data::PoleZeroData;
use rspice_results::population::PopulationData;
use rspice_results::result_presentation::ResultViewer;
use rspice_results::sweep_table::SweepTable;
use rspice_results::visualization_document::PaneId;
use rspice_results::waveform::HeldColumn;
use rspice_vocabulary::product::{DatasetId, ResultDocumentId};

use crate::eye_diagram::EyeDiagramState;
use crate::eye_diagram::state::EyeSignal;
use crate::fft::FftState;
use crate::floquet::FloquetData;
use crate::harmonic_balance::HarmonicBalanceModel;
use crate::histogram::view::{MonteCarloMethod, SpecLimits, YieldCount};
use crate::nyquist::view::NyquistStability;
use crate::phase_noise::PhaseNoiseSettings;
use crate::session::ResultViewerState;
use crate::table::PrintedTable;
use crate::waves::StripModel;
use crate::waves::pane::ResolvedExpr;

/// The view asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SheetRequest {
    /// The sheet `viewer` of an analysis, by its place in its run.
    Sheet {
        dataset: DatasetId,
        analysis: usize,
        viewer: ResultViewer,
    },
    /// A pane of a result document the author saved.
    Pane {
        document: ResultDocumentId,
        pane: PaneId,
    },
}

/// One analysis on one sheet.
pub struct SheetView {
    pub viewer: ResultViewer,
    pub dataset: DatasetId,
    /// The analysis' place in its run.
    pub analysis: usize,
    /// The view applied: axes, markers, cursors and each sheet's settings.
    pub session: Box<ResultViewerState>,
    pub content: SheetContent,
    /// What the card beside the sheet reads off it, each with its name.
    pub figures: Vec<(String, String)>,
    /// The signal the card measures, where the sheet has several.
    pub measured: Option<String>,
    /// The tables of a sheet that works its words out as it is shown, each
    /// with its title.
    pub tables: Vec<(String, PrintedTable)>,
}

/// What a sheet draws. Each is the model the sheet's own window draws.
pub enum SheetContent {
    /// The strips of the run, and the expressions of the analysis' own.
    Strips {
        models: Arc<Vec<StripModel>>,
        expressions: Vec<ResolvedExpr>,
    },
    Spectrum(Box<FftState>),
    Coefficients(Box<HarmonicBalanceModel>, CoefficientSettings),
    PhaseNoise(Vec<PhaseNoiseCurve>, PhaseNoiseSettings),
    /// The eye, the signal it folds, and the clock signal it is triggered
    /// from, where it has one.
    Eye(Box<EyeDiagramState>, EyeSignal, Option<String>),
    Histogram(Box<HistogramSheet>),
    Population(Arc<PopulationData>),
    Nyquist(Arc<NyquistData>, NyquistStability),
    /// The curves of a Smith chart or a polar plot.
    Loci(Vec<Locus>),
    PoleZero(PoleZeroData),
    Floquet(FloquetData),
    /// A family as a table, and each row's value of the output drawn.
    Sweep(Box<SweepTable>, Vec<Option<f64>>),
    /// The sheet lists what the analysis itself holds.
    Listed,
}

pub struct PhaseNoiseCurve {
    pub label: String,
    pub carrier_frequency_hz: f64,
    pub offset_hz: HeldColumn,
    pub level_dbc_per_hz: HeldColumn,
}

/// One curve in the complex plane. A Smith chart's is read as a reflection
/// coefficient already.
pub struct Locus {
    pub name: String,
    pub unit: String,
    /// Its place among the trace colours.
    pub ink: usize,
    pub frequencies: HeldColumn,
    pub real: HeldColumn,
    pub imaginary: HeldColumn,
    /// The samples the reader marked.
    pub marked: Vec<usize>,
    /// The impedance that a reflection is taken against, in ohms.
    pub reference_ohm: Option<f64>,
}

/// A distribution with what is read off it.
pub struct HistogramSheet {
    pub histogram: Arc<Histogram>,
    pub display: Arc<HistogramDisplay>,
    pub unit: String,
    pub moments: Option<SampleMoments>,
    pub limits: Option<SpecLimits>,
    pub yield_count: Option<YieldCount>,
    pub method: Option<MonteCarloMethod>,
    /// The normal distribution of the same mean and spread is drawn over it.
    pub normal_fit: bool,
}

/// Reads sheets of a project's results, away from the window that shows them.
pub trait SheetReader {
    /// The sheet as its window would draw it, or why it would draw nothing.
    fn read(&mut self, request: SheetRequest) -> Result<SheetView, String>;
}

/// Opens the results of a project for reading. It is made where the project
/// is open and run where the reading is done, which can be another thread.
pub type OpenSheets = Box<dyn Fn() -> Box<dyn SheetReader> + Send>;
