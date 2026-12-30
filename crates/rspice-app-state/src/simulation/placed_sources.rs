//! Every excitation placed in the design, and what reads each one.
//!
//! Two questions are answered together here, which excitations are placed and
//! what reads each, because either alone is a dead end: a list of sources with
//! no way to tell which are actually driving anything, or a plan whose source
//! fields name strings that may not correspond to a placed instance at all.
//!
//! The consumer side has exactly one walk of the plan, [`attribute_plan`], and
//! the two match-arm sets it is handed — [`consumers_for`] for sources,
//! [`port_consumers_for`] for RF ports — are private. Both surfaces that show
//! these lists — the Simulation Studio page and the Design navigator —
//! render the rows this module returns; neither re-derives a reference, so
//! neither can disagree with the other about what an analysis is reading.
//!
//! A consumer comes in one of two shapes, and the difference is what a reader
//! needs in order to decide whether a row is a finding:
//!
//! - **Named.** The analysis's own draft holds this instance's reference: a DC
//!   sweep variable, a noise input, a PSS tone, an envelope modulation source.
//!   Rename the instance and the binding breaks.
//! - **Whole-design.** The analysis reads every placed source and names none of
//!   them. Every analysis solves an operating point — on its own, as the DC
//!   start of a periodic or transient solve, or inside the analysis it
//!   repeats — and an operating point reads every source's DC value
//!   (`rspice-core/src/engine/source_values.rs`, whose `extract_dc_value`
//!   match over `SourceSpec` is total). A transient — and every analysis built
//!   on one — goes on to re-evaluate every source at every accepted timestep
//!   (`VoltageSources::update_transient_rhs`,
//!   `rspice-core/src/circuit/storage/sources.rs:845-867`;
//!   `CurrentSources::update_transient_rhs`, same file `:2280-2305`). An `.ac`
//!   card sweeps whatever carries an AC magnitude, so a source with one is read
//!   as the excitation rather than for its bias. So every enabled analysis
//!   reads every source, and a source is unread only when no analysis runs.
//!
//! `.four` is not a third shape. The Fourier analysis runs a transient and
//! decomposes one output of it (rspice-simulation's transient bridge hands
//! that signal to `engine_services::run_fourier_from_signal_with_abort`), so
//! it reads every source and names none; the one fundamental-to-source
//! binding in the product is harmonic balance, which is listed as a named
//! consumer.
//!
//! Matching is case-insensitive against [`Component::spice_instance_name`],
//! which is the spelling the deck carries and therefore the spelling a plan's
//! source field was picked from.
//!
//! RF ports are derived beside the sources rather than among them, by
//! [`placed_rf_ports`]. A port is not a waveform: it is a Z0 termination an
//! S-parameter run indexes by port number, and only a port carrying a drive
//! spec is a generator behind that impedance. Counting one as a source would
//! make the number of placed excitations wrong, but leaving it out of this
//! module altogether would let an S-parameter testbench, whose every excitation
//! is a placed port, report that the design places nothing at all. So a port
//! gets the same two answers a source gets, off the same walk of the plan, in a
//! list of its own.
//!
//! Each list is answered from two different questions, and the difference is
//! which design is being asked about.
//!
//! - **One buffer.** [`sheet_excitations`] and [`placed_rf_ports`] read the
//!   schematic handed to them: the sheet in front of the reader, live, with
//!   uncommitted edits included. That is what the Design navigator lists
//!   first, because its first duty is the drawing on screen; the model keeps
//!   what it read of it between frames.
//! - **The whole design.** [`design_excitations`] reads the frozen [`DesignProjection`]: every occurrence the execution plan binds,
//!   each master's own placed excitations tagged with the occurrence path the
//!   run reaches them through. A source drawn inside a child master is driven
//!   by the run and is listed only here, so the studio page whose one job is
//!   to say what drives the circuit reads this list.
//!
//! Multiplicity is per occurrence rather than per drawing, because that is
//! what the run has. A run flattens the hierarchy, so one source drawn in a
//! master two instances reach is two cards in the deck: `XA.V1` and `XB.V1`
//! sit across different nodes, bias different devices, and are separately
//! selectable. Listing the drawing once would state a number no run ever has,
//! and would leave the reader no row to click through to the second instance.

use rspice_design::schematic::document::SchematicDocument;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use crate::simulation::plan::{AnalysisDraft, SimulationPlan};
use crate::state::stimulus_library::definition::{StimulusFamily, StimulusId};
use crate::state::stimulus_library::follow::Drive;
use crate::state::workspace::DesignProjection;
use crate::state::{
    CellViewRef, Component, ComponentType, InstancePath, LibraryManager, SchematicState,
    StimulusLibrary,
};
use rspice_design::connectivity::summary::{
    keyed_by_terminal, net_names_by_terminal, projection_nets, terminal_nets,
};
use rspice_design::parameters::carries_source_value as carries_value;
pub use rspice_design::rf_ports::RfPortMode;
use rspice_design::stimulus_library::test_choice::{SourceDrive as TestSourceDrive, TestStimuli};
use rspice_vocabulary::natural_order::natural_cmp;

/// Net names keyed by (component id, terminal name), as
/// [`net_names_by_terminal`] resolves them for one schematic.
pub(crate) type TerminalNets = HashMap<(u64, String), String>;

/// One analysis that reads a source, and what it reads it as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceConsumer {
    /// The analysis instance's own display name, not its kind's label: a plan
    /// may hold several analyses of one kind and the row has to say which.
    pub analysis: String,
    /// The part the source plays in that analysis.
    pub role: &'static str,
    /// Whether the instance is enabled in the plan.
    ///
    /// A disabled instance is not a reader: the run it would belong to does not
    /// contain it, so a source only it names is a source this plan runs without
    /// looking at. It is still listed, dimmed, because deleting the row instead
    /// would make a disabled transient look like a plan that never read the
    /// source at all — and re-enabling it is the one edit that changes the
    /// answer.
    pub enabled: bool,
}

impl SourceConsumer {
    /// Whether this consumer's analysis is in the run the plan would dispatch.
    #[must_use]
    pub const fn reads(&self) -> bool {
        self.enabled
    }
}

/// Where a placed source's drive comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Following {
    /// Its own fields: a local source.
    Nothing,
    /// The stimulus it follows, by id and by the name it has now.
    Stimulus { id: StimulusId, name: String },
    /// A stimulus the project no longer has; the source drives nothing.
    Missing,
}

impl Following {
    fn of(drive: Drive<'_>) -> Self {
        match drive {
            Drive::Local => Self::Nothing,
            Drive::Follows(stimulus) => Self::Stimulus {
                id: stimulus.id(),
                name: stimulus.name().to_owned(),
            },
            Drive::Missing(_) => Self::Missing,
        }
    }

    /// The stimulus followed, when there is one.
    #[must_use]
    pub const fn stimulus(&self) -> Option<StimulusId> {
        match self {
            Self::Stimulus { id, .. } => Some(*id),
            Self::Nothing | Self::Missing => None,
        }
    }
}

/// One independent source placed in the design.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedSource {
    pub component_id: u64,
    /// The deck spelling, which is what a plan's source field holds.
    pub reference: String,
    pub is_voltage: bool,
    /// The waveform family, which for these components is the kind itself,
    /// by the plain name the Stimulus Library gives the type.
    pub family: &'static str,
    /// The keyword the source's netlist line spells its type with, where it
    /// differs from [`Self::family`] by more than letter case: `LFSR` for a
    /// PRBS source. A reader who knows the line finds the source by it.
    pub keyword: Option<&'static str>,
    /// The one number that identifies this source at a glance.
    pub key_figure: KeyFigure,
    /// The small-signal magnitude an AC analysis drives this source at, as
    /// the deck writes it after `AC`; empty when the source carries none.
    pub ac_magnitude: String,
    /// The phase of that drive in degrees, as the deck writes it; empty when
    /// the source carries no AC magnitude.
    pub ac_phase: String,
    /// Which stimulus this source follows, if any.
    ///
    /// Resolved here rather than on the page because the page has no component
    /// in hand: the walk does, and a second derivation from a row is exactly
    /// how a chip and a cell come to disagree.
    pub follows: Following,
    /// The deck line this instance emits between its own nets, or why the
    /// generator will not write one.
    ///
    /// Resolved here because this is the one walk that holds both the component
    /// and the nets it sits across. Every surface that shows a follower's card —
    /// the Stimulus Library's realization band and its inspector — used to
    /// re-resolve the sheet's connectivity to name those two nets, which is how
    /// a stage listing one sheet and an inspector listing the design came to
    /// print two different cards for one instance.
    pub card: Result<String, String>,
    /// Terminal nets in pin order.
    pub nets: Vec<String>,
    pub consumers: Vec<SourceConsumer>,
    /// The occurrence the run reaches this instance through, or `None` when
    /// the list was derived from one schematic buffer and therefore has no
    /// hierarchy to place it in.
    ///
    /// `None` is not the root. A buffer read on its own is its own root as far
    /// as that reading goes, and saying so is what keeps a list showing the
    /// sheet in front of the reader when the configured design does not
    /// resolve — but it is not a claim about where the run reaches it, which
    /// is what [`design_excitations`] answers.
    pub occurrence: Option<InstancePath>,
    /// The cell view the source is drawn in, when the list was read from a
    /// design: the testbench for a source its root places, the master for
    /// one drawn inside a cell.
    pub cell_view: Option<CellViewRef>,
    /// What the test the list was read for drives the source with, beside
    /// what is drawn; as drawn for a list read for no test.
    pub test: TestDrive,
}

/// What one test drives a placed source with, against its drawing.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum TestDrive {
    /// The source as it is drawn.
    #[default]
    AsDrawn,
    /// A stimulus the test chose, which the project holds.
    Chosen(ChosenDrive),
    /// A stimulus the test chose that the project no longer has, by the name
    /// it was chosen under.
    Missing(String),
    /// A stimulus the test chose of the other quantity, by its name.
    OtherQuantity(String),
}

impl TestDrive {
    /// The stimulus the test chose, by id, when the project holds it.
    #[must_use]
    pub const fn chosen(&self) -> Option<&ChosenDrive> {
        match self {
            Self::Chosen(chosen) => Some(chosen),
            Self::AsDrawn | Self::Missing(_) | Self::OtherQuantity(_) => None,
        }
    }

    /// Whether the test, rather than the drawing, says what drives the
    /// source.
    #[must_use]
    pub const fn is_chosen(&self) -> bool {
        !matches!(self, Self::AsDrawn)
    }
}

/// The stimulus a test chose for a source, and what it drives there.
#[derive(Debug, Clone, PartialEq)]
pub struct ChosenDrive {
    pub id: StimulusId,
    /// Its name in the library now.
    pub name: String,
    /// The waveform family it drives, as [`PlacedSource::family`] names one.
    pub family: &'static str,
    /// Its key figure, as [`PlacedSource::key_figure`] states one.
    pub key_figure: KeyFigure,
    /// The AC magnitude and phase it drives at, as [`PlacedSource::ac_magnitude`]
    /// and [`PlacedSource::ac_phase`] state them.
    pub ac_magnitude: String,
    pub ac_phase: String,
}

impl PlacedSource {
    /// Whether the run this plan would dispatch reads this source.
    ///
    /// Disabled instances do not count: walking `consumers` as a whole would
    /// let one disabled transient in the plan mark every placed source "read",
    /// which is the opposite of the finding this list exists to surface.
    #[must_use]
    pub fn is_read(&self) -> bool {
        self.consumers.iter().any(SourceConsumer::reads)
    }

    /// The consumers the run actually contains.
    pub fn reading_consumers(&self) -> impl Iterator<Item = &SourceConsumer> {
        self.consumers.iter().filter(|consumer| consumer.reads())
    }
    /// The quantity letter, for a column that has room for one character.
    pub const fn quantity(&self) -> &'static str {
        if self.is_voltage { "V" } else { "I" }
    }

    /// `Pulse · PER 2us`, the row's one-line identity, its number spelled as
    /// the deck spells it.
    pub fn summary(&self) -> String {
        self.summary_spelled(deck_spelling)
    }

    /// [`Self::summary`], its number spelled by `spell`: `Pulse · PER 2 µs`
    /// on a surface whose readouts beside it are spelled that way.
    #[must_use]
    pub fn summary_spelled(&self, spell: impl Fn(f64, &str) -> String) -> String {
        identity_words(self.family, &self.key_figure, spell)
    }

    /// What an Occurrence column states for this row.
    #[must_use]
    pub fn occurrence_label(&self) -> String {
        occurrence_label(self.occurrence.as_ref())
    }

    /// [`Self::summary`] of what drives the source in the test the list was
    /// read for: the chosen stimulus's waveform where the test chose one.
    #[must_use]
    pub fn driven_summary(&self) -> String {
        self.driven_summary_spelled(deck_spelling)
    }

    /// [`Self::driven_summary`], its number spelled by `spell`.
    #[must_use]
    pub fn driven_summary_spelled(&self, spell: impl Fn(f64, &str) -> String) -> String {
        match self.test.chosen() {
            Some(chosen) => identity_words(chosen.family, &chosen.key_figure, spell),
            None => self.summary_spelled(spell),
        }
    }

    /// The AC magnitude and phase the source drives at in the test the list
    /// was read for; two empty strings where it carries none.
    #[must_use]
    pub fn driven_ac(&self) -> (&str, &str) {
        match self.test.chosen() {
            Some(chosen) => (&chosen.ac_magnitude, &chosen.ac_phase),
            None => (&self.ac_magnitude, &self.ac_phase),
        }
    }

    /// Whether a test can choose what drives this source: one drawn on the
    /// testbench, the root of the design the test runs. A source inside a
    /// cell is shared by every instance of that cell.
    #[must_use]
    pub fn on_testbench(&self) -> bool {
        self.occurrence.as_ref().is_none_or(InstancePath::is_root)
    }
}

/// One RF port placed in the design.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedRfPort {
    pub component_id: u64,
    /// The deck spelling, which is what the `P` card carries.
    pub reference: String,
    /// The index an S-parameter run addresses this port by. Two ports may
    /// carry the same one; see [`duplicate_port_numbers`].
    pub port_number: u32,
    /// Reference impedance, re-formatted rather than echoed so `5e1` and `50`
    /// print identically.
    pub z0: String,
    pub mode: RfPortMode,
    /// Terminal nets in pin order.
    pub nets: Vec<String>,
    pub consumers: Vec<SourceConsumer>,
    /// The occurrence the run reaches this port through, read exactly as
    /// [`PlacedSource::occurrence`] is.
    pub occurrence: Option<InstancePath>,
}

impl PlacedRfPort {
    /// Whether the run this plan would dispatch reads this port.
    ///
    /// Run-scoped for the same reason [`PlacedSource::is_read`] is: a disabled
    /// S-parameter analysis is not in the run, so the ports it would have
    /// indexed are terminations for the length of that run.
    #[must_use]
    pub fn is_read(&self) -> bool {
        self.consumers.iter().any(SourceConsumer::reads)
    }

    /// The quantity letter, for a column that has room for one character.
    ///
    /// The card's own letter, as a source row states `V` or `I`.
    pub const fn quantity(&self) -> &'static str {
        "P"
    }

    /// `term · Z0 50`, the row's one-line identity.
    ///
    /// What the port does and the one number that tells two of them apart,
    /// which is the same pair [`PlacedSource::summary`] states.
    pub fn summary(&self) -> String {
        if self.z0.is_empty() {
            self.mode.label().to_owned()
        } else {
            format!("{} \u{00b7} Z0 {}", self.mode.label(), self.z0)
        }
    }

    /// What an Occurrence column states for this row.
    #[must_use]
    pub fn occurrence_label(&self) -> String {
        occurrence_label(self.occurrence.as_ref())
    }
}

/// The Occurrence column's one spelling, for both row kinds.
///
/// `/` for an instance the design root places directly, and for a row derived
/// from one buffer — a sheet read on its own is its own root, so `/` is what
/// it is being read as. Blank was the other candidate and says less: an empty
/// cell in a ledger reads as a value the page failed to find, and `/` is the
/// spelling the rest of the product already renders the design root in
/// (`InstancePath`'s own `Display`, the breadcrumb, every stored path).
fn occurrence_label(occurrence: Option<&InstancePath>) -> String {
    occurrence.map_or_else(|| InstancePath::root().to_string(), InstancePath::to_string)
}

/// Every independent source on this sheet, with what the plan reads it as,
/// in reference order, so the list is stable across edits that do not add or
/// remove one.
#[cfg(any(test, feature = "test-support"))]
pub fn placed_sources(
    schematic: &impl AsRef<SchematicDocument>,
    stimulus_library: &StimulusLibrary,
    data_root: Option<&Path>,
    plan: Option<&SimulationPlan>,
) -> Vec<PlacedSource> {
    let nets = || net_names_by_terminal(schematic, None);
    sheet_excitations(schematic, stimulus_library, data_root, nets).sources(plan)
}

/// Every excitation of one drawing, read on its own: no row states an
/// occurrence. `nets` names the nets on its pins, and is asked only for a
/// drawing that places an excitation, because it walks the whole drawing.
///
/// `data_root` is the project's data folder, against which a data file the
/// run could not read is found missing here too.
pub(crate) fn sheet_excitations(
    schematic: &impl AsRef<SchematicDocument>,
    stimulus_library: &StimulusLibrary,
    data_root: Option<&Path>,
    nets: impl FnOnce() -> TerminalNets,
) -> DesignExcitations {
    #[cfg(any(test, feature = "test-support"))]
    rspice_simulation_contract::cost_probe::record(
        rspice_simulation_contract::cost_probe::Derivation::PlacedSources,
    );
    if !places_excitation(schematic) {
        return DesignExcitations::default();
    }
    let nets = nets();
    let components = &schematic.as_ref().components;
    let mut sources: Vec<(PlacedSource, SourceDrive)> = components
        .iter()
        .filter_map(|component| placed_source(component, &nets, stimulus_library, data_root))
        .collect();
    sources.sort_by(|(a, _), (b, _)| source_order(a, b));
    let mut ports: Vec<PlacedRfPort> = components
        .iter()
        .filter(|component| component.kind == ComponentType::RfPort)
        .map(|component| placed_rf_port(component, &nets))
        .collect();
    ports.sort_by(port_order);
    DesignExcitations { sources, ports }
}

/// Every independent source the whole design places, with the occurrence each
/// one is reached through and what the plan reads it as.
///
/// This is the list the run has. The plan the projection carries is the one
/// authority on which occurrences exist, so the walk is over its bindings
/// rather than over the library: a cell view nothing instantiates places no
/// source in this design, and a master two instances reach places its sources
/// twice.
///
/// Sources come back by occurrence and then by reference, which puts the
/// design root's own first and keeps each occurrence's sources in the order
/// [`placed_sources`] lists a sheet's.
#[cfg(test)]
fn design_sources(
    libraries: &LibraryManager,
    stimulus_library: &StimulusLibrary,
    data_root: Option<&Path>,
    projection: &Arc<DesignProjection>,
    plan: Option<&SimulationPlan>,
) -> Vec<PlacedSource> {
    design_excitations(libraries, stimulus_library, data_root, projection).sources(plan)
}

/// Every RF port the whole design places, read exactly as [`design_sources`]
/// reads its sources.
///
/// Ports stay in port-number order across the whole design rather than being
/// grouped by occurrence, because the number is what an S-parameter run
/// addresses them by and the run has one index for the flattened design. That
/// is also why [`duplicate_port_numbers`] over this list is a real finding: two
/// occurrences each carrying `P1` claim one index of one matrix.
#[cfg(test)]
fn design_rf_ports(
    libraries: &LibraryManager,
    stimulus_library: &StimulusLibrary,
    data_root: Option<&Path>,
    projection: &Arc<DesignProjection>,
    plan: Option<&SimulationPlan>,
) -> Vec<PlacedRfPort> {
    design_excitations(libraries, stimulus_library, data_root, projection).rf_ports(plan)
}

/// Every excitation of the design one test runs, each source as that test
/// drives it.
///
/// `projection` is the design under the test's own configuration, whose root
/// is the test's testbench, and `stimuli` holds the test's choices there:
/// a source the test chooses a stimulus for states that stimulus's waveform,
/// key figure and AC drive, and is read by the analyses as that stimulus
/// drives it. A projection that does not resolve falls back to the editor's
/// buffer, and the test's choices are in force there when that buffer is the
/// testbench: a project can be in a state that has no projection — an
/// unresolved binding, a missing root — and answering "nothing drives this
/// circuit" because a binding elsewhere is unresolved is the wrong answer to a
/// different question, so the rows say so by carrying no occurrence instead.
pub fn test_excitations<E>(
    libraries: &LibraryManager,
    workspace: &crate::state::ProjectWorkspace,
    active_schematic: &SchematicState,
    projection: Result<Arc<DesignProjection>, E>,
    stimuli: &TestStimuli<'_>,
    plan: Option<&SimulationPlan>,
) -> (Vec<PlacedSource>, Vec<PlacedRfPort>) {
    let stimulus_library = &workspace.content.stimulus_library;
    let data_root = workspace.content.project.data_root();
    let Ok(projection) = projection else {
        let buffer = &workspace.content.active_view;
        let testbench = stimuli
            .testbench()
            .filter(|testbench| testbench.key().eq_ignore_ascii_case(&buffer.key()));
        let sheet = sheet_excitations(active_schematic, stimulus_library, data_root, || {
            let drawing = workspace.content.active_schematic_reference().key();
            let sheets = workspace.content.design_management.sheet_catalog(&drawing);
            net_names_by_terminal(active_schematic, sheets)
        });
        let ports = sheet.rf_ports(plan);
        let sources = sheet
            .sources
            .into_iter()
            .map(|(mut source, drive)| {
                source.cell_view = Some(buffer.clone());
                let drive = match testbench.zip(
                    active_schematic
                        .document()
                        .components
                        .iter()
                        .find(|component| component.id == source.component_id),
                ) {
                    Some((testbench, component)) => {
                        as_the_test_drives(&mut source, drive, stimuli, testbench, component)
                    }
                    None => drive,
                };
                with_source_consumers(source, drive, plan)
            })
            .collect();
        return (sources, ports);
    };
    let excitations = design_excitations(libraries, stimulus_library, data_root, &projection);
    let root = projection.root();
    let testbench = projection.root_schematic();
    let sources = excitations
        .sources
        .iter()
        .map(|(source, drive)| {
            let mut source = source.clone();
            let drive = match testbench.and_then(|testbench| {
                testbench
                    .document()
                    .components
                    .iter()
                    .find(|component| component.id == source.component_id)
            }) {
                Some(component) if source.on_testbench() => {
                    as_the_test_drives(&mut source, *drive, stimuli, root, component)
                }
                _ => *drive,
            };
            with_source_consumers(source, drive, plan)
        })
        .collect();
    (sources, excitations.rf_ports(plan))
}

/// `source`, drawn on `testbench` as `component`, as the test `stimuli`
/// drives it, and what its annotations drive there; `drive`, what they drive
/// as drawn, when the test drives it as drawn or its choice cannot be in
/// force.
fn as_the_test_drives(
    source: &mut PlacedSource,
    drive: SourceDrive,
    stimuli: &TestStimuli<'_>,
    testbench: &CellViewRef,
    component: &Component,
) -> SourceDrive {
    match stimuli.drive_of(Some(testbench), component) {
        TestSourceDrive::Drawn(_) => drive,
        TestSourceDrive::ChosenMissing(choice) => {
            source.test = TestDrive::Missing(choice.stimulus_name.clone());
            drive
        }
        TestSourceDrive::ChosenOtherQuantity(stimulus) => {
            source.test = TestDrive::OtherQuantity(stimulus.name().to_owned());
            drive
        }
        TestSourceDrive::Chosen(stimulus) => {
            let driven = stimuli.driven(Some(testbench), component);
            let driven = driven.as_ref();
            let params = crate::state::parse_params_string(&driven.params);
            let (ac_magnitude, ac_phase) = ac_drive(driven, &params);
            source.test = TestDrive::Chosen(ChosenDrive {
                id: stimulus.id(),
                name: stimulus.name().to_owned(),
                family: source_family(driven.kind).unwrap_or(source.family),
                key_figure: key_figure(driven, &params),
                ac_magnitude,
                ac_phase,
            });
            SourceDrive::of(driven.kind, &params)
        }
    }
}

/// Every excitation the whole design places, or one sheet of it, before any
/// plan is read against it — the half the drawings decide.
///
/// The consumer lists are deliberately not part of it. A consumer is decided
/// by the simulation plan, which is not an input to the projection and carries
/// no revision this module may key a memo on: the plan is edited through
/// several paths, and a memo trusting a counter would serve a role from before
/// the edit that changed it. The plan-side walk therefore runs per call, which
/// is a walk of the plan's instances per row over two small collections.
#[derive(Default)]
pub(crate) struct DesignExcitations {
    /// Each placed source with an empty consumer list, paired with what its
    /// own annotations drive. The parameter string those answers were read
    /// from is not retained; those bits are all the plan-side walk needs.
    sources: Vec<(PlacedSource, SourceDrive)>,
    /// Each placed port with an empty consumer list. Nothing about which port
    /// it is decides its readership, so there is no second half to keep.
    ports: Vec<PlacedRfPort>,
}

impl DesignExcitations {
    /// The sources, each with what `plan` reads it as.
    pub(crate) fn sources(&self, plan: Option<&SimulationPlan>) -> Vec<PlacedSource> {
        self.sources
            .iter()
            .map(|(source, drive)| with_source_consumers(source.clone(), *drive, plan))
            .collect()
    }

    /// The RF ports, each with what `plan` reads it as.
    pub(crate) fn rf_ports(&self, plan: Option<&SimulationPlan>) -> Vec<PlacedRfPort> {
        let consumers = plan.map(port_consumers_for).unwrap_or_default();
        self.ports
            .iter()
            .map(|port| PlacedRfPort {
                consumers: consumers.clone(),
                ..port.clone()
            })
            .collect()
    }

    pub(crate) fn source_count(&self) -> usize {
        self.sources.len()
    }

    /// The source at `index` with what `plan` reads it as.
    pub(crate) fn source(
        &self,
        index: usize,
        plan: Option<&SimulationPlan>,
    ) -> Option<PlacedSource> {
        let (source, drive) = self.sources.get(index)?;
        Some(with_source_consumers(source.clone(), *drive, plan))
    }

    /// The sources in order, each with an empty consumer list.
    pub(crate) fn placed_sources(&self) -> impl Iterator<Item = &PlacedSource> {
        self.sources.iter().map(|(source, _)| source)
    }

    /// The RF ports in order, each with an empty consumer list.
    pub(crate) fn placed_ports(&self) -> &[PlacedRfPort] {
        &self.ports
    }
}

thread_local! {
    /// The whole-design half of both lists, against the projection that
    /// decided it.
    ///
    /// Keyed on the projection's identity rather than on a digest of its
    /// contents, because identity *is* the epoch here.
    /// `ProjectWorkspace::design_projection` digests every authority and every
    /// cell view on each call and mints a new `Arc` whenever one of them moved,
    /// so two calls that see one `Arc` saw one design — the same discipline
    /// `rspice_design::connectivity::summary::projection_nets` gets by retaining its extraction inside
    /// the projection. A projection the workspace could not key, because its
    /// authorities do not serialize, is a fresh `Arc` every frame and therefore
    /// misses every frame, which is exactly the answer the projection itself
    /// gives for that design.
    ///
    /// The key is a `Weak` rather than a bare pointer: a weak reference keeps
    /// the allocation alive after the projection is dropped, so no later
    /// projection can be minted at that address while it is still the key, and
    /// equal pointers therefore mean one projection rather than two that
    /// happened to reuse an address. It holds nothing else alive.
    ///
    /// Per thread, because that is where a frame is painted and because two
    /// threads deriving against two projections would otherwise evict each
    /// other on every call.
    /// The stimulus library is part of the key for the same reason the
    /// projection is: a row states where its instance stands with respect to
    /// the library, so publishing a revision moves an answer this memo holds.
    /// The library is not part of the projection and has no epoch of its own,
    /// so what a row reads from it is stamped instead — see [`LibraryStamp`].
    static DESIGN_EXCITATIONS: RefCell<Option<RetainedExcitations>> =
        const { RefCell::new(None) };
}

/// One thread's retained answer, and the two authorities it was derived from.
struct RetainedExcitations {
    projection: Weak<DesignProjection>,
    library: LibraryStamp,
    /// The data folder the rows' data files were found in, or not.
    data_root: Option<PathBuf>,
    excitations: Arc<DesignExcitations>,
}

/// Exactly what a placed source's row reads from the stimulus library.
///
/// A follower's row states its stimulus's name and the drive the stimulus
/// gives it: its type, value and fields. Those are the whole of the library a
/// row depends on.
///
/// Keying the memo on the library *itself* would have been correct and far too
/// expensive: a stimulus can store the bytes of a data file, so a by-value key
/// is megabytes cloned on every change and memcmp'd several times a frame to
/// answer a question no row asks. This stamp is what a row reads, compared in
/// place against the live library so the hit path allocates nothing, and
/// rebuilt only when the walk is rebuilt.
///
/// The library's own [stamp](StimulusLibrary::stamp) answers first: while it
/// is the one the rows were checked against, nothing in the library has
/// changed and nothing is compared. A library that changed only where no row
/// reads — a purpose typed — is compared once and its stamp kept, so the
/// frames after it answer from the stamp again.
pub(crate) struct LibraryStamp {
    /// The library's stamp when the rows last matched it.
    checked: u64,
    stimuli: Vec<StampedStimulus>,
}

/// One stimulus, as far as a row reads it.
struct StampedStimulus {
    id: StimulusId,
    name: String,
    component_type: ComponentType,
    value: String,
    params: String,
}

impl LibraryStamp {
    /// Stamp what the rows will read.
    pub(crate) fn of(library: &StimulusLibrary) -> Self {
        Self {
            checked: library.stamp(),
            stimuli: library
                .definitions()
                .iter()
                .map(|definition| StampedStimulus {
                    id: definition.id(),
                    name: definition.name().to_owned(),
                    component_type: definition.component_type(),
                    value: definition.value.clone(),
                    params: definition.params.clone(),
                })
                .collect(),
        }
    }

    /// Whether this stamp still describes `library`, without allocating.
    ///
    /// A stimulus that only moved in the list order reads as a miss, which
    /// costs one extra walk and can never answer wrongly.
    pub(crate) fn still_describes(&mut self, library: &StimulusLibrary) -> bool {
        if self.checked == library.stamp() {
            return true;
        }
        let held = library.definitions();
        let describes = held.len() == self.stimuli.len()
            && held.iter().zip(&self.stimuli).all(|(definition, stamped)| {
                definition.id() == stamped.id
                    && definition.component_type() == stamped.component_type
                    && definition.name() == stamped.name
                    && definition.value == stamped.value
                    && definition.params == stamped.params
            });
        if describes {
            self.checked = library.stamp();
        }
        describes
    }
}

/// The retained whole-design half, rebuilt only for a projection this thread
/// has not already answered about.
pub(crate) fn design_excitations(
    libraries: &LibraryManager,
    stimulus_library: &StimulusLibrary,
    data_root: Option<&Path>,
    projection: &Arc<DesignProjection>,
) -> Arc<DesignExcitations> {
    let key: *const DesignProjection = Arc::as_ptr(projection);
    let retained = DESIGN_EXCITATIONS.with_borrow_mut(|slot| {
        let retained = slot.as_mut()?;
        (std::ptr::eq(retained.projection.as_ptr(), key)
            && retained.data_root.as_deref() == data_root
            && retained.library.still_describes(stimulus_library))
        .then(|| Arc::clone(&retained.excitations))
    });
    if let Some(excitations) = retained {
        return excitations;
    }
    let excitations = Arc::new(walk_design(
        libraries,
        stimulus_library,
        data_root,
        projection,
    ));
    DESIGN_EXCITATIONS.with_borrow_mut(|slot| {
        *slot = Some(RetainedExcitations {
            projection: Arc::downgrade(projection),
            library: LibraryStamp::of(stimulus_library),
            data_root: data_root.map(Path::to_path_buf),
            excitations: Arc::clone(&excitations),
        });
    });
    excitations
}

/// One walk of the occurrences whose master places an excitation.
///
/// Whether a master places one is asked once per context, and only those
/// contexts' occurrences are walked: a source at the top of a design of a
/// million resistors is found without visiting the resistors. Masters are
/// resolved once each and shared by their occurrences: the net summary comes
/// from `projection_nets`, which the projection itself retains, and the
/// terminal map built over it is kept for the length of this walk. A design
/// instantiating one master a hundred times therefore resolves its nets once,
/// not a hundred times.
fn walk_design(
    libraries: &LibraryManager,
    stimulus_library: &StimulusLibrary,
    data_root: Option<&Path>,
    projection: &Arc<DesignProjection>,
) -> DesignExcitations {
    #[cfg(any(test, feature = "test-support"))]
    rspice_simulation_contract::cost_probe::record(
        rspice_simulation_contract::cost_probe::Derivation::PlacedSources,
    );
    let mut terminals: HashMap<String, Arc<TerminalNets>> = HashMap::new();
    let mut sources = Vec::new();
    let mut ports = Vec::new();
    // A binding whose resolved view is not a schematic — a stop boundary, a
    // SPICE or Verilog-A view — has no drawing to place an excitation in, and
    // the projection is the authority on which buffers exist.
    let places = |binding: &rspice_design::hierarchy::ConfigurationExecutionBinding| {
        materialized(projection, binding.resolved_reference()).is_some_and(places_excitation)
    };
    for binding in projection.plan().bindings_where(places) {
        let master = binding.resolved_reference();
        let Some(schematic) = materialized(projection, master) else {
            continue;
        };
        let nets = Arc::clone(
            terminals
                .entry(master.key().to_ascii_lowercase())
                .or_insert_with(|| {
                    Arc::new(projection_terminal_nets(
                        libraries,
                        projection,
                        &master.key(),
                    ))
                }),
        );
        let occurrence = binding.instance_path().clone();
        for component in &schematic.document().components {
            if let Some((mut source, drive)) =
                placed_source(component, &nets, stimulus_library, data_root)
            {
                source.occurrence = Some(occurrence.clone());
                source.cell_view = Some(master.clone());
                sources.push((source, drive));
            } else if component.kind == ComponentType::RfPort {
                let mut port = placed_rf_port(component, &nets);
                port.occurrence = Some(occurrence.clone());
                ports.push(port);
            }
        }
    }
    sources.sort_by(|(a, _), (b, _)| {
        occurrence_order(a.occurrence.as_ref(), b.occurrence.as_ref())
            .then_with(|| source_order(a, b))
    });
    ports.sort_by(port_order);
    DesignExcitations { sources, ports }
}

/// The words a search finds a source by beside its own texts: the plain name
/// of its type, the keyword its netlist line spells that with, and the name
/// of the stimulus it follows. A part that is no source has none.
pub fn source_words(component: &Component, library: &StimulusLibrary) -> Vec<String> {
    if source_family(component.kind).is_none() {
        return Vec::new();
    }
    let kind = library.driven(component).kind;
    let keyword = StimulusFamily::of(kind).and_then(StimulusFamily::keyword);
    let stimulus = library.drive_of(component).stimulus();
    source_family(kind)
        .into_iter()
        .chain(keyword)
        .chain(stimulus.map(|stimulus| stimulus.name()))
        .map(str::to_owned)
        .collect()
}

/// Whether a master places anything either list would carry. Asked before the
/// net summary is resolved, because resolving it is the expensive half and a
/// master that places no excitation has no use for it.
fn places_excitation(schematic: &impl AsRef<SchematicDocument>) -> bool {
    schematic.as_ref().components.iter().any(|component| {
        source_family(component.kind).is_some() || component.kind == ComponentType::RfPort
    })
}

/// The projection's materialized buffer for one cell view.
///
/// The projection keys its buffers in the design's own spelling, so the lookup
/// folds case rather than assuming one — the same rule the hierarchy tree
/// reads its masters by.
fn materialized<'a>(
    projection: &'a DesignProjection,
    reference: &CellViewRef,
) -> Option<&'a rspice_design::projection::ProjectedSchematic> {
    let key = reference.key();
    projection
        .schematic_buffers()
        .iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(&key))
        .map(|(_, schematic)| schematic)
}

/// The row order within one occurrence: reference, counted as a designer
/// counts (`V2` before `V10`).
fn source_order(a: &PlacedSource, b: &PlacedSource) -> Ordering {
    natural_cmp(&a.reference, &b.reference)
}

/// The row order across occurrences: the folded path, which sorts the design
/// root first because `/` is a prefix of every path below it.
fn occurrence_order(a: Option<&InstancePath>, b: Option<&InstancePath>) -> Ordering {
    let folded = |occurrence: Option<&InstancePath>| {
        occurrence.map(InstancePath::fold_key).unwrap_or_default()
    };
    natural_cmp(&folded(a), &folded(b))
}

/// The row order of a port: its matrix index first, then where it is, then its
/// reference.
fn port_order(a: &PlacedRfPort, b: &PlacedRfPort) -> Ordering {
    a.port_number
        .cmp(&b.port_number)
        .then_with(|| occurrence_order(a.occurrence.as_ref(), b.occurrence.as_ref()))
        .then_with(|| natural_cmp(&a.reference, &b.reference))
}

/// What this instance's own annotations drive, read once from its parameter
/// string: the `.ac` magnitude and the two distortion tones. Retaining these
/// three bits is what lets the parameter string itself go unretained.
#[derive(Clone, Copy)]
struct SourceDrive {
    ac: bool,
    distof1: bool,
    distof2: bool,
}

impl SourceDrive {
    /// What a source of `kind` whose parameters are `params` drives.
    fn of(kind: ComponentType, params: &HashMap<String, String>) -> Self {
        Self {
            ac: carries_ac_excitation(params, kind),
            distof1: carries_value(params.get("distof1_mag").map(String::as_str)),
            distof2: carries_value(params.get("distof2_mag").map(String::as_str)),
        }
    }
}

/// One component read as a source, with what its annotations drive, or `None`
/// for anything that is not an independent source.
fn placed_source(
    component: &Component,
    nets: &HashMap<(u64, String), String>,
    stimulus_library: &StimulusLibrary,
    data_root: Option<&Path>,
) -> Option<(PlacedSource, SourceDrive)> {
    // A follower's row states the drive its stimulus gives it, through the
    // one resolver every reader uses.
    let follows = Following::of(stimulus_library.drive_of(component));
    let placed = component;
    let driven = stimulus_library.driven(component);
    let component = driven.as_ref();
    let family = source_family(component.kind)?;
    let params = crate::state::parse_params_string(&component.params);
    let terminals = terminal_nets(component, nets);
    let (ac_magnitude, ac_phase) = ac_drive(component, &params);
    let card_nets = [
        terminals.first().map_or("unconnected", String::as_str),
        terminals.get(1).map_or("unconnected", String::as_str),
    ];
    // The card is judged as the run judges it, so a data file the run could
    // not read is refused here too; a file source that passes then states its
    // file as the source names it, never where this machine found it.
    let card = match crate::simulation::stimulus_realize::source_card_text(
        placed,
        card_nets,
        crate::simulation::table_route::project_source_data(data_root, stimulus_library),
    ) {
        Ok(_) if component.kind.is_pwl_file_source() => {
            crate::simulation::stimulus_realize::stated_card_text(
                placed,
                card_nets,
                stimulus_library,
            )
        }
        judged => judged,
    }
    .map_err(|errors| errors.join("; "));
    Some((
        PlacedSource {
            component_id: component.id,
            reference: component.spice_instance_name(),
            is_voltage: is_voltage_source(component.kind),
            family,
            keyword: StimulusFamily::of(component.kind).and_then(StimulusFamily::keyword),
            key_figure: key_figure(component, &params),
            ac_magnitude,
            ac_phase,
            follows,
            card,
            nets: terminals,
            consumers: Vec::new(),
            occurrence: None,
            cell_view: None,
            test: TestDrive::AsDrawn,
        },
        SourceDrive::of(component.kind, &params),
    ))
}

fn placed_rf_port(component: &Component, nets: &HashMap<(u64, String), String>) -> PlacedRfPort {
    rspice_design::rf_ports::rf_port(component, nets).into()
}

impl From<rspice_design::rf_ports::RfPort> for PlacedRfPort {
    fn from(port: rspice_design::rf_ports::RfPort) -> Self {
        Self {
            component_id: port.component_id,
            reference: port.reference,
            port_number: port.port_number,
            z0: port.z0,
            mode: port.mode,
            nets: port.nets,
            consumers: Vec::new(),
            occurrence: None,
        }
    }
}

/// The one place a resolved source is paired with what a plan reads it as.
fn with_source_consumers(
    mut source: PlacedSource,
    drive: SourceDrive,
    plan: Option<&SimulationPlan>,
) -> PlacedSource {
    source.consumers = plan
        .map(|plan| consumers_for(plan, &source.reference, drive))
        .unwrap_or_default();
    source
}

/// Every RF port on this sheet, with the plan's consumers attached.
pub fn placed_rf_ports(
    schematic: &impl AsRef<SchematicDocument>,
    plan: Option<&SimulationPlan>,
) -> Vec<PlacedRfPort> {
    let ports = rspice_design::rf_ports::rf_ports(schematic);
    if ports.is_empty() {
        return Vec::new();
    }
    let consumers = plan.map(port_consumers_for).unwrap_or_default();
    ports
        .into_iter()
        .map(|port| PlacedRfPort {
            consumers: consumers.clone(),
            ..port.into()
        })
        .collect()
}

/// The port numbers more than one placed port claims, in ascending order.
///
/// Not an error here, and deliberately not resolved here either: an
/// S-parameter run addresses a port by number, so two ports sharing one is a
/// design defect — but which of them wins, and whether the run is refused, is
/// the dispatching surface's answer to give. This states the collision so that
/// surface has one set to state it about.
#[must_use]
pub fn duplicate_port_numbers(ports: &[PlacedRfPort]) -> Vec<u32> {
    rspice_simulation_contract::sp_draft::duplicate_port_numbers(
        ports.iter().map(|port| port.port_number),
    )
}

/// The one walk of the plan both consumer derivations are built on.
///
/// `arms` is handed each instance's draft and a recorder that already carries
/// that instance's display name and enabled flag, so an arm states only the
/// role it is claiming. Two loops over `plan.instances()` would be two places
/// for an analysis kind to be attributed, and the surfaces that render the
/// result show sources and ports in one table — the moment the two disagreed
/// about whether an instance is enabled, the table would say both.
fn attribute_plan<F>(plan: &SimulationPlan, mut arms: F) -> Vec<SourceConsumer>
where
    F: FnMut(&AnalysisDraft, &mut dyn FnMut(&'static str)),
{
    let mut consumers = Vec::new();
    for instance in plan.instances() {
        let analysis = instance.display_name().to_owned();
        let enabled = instance.enabled();
        let mut record = |role: &'static str| {
            consumers.push(SourceConsumer {
                analysis: analysis.clone(),
                role,
                enabled,
            });
        };
        arms(instance.draft(), &mut record);
    }
    consumers
}

/// What the plan reads every placed RF port as.
///
/// Whole-design by construction: an S-parameter run drives and measures the
/// ports the design places, indexing them by their own port numbers rather than
/// naming references in the draft. Nothing here depends on which port it is, so
/// the answer is derived once per sheet.
///
/// Only `.sp` and `.qpsp` claim a port. The other analyses that reach a port reach it as a
/// two-terminal element the netlist already carries — a termination loads a
/// transient exactly as a resistor does — and recording that as readership
/// would mean every plan reads every port, which is the reading that makes the
/// unread state say nothing at all.
fn port_consumers_for(plan: &SimulationPlan) -> Vec<SourceConsumer> {
    attribute_plan(plan, |draft, record| match draft {
        AnalysisDraft::SParameter(_) => record("S-parameter port"),
        AnalysisDraft::Qpsp(_) => record("quasi-periodic S-parameter port"),
        _ => {}
    })
}

/// What a source is read as by an analysis that names nothing about it: the
/// DC value its operating point reads.
const DC_BIAS: &str = "DC bias";

/// The one place a plan is read for source references.
///
/// Every enabled analysis reads every placed source, once. Each one solves an
/// operating point — on its own, as the DC start of a periodic or transient
/// solve, or inside the analysis it repeats — and an operating point reads
/// every source's DC value; a transient goes on to re-evaluate every source at
/// every accepted timestep. So an analysis contributes exactly one consumer
/// per source, and [`source_role`] says which part the source plays in it.
fn consumers_for(
    plan: &SimulationPlan,
    reference: &str,
    drive: SourceDrive,
) -> Vec<SourceConsumer> {
    attribute_plan(plan, |draft, record| {
        record(source_role(draft, reference, drive));
    })
}

/// The part one source plays in one analysis.
///
/// The narrower part where there is one: the analysis names the instance in
/// its draft (a DC sweep variable, a noise input, a PSS tone), or the instance
/// carries what the analysis drives (an AC magnitude, a distortion tone). A
/// transient and the analyses built on one drive every source; everything else
/// reads the source's DC value for its operating point.
///
/// The match is total, so a kind added to the plan has to say what it reads.
fn source_role(draft: &AnalysisDraft, reference: &str, drive: SourceDrive) -> &'static str {
    let named = |field: &str, role: &'static str| names(field, reference).then_some(role);
    let narrower = match draft {
        // The analysis names nothing; the instance carries the drive.
        AnalysisDraft::Ac(_) | AnalysisDraft::AcData(_) => drive.ac.then_some("AC excitation"),
        AnalysisDraft::Disto(disto) => {
            // The analysis names nothing; the instance carries the tone. A
            // distortion run takes its excitation only from the
            // `DISTOF1`/`DISTOF2` annotations the instance's distortion
            // properties emit — `build_distortion_rhs` in
            // `rspice-core/src/engine/distortion.rs` skips every source whose
            // spec carries no tone — so an AC magnitude contributes nothing
            // here. The second-tone vector is built only by a run whose draft
            // requests a ratio, so a source carrying only `DISTOF2` is driven
            // by exactly those runs.
            (drive.distof1 || (requests_second_tone(&disto.f2_over_f1) && drive.distof2))
                .then_some("distortion drive")
        }
        AnalysisDraft::Transient(draft) if draft.noise.enabled => Some("noise-transient drive"),
        // A transient re-evaluates every source at every accepted timestep,
        // and Fourier and FFT runs are transients with a projection on top.
        AnalysisDraft::Transient(_) | AnalysisDraft::Fft(_) => Some("transient drive"),
        AnalysisDraft::Fourier(_) => Some("Fourier transient drive"),
        // Both shapes at once: the envelope run is a transient, and the sources
        // it names are the ones whose modulation it tracks. The named role wins
        // so the row states the stronger relationship.
        AnalysisDraft::Envelope(envelope) => {
            Some(if names_any(&envelope.modulation_sources, reference) {
                "envelope modulation source"
            } else {
                "envelope transient drive"
            })
        }
        AnalysisDraft::Pss(pss) => names_any(&pss.tone_sources, reference).then_some("PSS tone"),
        AnalysisDraft::Noise(noise) => named(&noise.input, "noise input"),
        AnalysisDraft::DcSweep(dc) => named(&dc.source, "DC sweep variable").or_else(|| {
            if dc.nested {
                named(&dc.source2, "DC inner sweep")
            } else {
                None
            }
        }),
        AnalysisDraft::Stb(stb) | AnalysisDraft::Hbstb(stb) | AnalysisDraft::Pstb(stb) => {
            named(&stb.probe_source, "loop probe source")
        }
        AnalysisDraft::TransferFunction(xf) => named(&xf.input_source, "transfer-function input"),
        AnalysisDraft::Pac(pac) | AnalysisDraft::Hbac(pac) => {
            named(&pac.input_source, "periodic AC input")
        }
        AnalysisDraft::Pnoise(pnoise) => named(&pnoise.input_source, "periodic noise input"),
        AnalysisDraft::Pxf(pxf) => named(&pxf.input_source, "periodic transfer input"),
        AnalysisDraft::HarmonicBalance(hb) => named(&hb.fundamental_source, "HB fundamental")
            .or_else(|| {
                hb.additional_tones
                    .iter()
                    .any(|tone| names(&tone.source, reference))
                    .then_some("HB tone")
            }),
        AnalysisDraft::Hbnoise(hbnoise) => named(&hbnoise.input_source, "HB noise input"),
        AnalysisDraft::Qpac(qpac) => named(&qpac.input_source, "quasi-periodic AC input"),
        AnalysisDraft::Qpnoise(qpnoise) => {
            if qpnoise.input_referral {
                named(&qpnoise.input_source, "quasi-periodic noise input")
            } else {
                None
            }
        }
        AnalysisDraft::Qpxf(qpxf) => named(&qpxf.input_source, "quasi-periodic transfer input"),
        // These drafts name no source. The Corners & sweeps rows that set a
        // source (a Source, Supply or Part row) are the run set's, not an
        // analysis's, and the Stimuli page names them beside these readers.
        AnalysisDraft::OperatingPoint(_)
        | AnalysisDraft::PoleZero(_)
        | AnalysisDraft::Sensitivity(_)
        | AnalysisDraft::SParameter(_)
        | AnalysisDraft::DcMismatch(_)
        | AnalysisDraft::AcMismatch(_)
        | AnalysisDraft::Qpss(_)
        | AnalysisDraft::Hbsp(_)
        | AnalysisDraft::Psp(_)
        | AnalysisDraft::Qpsp(_) => None,
    };
    narrower.unwrap_or(DC_BIAS)
}

/// Whether a plan's source field names this instance.
fn names(field: &str, reference: &str) -> bool {
    !field.trim().is_empty() && field.trim().eq_ignore_ascii_case(reference)
}

/// Whether a plan's *list*-valued source field names this instance, read as
/// the analysis reads it.
fn names_any(field: &str, reference: &str) -> bool {
    rspice_simulation_contract::design_names::listed_names(field)
        .into_iter()
        .any(|name| names(&field[name], reference))
}

/// Whether a distortion draft's ratio field requests a second tone.
///
/// Empty and `auto` select single-tone harmonic distortion — the same reading
/// `sim_setup` applies when it validates and dispatches the draft — and only a
/// two-tone run builds the `DISTOF2` excitation vector.
fn requests_second_tone(ratio: &str) -> bool {
    let ratio = ratio.trim();
    !ratio.is_empty() && !ratio.eq_ignore_ascii_case("auto")
}

/// Whether an `.ac` run would drive this source.
///
/// A dedicated AC source always carries a magnitude; any other source carries
/// one only when its `ac` parameter is set to something that is not zero, which
/// is the same test the netlist generator applies before emitting the `AC`
/// annotation.
fn carries_ac_excitation(params: &HashMap<String, String>, kind: ComponentType) -> bool {
    if matches!(
        kind,
        ComponentType::VoltageSourceAc | ComponentType::CurrentSourceAc
    ) {
        return true;
    }
    carries_value(params.get("ac").map(String::as_str))
}

/// The AC magnitude and phase this source carries, as the netlist generator
/// writes them after `AC`, or two empty strings when it carries none.
///
/// An AC source always carries a magnitude: its value, `1` when unwritten,
/// at its `acphase` (or `phase`). Any other source carries one only when its
/// `ac` is set to something that is not zero — the test
/// [`carries_ac_excitation`] applies — at its `acphase`. An unwritten phase
/// is the `0` the card writes.
fn ac_drive(component: &Component, params: &HashMap<String, String>) -> (String, String) {
    let written = |key: &str| {
        params
            .get(key)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
    };
    let (magnitude, phase) = if matches!(
        component.kind,
        ComponentType::VoltageSourceAc | ComponentType::CurrentSourceAc
    ) {
        (
            Some(match component.value.trim() {
                "" => "1",
                value => value,
            }),
            written("acphase").or_else(|| written("phase")),
        )
    } else {
        (
            written("ac").filter(|magnitude| carries_value(Some(*magnitude))),
            written("acphase"),
        )
    };
    magnitude.map_or_else(Default::default, |magnitude| {
        (magnitude.to_owned(), phase.unwrap_or("0").to_owned())
    })
}

/// The waveform family label, or `None` for anything that is not an
/// independent source: the plain name the Stimulus Library gives the type,
/// as every surface that names a source's function names it, and `AC` for a
/// source that drives an AC analysis alone, a type the library does not hold.
/// The keyword the netlist line spells the type with is the line's own.
///
/// Controlled sources, behavioural sources and RF ports are excluded: none of
/// them is an excitation a plan can name as a source, and listing them would
/// make the count of excitations wrong. An RF port is not thereby unlisted —
/// it is indexed by number rather than named, so it has a list of its own,
/// [`placed_rf_ports`].
const fn source_family(kind: ComponentType) -> Option<&'static str> {
    Some(match kind {
        ComponentType::VoltageSource | ComponentType::CurrentSource => {
            StimulusFamily::Dc.plain_name()
        }
        ComponentType::VoltageSourceAc | ComponentType::CurrentSourceAc => "AC",
        ComponentType::VoltageSourcePulse | ComponentType::CurrentSourcePulse => {
            StimulusFamily::Pulse.plain_name()
        }
        ComponentType::VoltageSourceSin | ComponentType::CurrentSourceSin => {
            StimulusFamily::Sin.plain_name()
        }
        ComponentType::VoltageSourcePwl | ComponentType::CurrentSourcePwl => {
            StimulusFamily::Pwl.plain_name()
        }
        ComponentType::VoltageSourcePwlFile | ComponentType::CurrentSourcePwlFile => {
            StimulusFamily::PwlFile.plain_name()
        }
        ComponentType::VoltageSourceExp | ComponentType::CurrentSourceExp => {
            StimulusFamily::Exp.plain_name()
        }
        ComponentType::VoltageSourceSffm | ComponentType::CurrentSourceSffm => {
            StimulusFamily::Sffm.plain_name()
        }
        ComponentType::VoltageSourceAm | ComponentType::CurrentSourceAm => {
            StimulusFamily::Am.plain_name()
        }
        ComponentType::VoltageSourcePat | ComponentType::CurrentSourcePat => {
            StimulusFamily::Pat.plain_name()
        }
        ComponentType::VoltageSourceNoise | ComponentType::CurrentSourceNoise => {
            StimulusFamily::Trnoise.plain_name()
        }
        ComponentType::VoltageSourceRandom | ComponentType::CurrentSourceRandom => {
            StimulusFamily::Trrandom.plain_name()
        }
        ComponentType::VoltageSourcePrbs | ComponentType::CurrentSourcePrbs => {
            StimulusFamily::Prbs.plain_name()
        }
        ComponentType::VoltageSourceMultiTone | ComponentType::CurrentSourceMultiTone => {
            StimulusFamily::MultiTone.plain_name()
        }
        _ => return None,
    })
}

const fn is_voltage_source(kind: ComponentType) -> bool {
    matches!(
        kind,
        ComponentType::VoltageSource
            | ComponentType::VoltageSourceAc
            | ComponentType::VoltageSourcePulse
            | ComponentType::VoltageSourceSin
            | ComponentType::VoltageSourcePwl
            | ComponentType::VoltageSourcePwlFile
            | ComponentType::VoltageSourceExp
            | ComponentType::VoltageSourceSffm
            | ComponentType::VoltageSourceAm
            | ComponentType::VoltageSourcePat
            | ComponentType::VoltageSourceNoise
            | ComponentType::VoltageSourceRandom
            | ComponentType::VoltageSourcePrbs
            | ComponentType::VoltageSourceMultiTone
    )
}

/// What one source is, in the words a narrow column has room for:
/// `V · Sinusoidal · 1 kHz` — the quantity, the waveform family, and the one number
/// that tells two sources of that family apart.
///
/// Derived from a component rather than from a definition, so the Component
/// shelf's stimulus rows, which ask it about the instance a definition would
/// realize to, cannot describe a card differently from the Excitations rows
/// its adopters get. `None` for anything that is not an independent source.
#[must_use]
pub fn source_identity_line(component: &Component) -> Option<String> {
    let family = source_family(component.kind)?;
    let quantity = if is_voltage_source(component.kind) {
        "V"
    } else {
        "I"
    };
    let figure = source_key_figure(component);
    Some(if figure.is_empty() {
        format!("{quantity} \u{00b7} {family}")
    } else {
        format!("{quantity} \u{00b7} {family} \u{00b7} {figure}")
    })
}

/// The one number that tells two sources of the same family apart, on its own.
///
/// [`source_identity_line`] is this number with the quantity and the family in
/// front of it, which is what a column with no other context needs. A list
/// already grouped by family states the family in the group label, so its rows
/// need the number alone — and deriving it a second time there is how two
/// surfaces come to disagree about what identifies a source.
///
/// Empty when the family has no such number, which the callers render as the
/// absence it is rather than as a blank field.
#[must_use]
pub fn source_key_figure(component: &Component) -> String {
    source_key_figure_spelled(component, deck_spelling)
}

/// [`source_key_figure`] with the caller's own spelling of the number.
///
/// *Which* number identifies a family is one fact and lives here. How a number
/// is written is not that fact: a deck column writes `2us` because that is what
/// a card holds, and an instrument surface writes `2 µs` because that is what
/// every axis and readout beside it writes. Handing the spelling in keeps the
/// one table of families from being copied to gain a space.
#[must_use]
pub fn source_key_figure_spelled(component: &Component, spell: fn(f64, &str) -> String) -> String {
    if source_family(component.kind).is_none() {
        return String::new();
    }
    let params = crate::state::parse_params_string(&component.params);
    key_figure(component, &params).spelled(spell)
}

/// The spelling a netlist column uses: the deck's own suffixes, no space.
fn deck_spelling(value: f64, unit: &str) -> String {
    format!("{}{unit}", crate::state::format_engineering(value))
}

/// The one number that tells two sources of a family apart, kept as a number
/// until a surface spells it.
///
/// A row carries the number rather than its words because two surfaces spell
/// one number two ways: a deck column writes `3.3V`, and a page whose readouts
/// follow the reader's significant digits writes `3.3 V`. Words a spelling
/// does not change — a design variable, a point count, a file name — are kept
/// as words.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum KeyFigure {
    /// The family has no such number, or the source does not state it.
    #[default]
    None,
    /// `PER 2 µs`, or `1 V AC`: `label` before the number, `after` behind it.
    Number {
        label: &'static str,
        value: f64,
        unit: &'static str,
        after: &'static str,
    },
    /// Words that are not a number.
    Words(String),
}

impl KeyFigure {
    /// Whether there is no figure to state.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        matches!(self, Self::None)
    }

    /// The figure, its number spelled by `spell`.
    #[must_use]
    pub fn spelled(&self, spell: impl Fn(f64, &str) -> String) -> String {
        match self {
            Self::None => String::new(),
            Self::Number {
                label,
                value,
                unit,
                after,
            } => {
                let number = spell(*value, unit);
                if label.is_empty() {
                    format!("{number}{after}")
                } else {
                    format!("{label} {number}{after}")
                }
            }
            Self::Words(words) => words.clone(),
        }
    }
}

/// The deck's spelling, which is what a netlist column and a search over one
/// match.
impl std::fmt::Display for KeyFigure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.spelled(deck_spelling))
    }
}

/// `Sinusoidal · 1 kHz`: a family and its figure, or the family alone.
fn identity_words(family: &str, figure: &KeyFigure, spell: impl Fn(f64, &str) -> String) -> String {
    if figure.is_empty() {
        family.to_owned()
    } else {
        format!("{family} \u{00b7} {}", figure.spelled(spell))
    }
}

/// The quantity this source drives, as a unit symbol for an axis or a readout.
#[must_use]
pub fn source_unit(component: &Component) -> &'static str {
    if is_voltage_source(component.kind) {
        "V"
    } else {
        "A"
    }
}

/// The one number that tells two sources of the same family apart.
///
/// Which number that is differs by family: a pulse train is identified by its
/// period, a sinusoid by its frequency, a modulated source by its carrier. The
/// value is re-formatted rather than echoed so a row reads the same whether the
/// field was typed as `1e6` or `1Meg`.
fn key_figure(component: &Component, params: &HashMap<String, String>) -> KeyFigure {
    let quantity = source_unit(component);
    let figure = |key: &str, label: &'static str, unit: &'static str| -> Option<KeyFigure> {
        let raw = params.get(key)?;
        let value = crate::quantity::parse_engineering_value(raw).ok()?;
        Some(KeyFigure::Number {
            label,
            value,
            unit,
            after: "",
        })
    };
    let words = |words: String| {
        if words.is_empty() {
            KeyFigure::None
        } else {
            KeyFigure::Words(words)
        }
    };
    match component.kind {
        // A level held by a design variable is named rather than left blank:
        // `{VSUP}` is the one fact that tells two supply definitions apart, and
        // the netlister, not this row, is who resolves it.
        ComponentType::VoltageSource | ComponentType::CurrentSource => {
            crate::quantity::parse_engineering_value(&component.value)
                .ok()
                .map(|value| KeyFigure::Number {
                    label: "",
                    value,
                    unit: quantity,
                    after: "",
                })
                .or_else(|| {
                    crate::simulation::stimulus_realize::design_variable(&component.value)
                        .map(|variable| KeyFigure::Words(format!("{{{variable}}}")))
                })
                .unwrap_or_default()
        }
        ComponentType::VoltageSourceAc | ComponentType::CurrentSourceAc => {
            crate::quantity::parse_engineering_value(&component.value)
                .ok()
                .map(|value| KeyFigure::Number {
                    label: "",
                    value,
                    unit: quantity,
                    after: " AC",
                })
                .unwrap_or_default()
        }
        ComponentType::VoltageSourcePulse | ComponentType::CurrentSourcePulse => {
            figure("per", "PER", "s")
                .or_else(|| figure("period", "PER", "s"))
                .or_else(|| figure("pw", "PW", "s"))
                .unwrap_or_default()
        }
        ComponentType::VoltageSourceSin | ComponentType::CurrentSourceSin => {
            figure("freq", "", "Hz").unwrap_or_default()
        }
        ComponentType::VoltageSourceExp | ComponentType::CurrentSourceExp => {
            figure("tau1", "TAU1", "s").unwrap_or_default()
        }
        ComponentType::VoltageSourceSffm
        | ComponentType::CurrentSourceSffm
        | ComponentType::VoltageSourceAm
        | ComponentType::CurrentSourceAm => figure("fc", "FC", "Hz").unwrap_or_default(),
        ComponentType::VoltageSourcePat | ComponentType::CurrentSourcePat => {
            figure("tsample", "TSAMPLE", "s").unwrap_or_default()
        }
        ComponentType::VoltageSourceNoise | ComponentType::CurrentSourceNoise => {
            figure("nt", "NT", "s").unwrap_or_default()
        }
        ComponentType::VoltageSourceRandom | ComponentType::CurrentSourceRandom => {
            figure("ts", "TS", "s").unwrap_or_default()
        }
        ComponentType::VoltageSourcePrbs | ComponentType::CurrentSourcePrbs => {
            figure("rate", "RATE", "bit/s").unwrap_or_default()
        }
        ComponentType::VoltageSourceMultiTone | ComponentType::CurrentSourceMultiTone => {
            figure("freq", "", "Hz").unwrap_or_default()
        }
        ComponentType::VoltageSourcePwl | ComponentType::CurrentSourcePwl => {
            let data = params
                .get("pwl_data")
                .map(String::as_str)
                .filter(|data| !data.trim().is_empty())
                .unwrap_or(component.value.as_str());
            let points = rspice_design::properties::pwl_table::tokens(data).len() / 2;
            if points == 0 {
                KeyFigure::None
            } else {
                KeyFigure::Words(format!(
                    "{points} point{}",
                    if points == 1 { "" } else { "s" }
                ))
            }
        }
        ComponentType::VoltageSourcePwlFile | ComponentType::CurrentSourcePwlFile => words(
            params
                .get("file")
                .map(String::as_str)
                .filter(|path| !path.trim().is_empty())
                .unwrap_or(component.value.as_str())
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default()
                .to_owned(),
        ),
        _ => KeyFigure::None,
    }
}

/// The same map for one cell view of a frozen projection.
///
/// Built on `projection_nets`, which resolves the hierarchy the way the run
/// does and is itself retained by the projection — so the terminals a source
/// inside a child master reports are the nets of that master, named as the
/// deck names them, rather than whatever the editor's own buffer would say.
pub(crate) fn projection_terminal_nets(
    libraries: &LibraryManager,
    projection: &DesignProjection,
    cell_view_key: &str,
) -> HashMap<(u64, String), String> {
    keyed_by_terminal(
        projection_nets(libraries.catalog(), projection, cell_view_key)
            .iter()
            .cloned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simulation::plan::AnalysisKind;
    use crate::state::Point;

    fn source(id: u64, kind: ComponentType, name: &str, params: &str) -> Component {
        let mut component = Component::new(id, kind, Point::origin()).with_name_value(name, "0");
        component.params = params.to_owned();
        component
    }

    fn schematic_with(components: Vec<Component>) -> SchematicState {
        let mut schematic = SchematicState::default();
        schematic.document_mut_for_test().components = components;
        schematic
    }

    /// An RF port with no value of its own, which is how one is placed.
    fn port(id: u64, name: &str, params: &str) -> Component {
        let mut component =
            Component::new(id, ComponentType::RfPort, Point::origin()).with_name_value(name, "");
        component.params = params.to_owned();
        component
    }

    /// A local data-file source whose file is not there is refused on the
    /// page as the run refuses it, and one whose file the project's data
    /// folder holds states the file as the source names it, not where this
    /// machine found it.
    #[test]
    fn a_data_file_the_run_cannot_read_is_refused_and_one_it_reads_is_named_as_written() {
        let folder =
            std::env::temp_dir().join(format!("rspice-placed-table-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        std::fs::write(folder.join("present.csv"), "0 0\n1e-6 1\n").expect("the table");
        let schematic = schematic_with(vec![
            source(
                1,
                ComponentType::VoltageSourcePwlFile,
                "V1",
                "file=present.csv",
            ),
            source(
                2,
                ComponentType::VoltageSourcePwlFile,
                "V2",
                "file=absent.csv",
            ),
        ]);
        let listed = placed_sources(&schematic, &StimulusLibrary::default(), Some(&folder), None);
        let card = |reference: &str| {
            listed
                .iter()
                .find(|source| source.reference == reference)
                .unwrap_or_else(|| panic!("{reference} is listed"))
                .card
                .clone()
        };
        let present = card("V1").expect("a file the data folder holds is read");
        assert!(present.contains("present.csv"), "{present}");
        assert!(
            !present.contains(&*folder.to_string_lossy()),
            "the card names the file as the source does: {present}"
        );
        let absent = card("V2").expect_err("a missing file is refused");
        assert!(absent.contains("absent.csv"), "{absent}");
        let _ = std::fs::remove_dir_all(&folder);
    }

    fn sp_plan(enabled: bool) -> SimulationPlan {
        let mut plan = SimulationPlan::empty();
        let (sp, _) = plan
            .insert(AnalysisKind::SParameter)
            .expect("an S-parameter analysis inserts");
        plan.set_enabled(sp, enabled)
            .expect("the fixture S-parameter analysis takes its enabled flag");
        plan
    }

    #[test]
    fn only_independent_sources_are_listed() {
        let schematic = schematic_with(vec![
            source(1, ComponentType::VoltageSourceSin, "V1", "freq=1k"),
            source(2, ComponentType::Resistor, "R1", ""),
            source(3, ComponentType::Vcvs, "E1", ""),
            source(4, ComponentType::CurrentSourcePulse, "I1", "per=1m"),
            port(5, "P1", "port=1"),
        ]);
        let listed = placed_sources(&schematic, &StimulusLibrary::default(), None, None);
        let references: Vec<&str> = listed
            .iter()
            .map(|source| source.reference.as_str())
            .collect();
        assert_eq!(references, vec!["I1", "V1"]);
    }

    /// The Excitations rail counts as a designer counts: V2 before V10.
    #[test]
    fn sources_are_listed_in_counting_order() {
        let schematic = schematic_with(
            ["V10", "V2", "V1"]
                .into_iter()
                .zip(1..)
                .map(|(name, id)| source(id, ComponentType::VoltageSourceSin, name, "freq=1k"))
                .collect(),
        );
        let listed = placed_sources(&schematic, &StimulusLibrary::default(), None, None);
        let references: Vec<&str> = listed
            .iter()
            .map(|source| source.reference.as_str())
            .collect();
        assert_eq!(references, vec!["V1", "V2", "V10"]);
    }

    /// The list an S-parameter testbench is made of.
    ///
    /// A port is excluded from `placed_sources` above and was in no list at
    /// all, so a design whose every excitation is a placed port reported that
    /// it places none.
    #[test]
    fn a_placed_port_is_listed_with_its_number_impedance_and_mode() {
        let schematic = schematic_with(vec![
            source(1, ComponentType::Resistor, "R1", ""),
            port(2, "P1", "port=2 z0=5e1"),
        ]);
        let listed = placed_rf_ports(&schematic, None);
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(listed[0].reference, "P1");
        assert_eq!(listed[0].port_number, 2);
        assert_eq!(listed[0].z0, "50", "5e1 and 50 are one impedance");
        assert_eq!(listed[0].mode, RfPortMode::Termination);
        assert_eq!(listed[0].summary(), "term \u{00b7} Z0 50");
        assert_eq!(listed[0].quantity(), "P");
    }

    /// A port with no `port` parameter is port 1, which is the registry's own
    /// default, and a port number below the registry's floor is not a port
    /// number.
    #[test]
    fn a_port_number_defaults_to_the_registrys_own_default() {
        let schematic = schematic_with(vec![port(1, "P1", ""), port(2, "P2", "port=0")]);
        let listed = placed_rf_ports(&schematic, None);
        assert_eq!(listed[0].port_number, 1);
        assert_eq!(listed[1].port_number, 1);
        assert_eq!(listed[0].z0, "50", "an unstated impedance is 50");
    }

    /// Each of the four things a port element can be, in the netlist
    /// generator's own precedence.
    #[test]
    fn a_ports_mode_follows_the_source_spec_the_card_would_carry() {
        let schematic = schematic_with(vec![
            port(1, "P1", "port=1 pwr=-10 ac_mag=1 dc=2"),
            port(2, "P2", "port=2 ac_mag=1 dc=2"),
            port(3, "P3", "port=3 dc=2"),
            port(4, "P4", "port=4"),
            // Every spelling of zero is the absence of the spec, because the
            // port it describes is electrically a termination.
            port(5, "P5", "port=5 pwr=0 ac_mag=0.0 dc=-0"),
        ]);
        let modes: Vec<RfPortMode> = placed_rf_ports(&schematic, None)
            .iter()
            .map(|port| port.mode)
            .collect();
        assert_eq!(
            modes,
            vec![
                RfPortMode::PowerDrive,
                RfPortMode::AcDrive,
                RfPortMode::DcBias,
                RfPortMode::Termination,
                RfPortMode::Termination,
            ]
        );
    }

    /// The emitted card takes its DC from the component's value when the
    /// parameter is unset, so a port biased that way is not a termination.
    #[test]
    fn a_port_biased_through_its_value_field_is_not_a_termination() {
        let component =
            Component::new(1, ComponentType::RfPort, Point::origin()).with_name_value("P1", "2");
        let listed = placed_rf_ports(&schematic_with(vec![component]), None);
        assert_eq!(listed[0].mode, RfPortMode::DcBias);
    }

    /// One entry per pin, in pin order, exactly as a source's row reports its
    /// terminals.
    ///
    /// Every pin gets a name here even with nothing drawn against it, because
    /// `design_nets` names the degenerate one-terminal net a lone pin forms;
    /// `unconnected` is what [`terminal_nets`] reports for a pin the net map
    /// does not carry at all. The port list must not invent a different answer
    /// from the source list directly above it in the same table.
    #[test]
    fn a_ports_terminals_are_reported_in_pin_order() {
        let schematic = schematic_with(vec![port(1, "P1", "port=1")]);
        let listed = placed_rf_ports(&schematic, None);
        assert_eq!(
            listed[0].nets.len(),
            schematic.document().components[0]
                .terminal_positions()
                .len()
        );
        assert!(
            listed[0].nets.iter().all(|net| !net.is_empty()),
            "{:?}",
            listed[0].nets
        );
    }

    /// Port-number order, not drawing order: the list reads the way the
    /// S-parameter matrix it feeds is indexed.
    #[test]
    fn ports_are_listed_in_port_number_order() {
        let schematic = schematic_with(vec![
            port(1, "PB", "port=2"),
            port(2, "PC", "port=1"),
            port(3, "PA", "port=1"),
        ]);
        let references: Vec<String> = placed_rf_ports(&schematic, None)
            .into_iter()
            .map(|port| port.reference)
            .collect();
        assert_eq!(references, vec!["PA", "PC", "PB"]);
    }

    /// Two ports claiming one number is a design defect this list reports
    /// rather than refuses: which of them an `.sp` run would address is the
    /// dispatching surface's answer, and it needs the collision set to give it.
    #[test]
    fn a_repeated_port_number_is_reported_as_a_collision() {
        let schematic = schematic_with(vec![
            port(1, "P1", "port=1"),
            port(2, "P2", "port=3"),
            port(3, "P3", "port=3"),
            port(4, "P4", "port=2"),
            port(5, "P5", "port=2"),
        ]);
        let listed = placed_rf_ports(&schematic, None);
        assert_eq!(listed.len(), 5, "every port is still listed");
        assert_eq!(duplicate_port_numbers(&listed), vec![2, 3]);

        let unique = schematic_with(vec![port(1, "P1", "port=1"), port(2, "P2", "port=2")]);
        assert!(duplicate_port_numbers(&placed_rf_ports(&unique, None)).is_empty());
    }

    /// An `.sp` run indexes the ports the design places; it names none of them
    /// in its draft, so the binding is recorded against all of them. An
    /// independent source it reads only for the operating point.
    #[test]
    fn an_s_parameter_analysis_reads_every_placed_port() {
        let schematic = schematic_with(vec![
            port(1, "P1", "port=1"),
            port(2, "P2", "port=2"),
            source(3, ComponentType::VoltageSourcePulse, "V1", "per=1m"),
        ]);
        let plan = sp_plan(true);
        let listed = placed_rf_ports(&schematic, Some(&plan));
        assert!(
            listed.iter().all(|port| port
                .consumers
                .iter()
                .all(|consumer| consumer.role == "S-parameter port")
                && port.is_read()),
            "{listed:?}"
        );
        let roles: Vec<_> =
            placed_sources(&schematic, &StimulusLibrary::default(), None, Some(&plan))[0]
                .consumers
                .iter()
                .map(|consumer| consumer.role)
                .collect();
        assert_eq!(
            roles,
            vec!["DC bias"],
            "an S-parameter run drives its ports, and reads an independent source only for the operating point it linearizes about"
        );
    }

    /// A disabled `.sp` run is not in the run the plan would dispatch, so the
    /// ports it would have indexed are terminations for its length. The row
    /// still names it, because re-enabling it is the one edit that changes the
    /// answer.
    #[test]
    fn a_disabled_s_parameter_analysis_is_listed_but_does_not_read_a_port() {
        let schematic = schematic_with(vec![port(1, "P1", "port=1")]);

        let listed = placed_rf_ports(&schematic, Some(&sp_plan(false)));
        assert_eq!(
            listed[0]
                .consumers
                .iter()
                .map(|consumer| consumer.role)
                .collect::<Vec<_>>(),
            vec!["S-parameter port"],
            "the disabled instance is still named"
        );
        assert!(!listed[0].is_read());

        let listed = placed_rf_ports(&schematic, Some(&sp_plan(true)));
        assert!(listed[0].is_read());
    }

    /// A transient loads a termination exactly as it loads a resistor, which is
    /// not readership: if it were, every plan would read every port and the
    /// unread state would say nothing at all.
    #[test]
    fn a_plan_that_names_no_port_reader_reads_no_port() {
        let plan = SimulationPlan::new();
        let schematic = schematic_with(vec![port(1, "P1", "port=1")]);
        let listed = placed_rf_ports(&schematic, Some(&plan));
        assert!(listed[0].consumers.is_empty(), "{:?}", listed[0].consumers);
    }

    #[test]
    fn a_row_states_its_family_and_one_figure() {
        let schematic = schematic_with(vec![source(
            1,
            ComponentType::VoltageSourceSin,
            "V1",
            "freq=1000",
        )]);
        let listed = placed_sources(&schematic, &StimulusLibrary::default(), None, None);
        assert_eq!(listed[0].summary(), "Sinusoidal · 1kHz");
        assert_eq!(listed[0].quantity(), "V");
    }

    /// A DC source is authored with its unit far more often than without it, so
    /// `5V` reads as its figure: the page whose one job is to say what drives
    /// the circuit never shows the bare word `DC` for it.
    #[test]
    fn a_dc_row_states_a_value_authored_with_its_unit() {
        let component = Component::new(1, ComponentType::VoltageSource, Point::origin())
            .with_name_value("V1", "5V");
        let listed = placed_sources(
            &schematic_with(vec![component]),
            &StimulusLibrary::default(),
            None,
            None,
        );
        assert_eq!(listed[0].summary(), "DC / AC · 5V");
    }

    /// The ampere that made atto unaffordable: `1A` is one ampere on every
    /// surface that reads it, not 1e-18.
    #[test]
    fn a_current_source_authored_in_amperes_reads_as_amperes() {
        let component = Component::new(1, ComponentType::CurrentSource, Point::origin())
            .with_name_value("I1", "1A");
        let listed = placed_sources(
            &schematic_with(vec![component]),
            &StimulusLibrary::default(),
            None,
            None,
        );
        assert_eq!(listed[0].summary(), "DC / AC · 1A");
        assert_eq!(listed[0].quantity(), "I");
    }

    /// Parameter figures carry units too: a pulse period authored `1ms` and a
    /// sinusoid frequency authored `10kHz` both fill the row's figure.
    #[test]
    fn a_parameter_figure_authored_with_its_unit_reaches_the_row() {
        let schematic = schematic_with(vec![
            source(1, ComponentType::CurrentSourcePulse, "I1", "per=1ms"),
            source(2, ComponentType::VoltageSourceSin, "V1", "freq=10kHz"),
        ]);
        let listed = placed_sources(&schematic, &StimulusLibrary::default(), None, None);
        let summaries: Vec<String> = listed.iter().map(PlacedSource::summary).collect();
        assert_eq!(summaries, vec!["Pulse · PER 1ms", "Sinusoidal · 10kHz"]);
    }

    /// The point list is the primary property, so it lives in `value` rather
    /// than in the parameter string, and the count has to read it from there.
    #[test]
    fn a_pwl_row_counts_its_points() {
        let component = Component::new(1, ComponentType::VoltageSourcePwl, Point::origin())
            .with_name_value("V1", "0 0 1u 1 2u 0");
        let listed = placed_sources(
            &schematic_with(vec![component]),
            &StimulusLibrary::default(),
            None,
            None,
        );
        assert_eq!(listed[0].summary(), "PWL · 3 points");
    }

    /// One entry per pin, in pin order, so the two terminals of a source line
    /// up with the columns that show them however the design is wired.
    #[test]
    fn every_terminal_is_reported_in_pin_order() {
        let schematic = schematic_with(vec![source(
            1,
            ComponentType::VoltageSourceSin,
            "V1",
            "freq=1k",
        )]);
        let listed = placed_sources(&schematic, &StimulusLibrary::default(), None, None);
        let pins = listed[0].nets.len();
        assert_eq!(
            pins,
            schematic.document().components[0]
                .terminal_positions()
                .len()
        );
        assert!(
            listed[0].nets.iter().all(|net| !net.is_empty()),
            "{:?}",
            listed[0].nets
        );
    }

    /// A source with no AC magnitude is not excited by an AC run, so it must
    /// not be reported as one of that analysis's inputs.
    #[test]
    fn ac_excitation_follows_the_instance_and_not_the_analysis() {
        let mut params = HashMap::new();
        assert!(!carries_ac_excitation(
            &params,
            ComponentType::VoltageSourceSin
        ));
        params.insert("ac".to_owned(), "0".to_owned());
        assert!(!carries_ac_excitation(
            &params,
            ComponentType::VoltageSourceSin
        ));
        params.insert("ac".to_owned(), "1".to_owned());
        assert!(carries_ac_excitation(
            &params,
            ComponentType::VoltageSourceSin
        ));
        assert!(carries_ac_excitation(
            &HashMap::new(),
            ComponentType::VoltageSourceAc
        ));
    }

    /// A source states the AC magnitude and phase it carries, as the card the
    /// run reads writes them: a DC supply with `ac=1` is a small-signal drive
    /// of 1 at 0 degrees, not a supply only.
    #[test]
    fn a_source_states_the_ac_magnitude_and_phase_its_card_carries() {
        let mut ac_source = Component::new(4, ComponentType::VoltageSourceAc, Point::origin())
            .with_name_value("VAC", "2");
        ac_source.params = "phase=45".to_owned();
        let schematic = schematic_with(vec![
            source(1, ComponentType::VoltageSource, "VDD", ""),
            source(2, ComponentType::VoltageSource, "VIN", "ac=1"),
            source(
                3,
                ComponentType::VoltageSourceSin,
                "VS",
                "freq=1k ac=10m acphase=90",
            ),
            ac_source,
            source(5, ComponentType::VoltageSource, "VZ", "ac=0"),
        ]);
        let listed = placed_sources(&schematic, &StimulusLibrary::default(), None, None);
        let source = |reference: &str| {
            listed
                .iter()
                .find(|source| source.reference == reference)
                .expect("the fixture places the source")
        };
        let drive = |reference: &str| {
            let source = source(reference);
            (source.ac_magnitude.as_str(), source.ac_phase.as_str())
        };

        assert_eq!(drive("VDD"), ("", ""));
        assert_eq!(drive("VZ"), ("", ""), "a zero magnitude is no AC drive");
        assert_eq!(drive("VIN"), ("1", "0"));
        assert_eq!(drive("VS"), ("10m", "90"));
        assert_eq!(drive("VAC"), ("2", "45"));
        for reference in ["VIN", "VS", "VAC"] {
            let (magnitude, phase) = drive(reference);
            let card = source(reference)
                .card
                .as_deref()
                .expect("the source writes a card");
            assert!(
                card.contains(&format!("AC {magnitude} {phase}")),
                "{reference}: {card}"
            );
        }
    }

    /// A distortion run is not an AC run with harmonics bolted on.
    ///
    /// Its excitation comes only from `DISTOF1`/`DISTOF2` annotations
    /// (`rspice-core` `engine::distortion::build_distortion_rhs` skips a source
    /// whose spec carries no tone and refuses a run whose vector is zero), so
    /// an AC magnitude — or a distortion magnitude of zero, which is the
    /// absence of the tone — claims nothing, and a source carrying only the
    /// second tone is read by exactly the runs that request a second-tone
    /// ratio.
    #[test]
    fn a_distortion_run_claims_the_sources_carrying_its_tones() {
        let mut plan = SimulationPlan::empty();
        let (disto, _) = plan
            .insert(AnalysisKind::Disto)
            .expect("a distortion analysis inserts");
        let schematic = schematic_with(vec![
            source(1, ComponentType::VoltageSourceAc, "V1", "distof1_mag=0"),
            source(
                2,
                ComponentType::VoltageSourceSin,
                "V2",
                "ac=1 freq=1k distof1_mag=1m",
            ),
            source(3, ComponentType::VoltageSource, "V3", "distof2_mag=2m"),
        ]);

        let roles = |listed: &[PlacedSource], index: usize| -> Vec<&'static str> {
            listed[index]
                .consumers
                .iter()
                .map(|consumer| consumer.role)
                .collect()
        };

        let listed = placed_sources(&schematic, &StimulusLibrary::default(), None, Some(&plan));
        assert_eq!(
            roles(&listed, 0),
            vec!["DC bias"],
            "an AC magnitude and a zero tone do not drive a distortion run; its \
             operating point still reads the source"
        );
        assert_eq!(roles(&listed, 1), vec!["distortion drive"]);
        assert_eq!(
            roles(&listed, 2),
            vec!["DC bias"],
            "a single-tone run never builds the DISTOF2 vector"
        );

        plan.edit(disto, |draft| {
            let AnalysisDraft::Disto(draft) = draft else {
                panic!("expected a Disto draft");
            };
            draft.f2_over_f1 = "0.9".to_owned();
        })
        .expect("Disto draft edits");
        let listed = placed_sources(&schematic, &StimulusLibrary::default(), None, Some(&plan));
        assert_eq!(
            roles(&listed, 2),
            vec!["distortion drive"],
            "a two-tone run reads its second-tone source"
        );
    }

    #[test]
    fn a_plan_field_matches_its_instance_case_insensitively() {
        assert!(names("v1", "V1"));
        assert!(names(" V1 ", "V1"));
        assert!(!names("", "V1"));
        assert!(!names("V10", "V1"));
    }

    /// The tone list is the one control a PSS run has over which sources define
    /// its period, so a source named there is the least "unread" row on the
    /// page. Before this arm existed it rendered as `not read`.
    #[test]
    fn a_pss_tone_source_resolves_to_its_pss_analysis() {
        let mut plan = SimulationPlan::empty();
        let (pss, _) = plan.insert(AnalysisKind::Pss).expect("PSS inserts");
        plan.edit(pss, |draft| {
            let AnalysisDraft::Pss(draft) = draft else {
                panic!("expected a PSS draft");
            };
            draft.osc_mode = false;
            draft.tone_sources = "VLO, V1".to_owned();
        })
        .expect("PSS draft edits");
        let schematic = schematic_with(vec![
            source(1, ComponentType::VoltageSourceSin, "V1", "freq=1k"),
            source(2, ComponentType::VoltageSourceSin, "V2", "freq=1k"),
        ]);
        let listed = placed_sources(&schematic, &StimulusLibrary::default(), None, Some(&plan));
        assert_eq!(
            listed[0]
                .consumers
                .iter()
                .map(|consumer| consumer.role)
                .collect::<Vec<_>>(),
            vec!["PSS tone"],
            "V1 is named in the tone list"
        );
        assert_eq!(
            listed[1].consumers[0].role, "DC bias",
            "V2 is not named; the PSS's DC start reads it"
        );
    }

    #[test]
    fn an_envelope_modulation_source_resolves_to_its_envelope_analysis() {
        let mut plan = SimulationPlan::empty();
        let (envelope, _) = plan
            .insert(AnalysisKind::Envelope)
            .expect("Envelope inserts");
        plan.edit(envelope, |draft| {
            let AnalysisDraft::Envelope(draft) = draft else {
                panic!("expected an Envelope draft");
            };
            draft.modulation_sources = "VMOD;V1".to_owned();
        })
        .expect("Envelope draft edits");
        let schematic = schematic_with(vec![
            source(1, ComponentType::VoltageSourceSin, "V1", "freq=1k"),
            source(2, ComponentType::VoltageSourceSin, "V2", "freq=1k"),
        ]);
        let listed = placed_sources(&schematic, &StimulusLibrary::default(), None, Some(&plan));
        assert_eq!(
            listed[0].consumers[0].role, "envelope modulation source",
            "V1 is named in the modulation list"
        );
        assert_eq!(
            listed[1].consumers[0].role, "envelope transient drive",
            "an envelope run is still a transient, and a transient reads every \
             source it is not told about"
        );
    }

    /// A transient re-evaluates every source at every accepted timestep
    /// (`VoltageSources::update_transient_rhs`), so a PULSE in a transient-only
    /// plan is read by that transient. The page said `not read`.
    #[test]
    fn a_pulse_in_a_transient_only_plan_is_read() {
        let plan = SimulationPlan::new();
        assert_eq!(
            plan.instances().len(),
            1,
            "a fresh plan holds one transient"
        );
        let schematic = schematic_with(vec![source(
            1,
            ComponentType::VoltageSourcePulse,
            "V1",
            "per=1m pw=100u",
        )]);
        let listed = placed_sources(&schematic, &StimulusLibrary::default(), None, Some(&plan));
        assert_eq!(
            listed[0]
                .consumers
                .iter()
                .map(|consumer| consumer.role)
                .collect::<Vec<_>>(),
            vec!["transient drive"]
        );
    }

    /// An operating point reads every source's DC value
    /// (`rspice-core` `engine::source_values::extract_dc_value` matches every
    /// `SourceSpec`), including the initial value of a waveform it never sweeps.
    #[test]
    fn an_operating_point_reads_every_placed_source() {
        let mut plan = SimulationPlan::empty();
        plan.insert(AnalysisKind::OperatingPoint)
            .expect("OP inserts");
        let schematic = schematic_with(vec![
            source(1, ComponentType::VoltageSourcePulse, "V1", "per=1m"),
            source(2, ComponentType::CurrentSourceSin, "I1", "freq=1k"),
        ]);
        let listed = placed_sources(&schematic, &StimulusLibrary::default(), None, Some(&plan));
        assert!(
            listed.iter().all(|source| source
                .consumers
                .iter()
                .any(|consumer| consumer.role == "DC bias")),
            "{listed:?}"
        );
    }

    /// An AC analysis solves an operating point before it sweeps, and that
    /// operating point reads every source's DC value: the supply that carries
    /// no AC magnitude is read for its bias, and the source that carries one
    /// is read as the excitation.
    #[test]
    fn an_ac_only_plan_reads_every_source() {
        let mut plan = SimulationPlan::empty();
        plan.insert(AnalysisKind::Ac).expect("AC inserts");
        let schematic = schematic_with(vec![
            source(1, ComponentType::VoltageSource, "VDD", ""),
            source(2, ComponentType::VoltageSourceSin, "VIN", "ac=1 freq=1k"),
        ]);
        let listed = placed_sources(&schematic, &StimulusLibrary::default(), None, Some(&plan));
        let roles = |reference: &str| -> Vec<&'static str> {
            listed
                .iter()
                .find(|source| source.reference == reference)
                .expect("the fixture places the source")
                .consumers
                .iter()
                .map(|consumer| consumer.role)
                .collect()
        };
        assert_eq!(roles("VDD"), vec!["DC bias"]);
        assert_eq!(roles("VIN"), vec!["AC excitation"]);
        assert!(listed.iter().all(PlacedSource::is_read), "{listed:?}");
    }

    /// Every analysis the plan can hold solves an operating point — itself,
    /// as the DC start of a periodic or transient solve, or inside the analysis
    /// it repeats — so every one of them reads a supply no analysis names, and
    /// each reads it once.
    #[test]
    fn every_analysis_reads_every_sources_dc_value() {
        let schematic = schematic_with(vec![source(1, ComponentType::VoltageSource, "VDD", "")]);
        for kind in AnalysisKind::ALL {
            let mut plan = SimulationPlan::empty();
            plan.insert(kind).expect("every kind inserts");
            let listed = placed_sources(&schematic, &StimulusLibrary::default(), None, Some(&plan));
            assert!(listed[0].is_read(), "{kind:?} does not read VDD");
            assert_eq!(
                listed[0].consumers.len(),
                1,
                "{kind:?} reads VDD once: {:?}",
                listed[0].consumers
            );
        }
    }

    /// The unread state is a plan with no enabled analysis: nothing runs, so
    /// nothing reads the source.
    #[test]
    fn a_source_is_unread_only_when_no_enabled_analysis_runs() {
        let schematic = schematic_with(vec![source(
            1,
            ComponentType::VoltageSourcePulse,
            "V1",
            "per=1m",
        )]);
        let empty = placed_sources(
            &schematic,
            &StimulusLibrary::default(),
            None,
            Some(&SimulationPlan::empty()),
        );
        assert!(empty[0].consumers.is_empty(), "{:?}", empty[0].consumers);

        let mut plan = SimulationPlan::empty();
        let (ac, _) = plan.insert(AnalysisKind::Ac).expect("AC inserts");
        plan.set_enabled(ac, false)
            .expect("the fixture AC disables");
        let listed = placed_sources(&schematic, &StimulusLibrary::default(), None, Some(&plan));
        assert!(!listed[0].is_read(), "{:?}", listed[0].consumers);
    }

    /// Both list-valued fields are split by their drafts on separators a source
    /// reference can never contain, so one matcher accepts exactly both.
    #[test]
    fn a_list_valued_plan_field_matches_any_of_its_items() {
        assert!(names_any("VLO, V1", "v1"));
        assert!(names_any("VLO;V1", "V1"));
        assert!(names_any("VLO V1", "V1"));
        assert!(names_any("VLO,\nV1", "V1"));
        assert!(!names_any("VLO, V10", "V1"));
        assert!(!names_any("", "V1"));
    }

    /// A disabled analysis is not a reader.
    ///
    /// The consumer walk read every instance the plan holds, so one disabled
    /// transient — a whole-design reader — marked every placed source "read".
    /// That is the exact opposite of the finding this list exists to surface:
    /// the run the plan would dispatch does not contain that analysis, so a
    /// source only it names is one the run drives without looking at.
    ///
    /// The row still lists it, dimmed, because re-enabling the instance is the
    /// one edit that changes the answer.
    #[test]
    fn a_disabled_analysis_is_listed_but_does_not_read_a_source() {
        let mut plan = SimulationPlan::empty();
        let (transient, _) = plan
            .insert(AnalysisKind::Transient)
            .expect("a transient inserts");
        plan.set_enabled(transient, false)
            .expect("the fixture transient disables");
        let schematic = schematic_with(vec![source(
            1,
            ComponentType::VoltageSourcePulse,
            "V1",
            "per=1m",
        )]);

        let listed = placed_sources(&schematic, &StimulusLibrary::default(), None, Some(&plan));

        assert_eq!(
            listed[0]
                .consumers
                .iter()
                .map(|consumer| consumer.role)
                .collect::<Vec<_>>(),
            vec!["transient drive"],
            "the disabled instance is still named"
        );
        assert!(
            !listed[0].is_read(),
            "a disabled instance is not in the run, so it does not read anything"
        );
        assert_eq!(
            listed[0].reading_consumers().count(),
            0,
            "and it is not one of the run's readers"
        );

        plan.set_enabled(transient, true)
            .expect("the fixture transient re-enables");
        let listed = placed_sources(&schematic, &StimulusLibrary::default(), None, Some(&plan));
        assert!(
            listed[0].is_read(),
            "re-enabling the instance is what makes the source read"
        );
        assert_eq!(listed[0].reading_consumers().count(), 1);
    }

    /// A list derived from one buffer states no occurrence, because it has no
    /// hierarchy to place the buffer in. That is not the root: the root is a
    /// claim about where the run reaches an instance, and this reading never
    /// asked.
    #[test]
    fn a_single_buffer_reading_claims_no_occurrence() {
        let schematic = schematic_with(vec![
            source(1, ComponentType::VoltageSourceSin, "V1", "freq=1k"),
            port(2, "P1", "port=1"),
        ]);
        assert_eq!(
            placed_sources(&schematic, &StimulusLibrary::default(), None, None)[0].occurrence,
            None
        );
        assert_eq!(placed_rf_ports(&schematic, None)[0].occurrence, None);
        // The column still states something, because a sheet read on its own
        // is being read as its own root.
        assert_eq!(
            placed_sources(&schematic, &StimulusLibrary::default(), None, None)[0]
                .occurrence_label(),
            "/"
        );
        assert_eq!(placed_rf_ports(&schematic, None)[0].occurrence_label(), "/");
    }

    /// What the whole design places, as opposed to what one sheet does.
    mod whole_design {
        use super::*;
        use crate::state::{
            Cell, Library, LibraryCellInstance, LibraryManager, Point, ProjectWorkspace, View,
            ViewType,
        };
        use rspice_simulation_contract::cost_probe::{Derivation, count, reset};

        /// One placed hierarchical instance, under the name the design gives
        /// it — which is the segment the occurrence path is spelled with.
        fn instance(id: u64, name: &str, cell: &str) -> Component {
            let mut component = Component::new(id, ComponentType::CellInstance, Point::origin())
                .with_library_cell(LibraryCellInstance::new("work", cell, "schematic"));
            component.name = name.to_owned();
            component
        }

        /// A workspace whose root drawing is `root` and whose `work` library
        /// holds one schematic master per entry of `masters`.
        struct Design {
            libraries: LibraryManager,
            workspace: ProjectWorkspace,
            active: CellViewRef,
            root: SchematicState,
        }

        impl Design {
            fn new(root: SchematicState, masters: &[(&str, SchematicState)]) -> Self {
                let mut libraries = LibraryManager::new();
                let mut work = Library::new("work");
                let mut workspace = ProjectWorkspace::default();
                for (cell, schematic) in masters {
                    let mut master = Cell::new(*cell);
                    master.add_view(View::new("schematic", ViewType::Schematic));
                    work.add_cell(master);
                    workspace.insert_schematic_editor(
                        CellViewRef::new("work", *cell, "schematic").key(),
                        schematic.clone(),
                    );
                }
                libraries.add_library(work);
                let active = workspace.content.active_view.clone();
                let mut top = Library::new(&active.library);
                let mut top_cell = Cell::new(&active.cell);
                top_cell.add_view(View::new(&active.view, ViewType::Schematic));
                top.add_cell(top_cell);
                libraries.add_library(top);
                workspace.insert_schematic_editor(active.key(), root.clone());
                Self {
                    libraries,
                    workspace,
                    active,
                    root,
                }
            }

            fn projection(&self) -> Arc<DesignProjection> {
                self.workspace
                    .configuration_execution_projection(&self.libraries, &self.active, &self.root)
                    .expect("the fixture design projects")
            }

            fn sources(&self, plan: Option<&SimulationPlan>) -> Vec<PlacedSource> {
                design_sources(
                    &self.libraries,
                    &StimulusLibrary::default(),
                    None,
                    &self.projection(),
                    plan,
                )
            }

            fn ports(&self, plan: Option<&SimulationPlan>) -> Vec<PlacedRfPort> {
                design_rf_ports(
                    &self.libraries,
                    &StimulusLibrary::default(),
                    None,
                    &self.projection(),
                    plan,
                )
            }
        }

        /// Every row's occurrence path and reference, in listed order.
        fn placements(sources: &[PlacedSource]) -> Vec<(String, &str)> {
            sources
                .iter()
                .map(|source| (source.occurrence_label(), source.reference.as_str()))
                .collect()
        }

        /// The finding this lane exists for: a source drawn inside a child
        /// master is netlisted, biases the circuit and is read by the
        /// analyses, and neither surface could see it.
        #[test]
        fn a_source_inside_a_child_master_is_listed_under_the_occurrence_that_reaches_it() {
            let mut root = SchematicState::default();
            root.document_mut_for_test().components.push(source(
                1,
                ComponentType::VoltageSource,
                "VDD",
                "",
            ));
            root.document_mut_for_test()
                .components
                .push(instance(2, "XAFE", "afe"));
            let mut child = SchematicState::default();
            child.document_mut_for_test().components.push(source(
                10,
                ComponentType::VoltageSourceSin,
                "V1",
                "freq=1k",
            ));

            let design = Design::new(root, &[("afe", child)]);

            assert_eq!(
                placements(&design.sources(None)),
                vec![("/".to_owned(), "VDD"), ("/XAFE".to_owned(), "V1")],
                "the design root's own source leads, and the child's states where it is"
            );
        }

        /// Per occurrence, not per drawing.
        ///
        /// A run flattens the hierarchy: one source drawn in a master two
        /// instances reach becomes `XA.V1` and `XB.V1`, across different
        /// nodes, biasing different devices, separately selectable. Listing
        /// the drawing once would state a number no run has, and would leave
        /// the reader no row to reach the second instance through.
        #[test]
        fn one_drawn_source_reached_twice_is_two_rows() {
            let mut root = SchematicState::default();
            root.document_mut_for_test()
                .components
                .push(instance(1, "XA", "afe"));
            root.document_mut_for_test()
                .components
                .push(instance(2, "XB", "afe"));
            let mut child = SchematicState::default();
            child.document_mut_for_test().components.push(source(
                10,
                ComponentType::VoltageSourceSin,
                "V1",
                "freq=1k",
            ));
            child
                .document_mut_for_test()
                .components
                .push(port(11, "P1", "port=1"));

            let design = Design::new(root, &[("afe", child)]);

            assert_eq!(
                placements(&design.sources(None)),
                vec![("/XA".to_owned(), "V1"), ("/XB".to_owned(), "V1")],
                "the deck carries one card per occurrence, so the page states one row per card"
            );
            let ports = design.ports(None);
            assert_eq!(
                ports
                    .iter()
                    .map(|port| (port.occurrence_label(), port.reference.as_str()))
                    .collect::<Vec<_>>(),
                vec![("/XA".to_owned(), "P1"), ("/XB".to_owned(), "P1")]
            );
            assert_eq!(
                duplicate_port_numbers(&ports),
                vec![1],
                "two occurrences claiming port 1 claim one index of one S-parameter matrix"
            );
        }

        /// The whole-design reading is what a plan is read against, so a
        /// source only a child master places is read by the plan's
        /// whole-design analyses exactly as a root-placed one is.
        #[test]
        fn a_child_master_source_is_read_by_the_plans_whole_design_analyses() {
            let mut root = SchematicState::default();
            root.document_mut_for_test()
                .components
                .push(instance(1, "XAFE", "afe"));
            let mut child = SchematicState::default();
            child.document_mut_for_test().components.push(source(
                10,
                ComponentType::VoltageSourcePulse,
                "V1",
                "per=1m",
            ));

            let design = Design::new(root, &[("afe", child)]);
            let listed = design.sources(Some(&SimulationPlan::new()));

            assert_eq!(
                listed[0]
                    .consumers
                    .iter()
                    .map(|consumer| consumer.role)
                    .collect::<Vec<_>>(),
                vec!["transient drive"]
            );
            assert!(listed[0].is_read());
        }

        /// A master that places no excitation is skipped before its nets are
        /// resolved, and a binding with no schematic behind it — a stop
        /// boundary, a SPICE or Verilog-A view — contributes nothing rather
        /// than an error.
        #[test]
        fn a_master_that_places_nothing_contributes_nothing() {
            let mut root = SchematicState::default();
            root.document_mut_for_test()
                .components
                .push(instance(1, "XEMPTY", "empty"));
            root.document_mut_for_test()
                .components
                .push(instance(2, "XGONE", "absent"));
            root.document_mut_for_test().components.push(source(
                3,
                ComponentType::VoltageSource,
                "V1",
                "",
            ));

            let design = Design::new(root, &[("empty", SchematicState::default())]);

            assert_eq!(
                placements(&design.sources(None)),
                vec![("/".to_owned(), "V1")]
            );
        }

        /// The walk is retained against the projection that decided it.
        ///
        /// Counted rather than read, because a rail that resolves the whole
        /// design twice a frame paints exactly the same pixels as one that
        /// resolves it once — the failure this probe exists for. The count is
        /// per build of the whole-design half, so an unchanged frame advances
        /// it not at all.
        #[test]
        fn the_whole_design_walk_is_not_repeated_for_one_projection() {
            let mut root = SchematicState::default();
            root.document_mut_for_test()
                .components
                .push(instance(1, "XA", "afe"));
            root.document_mut_for_test()
                .components
                .push(instance(2, "XB", "afe"));
            let mut child = SchematicState::default();
            child.document_mut_for_test().components.push(source(
                10,
                ComponentType::VoltageSourceSin,
                "V1",
                "freq=1k",
            ));
            let design = Design::new(root, &[("afe", child)]);
            let projection = design.projection();

            reset();
            let first = design_sources(
                &design.libraries,
                &StimulusLibrary::default(),
                None,
                &projection,
                None,
            );
            assert_eq!(count(Derivation::PlacedSources), 1, "the first call walks");

            let again = design_sources(
                &design.libraries,
                &StimulusLibrary::default(),
                None,
                &projection,
                None,
            );
            let ports = design_rf_ports(
                &design.libraries,
                &StimulusLibrary::default(),
                None,
                &projection,
                None,
            );
            assert_eq!(
                count(Derivation::PlacedSources),
                1,
                "a second reading of one projection re-walks nothing, and neither does the \
                 other list"
            );
            assert_eq!(placements(&first), placements(&again));
            assert!(ports.is_empty());

            // The one thing that must invalidate it: a design the workspace
            // digests differently is a different projection, and a different
            // projection is a different answer.
            let mut edited = design;
            edited.root.document_mut_for_test().components.push(source(
                4,
                ComponentType::VoltageSource,
                "VDD",
                "",
            ));
            let moved = edited.projection();
            assert!(
                !Arc::ptr_eq(&projection, &moved),
                "an edit mints a new projection"
            );
            assert_eq!(
                placements(&design_sources(
                    &edited.libraries,
                    &StimulusLibrary::default(),
                    None,
                    &moved,
                    None
                )),
                vec![
                    ("/".to_owned(), "VDD"),
                    ("/XA".to_owned(), "V1"),
                    ("/XB".to_owned(), "V1"),
                ]
            );
            assert_eq!(count(Derivation::PlacedSources), 2, "and it is walked once");
        }

        /// The library half of the key is exactly what a row reads from it.
        ///
        /// A changed drive moves every follower's row, so the walk has to run
        /// again. Everything else a stimulus holds — its purpose, the bytes of
        /// a stored data file — is invisible to a row, and a key that noticed
        /// it would re-walk the whole design because someone typed in a
        /// description field. The stored data is the reason this is a stamp
        /// rather than the library itself: it is megabytes, and it answers no
        /// question this list asks.
        #[test]
        fn the_walk_follows_the_drive_a_row_reads_and_nothing_else() {
            use crate::state::stimulus_library::definition::{StimulusDefinition, StoredDataFile};

            let mut root = SchematicState::default();
            root.document_mut_for_test().components.push(source(
                1,
                ComponentType::VoltageSourceSin,
                "V1",
                "freq=1k",
            ));
            let design = Design::new(root, &[]);
            let projection = design.projection();

            let mut definition =
                StimulusDefinition::new("sensor_drive", ComponentType::VoltageSourceSin)
                    .expect("definition");
            definition.params = "freq=1k".to_owned();
            let mut library = StimulusLibrary::default();
            library.insert(definition.clone()).expect("insert");

            reset();
            let _ = design_sources(&design.libraries, &library, None, &projection, None);
            assert_eq!(count(Derivation::PlacedSources), 1, "the first call walks");
            let _ = design_sources(&design.libraries, &library, None, &projection, None);
            assert_eq!(count(Derivation::PlacedSources), 1, "the second does not");

            // Neither of these is a fact any row states.
            let held = library.by_name("sensor_drive").cloned().expect("held");
            let mut quiet = library.clone();
            let mut edited = held.clone();
            edited.purpose = "bench clock".to_owned();
            edited.data_file = Some(StoredDataFile::new("step.csv", "0 0\n1e-9 1\n".as_bytes()));
            quiet.replace(edited).expect("replace");
            let _ = design_sources(&design.libraries, &quiet, None, &projection, None);
            assert_eq!(
                count(Derivation::PlacedSources),
                1,
                "a purpose and stored data are invisible to every row"
            );

            // A changed drive is, because every follower's row states it.
            let mut changed = library.clone();
            let mut edited = held;
            edited.params = "freq=2k".to_owned();
            changed.replace(edited).expect("replace");
            let _ = design_sources(&design.libraries, &changed, None, &projection, None);
            assert_eq!(
                count(Derivation::PlacedSources),
                2,
                "a changed drive moves every follower's row"
            );
        }
    }
}
