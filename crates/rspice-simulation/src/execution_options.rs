/// Optional execution overrides for spec-driven analyses.
#[derive(Debug, Clone, Default)]
pub struct SpecExecutionOptions {
    pub tran_checkpoint: Option<crate::transient_checkpoint::TransientCheckpointRequest>,
    /// Histogram bins for a deck's own all-node OP study.
    pub mc_histogram_bins: Option<usize>,
    pub temp: Option<crate::sweeps::TempRunConfig>,
    /// Base analysis paired with a design-parameter `.STEP`. `None` retains
    /// the classic operating-point behavior for older prepared requests.
    pub parametric_base: Option<crate::sweeps::CornerBaseMode>,
    pub pac: Option<crate::periodic::PacRunConfig>,
    pub pxf: Option<crate::periodic::PxfRunConfig>,
    pub pnoise: Option<crate::periodic::PnoiseRunConfig>,
    /// The one member of the deck's own `.MC` study or `.STEP` sweep this
    /// analysis solves. `None` solves the deck as it stands.
    pub member: Option<FamilyMember>,
    /// Resume this transient from the checkpoint the transient it depends on
    /// captured at this scheduled time, rather than solving from the start.
    /// That transient is the same request on the same circuit with this time
    /// in its checkpoint schedule; the image is the one it captured there.
    pub resume_at: Option<f64>,
    /// The plan's SOA limits, checked on this transient's own solve over its
    /// own window. `None` checks nothing.
    pub soa_checks: Option<Box<rspice_simulation_contract::soa_draft::SoaConfig>>,
    /// The tolerances this transient's waveforms are thinned to once it has
    /// solved, as the command line's `--compress` thins them. `None` keeps
    /// every point it solves.
    pub compression: Option<WaveformCompression>,
}

impl SpecExecutionOptions {
    /// Whether nothing is asked for beyond the analysis itself, which its
    /// basic configuration then states in full. Every option is named here,
    /// so a new one cannot be left out.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        let Self {
            tran_checkpoint: None,
            mc_histogram_bins: None,
            temp: None,
            parametric_base: None,
            pac: None,
            pxf: None,
            pnoise: None,
            member: None,
            resume_at: None,
            soa_checks: None,
            compression: None,
        } = self
        else {
            return false;
        };
        true
    }
}

/// How far a point a transient's waveforms drop may lie from the line
/// through the points kept around it: within `relative` of its value, a
/// fraction, or within `absolute`, in its signal's own unit.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaveformCompression {
    pub relative: f64,
    pub absolute: f64,
}

impl WaveformCompression {
    /// The engine's compression at these tolerances, keeping a point at
    /// least every `maximum_interval` seconds, as the command line keeps one
    /// at least every static step ceiling.
    #[must_use]
    pub fn config(self, maximum_interval: f64) -> rspice_core::engine::CompressionConfig {
        rspice_core::engine::CompressionConfig {
            enabled: true,
            abs_tol: self.absolute,
            rel_tol: self.relative,
            maximum_retained_interval: maximum_interval,
        }
    }
}

/// One member of a statistical study or a parameter sweep, solved as an
/// ordinary analysis with its own waveforms, events, `.MEAS` results and
/// checks.
///
/// The task's deck carries the card the member belongs to, `.MC`, `.STEP` or
/// `.TEMP`, and the member is materialized from it exactly as the engine's own
/// Monte Carlo transient and `.STEP` sweep materialize theirs: a trial is
/// drawn from the card's seed at its own index, so trial `k` of a run of one
/// draws what trial `k` of the whole study draws; a point is the sweep's own
/// coordinate. A study is then one task per member, each with its full
/// result, rather than one task reduced to a scalar per trial or per point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case", tag = "member")]
pub enum FamilyMember {
    /// Trial `index` of the deck's `.MC` study, in the card's own numbering
    /// (its first trial included). What it varies is settled once for the
    /// whole study, by the engine. A trial is a transient, with what is read
    /// off its waveforms.
    MonteCarloTrial {
        index: usize,
        /// Whether the deck's random functions are drawn again.
        redraws_functions: bool,
        /// Whether the card's own spread varies the deck's parameters.
        varies_parameters: bool,
    },
    /// Point `index` of the deck's `.STEP` sweep or list of temperatures, in
    /// sweep order.
    StepPoint { index: usize },
}

impl FamilyMember {
    /// What a result of this member is called, `trial 3` or `point 0`.
    pub fn label(self) -> String {
        match self {
            Self::MonteCarloTrial { index, .. } => {
                format!(
                    "trial {}",
                    rspice_results::family_measurements::trial_number(index)
                )
            }
            Self::StepPoint { index } => format!("point {index}"),
        }
    }

    /// Whether `spec` is solved at this member: a trial is a transient and
    /// the spectra read off it, a point is any analysis that does not step
    /// the circuit itself.
    pub(crate) const fn solves(
        self,
        spec: &rspice_simulation_contract::analysis_spec::AnalysisSpec,
    ) -> bool {
        use rspice_simulation_contract::analysis_spec::AnalysisSpec;
        match self {
            Self::MonteCarloTrial { .. } => matches!(
                spec,
                AnalysisSpec::Transient { .. }
                    | AnalysisSpec::Fourier { .. }
                    | AnalysisSpec::Fft { .. }
            ),
            Self::StepPoint { .. } => !matches!(
                spec,
                AnalysisSpec::Parametric | AnalysisSpec::Optimization { .. }
            ),
        }
    }

    /// The point of the deck's sweep this member is, when it is one.
    pub(crate) const fn step_point(self) -> Option<usize> {
        match self {
            Self::MonteCarloTrial { .. } => None,
            Self::StepPoint { index } => Some(index),
        }
    }
}
