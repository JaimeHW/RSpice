//! The conditions that stand against the design, in one place.
//!
//! Before this, every producer kept its findings in whatever shape suited it
//! and the Problems page assembled a view out of four of them plus the
//! session log. That is why the same finding could be current on one surface
//! and absent from another, why a refusal the reader had already dismissed
//! stood on the page forever, and why "where is this?" had a different
//! answer per producer.
//!
//! One store answers all three. A record is keyed by its canonical
//! `diagnostic_id`, says what it is about, carries the one route that repairs
//! it, and belongs to a batch whose currency is decided by a digest of the
//! inputs the batch was derived from — the same rule
//! [`super::design_checks`] already used for schematic check receipts,
//! applied to every producer. Nothing here decides how a finding is drawn;
//! that is the Problems page's business.
//!
//! Two producers are read rather than copied. The netlist editor and the code
//! editors already publish canonical collections behind an `Arc`, sized for a
//! million records, and copying those into this store every validation would
//! buy nothing and cost the editors their publication model. The listing in
//! [`listing`] reads them in place.

pub(crate) mod current;
pub mod digest_memo;
pub mod listing;
pub mod producers;
mod run_checks;
pub mod run_notices;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use sha2::{Digest, Sha256};

use rspice_vocabulary::diagnostics::{CanonicalDiagnosticMetadata, DiagnosticSeverity};

use crate::diagnostics::LogAnchor;
use crate::product::{ContentDigest, ProjectId, SimulationPlanId};
use crate::state::PreflightRemediation;
use crate::state::{CanonicalCellViewOwnerKey, CellViewRef};

pub use current::{NetlistCollection, SourceCollections, VerilogACollection};

use super::design_checks;
use super::model::{Model, SlotFacts};

const DIAGNOSTIC_INPUT_DIGEST_DOMAIN: &[u8] = b"rspice-diagnostic-inputs/v1\0";

/// How bad a finding is, on the one ladder every producer reports against.
///
/// Five rungs rather than the canonical four because the schematic checks
/// distinguish a critical failure from an error and the reader is entitled to
/// that word: `Critical` means the design cannot be simulated at all,
/// `Error` means a specific thing is wrong with it. Both are errors when the
/// counts are added up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DiagnosticLevel {
    Hint,
    Info,
    Warning,
    Error,
    Critical,
}

impl DiagnosticLevel {
    /// Every rung, worst first — the order a reader scans a severity filter
    /// in, and the order a worst-first tour visits findings in.
    pub const ALL: [Self; 5] = [
        Self::Critical,
        Self::Error,
        Self::Warning,
        Self::Info,
        Self::Hint,
    ];

    /// This rung's position in [`Self::ALL`].
    ///
    /// One mapping, because anything that keeps a count or a flag per severity
    /// indexes by it, and two copies of the order would be two orders.
    pub const fn rung(self) -> usize {
        match self {
            Self::Critical => 0,
            Self::Error => 1,
            Self::Warning => 2,
            Self::Info => 3,
            Self::Hint => 4,
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Hint => "Hint",
            Self::Info => "Info",
            Self::Warning => "Warning",
            Self::Error => "Error",
            Self::Critical => "Critical",
        }
    }

    /// Whether this rung stops the design working, which is what separates an
    /// error from an advisory in every count the product states.
    pub const fn is_error(self) -> bool {
        matches!(self, Self::Error | Self::Critical)
    }
}

impl From<DiagnosticSeverity> for DiagnosticLevel {
    fn from(severity: DiagnosticSeverity) -> Self {
        match severity {
            DiagnosticSeverity::Hint => Self::Hint,
            DiagnosticSeverity::Info => Self::Info,
            DiagnosticSeverity::Warning => Self::Warning,
            DiagnosticSeverity::Error => Self::Error,
        }
    }
}

impl From<rspice_design::drc::DrcSeverity> for DiagnosticLevel {
    fn from(severity: rspice_design::drc::DrcSeverity) -> Self {
        use rspice_design::drc::DrcSeverity;
        match severity {
            // No finding is Off: the checker publishes none of an Off rule's.
            DrcSeverity::Off | DrcSeverity::Info => Self::Info,
            DrcSeverity::Warning => Self::Warning,
            DrcSeverity::Error => Self::Error,
            DrcSeverity::Critical => Self::Critical,
        }
    }
}

/// What a finding is about: the project it belongs to, the cell view it is
/// inside where it is inside one, and the object the producer named.
///
/// The object is the producer's own words — `Component M1`, `line 42`,
/// `Corner tt` — because the producer is the only thing that knows how the
/// object is addressed in its own domain. What this type adds is the context
/// that makes those words unambiguous across a project.
///
/// The two are kept apart rather than spelled into one line, because the grid
/// prints them in two columns: the object is what the finding is about, and
/// the cell view is where that object is. Spelling them together was what made
/// every row of one view repeat its path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticSubject {
    pub(in crate::workbench) project: ProjectId,
    pub cell_view: Option<CellViewRef>,
    pub object: String,
    /// The source line the object was written on, `tb.v:40`, for a finding a
    /// run's checks stated against a call or a card rather than a drawn
    /// object. The location column prints it where no cell view is named.
    pub source_line: Option<String>,
}

impl DiagnosticSubject {
    pub fn new(project: ProjectId, object: impl Into<String>) -> Self {
        Self {
            project,
            cell_view: None,
            object: object.into(),
            source_line: None,
        }
    }

    pub fn in_cell_view(mut self, cell_view: CellViewRef) -> Self {
        self.cell_view = Some(cell_view);
        self
    }

    pub fn on_source_line(mut self, source_line: Option<String>) -> Self {
        self.source_line = source_line;
        self
    }
}

/// Where a finding is repaired.
///
/// Each variant addresses the most specific thing its producer can name — an
/// object in a drawing, a record, a line of a source, or the destination a
/// dispatch finding named for itself — rather than whichever document
/// happened to be open. A finding with no route is still a finding: the page
/// renders it inert rather than offering a jump it cannot honour.
#[derive(Debug, Clone, PartialEq)]
pub enum DiagnosticRoute {
    /// A place in the drawing, or the objects a failed run named.
    Anchor(LogAnchor),
    /// A record the netlist editor owns, opened by its canonical identity.
    NetlistDiagnostic(uuid::Uuid),
    /// A source document a code editor owns: the bundle that holds it, its
    /// logical path inside that bundle, and the one-based line and column.
    ///
    /// The bundle rather than the language, because the bundle is what names
    /// the editor: a Verilog-A bundle belongs to a cell view and is edited in
    /// the Design workspace showing that view. Carrying the language alone
    /// would leave a Verilog-A finding resolvable only while its own view
    /// already happened to be open.
    CodeDocument {
        bundle: crate::state::ProjectSourceId,
        logical_path: Arc<str>,
        line: Option<usize>,
        column: Option<usize>,
    },
    /// A place in the open deck `deck`, or in the generated netlist with
    /// none: the include it is in, by its identity there (none for the deck
    /// itself), and the one-based line and column.
    DeckPlace {
        deck: Option<crate::state::DeckId>,
        include: Option<Arc<str>>,
        line: usize,
        column: usize,
    },
    /// The destination a blocking dispatch finding named for itself.
    Repair(PreflightRemediation),
    /// A line of one run's own log, opened in the Console with the line
    /// selected.
    RunLogLine { run_sequence: u64, line: usize },
    /// One sheet of a drawing, brought forward to show what of it stands
    /// outside its drawing area. What is outside is found again when the
    /// route is followed, so an edit made since never sends the reader to an
    /// object that has moved inside.
    SheetOverflow {
        cell_view: CellViewRef,
        sheet: Option<crate::state::SheetId>,
        step: OverflowStep,
    },
    /// Every part of one kind that has no model on the sheet of the first of
    /// them, selected together so that one choice of model goes to them all.
    /// The parts are found again when the route is followed, so an edit made
    /// since never selects a part that has a model now.
    PartsNeedingModel {
        /// The design they were found in, across which the parts drawn in
        /// other views are counted.
        subject: CellViewRef,
        /// The view the first of them is drawn in, which is opened.
        cell_view: CellViewRef,
        requirement: rspice_design::schematic::component::ModelRequirement,
        /// Choose model… is opened over them once they are selected.
        choose: bool,
    },
    /// Add model file…: the project is given the model file that holds the
    /// model a finding's parts need.
    AddModelFile,
    /// Pins of a placed part, marked as meant to stay open in the view it is
    /// drawn in. The part is found again when the route is followed, so
    /// an edit made since never marks a pin on a part that has gone.
    MarkNoConnect {
        cell_view: CellViewRef,
        component_id: u64,
        pins: Vec<String>,
    },
    /// The labels named `name` in one view, each made the symbol of the
    /// supply of that name. They are found again when the route is followed.
    ConnectToSupply {
        cell_view: CellViewRef,
        name: String,
    },
    /// A symbol opened with its pins brought in step with its cell's
    /// interface, as Update pins does.
    UpdateSymbolPins { symbol: CellViewRef },
    /// One stimulus of the project's library, opened in the Stimulus Library
    /// with the field the finding is about holding the keyboard, or its name
    /// where the finding is about the whole stimulus.
    Stimulus {
        stimulus: crate::state::stimulus_library::definition::StimulusId,
        field: Option<String>,
    },
}

/// What following a sheet's overflow shows of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverflowStep {
    /// The first object outside the drawing area, selected and framed.
    ShowFirst,
    /// The review that lists every one of them.
    ReviewAll,
}

/// A verb a producer offers on its finding, in the menu of the finding's row:
/// the word printed on it, what it does as a screen reader says it, and where
/// choosing it goes.
#[derive(Debug, Clone, PartialEq)]
pub struct FindingVerb {
    pub label: String,
    pub description: String,
    pub route: DiagnosticRoute,
}

/// What a finding is about, independent of when it was found or how it is
/// worded: the producer, the rule, the document the object is in, and a
/// stable key of the object itself.
///
/// This is what a finding's canonical identity is minted from, so it is also
/// what decides whether a finding in a new pass is the same finding as one in
/// the last. An identity bound to the pass instead — its ordinal, the project
/// revision, the message — was re-minted by every re-check, and fixing one
/// finding handed its identity to the next finding of the same rule.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FindingKey {
    pub(in crate::workbench) producer: Arc<str>,
    pub code: Arc<str>,
    pub(in crate::workbench) document: Arc<str>,
    pub(in crate::workbench) object: Arc<str>,
}

impl FindingKey {
    pub fn new(
        producer: impl Into<Arc<str>>,
        code: impl Into<Arc<str>>,
        document: impl Into<Arc<str>>,
        object: impl Into<Arc<str>>,
    ) -> Self {
        Self {
            producer: producer.into(),
            code: code.into(),
            document: document.into(),
            object: object.into(),
        }
    }
}

/// The canonical metadata of every finding one pass reported, in the order it
/// reported them.
///
/// The one place a store record's identity is minted, so a surface that holds
/// the findings rather than the records — the canvas tour holds violations —
/// names them exactly as the records do by asking here. The occurrence index
/// counts only findings whose keys are identical, in the order they were
/// reported: it separates two findings about one object, and nothing else
/// about the pass can move an identity.
pub fn mint_canonical(
    keys: &[FindingKey],
    revision: u64,
    validation_id: &str,
) -> Vec<CanonicalDiagnosticMetadata> {
    let mut occurrences: HashMap<&FindingKey, usize> = HashMap::with_capacity(keys.len());
    keys.iter()
        .map(|key| {
            let occurrence = occurrences.entry(key).or_insert(0);
            let canonical = CanonicalDiagnosticMetadata::structural(
                Arc::clone(&key.producer),
                Arc::clone(&key.code),
                Arc::clone(&key.document),
                &key.object,
                *occurrence,
                revision,
                validation_id,
            );
            *occurrence += 1;
            canonical
        })
        .collect()
}

/// One condition, in the shape every consumer reads it in.
#[derive(Debug, Clone)]
pub struct DiagnosticRecord {
    pub canonical: CanonicalDiagnosticMetadata,
    /// What the finding is about, as its identity was minted from it. A
    /// republication that re-mints the current finding under a new
    /// occurrence finds it again by this.
    pub key: FindingKey,
    pub level: DiagnosticLevel,
    pub subject: DiagnosticSubject,
    pub message: String,
    /// What else the reader needs, shown on hover. Empty when the message is
    /// the whole finding.
    pub details: String,
    pub route: Option<DiagnosticRoute>,
    /// The verbs the producer names for its finding, where it names its own.
    /// The first is what following the finding does, by a click on its row or
    /// by Enter, so it is [`Self::route`] too; the rest go elsewhere, and the
    /// row's menu offers them. Empty where following says it all.
    pub verbs: Vec<FindingVerb>,
    /// What the reader may do about this finding's waiver: waive it, remove
    /// the waiver covering it, or — `None` — nothing, because it is not a
    /// design-rule finding or its rule may not be waived.
    pub waiver_action: Option<super::waivers::WaiverAction>,
    /// The cellview the object a design-rule finding is about is drawn in,
    /// which is not the checked subject for a finding stated inside an
    /// instance. A later check that states that cellview's findings takes
    /// this one over: see [`super::design_checks::RuleCoverage`]. `None` for
    /// every other producer's records.
    pub(in crate::workbench) drawn_in: Option<CanonicalCellViewOwnerKey>,
    /// The object a design-rule finding is about, as a waiver stored in
    /// [`Self::drawn_in`] names it: what tells a later pass's statement of
    /// the same finding from another finding of the rule there. `None` for
    /// every other record.
    pub(in crate::workbench) drawn_object: Option<String>,
    /// Every other object the finding involves, in the order its producer
    /// stated them: each source in a loop, each instance carrying a
    /// duplicated name. Empty where it involves only what it is about.
    pub related_places: Vec<RelatedPlace>,
    /// Whether the row's menu offers [`Self::related_places`], one row each.
    /// A finding about many objects of one kind lists none of them:
    /// its message counts them, its verbs reach them, and the canvas marks
    /// every one while the finding is current.
    pub(in crate::workbench) places_listed: bool,
    /// The line of a run's own log that states the finding, for a condition
    /// a run raised and logged. `None` where no line of a log states it.
    pub log_place: Option<RunLogPlace>,
}

/// One line of a run's own log.
///
/// A place a finding names rather than a route it is repaired by: the log is
/// what the run said, so an edit to the design moves nothing in it, and the
/// line stays where it is for as long as the run is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunLogPlace {
    pub run_sequence: u64,
    /// Its position in the run's log, from zero, which is how the Console
    /// addresses a run's lines.
    pub line: usize,
}

impl RunLogPlace {
    /// `Run 3 log · line 14`, counted from one as a reader counts.
    pub fn label(self) -> String {
        format!(
            "Run {} log \u{00b7} line {}",
            self.run_sequence,
            self.line.saturating_add(1)
        )
    }

    pub const fn route(self) -> DiagnosticRoute {
        DiagnosticRoute::RunLogLine {
            run_sequence: self.run_sequence,
            line: self.line,
        }
    }
}

/// One other object a finding involves, where it is drawn and how to get
/// there.
///
/// What it is to the finding is presentation, like the message: neither the
/// record's identity nor a waiver of it is keyed by these.
#[derive(Debug, Clone)]
pub struct RelatedPlace {
    /// What the object is called and what it is to the finding, as the
    /// reader is told it: `V1 · source in the loop`.
    pub label: String,
    /// The cellview the object is drawn in, which for a finding stated inside
    /// an instance is that instance's master, not the checked subject.
    pub cell_view: CellViewRef,
    /// Where the object is in that cellview.
    pub location: rspice_design::drc::DrcLocation,
    /// Where following it goes, where the drawing can say: the same
    /// resolution a record's own route is made by.
    pub route: Option<DiagnosticRoute>,
}

impl DiagnosticRecord {
    pub fn new(
        canonical: CanonicalDiagnosticMetadata,
        level: DiagnosticLevel,
        subject: DiagnosticSubject,
        message: impl Into<String>,
    ) -> Self {
        // A record built from metadata alone is keyed by the document it is
        // in; a structural producer states the object with `keyed`.
        let key = FindingKey::new(
            Arc::clone(&canonical.source),
            Arc::clone(&canonical.code),
            Arc::clone(&canonical.document_id),
            "",
        );
        Self {
            canonical,
            key,
            level,
            subject,
            message: message.into(),
            details: String::new(),
            route: None,
            verbs: Vec::new(),
            waiver_action: None,
            drawn_in: None,
            drawn_object: None,
            related_places: Vec::new(),
            places_listed: true,
            log_place: None,
        }
    }

    /// State the cellview the finding's object is drawn in.
    pub(in crate::workbench) fn drawn_in(mut self, cell_view: &CellViewRef) -> Self {
        self.drawn_in = Some(crate::state::canonical_cell_view_owner_key(
            &cell_view.library,
            &cell_view.cell,
            &cell_view.view,
        ));
        self
    }

    /// State the object the finding is about, as a waiver names it.
    pub(in crate::workbench) fn drawn_object(mut self, object: String) -> Self {
        self.drawn_object = Some(object);
        self
    }

    pub fn with_waiver_action(mut self, action: Option<super::waivers::WaiverAction>) -> Self {
        self.waiver_action = action;
        self
    }

    /// State the key the record's identity was minted from.
    pub fn keyed(mut self, key: FindingKey) -> Self {
        self.key = key;
        self
    }

    pub fn with_details(mut self, details: impl Into<String>) -> Self {
        self.details = details.into();
        self
    }

    pub fn with_route(mut self, route: Option<DiagnosticRoute>) -> Self {
        self.route = route;
        self
    }

    /// Name the finding's own `verbs`. The first is what following the
    /// finding does, so it becomes the record's route; the rest are offered
    /// in its row's menu.
    pub fn with_verbs(mut self, verbs: Vec<FindingVerb>) -> Self {
        self.route = verbs.first().map(|verb| verb.route.clone());
        self.verbs = verbs;
        self
    }

    /// State the other objects the finding involves.
    pub(in crate::workbench) fn with_related_places(mut self, places: Vec<RelatedPlace>) -> Self {
        self.related_places = places;
        self
    }

    /// State the other objects the finding involves for the canvas to mark,
    /// without a menu row for each.
    pub(in crate::workbench) fn with_marked_places(mut self, places: Vec<RelatedPlace>) -> Self {
        self.related_places = places;
        self.places_listed = false;
        self
    }

    /// State the line of a run's log that states the finding, where one does.
    pub fn with_log_place(mut self, place: Option<RunLogPlace>) -> Self {
        self.log_place = place;
        self
    }

    /// Whether a waiver covers this finding.
    ///
    /// A waived finding is a decision someone recorded, not a condition that
    /// went away, so it stays in the store and stays on the page — it just
    /// stops counting against the design. The decision itself rides on the
    /// canonical record's suppression, so there is exactly one place a waiver
    /// can be stated: the design-rule producers state there the waiver stored
    /// with the cellview that covers the finding.
    pub const fn waived(&self) -> bool {
        self.canonical.suppression.is_some()
    }
}

/// The owner of one currency rule. Not the producer identity a record states:
/// several producers can share a batch when they share the inputs their
/// findings were derived from, and `canonical.source` is what says which one
/// reported a given record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DiagnosticOwner {
    /// The schematic and electrical rule checks, per cell view.
    DesignRules,
    /// One symbol's pin contract against the interface its cell declares,
    /// per symbol view.
    ///
    /// Not [`Self::DesignRules`]: those findings are about a schematic's
    /// electrical rules and are keyed to a cell view that has a schematic,
    /// while these are about the pins drawn on a symbol and stand or fall
    /// with that symbol's own artwork.
    SymbolPins,
    /// Everything a run has to be true before it can be dispatched: the
    /// plan, the technology, the model bindings, the hierarchy, and the
    /// netlist the deck is generated from. The design rules it checks are
    /// published under [`Self::DesignRules`], for the configured root.
    Dispatch,
    /// One failed run, attributed to the objects the engine named.
    Run,
    /// What the project's stored rule deck could not apply as written.
    RuleDeck,
    /// The characters no typeface here can letter, wherever the project's
    /// text holds them.
    Lettering,
    /// What an imported drawing held that did not come across, per drawing
    /// the import made.
    Import,
    /// Sheet geometry, including paper overflow and visual layout checks.
    DrawingSheet,
    /// What the deck would refuse, or most likely not mean, in the project's
    /// stimuli: one finding per field of a stimulus.
    Stimuli,
}

impl DiagnosticOwner {
    /// Every owner, in the order the page lists their batches.
    ///
    /// Beside the enum, so a new owner joins it in the same change: the
    /// exhaustive [`Self::position`] makes the author give it a place, and
    /// the assertion below holds this list to one owner per place. The tests
    /// that must drive every owner walk this list rather than naming the
    /// owners they happen to know about.
    pub const ALL: [Self; 9] = [
        Self::DesignRules,
        Self::SymbolPins,
        Self::Dispatch,
        Self::Run,
        Self::RuleDeck,
        Self::Lettering,
        Self::Import,
        Self::DrawingSheet,
        Self::Stimuli,
    ];

    /// This owner's place in [`Self::ALL`].
    const fn position(self) -> usize {
        match self {
            Self::DesignRules => 0,
            Self::SymbolPins => 1,
            Self::Dispatch => 2,
            Self::Run => 3,
            Self::RuleDeck => 4,
            Self::Lettering => 5,
            Self::Import => 6,
            Self::DrawingSheet => 7,
            Self::Stimuli => 8,
        }
    }

    const fn key_prefix(self) -> &'static str {
        match self {
            Self::DesignRules => "design-rules",
            Self::SymbolPins => "symbol-pins",
            Self::Dispatch => "dispatch",
            Self::Run => "run",
            Self::RuleDeck => "rule-deck",
            Self::Lettering => "lettering",
            Self::Import => "import",
            Self::DrawingSheet => "drawing-sheet",
            Self::Stimuli => "stimuli",
        }
    }
}

// `ALL` holds every owner exactly once, at its own position.
const _: () = {
    let mut index = 0;
    while index < DiagnosticOwner::ALL.len() {
        assert!(DiagnosticOwner::ALL[index].position() == index);
        index += 1;
    }
};

/// What a batch was derived from.
///
/// One rule, one place: a batch is current while the inputs it names still
/// digest to what they digested when it was published. Adding a producer
/// means adding the inputs it reads, and the compiler then insists the digest
/// is defined for them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiagnosticInputs {
    /// Everything one cell view's checks read, exactly as the check receipt
    /// digests it.
    DesignCheck { subject: CellViewRef },
    /// One cellview's drawing as the live rules read it while it is drawn:
    /// the drawing itself and the interfaces of the masters it places.
    LiveCheck { subject: CellViewRef },
    /// One symbol view's published artwork and the interface contract its
    /// pins are compared against — exactly what the pin checks read.
    SymbolPins { subject: CellViewRef },
    /// The configured topology closure, the active simulation plan, and the
    /// preflight report the findings came from.
    Dispatch,
    /// One retained run, and the design and solver setup of the test it ran.
    Run { run_sequence: u64 },
    /// One member of a campaign that never became a run — refused when it
    /// was authorized or when it was started — and the design and solver
    /// setup of its test. There is no run to retain, so the member is named
    /// by its campaign and its place in it.
    CampaignMember {
        campaign: crate::product::SimulationCampaignId,
        member_index: u32,
        test: SimulationPlanId,
    },
    /// The project's stored rule deck: what it holds that this build did not
    /// apply as written.
    RuleDeck,
    /// Every text the project letters, and what the typefaces here are known
    /// to have.
    Lettering,
    /// One thing of the source file that did not come across into the drawing
    /// an import made, and the part or note standing for it there: the row
    /// is listed while the drawing holds that as the import left it.
    Import {
        subject: CellViewRef,
        /// Its place among what that import left out.
        row: u32,
        object: Option<u64>,
    },
    /// One sheet of a drawing, `None` for a drawing without a sheet
    /// catalog: the drawing, the format the sheet prints on and the library
    /// its symbols are drawn from, which is everything that decides what of
    /// it stands outside its drawing area.
    SheetOverflow {
        subject: CellViewRef,
        sheet: Option<crate::state::SheetId>,
    },
    /// Advisory checks on a drawing's visible sheet, separate from the
    /// electrical checks used to authorize a run.
    LayoutCheck {
        subject: CellViewRef,
        sheet: Option<crate::state::SheetId>,
    },
    /// The project's stimuli, and the rules the active test's run reads
    /// their lines by.
    Stimuli,
    /// Why the Netlist page's Generated netlist cannot be built, in Run's
    /// words, and the configured design and solver setup it was built from.
    GeneratedNetlist,
    /// Why the configured design does not resolve, stated while it is drawn.
    DesignResolution,
}

impl DiagnosticInputs {
    pub const fn owner(&self) -> DiagnosticOwner {
        match self {
            Self::DesignCheck { .. } | Self::LiveCheck { .. } => DiagnosticOwner::DesignRules,
            Self::SymbolPins { .. } => DiagnosticOwner::SymbolPins,
            // Run's reason, stated before Run is pressed, beside Run's own.
            Self::Dispatch | Self::GeneratedNetlist | Self::DesignResolution => {
                DiagnosticOwner::Dispatch
            }
            Self::Run { .. } | Self::CampaignMember { .. } => DiagnosticOwner::Run,
            Self::RuleDeck => DiagnosticOwner::RuleDeck,
            Self::Lettering => DiagnosticOwner::Lettering,
            Self::Import { .. } => DiagnosticOwner::Import,
            Self::SheetOverflow { .. } | Self::LayoutCheck { .. } => DiagnosticOwner::DrawingSheet,
            Self::Stimuli => DiagnosticOwner::Stimuli,
        }
    }

    /// What moved under a stale batch, as one clause a reader can check
    /// against the design.
    ///
    /// A whole clause, as a source editor states its own stale findings, so
    /// every stale row reads the same way wherever it came from: what the
    /// batch was derived from, and that it has changed since.
    pub(in crate::workbench) fn stale_reason(&self) -> String {
        match self {
            Self::DesignCheck { subject } => format!(
                "a cellview or binding the check of {} read has changed since this was reported",
                subject.display_path()
            ),
            Self::LiveCheck { subject } => format!(
                "the drawing of {}, or the interface of a cellview it places, has changed since \
                 this was reported",
                subject.display_path()
            ),
            Self::SymbolPins { subject } => format!(
                "the artwork of {}, or the interface contract its pins are checked against, has \
                 changed since this was reported",
                subject.display_path()
            ),
            Self::Dispatch => "the design, the test or its Check has changed since this was \
                               reported"
                .to_owned(),
            Self::Run { run_sequence } => format!(
                "the design or solver setup run {run_sequence} ran against has changed since \
                 this was reported"
            ),
            Self::CampaignMember { member_index, .. } => format!(
                "the design or solver setup campaign member {member_index} was to run against has \
                 changed since this was reported"
            ),
            Self::RuleDeck => {
                "the project's rule deck has changed since this was reported".to_owned()
            }
            Self::Lettering => "the project's text, or what the typefaces here are known to \
                                have, has changed since this was reported"
                .to_owned(),
            Self::Import { subject, .. } => format!(
                "this has been dealt with in {} since it was imported",
                subject.display_path()
            ),
            Self::SheetOverflow { subject, .. } | Self::LayoutCheck { subject, .. } => format!(
                "the drawing {}, or the format of its sheet, has changed since this was reported",
                subject.display_path()
            ),
            Self::Stimuli => "the project's stimuli, or the simulator the test writes its deck \
                              for, have changed since this was reported"
                .to_owned(),
            Self::DesignResolution => "the design has changed since this was reported".to_owned(),
            Self::GeneratedNetlist => "the design or the test the netlist is built from has \
                                       changed since this was reported"
                .to_owned(),
        }
    }

    /// Where the store files this batch.
    ///
    /// A cell view by the canonical key its receipt is filed under, so two
    /// spellings of one view are one batch rather than two listing the same
    /// findings. A run by its sequence padded to a fixed width, so the store's
    /// order is the order the runs were made in and run 10 follows run 9.
    fn key(&self) -> String {
        let owner = self.owner().key_prefix();
        match self {
            Self::DesignCheck { subject } | Self::SymbolPins { subject } => {
                let subject = crate::state::canonical_cell_view_owner_key(
                    &subject.library,
                    &subject.cell,
                    &subject.view,
                );
                format!("{owner}\u{1f}{subject}")
            }
            Self::Import { subject, row, .. } => {
                let subject = crate::state::canonical_cell_view_owner_key(
                    &subject.library,
                    &subject.cell,
                    &subject.view,
                );
                format!("{owner}\u{1f}{subject}\u{1f}{row:010}")
            }
            // Beside the explicit checks it shares an owner with, and never
            // under the same key as the one of the same cellview.
            Self::LiveCheck { subject } => {
                let subject = crate::state::canonical_cell_view_owner_key(
                    &subject.library,
                    &subject.cell,
                    &subject.view,
                );
                format!("{owner}\u{1f}live\u{1f}{subject}")
            }
            // A drawing without a catalog has the one sheet, filed apart
            // from any named one.
            Self::SheetOverflow { subject, sheet } | Self::LayoutCheck { subject, sheet } => {
                let subject = crate::state::canonical_cell_view_owner_key(
                    &subject.library,
                    &subject.cell,
                    &subject.view,
                );
                let sheet = sheet.map_or_else(String::new, |sheet| sheet.to_string());
                if matches!(self, Self::LayoutCheck { .. }) {
                    format!("{owner}\u{1f}layout\u{1f}{subject}\u{1f}{sheet}")
                } else {
                    format!("{owner}\u{1f}{subject}\u{1f}{sheet}")
                }
            }
            Self::Dispatch | Self::RuleDeck | Self::Lettering | Self::Stimuli => owner.to_owned(),
            Self::GeneratedNetlist => format!("{owner}\u{1f}generated-netlist"),
            Self::DesignResolution => format!("{owner}\u{1f}design-resolution"),
            Self::Run { run_sequence } => format!("{owner}\u{1f}{run_sequence:020}"),
            // After every run, and in the order the campaign dispatched them.
            Self::CampaignMember {
                campaign,
                member_index,
                ..
            } => format!("{owner}\u{1f}member\u{1f}{campaign}\u{1f}{member_index:010}"),
        }
    }

    /// The digest of these inputs as they stand now.
    ///
    /// `Err` is not "stale": it is "cannot be evaluated", which the reader is
    /// told in the producer's own words rather than having findings silently
    /// dropped or silently kept.
    fn digest(&self, scope: &DigestScope<'_>) -> Result<ContentDigest, String> {
        #[cfg(any(test, feature = "test-support"))]
        digest_memo::count_computed();
        let model = scope.model;
        match self {
            Self::DesignCheck { subject } => {
                super::design_checks::live_input_digest(model, subject)
            }
            Self::LiveCheck { subject } => super::design_checks::live_check_digest(model, subject),
            // The artwork and the contract, through the one accessor the
            // checks themselves read them through: a digest taken over
            // anything else would be a second notion of staleness.
            Self::SymbolPins { subject } => digest_of(&(
                model.workspace.content.project.id(),
                subject,
                model.symbol_pin_check_inputs(subject)?,
            )),
            Self::Dispatch => dispatch_digest(scope, scope.facts.preflight_report_retained),
            Self::Run { run_sequence } => {
                let run = model.simulation.retained.run_by_sequence(*run_sequence);
                let identity = (run_sequence, run.is_some());
                dispatched_setup_digest(scope, &identity, self.test(model))
            }
            // A refused member is decided as a member that ran is: against
            // the design and setup it was to solve.
            Self::CampaignMember {
                campaign,
                member_index,
                ..
            } => dispatched_setup_digest(scope, &(campaign, member_index), self.test(model)),
            Self::RuleDeck => super::rule_deck::live_input_digest(model),
            Self::Lettering => super::lettering::live_input_digest(model),
            Self::Import {
                subject, object, ..
            } => super::import_report::live_input_digest(model, subject, *object),
            Self::SheetOverflow { subject, sheet } | Self::LayoutCheck { subject, sheet } => {
                super::model::sheet_overflow_digest(model, subject, *sheet)
            }
            Self::Stimuli => stimuli_digest(model),
            // Decided as a run of the design is: against the design and the
            // setup the netlist is built from.
            Self::GeneratedNetlist => dispatched_setup_digest(scope, &"generated-netlist", None),
            Self::DesignResolution => model.design_resolution_digest(),
        }
    }

    /// The test whose run or refusal the findings are about, where they are
    /// about one: a deck's run names none.
    fn test(&self, model: &Model) -> Option<SimulationPlanId> {
        match self {
            Self::Run { run_sequence } => {
                let run = model.simulation.retained.run_by_sequence(*run_sequence)?;
                Some(run.setup.as_ref()?.test)
            }
            Self::CampaignMember { test, .. } => Some(*test),
            _ => None,
        }
    }

    /// [`Self::digest`], read from the memo while nothing it reads has moved.
    fn live_digest(&self, scope: &DigestScope<'_>) -> Result<ContentDigest, String> {
        let model = scope.model;
        let Some(key) = digest_memo::DigestKey::of(model, scope.facts, self) else {
            return self.digest(scope);
        };
        let slot = self.key();
        if let Some(remembered) = model.diagnostics.digests.get(&slot, &key) {
            return remembered;
        }
        let digest = self.digest(scope);
        model
            .diagnostics
            .digests
            .remember(slot, key, digest.clone());
        digest
    }
}

/// The dispatch inputs: the configured topology closure, the active plan, and
/// whether the report the findings came from is retained.
fn dispatch_digest(
    scope: &DigestScope<'_>,
    report_retained: bool,
) -> Result<ContentDigest, String> {
    let model = scope.model;
    let (root, revision, closure) = scope.configured_topology();
    digest_of(&(
        model.workspace.content.project.id(),
        model.workspace.content.project.revision().get(),
        root,
        revision,
        closure,
        model.active_plan_revision(),
        // The report these findings were published from. Every edit to a
        // simulation input — plan, models, technology, bindings, solver
        // options — invalidates it at its own commit boundary, and so does
        // dispatching the run it authorized. Once it is gone its findings
        // describe a pass nobody can act on, so they read stale with it.
        report_retained,
    ))
}

impl Model {
    /// The digest a pass started now publishes its findings against, taken
    /// before the engine builds its decks.
    ///
    /// The build runs off the UI thread while the reader goes on editing, so
    /// the findings it returns are about the design as it stood at the press.
    /// Decided against the live inputs instead, a finding about an edited
    /// design would read as current. The report is counted as retained, as
    /// it will be when they are published.
    pub fn dispatch_inputs_at_press(&self, facts: SlotFacts) -> Result<ContentDigest, String> {
        dispatch_digest(&DigestScope::new(self, facts), true)
    }
}

/// The design and solver setup of the test `test`, for the run or campaign
/// member of it `identity` names; the open test's where that names none.
///
/// A failure names conductors and devices; an edited design is no longer the
/// one those names were read off. The design is the one the test that ran
/// simulates — not whichever view or test the reader happens to have open,
/// which staled a failure on opening another and un-staled it on coming back
/// — and it is its content: a value edit is the commonest repair for a run
/// that would not converge, and the topology counter ignores it. The solver
/// setup is the run's other input, and the other repair. A test deleted since
/// has neither.
fn dispatched_setup_digest(
    scope: &DigestScope<'_>,
    identity: &impl serde::Serialize,
    test: Option<SimulationPlanId>,
) -> Result<ContentDigest, String> {
    let model = scope.model;
    let project = model.workspace.content.project.id();
    let Some(solved) = model.solved_test(test) else {
        return digest_of(&(project, identity, test));
    };
    let content = scope.configured_content(solved.design);
    digest_of(&(
        project,
        identity,
        model.workspace.plan_simulation_root(solved.design).key(),
        (*content).as_ref().map_err(Clone::clone)?,
        solved.plan,
        solved.options_block(),
        solved.temperature_celsius.to_bits(),
        model.model_library_manager.design_inspection_catalog_key(),
    ))
}

/// The configured root, its revision, and the topology version of every cell
/// view it instantiates.
type ConfiguredTopology = (String, u64, Vec<(String, u64)>);

/// The content digest of every cell view the configured design is made of,
/// or why it cannot be read.
type ConfiguredContent = Result<Vec<(String, ContentDigest)>, String>;

/// The live state digests are taken against, for one reading of the store.
///
/// Each reading of the configured design walks the configured hierarchy, and
/// every run batch reads its design's content — a campaign stands one batch
/// per member — so each design is read once per scope and shared, never
/// across scopes: a scope lives for one reading of the store and sees one
/// state: the model, and the facts of the features' state it reads.
struct DigestScope<'a> {
    model: &'a Model,
    facts: SlotFacts,
    topology: std::cell::OnceCell<ConfiguredTopology>,
    content: std::cell::RefCell<Vec<(DesignRun, Arc<ConfiguredContent>)>>,
}

/// The design a test runs: its cell, and what that elaborates under.
type DesignRun = (
    Option<CellViewRef>,
    rspice_simulation_contract::design_configuration::DesignConfiguration,
);

impl<'a> DigestScope<'a> {
    fn new(model: &'a Model, facts: SlotFacts) -> Self {
        Self {
            model,
            facts,
            topology: std::cell::OnceCell::new(),
            content: std::cell::RefCell::default(),
        }
    }

    fn configured_topology(&self) -> &ConfiguredTopology {
        self.topology
            .get_or_init(|| self.model.configured_topology_revision())
    }

    fn configured_content(
        &self,
        design: rspice_simulation_contract::design_configuration::PlanDesign<'_>,
    ) -> Arc<ConfiguredContent> {
        let mut read = self.content.borrow_mut();
        if let Some((_, content)) = read.iter().find(|((cell, configuration), _)| {
            cell.as_ref() == design.cell && *configuration == design.configuration
        }) {
            return Arc::clone(content);
        }
        let content = Arc::new(self.model.configured_design_content(design));
        let design = (design.cell.cloned(), design.configuration);
        read.push((design, Arc::clone(&content)));
        content
    }
}

/// The digest of what the stimulus findings read: every stimulus as its line
/// is written from it, a stored table by its fingerprint rather than its
/// bytes, and the rules the active test's run reads the lines by.
///
/// Over the records rather than over their stored form: a table of a million
/// samples would otherwise be encoded again on every frame the batch is
/// asked whether it stands.
fn stimuli_digest(model: &Model) -> Result<ContentDigest, String> {
    let stimuli = model
        .workspace
        .content
        .stimulus_library
        .definitions()
        .iter()
        .map(|stimulus| {
            (
                stimulus.id().to_string(),
                stimulus.name(),
                format!("{:?}", stimulus.component_type()),
                &stimulus.value,
                &stimulus.params,
                stimulus
                    .data_file
                    .as_ref()
                    .map(|file| (file.reference(), file.fingerprint().to_string())),
            )
        })
        .collect::<Vec<_>>();
    let options = &model.sim_setup.options;
    digest_of(&(
        model.workspace.content.project.id(),
        stimuli,
        format!("{:?}", options.compatibility),
        format!("{:?}", options.source_simulator),
    ))
}

pub(super) fn digest_of(material: &impl serde::Serialize) -> Result<ContentDigest, String> {
    let encoded = serde_json::to_vec(material)
        .map_err(|error| format!("could not encode diagnostic inputs: {error}"))?;
    let mut digest = Sha256::new();
    digest.update(DIAGNOSTIC_INPUT_DIGEST_DOMAIN);
    digest.update(encoded);
    Ok(ContentDigest::from_bytes(digest.finalize().into()))
}

/// Everything one producer published in one pass, with the digest that decides
/// whether it still describes the design in front of the reader.
#[derive(Debug, Clone)]
pub struct DiagnosticBatch {
    pub inputs: DiagnosticInputs,
    pub input_digest: ContentDigest,
    pub records: Vec<DiagnosticRecord>,
    /// What the records say about themselves, folded once when the batch is
    /// published: see [`fingerprint`].
    pub fingerprint: u64,
}

/// A hash of everything a listed row reads off its record — identity,
/// severity, waiver, subject, place and message — so a reader that arranges
/// the rows can tell a batch republished unchanged from one that says
/// something new without walking either.
fn fingerprint(records: &[DiagnosticRecord]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for record in records {
        (
            record.canonical.diagnostic_id,
            record.level.rung(),
            record.waived(),
            &record.subject.object,
            record.subject.cell_view.as_ref().map(CellViewRef::key),
            &record.message,
        )
            .hash(&mut hasher);
    }
    hasher.finish()
}

/// Where a published batch stands against the live design.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchStanding {
    Current,
    /// The inputs moved under it. Its findings usually still point at
    /// something real, so they are kept and said to be stale.
    Stale,
    /// The inputs cannot be read at all, in the producer's own words.
    Unavailable(String),
}

impl BatchStanding {
    pub const fn is_current(&self) -> bool {
        matches!(self, Self::Current)
    }
}

/// The canonical diagnostic store.
///
/// Runtime-only, and deliberately so: a finding is evidence about a live
/// design, and evidence that outlives the session that produced it is a claim
/// nobody checked.
#[derive(Debug, Clone, Default)]
pub struct DiagnosticStore {
    batches: BTreeMap<String, DiagnosticBatch>,
    /// Which batch owns each record, keyed by canonical `diagnostic_id`.
    ///
    /// This is what makes the identity mean something: a producer that mints
    /// the same identity for two conditions is refused rather than quietly
    /// shadowing one with the other, which is the same rule the netlist and
    /// code collections already hold themselves to.
    owners: BTreeMap<uuid::Uuid, String>,
    /// A route a consumer asked to follow and the frame loop has not applied.
    ///
    /// The page that asks holds `&mut AppState`; applying a route runs
    /// commands, which is the application root's business. Recording the
    /// request keeps the page from reaching up for the dispatcher.
    pending_route: Option<DiagnosticRoute>,
    /// The one finding every surface treats as current, by canonical identity.
    ///
    /// The Problems grid's current row and the canvas finding tour are the
    /// same selection. They used to be two: the page had no selection at all
    /// and the tour kept an index into a list it sorted for itself, so
    /// "finding 3 of 7" named a different condition from the row a reader was
    /// looking at, and nothing could carry a selection from one surface to the
    /// other.
    ///
    /// An identity rather than an index, because every ordering here is a
    /// presentation choice: the grid sorts, filters and groups, the tour walks
    /// worst-severity-first, and an index means something different in each.
    /// A finding that leaves the store stops being current because nothing
    /// resolves it any more, which is what the index could not do when a
    /// batch was republished under it.
    current: Option<uuid::Uuid>,
    /// What the current finding is about, captured while a record of it was
    /// in reach.
    ///
    /// Identities are structural, so a re-check names an unchanged finding
    /// exactly as before and this is not consulted. It is what carries the
    /// selection across the republications that do re-mint: an occurrence
    /// index that moved because an identical finding before it was fixed,
    /// and a run outcome superseded by the next run's outcome for the same
    /// analysis.
    current_key: Option<FindingKey>,
    /// Where the current finding was last seen among the source editors'
    /// findings, when it is one of theirs.
    source_anchor: Option<current::SourceAnchor>,
    /// A current finding a search of the source editors' findings could
    /// neither resolve nor re-anchor, and the collections it searched. The
    /// search is not repeated until one of them changes.
    unresolved: Option<(uuid::Uuid, current::SourceFingerprint)>,
    /// The digest each retained run's outcome is decided against, taken when
    /// the run was dispatched. A batch is opened only once the run fails
    /// something, so a run that fails nothing costs the list nothing.
    run_baselines: BTreeMap<u64, ContentDigest>,
    /// What each retained run's analyses raised and went on past, in the
    /// order they reported it: the facts its notice records are rebuilt from
    /// as each further analysis reports, so one condition stays one record.
    run_notices: BTreeMap<u64, run_notices::RunNoticeFacts>,
    /// Moves on every publication and withdrawal, so a memo taken over the
    /// store's batches can tell it is describing a different store.
    generation: u64,
    /// What the current rendering pass decided about the list.
    pass_memo: PassMemoCell,
    /// The current finding's other objects, as of one generation: what the
    /// canvas marks on every frame without looking the finding up again.
    places_memo: PlacesMemoCell,
    /// Each batch's live digest, by the key of what it read.
    digests: digest_memo::DigestMemo,
}

/// The other objects the current finding involves, with what marking them
/// needs: how bad the finding is, and the batch whose standing says whether
/// they still describe the design.
#[derive(Debug)]
pub(in crate::workbench) struct CurrentPlaces {
    /// The key the store files the finding's batch under.
    batch: String,
    pub(in crate::workbench) level: DiagnosticLevel,
    pub(in crate::workbench) places: Vec<RelatedPlace>,
}

/// The current finding's places, by the finding and the store generation they
/// were read at. Behind a lock for the reason [`PassMemoCell`] is, and empty
/// in a clone for the same reason.
#[derive(Default)]
struct PlacesMemoCell(std::sync::Mutex<Option<PlacesMemo>>);

/// One reading: the finding, the generation, and what it involves, `None`
/// where it involves nothing else or the store does not hold it.
type PlacesMemo = (uuid::Uuid, u64, Option<Arc<CurrentPlaces>>);

impl Clone for PlacesMemoCell {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for PlacesMemoCell {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PlacesMemoCell")
    }
}

/// The list's standings and counts for one rendering pass.
///
/// Behind a lock because every surface that reads the list holds the session
/// immutably while it draws. A clone starts empty: a memo describes the store
/// it was taken from, not a copy of it.
#[derive(Default)]
struct PassMemoCell(std::sync::Mutex<Option<listing::PassMemo>>);

impl Clone for PassMemoCell {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for PassMemoCell {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PassMemoCell")
    }
}

impl DiagnosticStore {
    pub fn batches(&self) -> impl Iterator<Item = &DiagnosticBatch> + Clone + '_ {
        self.batches.values()
    }

    /// The batch published for `inputs`, found the way the store files it.
    pub fn batch(&self, inputs: &DiagnosticInputs) -> Option<&DiagnosticBatch> {
        self.batches.get(&inputs.key())
    }

    /// Moves on every publication and withdrawal.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// The memo the given pass took over this generation of the store, if
    /// one was taken.
    fn pass_memo(&self, pass: u64, generation: u64) -> Option<listing::PassMemo> {
        let memo = self
            .pass_memo
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        memo.as_ref()
            .filter(|memo| memo.pass == pass && memo.generation == generation)
            .cloned()
    }

    /// Drop the pass memo. A test that draws the same session in a second
    /// egui context counts passes from zero again, and would otherwise read
    /// the first context's memo for a pass of the same number.
    #[cfg(any(test, feature = "test-support"))]
    pub fn forget_pass(&self) {
        *self
            .pass_memo
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    fn remember_pass(&self, memo: listing::PassMemo) {
        *self
            .pass_memo
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(memo);
    }

    /// What the store holds for one run's failures, as (subject, message),
    /// for the controller's tests: the controller sits below the shell and
    /// cannot name a batch.
    #[cfg(any(test, feature = "test-support"))]
    pub fn published_run_failures(&self, run_sequence: u64) -> Vec<(String, String)> {
        self.batches
            .values()
            .filter(|batch| batch.inputs == DiagnosticInputs::Run { run_sequence })
            .flat_map(|batch| batch.records.iter())
            .map(|record| (record.subject.object.clone(), record.message.clone()))
            .collect()
    }

    /// Every record the store holds for one run, in the batch's order, for
    /// the controller's tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn published_run_records(&self, run_sequence: u64) -> Vec<&DiagnosticRecord> {
        self.batches
            .values()
            .filter(|batch| batch.inputs == DiagnosticInputs::Run { run_sequence })
            .flat_map(|batch| batch.records.iter())
            .collect()
    }

    /// The campaign members the store holds as refused, as (the place each
    /// stands in, subject, message), for the controller's tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn published_member_refusals(&self) -> Vec<(String, String, String)> {
        self.batches
            .values()
            .filter(|batch| matches!(batch.inputs, DiagnosticInputs::CampaignMember { .. }))
            .flat_map(|batch| batch.records.iter())
            .map(|record| {
                (
                    record.key.document.to_string(),
                    record.subject.object.clone(),
                    record.message.clone(),
                )
            })
            .collect()
    }

    pub fn request_route(&mut self, route: DiagnosticRoute) {
        self.pending_route = Some(route);
    }

    pub fn take_pending_route(&mut self) -> Option<DiagnosticRoute> {
        self.pending_route.take()
    }

    /// The finding the grid and the canvas tour are both standing on.
    ///
    /// Reachable from the whole crate because the canvas is: the finding tour
    /// lives with the drawing it moves, outside the shell, and the point of
    /// one selection is that both ends of it can read it.
    pub const fn current_finding(&self) -> Option<uuid::Uuid> {
        self.current
    }

    /// Stand on a finding, by the identity its producer minted for it.
    ///
    /// Accepting an identity the store does not hold is deliberate: the
    /// netlist and code editors own their own collections and the store never
    /// sees those records, so a selection in one of them would be refused by
    /// any check made here. What makes a selection meaningful is that
    /// something resolves it, which every reader of it does by looking the
    /// identity up in the list it is drawing.
    pub fn set_current_finding(&mut self, finding: Option<uuid::Uuid>) {
        if finding == self.current {
            return;
        }
        self.current = finding;
        self.current_key = finding
            .and_then(|id| self.record(id))
            .map(|record| record.key.clone());
        self.source_anchor = None;
        self.unresolved = None;
    }

    /// The other objects the current finding involves, where it involves any.
    ///
    /// Read off its record once per finding and generation, and remembered:
    /// the canvas asks on every frame, and a frame must cost the current
    /// finding's objects, not a search of the batch that holds it.
    pub(in crate::workbench) fn current_places(&self) -> Option<Arc<CurrentPlaces>> {
        let current = self.current?;
        let mut memo = self
            .places_memo
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((finding, generation, places)) = memo.as_ref()
            && *finding == current
            && *generation == self.generation
        {
            return places.clone();
        }
        let places = self.owners.get(&current).and_then(|batch| {
            let record = self
                .record(current)
                .filter(|record| !record.related_places.is_empty())?;
            Some(Arc::new(CurrentPlaces {
                batch: batch.clone(),
                level: record.level,
                places: record.related_places.clone(),
            }))
        });
        *memo = Some((current, self.generation, places.clone()));
        places
    }

    /// The batch the current finding's places were read from.
    pub(in crate::workbench) fn batch_of(
        &self,
        places: &CurrentPlaces,
    ) -> Option<&DiagnosticBatch> {
        self.batches.get(&places.batch)
    }

    /// The record a held identity names, where this store holds it.
    fn record(&self, id: uuid::Uuid) -> Option<&DiagnosticRecord> {
        let batch = self.batches.get(self.owners.get(&id)?)?;
        batch
            .records
            .iter()
            .find(|record| record.canonical.diagnostic_id == id)
    }

    /// Remember what the current finding is about while a record of it is
    /// still held, before a republication or a withdrawal takes it away.
    fn capture_current_key(&mut self) {
        if let Some(record) = self.current.and_then(|id| self.record(id)) {
            self.current_key = Some(record.key.clone());
        }
    }

    /// Stand on the same finding again after a republication re-minted it.
    ///
    /// Only when the held identity no longer resolves: a finding still in
    /// the store is still the current one, whatever else moved.
    fn reanchor_current(&mut self) {
        let (Some(current), Some(key)) = (self.current, self.current_key.as_ref()) else {
            return;
        };
        if self.owners.contains_key(&current) {
            return;
        }
        let found = self
            .batches
            .values()
            .flat_map(|batch| batch.records.iter())
            .find(|record| record.key == *key)
            .map(|record| record.canonical.diagnostic_id);
        if found.is_some() {
            self.current = found;
        }
    }

    pub fn clear(&mut self) {
        self.batches.clear();
        self.owners.clear();
        self.pending_route = None;
        self.current = None;
        self.current_key = None;
        self.source_anchor = None;
        self.unresolved = None;
        self.run_baselines.clear();
        self.run_notices.clear();
        self.digests.clear();
        self.generation = self.generation.wrapping_add(1);
    }

    /// Replace a batch, and with it every identity the old one held.
    ///
    /// An empty batch is still evidence: it is what says the checks ran and
    /// found nothing, which the page states differently from "nobody has
    /// looked".
    ///
    /// With a `coverage`, the batch takes over every finding an earlier
    /// design-rule batch states under it: those records leave the earlier
    /// batch, so the finding is listed once, by the newest check that looked
    /// at it, and the identity they shared with this batch's own record of
    /// the same finding is this batch's.
    fn insert(
        &mut self,
        digest: ContentDigest,
        inputs: DiagnosticInputs,
        records: Vec<DiagnosticRecord>,
        coverage: Option<&design_checks::RuleCoverage>,
    ) -> Result<(), String> {
        self.capture_current_key();
        let key = inputs.key();
        let superseded: std::collections::HashSet<uuid::Uuid> =
            coverage.map_or_else(Default::default, |coverage| {
                self.batches
                    .iter()
                    .filter(|(other, batch)| {
                        **other != key && batch.inputs.owner() == DiagnosticOwner::DesignRules
                    })
                    .flat_map(|(_, batch)| batch.records.iter())
                    .filter(|record| coverage.covers(record))
                    .map(|record| record.canonical.diagnostic_id)
                    .collect()
            });
        // Decided before anything moves, so a refused publication leaves the
        // store exactly as it found it. An identity already claimed is
        // either another batch's or one this batch minted twice; one held by
        // the batch this replaces, or by a record this batch supersedes, is
        // free.
        let mut claimed = std::collections::HashSet::with_capacity(records.len());
        for record in &records {
            let id = record.canonical.diagnostic_id;
            let held_elsewhere = self
                .owners
                .get(&id)
                .is_some_and(|owner| *owner != key && !superseded.contains(&id));
            if held_elsewhere || !claimed.insert(id) {
                return Err(format!(
                    "Diagnostic collection contains duplicate diagnostic ID {id}."
                ));
            }
        }
        if !superseded.is_empty() {
            for (other, batch) in &mut self.batches {
                if *other == key {
                    continue;
                }
                let before = batch.records.len();
                batch
                    .records
                    .retain(|record| !superseded.contains(&record.canonical.diagnostic_id));
                if batch.records.len() != before {
                    batch.fingerprint = fingerprint(&batch.records);
                }
            }
            for id in &superseded {
                self.owners.remove(id);
            }
        }
        if let Some(replaced) = self.batches.remove(&key) {
            for record in &replaced.records {
                self.owners.remove(&record.canonical.diagnostic_id);
            }
        }
        for id in claimed {
            self.owners.insert(id, key.clone());
        }
        self.batches.insert(
            key,
            DiagnosticBatch {
                inputs,
                input_digest: digest,
                fingerprint: fingerprint(&records),
                records,
            },
        );
        self.generation = self.generation.wrapping_add(1);
        self.reanchor_current();
        Ok(())
    }

    fn remove(&mut self, inputs: &DiagnosticInputs) {
        self.capture_current_key();
        if let Some(removed) = self.batches.remove(&inputs.key()) {
            self.generation = self.generation.wrapping_add(1);
            for record in &removed.records {
                self.owners.remove(&record.canonical.diagnostic_id);
            }
        }
    }
}

impl Model {
    /// Publish everything one producer found in one pass.
    ///
    /// The digest is taken here, from the live state, which is what makes the
    /// currency rule one rule: a producer cannot publish evidence and declare
    /// it current against inputs it never read.
    pub fn publish_diagnostics(
        &mut self,
        inputs: DiagnosticInputs,
        records: Vec<DiagnosticRecord>,
        facts: SlotFacts,
    ) -> Result<(), String> {
        let digest = inputs.live_digest(&DigestScope::new(self, facts))?;
        self.diagnostics.insert(digest, inputs, records, None)
    }

    /// Publish a design-rule pass that takes over every finding an earlier
    /// pass states under `coverage`.
    pub(in crate::workbench) fn publish_superseding(
        &mut self,
        inputs: DiagnosticInputs,
        records: Vec<DiagnosticRecord>,
        coverage: &design_checks::RuleCoverage,
        facts: SlotFacts,
    ) -> Result<(), String> {
        let digest = inputs.live_digest(&DigestScope::new(self, facts))?;
        self.diagnostics
            .insert(digest, inputs, records, Some(coverage))
    }

    /// Withdraw a batch, for a producer whose evidence no longer exists at
    /// all — a closed project, a retired run, a cell view that was deleted.
    pub fn withdraw_diagnostics(&mut self, inputs: &DiagnosticInputs) {
        self.diagnostics.remove(inputs);
    }

    /// Withdraw the run outcomes a newly dispatched run supersedes.
    ///
    /// A run is a new measurement of the design as it now stands, so the
    /// failures an earlier run reported stop standing the moment the next one
    /// is dispatched — the way a simulator's run log starts over. Waiting for
    /// the new run to finish instead would leave the earlier failure current
    /// beside the new run's own failure of the same analysis, and both cannot
    /// stand: they are one condition with one identity. A run that is
    /// cancelled before it reports anything does not bring the earlier
    /// failure back; that failure is still in the Console and in the earlier
    /// run's own record.
    ///
    /// Members of one campaign do not supersede each other. They are
    /// dispatched one after another, but each measures its own configuration,
    /// and a campaign's outcome is all of them — the members that were
    /// refused before they became runs included.
    pub fn supersede_run_diagnostics(&mut self, dispatched: u64) {
        let campaign = self.run_campaign(dispatched);
        self.supersede_run_outcomes(Some(dispatched), campaign);
    }

    /// Withdraw what the runs of a deck reported: a deck pressed since was
    /// refused, and why is the newer answer. The design tells nothing of how
    /// a deck reads now, so nothing else would age them. What a run of the
    /// drawing reported stands or falls with the design it ran, and stays.
    pub fn supersede_deck_run_diagnostics(&mut self) {
        let superseded: Vec<DiagnosticInputs> = self
            .diagnostics
            .batches()
            .map(|batch| &batch.inputs)
            .filter(|inputs| {
                let DiagnosticInputs::Run { run_sequence } = inputs else {
                    return false;
                };
                self.simulation
                    .retained
                    .run_by_sequence(*run_sequence)
                    .and_then(|run| run.facts.as_ref())
                    .is_some_and(|facts| !facts.deck.is_empty())
            })
            .cloned()
            .collect();
        for inputs in &superseded {
            self.withdraw_diagnostics(inputs);
        }
    }

    /// Whether the outcome of the run `run_sequence` still stands: no run has
    /// been dispatched since, but for other members of its own campaign. What
    /// is learned of an older run later is no finding, for the newer run may
    /// have found the same.
    #[must_use]
    pub fn run_outcome_stands(&self, run_sequence: u64) -> bool {
        let newest = self.simulation.retained.runs.iter().map(|run| run.id).max();
        newest.is_some_and(|newest| {
            newest == run_sequence
                || self
                    .run_campaign(newest)
                    .is_some_and(|campaign| self.run_campaign(run_sequence) == Some(campaign))
        })
    }

    /// Withdraw every run outcome except the dispatched run's own and, inside
    /// a campaign, the outcomes of that campaign's other members.
    ///
    /// A campaign member refused before it became a run is an attempt to
    /// measure the design all the same, so it supersedes what earlier runs
    /// reported exactly as a dispatched member does — and a campaign whose
    /// every member is refused still replaces the last campaign's refusals
    /// rather than standing beside them under the same identities.
    fn supersede_run_outcomes(
        &mut self,
        dispatched: Option<u64>,
        campaign: Option<crate::product::SimulationCampaignId>,
    ) {
        let superseded: Vec<DiagnosticInputs> = self
            .diagnostics
            .batches()
            .filter(|batch| match batch.inputs {
                DiagnosticInputs::Run { run_sequence } => {
                    Some(run_sequence) != dispatched
                        && (campaign.is_none() || self.run_campaign(run_sequence) != campaign)
                }
                DiagnosticInputs::CampaignMember {
                    campaign: member_campaign,
                    ..
                } => campaign != Some(member_campaign),
                DiagnosticInputs::DesignCheck { .. }
                | DiagnosticInputs::LiveCheck { .. }
                | DiagnosticInputs::SymbolPins { .. }
                | DiagnosticInputs::Dispatch
                | DiagnosticInputs::RuleDeck
                | DiagnosticInputs::Lettering
                | DiagnosticInputs::Import { .. }
                | DiagnosticInputs::SheetOverflow { .. }
                | DiagnosticInputs::LayoutCheck { .. }
                | DiagnosticInputs::Stimuli
                | DiagnosticInputs::GeneratedNetlist
                | DiagnosticInputs::DesignResolution => false,
            })
            .map(|batch| batch.inputs.clone())
            .collect();
        for inputs in &superseded {
            self.withdraw_diagnostics(inputs);
        }
        self.withdraw_retired_run_diagnostics();
    }

    /// Withdraw the outcomes of every run this session no longer retains.
    ///
    /// A pruned, deleted or cleared run has no outcome left to state: its
    /// dataset is gone and its failure cannot be opened. Removing a run is
    /// spread over the simulation state, so this is asked at the frame
    /// boundary as well as wherever the shell itself retires a run. A refused
    /// campaign member never had a run to retire; it stands until a later
    /// measurement supersedes it.
    pub fn withdraw_retired_run_diagnostics(&mut self) {
        let retired: Vec<DiagnosticInputs> = self
            .diagnostics
            .batches()
            .filter(|batch| match batch.inputs {
                DiagnosticInputs::Run { run_sequence } => self
                    .simulation
                    .retained
                    .runs
                    .iter()
                    .all(|run| run.id != run_sequence),
                DiagnosticInputs::DesignCheck { .. }
                | DiagnosticInputs::LiveCheck { .. }
                | DiagnosticInputs::SymbolPins { .. }
                | DiagnosticInputs::Dispatch
                | DiagnosticInputs::CampaignMember { .. }
                | DiagnosticInputs::RuleDeck
                | DiagnosticInputs::Lettering
                | DiagnosticInputs::Import { .. }
                | DiagnosticInputs::SheetOverflow { .. }
                | DiagnosticInputs::LayoutCheck { .. }
                | DiagnosticInputs::Stimuli
                | DiagnosticInputs::GeneratedNetlist
                | DiagnosticInputs::DesignResolution => false,
            })
            .map(|batch| batch.inputs.clone())
            .collect();
        for inputs in &retired {
            self.withdraw_diagnostics(inputs);
        }
    }

    /// The campaign a retained run belongs to, if it belongs to one.
    fn run_campaign(&self, run_sequence: u64) -> Option<crate::product::SimulationCampaignId> {
        self.simulation
            .retained
            .run_by_sequence(run_sequence)
            .and_then(|run| run.campaign_membership())
            .map(|membership| membership.campaign_id())
    }

    /// Where one published batch stands against the live design.
    pub fn diagnostic_batch_standing(
        &self,
        batch: &DiagnosticBatch,
        facts: SlotFacts,
    ) -> BatchStanding {
        batch_standing(batch, &DigestScope::new(self, facts))
    }

    /// The live digest of `inputs`, as the store decides currency by.
    pub(in crate::workbench) fn diagnostic_live_digest(
        &self,
        inputs: &DiagnosticInputs,
        facts: SlotFacts,
    ) -> Result<ContentDigest, String> {
        inputs.live_digest(&DigestScope::new(self, facts))
    }

    /// What the live digest of `inputs` is taken from here, kept beside a
    /// digest taken on a copy of this model: see
    /// [`Self::adopt_diagnostic_digest`].
    pub(in crate::workbench) fn diagnostic_digest_stamp(
        &self,
        inputs: &DiagnosticInputs,
        facts: SlotFacts,
    ) -> DigestStamp {
        DigestStamp(digest_memo::DigestKey::of(self, facts, inputs))
    }

    /// Whether `digest`, taken under `stamp` on this model or on a copy of
    /// it, is the live digest of `inputs` here now. When it is, it is
    /// remembered as theirs, so the store does not take it again. Inputs
    /// whose key cannot be stated are digested again to tell.
    pub(in crate::workbench) fn adopt_diagnostic_digest(
        &self,
        inputs: &DiagnosticInputs,
        facts: SlotFacts,
        stamp: &DigestStamp,
        digest: ContentDigest,
    ) -> bool {
        match (&stamp.0, digest_memo::DigestKey::of(self, facts, inputs)) {
            (Some(taken), Some(now)) => {
                let stands = *taken == now;
                if stands {
                    self.diagnostics
                        .digests
                        .remember(inputs.key(), now, Ok(digest));
                }
                stands
            }
            _ => self
                .diagnostic_live_digest(inputs, facts)
                .is_ok_and(|now| now == digest),
        }
    }
}

/// What a live digest was taken from: the key of everything it read, or
/// none where that cannot be stated cheaply. A digest taken on a copy of the
/// model is the model's own while its stamp is the model's.
#[derive(Debug, Clone)]
pub struct DigestStamp(Option<digest_memo::DigestKey>);

/// Where one published batch stands, digested within one scope.
fn batch_standing(batch: &DiagnosticBatch, scope: &DigestScope<'_>) -> BatchStanding {
    match batch.inputs.live_digest(scope) {
        Ok(digest) if digest == batch.input_digest => BatchStanding::Current,
        Ok(_) => BatchStanding::Stale,
        Err(reason) => BatchStanding::Unavailable(reason),
    }
}
