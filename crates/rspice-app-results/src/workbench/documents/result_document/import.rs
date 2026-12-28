//! The draft an external result dataset is imported through, before it is
//! committed to the retained history.

/// Step currently presented by the external-result import transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultImportStage {
    Detect,
    Map,
    Validate,
}

/// Runtime-only, non-mutating draft for importing an external result dataset.
///
/// Parsed samples remain outside `SimulationState` until the user reaches the
/// final commit action. `Arc` keeps workbench/window projection clones cheap
/// even for a large import preview.
#[derive(Debug, Clone)]
pub struct ResultImportDialogState {
    pub open: bool,
    pub stage: ResultImportStage,
    pub source_name: String,
    /// Canonical ID from the result-data interchange contract. This is kept
    /// with the draft so review never has to infer the format a second time.
    pub source_format_id: String,
    pub delimiter: u8,
    pub analysis_type: crate::state::AnalysisType,
    /// The domain the source read as before the Map step chose one: what
    /// Detect states, and what says whether a DC sweep was the reader's
    /// guess or the user's choice.
    pub inferred_analysis_type: crate::state::AnalysisType,
    pub coordinate_name: String,
    pub coordinate_unit: Option<String>,
    pub sample_count: usize,
    pub waveforms: std::sync::Arc<Vec<crate::state::RetainedTrace>>,
    /// Analysis-family authority recovered from the source (for example,
    /// Touchstone per-port reference impedances). It is committed atomically
    /// with the selected waveforms or discarded with the draft.
    pub family_metadata: Option<crate::state::AnalysisResultFamilyMetadata>,
    /// What the adapter had to decide that the source did not state. These are
    /// not errors — the draft is committable with them — so they are shown
    /// beside the review summary and repeated in the console at commit,
    /// rather than filling `validation_error`.
    pub notes: Vec<String>,
    /// The exact event history and bus declarations a digital source
    /// carried, held across review so the commit does not have to parse the
    /// file a second time. Committed whole: it is evidence about events, not
    /// a projection of the sampled columns the reader is selecting among.
    pub event_payload: Option<crate::state::AnalysisResultPayload>,
    /// Where and in what order a dump declared the variables of `event_payload`.
    pub event_dump: Option<rspice_results::result_import::ImportedEventDump>,
    /// The source's other analyses, when it holds several (a rawfile of an
    /// operating point and a transient, say). The fields above review one of
    /// them; these are committed beside it, as written, in the same run.
    pub plots: Option<std::sync::Arc<ResultImportPlots>>,
    pub selected_signals: Vec<bool>,
    pub validation_error: Option<String>,
    /// The work running for the draft, which the dialog shows with its
    /// progress and Cancel in place of the review pages.
    pub job: Option<ResultImportJob>,
    /// What the review pages show of the parsed samples, read by the job
    /// that parsed them, so no frame of the dialog reads a sample.
    pub sample_facts: std::sync::Arc<ResultImportSampleFacts>,
}

/// The work an import runs off the UI thread.
#[derive(Debug, Clone)]
pub enum ResultImportJob {
    /// Reading and parsing the source, and keeping its samples.
    Reading(
        crate::workbench::results_job::ResultsJob<
            crate::workbench::workflows::result_import_workflow::StagedResultImport,
        >,
    ),
    /// Building and checking the reviewed analyses before the run is added.
    Committing(
        crate::workbench::results_job::ResultsJob<
            crate::workbench::workflows::result_import_workflow::KeptResultImport,
        >,
    ),
}

impl ResultImportJob {
    /// What a frame shows of the job.
    #[must_use]
    pub fn state(&self) -> crate::workbench::results_job::JobState {
        match self {
            Self::Reading(job) => job.state(),
            Self::Committing(job) => job.state(),
        }
    }

    /// Ask the job to stop; what it kept is deleted as it ends.
    pub fn cancel(&self) {
        match self {
            Self::Reading(job) => job.cancel(),
            Self::Committing(job) => job.cancel(),
        }
    }
}

/// Rows of each parsed signal kept for the review's preview: as many as the
/// review's whole height holds in a grid's densest rows, so the preview,
/// which shows the rows its page leaves room for, is never short of them.
pub const RESULT_IMPORT_PREVIEW_ROWS: usize = 36;

/// What the review pages need of the parsed samples, read once.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResultImportSampleFacts {
    /// Per parsed signal: whether its coordinate is non-empty, finite,
    /// positive and strictly ascending, as a frequency grid must be.
    pub frequency_grid: Vec<bool>,
    /// Per parsed signal: its first rows as (coordinate, sample), the sample
    /// `None` where the source marked it unavailable.
    pub first_rows: Vec<Vec<(f64, Option<f64>)>>,
}

impl ResultImportSampleFacts {
    /// The facts of `waveforms`, read from their samples.
    #[must_use]
    pub fn read(waveforms: &[crate::state::RetainedTrace]) -> Self {
        let is_grid = |x: &rspice_results::waveform::WaveformValues| {
            !x.is_empty()
                && x.samples(..)
                    .all(|frequency| frequency.is_finite() && frequency > 0.0)
                && x.samples(..)
                    .zip(x.samples(1..))
                    .all(|(left, right)| left < right)
        };
        // The signals of a source share its coordinate, which is read once.
        let mut read = None;
        Self {
            frequency_grid: waveforms
                .iter()
                .map(|waveform| {
                    let shared = waveform.x.sharing_key();
                    match read {
                        Some((x, grid)) if x == shared => grid,
                        _ => {
                            let grid = is_grid(&waveform.x);
                            read = Some((shared, grid));
                            grid
                        }
                    }
                })
                .collect(),
            first_rows: waveforms
                .iter()
                .map(|waveform| {
                    (0..waveform.x.len().min(RESULT_IMPORT_PREVIEW_ROWS))
                        .map(|row| {
                            (
                                waveform.x.sample(row).unwrap_or(f64::NAN),
                                waveform.sample(row),
                            )
                        })
                        .collect()
                })
                .collect(),
        }
    }
}

/// The analyses of a source that holds more than one.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultImportPlots {
    /// The source's own title for the analysis the draft reviews.
    pub reviewed: String,
    /// The `.step` run the reviewed analysis is, when the source held every
    /// run of a sweep in one plot.
    pub reviewed_member: Option<rspice_results::provenance::AnalysisResultFamilyMember>,
    /// Every other analysis, in source order.
    pub further: Vec<ResultImportPlot>,
}

/// One further analysis of a multi-analysis source, imported as written.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultImportPlot {
    /// The source's own title for this analysis.
    pub name: String,
    pub analysis_type: crate::state::AnalysisType,
    pub coordinate_name: String,
    pub coordinate_unit: Option<String>,
    pub sample_count: usize,
    pub waveforms: Vec<crate::state::RetainedTrace>,
    pub event_payload: Option<crate::state::AnalysisResultPayload>,
    /// The `.step` run this analysis is, as for
    /// [`ResultImportPlots::reviewed_member`].
    pub family_member: Option<rspice_results::provenance::AnalysisResultFamilyMember>,
}

impl Default for ResultImportDialogState {
    fn default() -> Self {
        Self {
            open: false,
            stage: ResultImportStage::Detect,
            source_name: String::new(),
            source_format_id: String::new(),
            delimiter: b',',
            analysis_type: crate::state::AnalysisType::Transient,
            inferred_analysis_type: crate::state::AnalysisType::Transient,
            coordinate_name: String::new(),
            coordinate_unit: None,
            sample_count: 0,
            waveforms: std::sync::Arc::new(Vec::new()),
            family_metadata: None,
            notes: Vec::new(),
            event_payload: None,
            event_dump: None,
            plots: None,
            selected_signals: Vec::new(),
            validation_error: None,
            job: None,
            sample_facts: std::sync::Arc::default(),
        }
    }
}
