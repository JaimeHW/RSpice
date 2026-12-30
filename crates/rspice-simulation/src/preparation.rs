//! Analysis preparation inputs and typed failures shared by source, model and dispatch checks.

use crate::execution_options::SpecExecutionOptions;
use rspice_simulation_contract::{
    analysis_spec::AnalysisSpec, config::AnalysisConfig, numeric_override::AnalysisNumericOverride,
};

/// An authored analysis awaiting snapshot validation and execution authorization.
#[derive(Debug, Clone)]
pub struct QueuedAnalysis {
    pub spec: AnalysisSpec,
    pub config: Option<AnalysisConfig>,
    pub spec_options: SpecExecutionOptions,
    pub analysis_line: String,
    /// Numerical departures authored against this analysis. Snapshot
    /// preparation turns them into a second `.OPTIONS` block in this task's own
    /// deck; a manual deck states its options in the deck itself and therefore
    /// never carries one.
    pub numeric_override: Option<AnalysisNumericOverride>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreparationStage {
    DesignChecks,
    SourceChecks,
    AnalysisPlan,
    ModelBindings,
    Netlist,
    Authorization,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparationError {
    stage: PreparationStage,
    message: String,
    /// The 1-based deck line this failure named, where it named one.
    line: Option<usize>,
    /// Where in `message` the parser's own words begin, after the line it
    /// names: what a finding on that line shows. Zero when the message is
    /// all one finding. An offset rather than a copy, so a failure stays as
    /// small as a `Result` should carry.
    finding_from: u32,
    interruption: Option<PreparationInterruption>,
    /// Whether the limit `interruption` went past was sized to the machine
    /// the deck runs on, which `message` says in the reader's words rather
    /// than the engine's. A flag beside the stage rather than a variant of
    /// its own, so a failure stays as small as a `Result` should carry.
    sized_limit: bool,
    /// What few failures say beside their message, in one box so a failure
    /// stays as small as a `Result` should carry.
    asides: Option<Box<PreparationAsides>>,
}

/// What a failure rarely says beside its message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct PreparationAsides {
    /// The SPICE directive note line the failure is on, where a note wrote
    /// the card that failed.
    directive_note: Option<crate::netlist_gen::DirectiveNoteLine>,
    /// The file and line that wrote the card that failed, in a deck run as
    /// written: a file the deck includes, or the deck's own.
    source: Option<rspice_core::netlist::NetlistSourceLocation>,
    /// What the machine lacks, when the failure refuses a run that needs
    /// more memory than the machine has installed.
    shortfall: Option<crate::execution::run_memory::MemoryShortfall>,
    /// The part of the test the failure is about, when the stage alone does
    /// not say: the corners and sweeps, or the outputs.
    subject: Option<PreparationSubject>,
    /// The source a periodic analysis refused for not repeating over its
    /// period.
    unrepeated: Option<UnrepeatedSource>,
    /// What the deck needs and RSpice lacks, where the failure refuses the
    /// deck rather than finding it wrong.
    refusal: Option<PreparationRefusal>,
    /// The value of an instance that reads a name nothing defines.
    instance_value: Option<rspice_core::netlist::UndefinedInstanceValueError>,
    /// Each cause the netlist generator raised, when the failure is that it
    /// could not write the deck.
    causes: Vec<crate::netlist_gen::GenerationError>,
    /// Each Verilog-A module of the design the compiler refused, when that
    /// is the failure.
    refused_modules: Vec<RefusedVerilogAModule>,
}

/// A Verilog-A module of the project the compiler refused as a run compiled
/// it: what a host lists of it is its own errors, where they were written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedVerilogAModule {
    /// The source that holds the module.
    pub bundle: rspice_design::project_sources::ProjectSourceId,
    pub module: String,
    /// The text the compiler read.
    pub closure_digest: rspice_vocabulary::product::ContentDigest,
    /// What the compiler found, each finding at its file and line.
    pub findings: Vec<rspice_vocabulary::diagnostics::SourceDiagnostic>,
    sentence: String,
}

impl RefusedVerilogAModule {
    pub(crate) fn new(
        bundle: &rspice_design::project_sources::ProjectSourceBundle,
        module: &str,
        findings: Vec<rspice_vocabulary::diagnostics::SourceDiagnostic>,
    ) -> Self {
        let first = findings.iter().find(|finding| {
            finding.severity == rspice_vocabulary::diagnostics::DiagnosticSeverity::Error
        });
        let sentence = first.map_or_else(
            || format!("{module} does not compile"),
            |error| {
                let file = bundle.shown_path(
                    error
                        .source_path
                        .as_deref()
                        .unwrap_or_else(|| bundle.root().logical_path()),
                );
                let place = match error.line {
                    Some(line) => format!("{file}:{line}"),
                    None => file,
                };
                format!(
                    "{module} does not compile: {} ({place})",
                    error.message.trim_end_matches('.')
                )
            },
        );
        Self {
            bundle: bundle.id(),
            module: module.to_owned(),
            closure_digest: bundle.closure_digest(),
            findings,
            sentence,
        }
    }

    /// The refusal in one sentence: the module, and the first of its errors
    /// with its file and line.
    #[must_use]
    pub fn sentence(&self) -> &str {
        &self.sentence
    }
}

/// What a failure that refuses a deck, rather than finding it wrong, says
/// RSpice cannot do: the capability by its token, and the instance that needs
/// it, where one does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparationRefusal {
    pub capability: &'static str,
    pub instance: Option<String>,
}

/// A source a periodic analysis cannot solve over, because it does not
/// repeat over the analysis's period: what a reader is told in the project's
/// words rather than the engine's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnrepeatedSource {
    /// What the analyses table calls the analysis.
    pub analysis: String,
    /// The source, as the deck names it.
    pub source: String,
    /// The analysis's period in seconds, held as its bits so a failure stays
    /// comparable.
    period: u64,
}

impl UnrepeatedSource {
    #[must_use]
    pub fn new(analysis: impl Into<String>, source: impl Into<String>, period: f64) -> Self {
        Self {
            analysis: analysis.into(),
            source: source.into(),
            period: period.to_bits(),
        }
    }

    /// The analysis's period, in seconds.
    #[must_use]
    pub fn period(&self) -> f64 {
        f64::from_bits(self.period)
    }
}

/// The part of a test a failure is about, where the reader changes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreparationSubject {
    /// The corners and sweeps, on the dimension the failure names when it
    /// names one.
    RunSet { dimension_id: Option<String> },
    /// The outputs.
    Outputs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreparationInterruption {
    Aborted,
    ResourceLimit(rspice_core::ResourceLimitError),
}

impl PreparationError {
    pub fn new(stage: PreparationStage, message: impl Into<String>) -> Self {
        Self {
            stage,
            message: message.into(),
            line: None,
            finding_from: 0,
            interruption: None,
            sized_limit: false,
            asides: None,
        }
    }

    /// The same failure, on a line of a SPICE directive note.
    pub fn on_directive_note(mut self, place: crate::netlist_gen::DirectiveNoteLine) -> Self {
        self.asides.get_or_insert_with(Box::default).directive_note = Some(place);
        self
    }

    /// The same failure, of a deck the netlist generator could not write for
    /// `causes`.
    pub(crate) fn caused_by(mut self, causes: Vec<crate::netlist_gen::GenerationError>) -> Self {
        self.asides.get_or_insert_with(Box::default).causes = causes;
        self
    }

    /// Each cause of a deck the netlist generator could not write, with the
    /// drawn object it is about: what a host lists one by one. Empty for
    /// every other failure.
    pub fn generation_errors(&self) -> &[crate::netlist_gen::GenerationError] {
        self.asides.as_ref().map_or(&[], |asides| &asides.causes)
    }

    /// The failure of a run whose design instantiates `modules`, which the
    /// Verilog-A compiler refused.
    pub(crate) fn of_refused_modules(modules: Vec<RefusedVerilogAModule>) -> Self {
        let message = modules
            .iter()
            .map(RefusedVerilogAModule::sentence)
            .collect::<Vec<_>>()
            .join("; ");
        let mut failure = Self::new(PreparationStage::ModelBindings, message);
        failure
            .asides
            .get_or_insert_with(Box::default)
            .refused_modules = modules;
        failure
    }

    /// The instance, its parameter and the value written for it, when the
    /// failure is that the value reads a name nothing defines.
    pub fn undefined_instance_value(
        &self,
    ) -> Option<&rspice_core::netlist::UndefinedInstanceValueError> {
        self.asides.as_ref()?.instance_value.as_ref()
    }

    /// Each Verilog-A module of the design the compiler refused, with what
    /// it found in it: what a host lists module by module. Empty for every
    /// other failure.
    pub fn refused_modules(&self) -> &[RefusedVerilogAModule] {
        self.asides
            .as_ref()
            .map_or(&[], |asides| &asides.refused_modules)
    }

    /// The same failure, on the directive note line `deck` wrote at the deck
    /// line the failure names, when a note wrote that line, and said there:
    /// the note's line, not the deck's, is the one its reader can find.
    pub fn located_in(self, deck: &str) -> Self {
        let Some(place) = self
            .line
            .and_then(|line| crate::netlist_gen::directive_note_at_deck_line(deck, line))
        else {
            return self;
        };
        let at = match &place.cell_view {
            Some(cell_view) => format!("SPICE directive on {}", cell_view.display_path()),
            None => "SPICE directive".to_owned(),
        };
        let message = format!("{at}, line {}: {}", place.line, self.finding());
        self.said_as(message).on_directive_note(place)
    }

    /// The same failure, about `subject`.
    pub fn about(mut self, subject: PreparationSubject) -> Self {
        self.asides.get_or_insert_with(Box::default).subject = Some(subject);
        self
    }

    /// The part of the test the failure is about, when the stage alone does
    /// not say.
    pub fn subject(&self) -> Option<&PreparationSubject> {
        self.asides
            .as_ref()
            .and_then(|asides| asides.subject.as_ref())
    }

    /// The same failure, as a periodic analysis refusing `source` for not
    /// repeating over its period.
    #[must_use]
    pub fn unrepeated(mut self, source: UnrepeatedSource) -> Self {
        self.asides.get_or_insert_with(Box::default).unrepeated = Some(source);
        self
    }

    /// The source a periodic analysis refused for not repeating over its
    /// period, when that is the failure.
    pub fn unrepeated_source(&self) -> Option<&UnrepeatedSource> {
        self.asides
            .as_ref()
            .and_then(|asides| asides.unrepeated.as_ref())
    }

    /// The SPICE directive note line the failure is on, if a note wrote the
    /// card that failed.
    pub fn directive_note(&self) -> Option<&crate::netlist_gen::DirectiveNoteLine> {
        self.asides
            .as_ref()
            .and_then(|asides| asides.directive_note.as_ref())
    }

    /// The same failure, on the card `source` names by the file and line
    /// that wrote it.
    #[must_use]
    pub(crate) fn written_at(
        mut self,
        source: rspice_core::netlist::NetlistSourceLocation,
    ) -> Self {
        self.asides.get_or_insert_with(Box::default).source = Some(source);
        self
    }

    /// The file and line that wrote the card the failure is on, when a deck
    /// run as written names one: a file the deck includes, or the deck's
    /// own, with no path for a deck that has no file.
    pub fn source_location(&self) -> Option<&rspice_core::netlist::NetlistSourceLocation> {
        self.asides
            .as_ref()
            .and_then(|asides| asides.source.as_ref())
    }

    /// What the deck needs and RSpice lacks, when the failure refuses the deck
    /// rather than finding it wrong.
    pub fn refusal(&self) -> Option<&PreparationRefusal> {
        self.asides
            .as_ref()
            .and_then(|asides| asides.refusal.as_ref())
    }

    /// The same failure, as the refusal of a run that needs more memory
    /// than the machine has installed: `shortfall` says how much.
    pub(crate) fn short_of_memory(
        mut self,
        shortfall: crate::execution::run_memory::MemoryShortfall,
    ) -> Self {
        self.asides.get_or_insert_with(Box::default).shortfall = Some(shortfall);
        self
    }

    /// What the machine lacks, when this failure refuses a run that needs
    /// more memory than the machine has installed: what a host says the
    /// refusal from, of a design or of a deck.
    pub fn memory_shortfall(&self) -> Option<&crate::execution::run_memory::MemoryShortfall> {
        self.asides
            .as_ref()
            .and_then(|asides| asides.shortfall.as_ref())
    }

    /// The same failure, said as `message`.
    pub(crate) fn said_as(mut self, message: impl Into<String>) -> Self {
        self.message = message.into();
        self.finding_from = 0;
        self
    }

    /// The same failure, at the line the parser reported it on.
    pub fn at_line(mut self, line: Option<usize>) -> Self {
        self.line = line;
        self
    }

    /// The same failure, its [`finding`](Self::finding) the parser's own
    /// `words` its message ends with, after the line it names.
    pub(crate) fn finding_ending(mut self, words: &str) -> Self {
        if let Some(from) = self.message.len().checked_sub(words.len())
            && self.message.ends_with(words)
        {
            self.finding_from = u32::try_from(from).unwrap_or(0);
        }
        self
    }

    /// The same failure, its [`finding`](Self::finding) what the parser says
    /// is wrong: a syntax error's words, why a capability is refused, or what
    /// an expansion says of a card.
    pub(crate) fn finding_of(self, failure: &rspice_core::netlist::ParseError) -> Self {
        use rspice_core::netlist::ParseError;
        match failure {
            ParseError::Syntax { message: words, .. }
            | ParseError::UnsupportedCapability { detail: words, .. } => self.finding_ending(words),
            ParseError::AtCard(at) => self.finding_ending(&at.words()),
            _ => self,
        }
    }

    pub const fn stage(&self) -> PreparationStage {
        self.stage
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    /// The same failure, its message put through `words`, which leaves the
    /// [`finding`](Self::finding) it ends with as it is.
    pub(crate) fn reworded(mut self, words: impl FnOnce(String) -> String) -> Self {
        let finding = (self.finding_from != 0).then(|| {
            self.message
                .len()
                .saturating_sub(self.finding_from as usize)
        });
        self.message = words(std::mem::take(&mut self.message));
        self.finding_from = finding
            .and_then(|length| u32::try_from(self.message.len().checked_sub(length)?).ok())
            .unwrap_or(0);
        self
    }

    pub const fn line(&self) -> Option<usize> {
        self.line
    }

    /// What is wrong, without where: for a syntax error or a refused
    /// capability the parser's own words, which a caller that names the
    /// [`line`](Self::line) puts after it; else the whole message.
    pub fn finding(&self) -> &str {
        usize::try_from(self.finding_from)
            .ok()
            .and_then(|from| self.message.get(from..))
            .unwrap_or(&self.message)
    }

    pub fn is_aborted(&self) -> bool {
        matches!(self.interruption, Some(PreparationInterruption::Aborted))
    }

    pub fn resource_limit(&self) -> Option<&rspice_core::ResourceLimitError> {
        match &self.interruption {
            Some(PreparationInterruption::ResourceLimit(error)) => Some(error),
            _ => None,
        }
    }

    /// The limit this failure went past when a host says it in its own
    /// catalogue's words. `None` for one sized to the machine the deck runs
    /// on, which the [`message`](Self::message) already says: that the
    /// machine has not the memory for the deck.
    pub fn catalogued_limit(&self) -> Option<&rspice_core::ResourceLimitError> {
        self.resource_limit().filter(|_| !self.sized_limit)
    }

    /// The same failure past a limit sized to the machine, said as `words`.
    pub(crate) fn sized_as(mut self, words: impl Into<String>) -> Self {
        self.sized_limit = self.resource_limit().is_some();
        self.said_as(words)
    }

    pub(crate) fn check_abort(
        abort: &dyn rspice_core::abort_signal::AbortSignal,
    ) -> Result<(), Self> {
        if abort.is_aborted() {
            let mut error = Self::new(PreparationStage::SourceChecks, "Preparation aborted");
            error.interruption = Some(PreparationInterruption::Aborted);
            Err(error)
        } else {
            Ok(())
        }
    }

    pub(crate) fn from_parse(
        stage: PreparationStage,
        context: &str,
        error: rspice_core::netlist::ParseWithAbortError,
    ) -> Self {
        use rspice_core::netlist::{ParseError, ParseWithAbortError};
        match error {
            ParseWithAbortError::Aborted => {
                let mut failure = Self::new(stage, format!("{context}: {error}"));
                failure.interruption = Some(PreparationInterruption::Aborted);
                failure
            }
            ParseWithAbortError::Parse(ParseError::ResourceLimit(error)) => {
                let mut failure = Self::new(stage, format!("{context}: {error}"));
                failure.interruption = Some(PreparationInterruption::ResourceLimit(error));
                failure
            }
            // A deck the parser refuses is wrong as written: the parser's
            // words say what and where, once, with no step of the
            // preparation in front of them.
            ParseWithAbortError::Parse(error) => {
                let mut failure = Self::new(stage, error.to_string())
                    .at_line(crate::execution::parse_error_line(&error));
                if let ParseError::UnsupportedCapability {
                    origin,
                    capability,
                    instance,
                    ..
                } = &error
                {
                    failure.asides.get_or_insert_with(Box::default).refusal =
                        Some(PreparationRefusal {
                            capability,
                            instance: instance.clone(),
                        });
                    if origin.path.is_some() {
                        failure = failure.written_at(origin.clone());
                    }
                }
                if let ParseError::AtCard(at) = &error
                    && at.place.card.path.is_some()
                {
                    failure = failure.written_at(at.place.card.clone());
                }
                if let ParseError::UndefinedInstanceValue(value) = error.cause() {
                    failure
                        .asides
                        .get_or_insert_with(Box::default)
                        .instance_value = Some((**value).clone());
                }
                failure.finding_of(&error)
            }
        }
    }

    /// Keep admission failures typed when a prepared analysis performs bounded
    /// elaboration or checkpoint validation before execution authorization.
    pub(crate) fn from_simulation(
        stage: PreparationStage,
        context: &str,
        error: crate::error::SimulationError,
    ) -> Self {
        use crate::error::SimulationError;
        let mut failure = Self::new(stage, format!("{context}: {error}"));
        failure.interruption = match error {
            SimulationError::Aborted => Some(PreparationInterruption::Aborted),
            SimulationError::ResourceLimit {
                resource,
                requested,
                limit,
            } => rspice_core::ResourceKind::from_name(&resource).map(|resource| {
                PreparationInterruption::ResourceLimit(rspice_core::ResourceLimitError {
                    resource,
                    requested,
                    limit,
                })
            }),
            _ => None,
        };
        failure
    }

    pub(crate) fn check_limit(
        resource: rspice_core::ResourceKind,
        requested: usize,
        limit: usize,
    ) -> Result<(), Self> {
        if requested > limit {
            Err(Self::from_parse(
                PreparationStage::SourceChecks,
                "Prepared source exceeds its resource policy",
                rspice_core::netlist::ParseError::ResourceLimit(rspice_core::ResourceLimitError {
                    resource,
                    requested,
                    limit,
                })
                .into(),
            ))
        } else {
            Ok(())
        }
    }
}

impl std::fmt::Display for PreparationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// Run the generated design's source checks before snapshot preparation.
///
/// The check reads the whole hierarchy below `root`, which names the root's
/// own cellview: under a configuration it reads what the deck runs, and an
/// instance of the root inside itself closes its cycle there. The run is
/// refused on an Error or a Critical finding and on nothing milder; a warning
/// travels with the run rather than stopping it.
///
/// `config` is the configuration the project checks `root` under, from the
/// caller that owns the project: its rule deck and its waivers.
/// The gate does not build its own. When it did, a rule the deck demoted
/// still refused the run, and one it promoted to an error passed every run
/// path that skipped preflight.
pub fn check_generated_design(
    schematic: &impl AsRef<rspice_design::schematic::document::SchematicDocument>,
    root: &rspice_design_model::cell_view::CellViewRef,
    hierarchy: &rspice_design::hierarchy::HierarchySource<'_>,
    config: rspice_design::drc::DrcConfig,
) -> Result<rspice_design::drc::DrcResult, PreparationError> {
    let drc = rspice_design::drc::run_check_of_cellview(
        schematic,
        root,
        hierarchy,
        config,
        rspice_design::drc::CheckReach::Hierarchy,
    );
    if !drc.completed {
        return Err(PreparationError::new(
            PreparationStage::DesignChecks,
            "Schematic source checks did not complete",
        ));
    }
    if drc.has_errors() {
        // Each finding is named, as the design check words it: a run refused
        // with only a count sends the engineer to the checks to learn why,
        // and a headless run has no checks panel to go to.
        let summary = drc.summary();
        let findings = drc
            .errors()
            .iter()
            .map(|violation| violation.message.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(PreparationError::new(
            PreparationStage::DesignChecks,
            format!(
                "Fix schematic source-check errors before simulation ({} critical, {} error{}): \
                 {findings}",
                summary.critical,
                summary.errors,
                if summary.errors == 1 { "" } else { "s" }
            ),
        ));
    }
    Ok(drc)
}

mod periodic_sources;
pub(crate) use periodic_sources::validate_prepared_periodic_sources;
pub mod bias_files;
pub mod touchstone;
