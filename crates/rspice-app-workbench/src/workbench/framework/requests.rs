//! One-shot requests between the parts of the workbench, and the points in
//! the frame where each is taken.
//!
//! A part that wants another part to act once (export the result on screen,
//! focus a search field, put text on the platform clipboard) pushes a typed
//! request into the [`Outbox`] rather than setting a flag in the other part's
//! state. Each request type names the one point in the frame where its
//! consumer takes it, so whether a request is answered in the frame that
//! raised it or in the next one follows from frame order alone.
//!
//! The outbox lives in the workbench session for the life of the process and
//! is never saved. A request waits there, across frames, until its consumer
//! takes it, as a set flag stayed set until it was read: nothing discards it
//! at a frame boundary or at its drain point. Raising a request again before
//! it is taken replaces the waiting one, as setting a flag twice left one flag
//! set and writing an `Option` twice kept the last value.

use std::any::Any;
use std::fmt;

use crate::state::workspace::WhenTaken;

/// The most times one drain answers its request in a single pass.
///
/// A drain answers until nothing of its type is left, so a consumer that
/// raises its own request again in answer is run again at once. Past this
/// many rounds that is a loop, not a cascade.
const DRAIN_ROUNDS: usize = 64;

/// A fixed point in the frame where a consumer takes its requests, listed in
/// the order the main window reaches them.
///
/// Each is the place a one-shot flag used to be read, and a request taken
/// there keeps that flag's timing: raised earlier in the frame, it is answered
/// in the same frame; raised later, it waits for the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drain {
    /// The last step of the frame's preparation: after the shortcuts, the
    /// imports and the run controller, before the cloud account's polls.
    EndOfPrepare,
    /// The live-session engine's pump, after the cloud account's polls.
    LiveSessionPump,
    /// Straight after the live-session pump, before autosave and the chrome.
    AfterLiveSession,
    /// A navigator's filter field, wherever the navigator on screen draws
    /// one: in its dock, or in its drawer after the surfaces.
    NavigatorFilter,
    /// The component shelf's search field.
    ShelfSearch,
    /// The source editor a workspace surface draws, just before drawing it.
    SourceEditor,
    /// The project launcher's search field.
    LauncherSearch,
    /// Just before the toasts.
    BeforeToasts,
    /// The last step of a window's chrome.
    AfterChrome,
    /// Straight after the feature call that raised it returns, wherever in
    /// the frame that call ran: a command another command raised runs once
    /// the one that raised it is done.
    AfterContribution,
    /// The drawing sheet's inspector section, as it draws: in the inspector's
    /// dock, or in its drawer after the surfaces.
    SheetSection,
}

/// A value one part of the workbench raises for another to act on once.
pub trait Request: Clone + fmt::Debug + 'static {
    /// Where in the frame the request is taken.
    const DRAIN: Drain;
}

/// Requests raised and not yet taken, in the order they were raised.
#[derive(Clone, Debug, Default)]
pub struct Outbox {
    waiting: Vec<Waiting>,
}

impl Outbox {
    /// Raise `request`. A request of the same type already waiting is
    /// replaced: the later raise is the one answered.
    pub fn push<R: Request>(&mut self, request: R) {
        self.waiting.retain(|waiting| !waiting.holds::<R>());
        self.waiting.push(Waiting {
            drain: R::DRAIN,
            request: Box::new(request),
        });
    }

    /// Take the waiting `R`, if one was raised. Only its consumer calls this,
    /// at `R::DRAIN`.
    pub fn take<R: Request>(&mut self) -> Option<R> {
        let index = self.waiting.iter().position(Waiting::holds::<R>)?;
        let request = self.waiting.remove(index).request.into_any();
        request.downcast::<R>().ok().map(|request| *request)
    }

    /// Whether a request waits to be taken at `drain`: the question a
    /// consumer asks when it does not name the type it takes there.
    pub fn waits_at(&self, drain: Drain) -> bool {
        self.waiting.iter().any(|waiting| waiting.drain == drain)
    }

    /// Take every request waiting at `drain` and drop it unanswered. This is
    /// a consumer turning a request down at its own point, never a frame
    /// boundary clearing what nobody has taken yet.
    pub(crate) fn decline_at(&mut self, drain: Drain) {
        self.waiting.retain(|waiting| waiting.drain != drain);
    }

    /// The waiting `R`, left where it is: a contribution reads a request it
    /// raised earlier in the same frame, before the drain answers it.
    pub fn peek<R: Request>(&self) -> Option<&R> {
        self.waiting
            .iter()
            .find_map(|waiting| waiting.request.as_any().downcast_ref::<R>())
    }
}

/// Answer the `R` waiting in `host`'s outbox, and any its answer raises
/// again, until none is left. The shell calls this at `R::DRAIN`; a request
/// raised after that point in the frame waits for the next frame's pass.
pub fn drain<H, R: Request>(
    host: &mut H,
    outbox: fn(&mut H) -> &mut Outbox,
    mut answer: impl FnMut(&mut H, R),
) {
    let mut rounds = 0;
    while let Some(request) = outbox(host).take::<R>() {
        rounds += 1;
        debug_assert!(
            rounds <= DRAIN_ROUNDS,
            "{} raised itself again in answer {DRAIN_ROUNDS} times in one drain",
            std::any::type_name::<R>()
        );
        answer(host, request);
    }
}

/// Export the quantities of the Data Browser rows the reader picked. Raised
/// by the navigator's data browser; the frame writes the file, because the
/// export IO belongs to the application. The keys, rather than a copied
/// payload, cross that boundary, so the export re-resolves immutable evidence
/// when it publishes.
#[derive(Clone, Debug)]
pub struct ExportResultQuantities(pub Vec<rspice_results_ui::selection::ResultBrowserSelectionKey>);

impl Request for ExportResultQuantities {
    const DRAIN: Drain = Drain::BeforeToasts;
}

/// Ask for a format and export the displayed dataset in it. Raised by a
/// result document's export control.
#[derive(Clone, Debug)]
pub struct ExportCsv;

impl Request for ExportCsv {
    const DRAIN: Drain = Drain::BeforeToasts;
}

/// Save what every strip on the sheet reads at the cursors and markers, tab
/// separated. Raised by the details panel's Cursors section.
#[derive(Clone, Debug)]
pub struct SaveCursorTable {
    pub contents: String,
}

impl Request for SaveCursorTable {
    const DRAIN: Drain = Drain::BeforeToasts;
}

/// Open the plan that produced the displayed result. Raised by the result
/// manifest and taken after the panels are drawn, so the workspace changes
/// between frames rather than under the control that asked for it.
#[derive(Clone, Debug)]
pub struct OpenProducingPlan;

impl Request for OpenProducingPlan {
    const DRAIN: Drain = Drain::BeforeToasts;
}

/// Export the active view as a publication figure, through the hardcopy
/// export workflow that renders a sheet as PDF/A, PDF, SVG or PNG at a chosen
/// resolution rather than a capture of the window. Raised by a result
/// document while it is drawn, so the next frame's preparation opens it.
#[derive(Clone, Debug)]
pub struct ExportFigure;

impl Request for ExportFigure {
    const DRAIN: Drain = Drain::EndOfPrepare;
}

/// Open the print workflow on the active view. Raised by a feature that
/// offers printing as the next step of its own dialog, so the workflow opens
/// straight after that dialog is drawn, in the same frame.
#[derive(Clone, Debug)]
pub struct PrintActiveView;

impl Request for PrintActiveView {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Move design's snap onto the open schematic's grid. Raised by a feature
/// that changes the grid the schematic is drawn on, so the snap follows the
/// grid in the same frame, as it does when design changes the grid itself.
#[derive(Clone, Debug)]
pub struct FollowSchematicGrid;

impl Request for FollowSchematicGrid {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Open Cell parameters on the cell in front. Raised by the inspector of its
/// sheet and of its symbol.
#[derive(Clone, Debug)]
pub struct EditCellParameters;

impl Request for EditCellParameters {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Drop whatever chord is half-typed: the shortcut library in use changed,
/// so a chord begun under the previous one must not complete under this
/// one. Raised by the settings feature when it puts a library in use, and
/// taken straight after the call that raised it, before any shortcut is
/// resolved again.
#[derive(Clone, Debug)]
pub struct ResetShortcutResolver;

impl Request for ResetShortcutResolver {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Start the open waveform view from Results ▸ Waveform defaults, as a new
/// view starts: wrapped or unwrapped phase, and the minor grid. Raised by
/// the settings feature when the reader changes or restores those
/// defaults, and taken straight after the call that raised it, before the
/// view is drawn again.
#[derive(Clone, Debug)]
pub struct ApplyWaveformDefaults;

impl Request for ApplyWaveformDefaults {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Apply the path variables Preferences ▸ Paths set: the table library
/// folders and linked model files name their roots by. Raised by the
/// settings feature when the reader sets, removes or restores a variable,
/// and taken straight after the call that raised it.
#[derive(Clone, Debug)]
pub struct ApplyPathVariables {
    pub variables: std::collections::BTreeMap<String, String>,
}

impl Request for ApplyPathVariables {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Export the displayed dataset as the File menu does: the edit typed into
/// the inspector lands, then the format is asked. Raised by the results
/// feature's Export dataset… command, and taken straight after it returns.
#[derive(Clone, Debug)]
pub struct ExportDataset;

impl Request for ExportDataset {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Open the test `test` with the analysis `analysis` selected, or none, and
/// say `note` on the status bar once it is open. Raised by the results
/// feature's hop back to the test that made a run, and taken straight after
/// it returns, before the page draws.
#[derive(Clone, Debug)]
pub struct OpenTestAt {
    pub test: crate::product::SimulationPlanId,
    pub analysis: Option<crate::product::AnalysisInstanceId>,
    pub note: String,
}

impl Request for OpenTestAt {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Open Setup of this run on the run `run`: the setup it ran beside its
/// test as it is now. Raised by a run's menu in Results' data browser and
/// on the Runs tab, and by Run details, and taken straight after the call
/// that raised it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenRunSetup {
    pub run: crate::product::RunId,
}

impl Request for OpenRunSetup {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Add `expression` to the open test's outputs, named by the expression, as
/// one step of Undo, or select the output that already reads it. Raised by
/// Results' Add measurement, the calculator and a trace's menu, and taken
/// straight after the call that raised it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddToOutputs(pub String);

impl Request for AddToOutputs {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Open Results' Add measurement over the workspace in front, for the open
/// test: what it adds goes to the test's outputs, with or without a run.
/// Raised by the dock's Measurements page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddMeasurementToTest;

impl Request for AddMeasurementToTest {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Open Verify on `page`, with the specification measured as `specification`
/// selected when it names one, or the SOA check `check` names. Raised by a
/// requirement line on a result, and taken straight after the call that
/// raised it.
#[derive(Clone, Debug)]
pub struct OpenInVerify {
    pub page: crate::state::VerificationPage,
    pub specification: Option<String>,
    pub check: Option<SoaCheckRef>,
}

/// Open Verify on the run of sequence `run_sequence`, with the test it is of
/// open, whose limits Verify judges it by, and the first specification the
/// run does not meet selected. Raised by the notice of a run
/// that does not meet its specifications, and taken straight after the call
/// that raised it by the simulate feature, whose view it is.
#[derive(Clone, Copy, Debug)]
pub struct ShowRunInVerify {
    pub run_sequence: u64,
}

impl Request for ShowRunInVerify {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// One SOA check of the active run, as the Checks view lists it: a device's
/// rule on one parameter, from the analysis at `analysis` in the run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoaCheckRef {
    pub analysis: usize,
    pub device: String,
    pub parameter: crate::state::SoaParameterEvidence,
}

impl Request for OpenInVerify {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Open the source the engine executed for task `point` of the run of
/// sequence `seq`, or say why it cannot be. Raised by the results feature's
/// Open task deck command, a check's Show in deck and the Runs page's Open
/// netlist, and taken straight after the call that raised it.
#[derive(Clone, Copy, Debug)]
pub struct RevealExecutedDeck {
    pub seq: u64,
    pub point: usize,
}

impl Request for RevealExecutedDeck {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Save a state a run kept to a file, or import a state file for a later
/// run to continue from. Raised by a run's row in Results, and taken straight
/// after the call that raised it by the simulate feature, whose files these
/// are.
#[derive(Clone, Debug)]
pub struct StateFile {
    pub ctx: egui::Context,
    pub action: StateFileAction,
}

/// What a [`StateFile`] request does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateFileAction {
    /// Save the state the result `result` of run `run` kept.
    Export {
        run: crate::product::RunId,
        result: usize,
    },
    /// Import a transient's state file.
    Import,
}

impl Request for StateFile {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Run anyway on the plan's run held for more memory than is free: start it,
/// the project's unsaved work kept as an autosave first. Raised by the band
/// above the plan, and taken straight after the call that raised it, because
/// the autosave is the application's.
#[derive(Clone, Copy, Debug)]
pub struct RunPlanAnyway;

impl Request for RunPlanAnyway {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Open Component Properties on placed instance `component_id`, once the
/// design shows it selected and centred at `occurrence` (the top sheet when
/// `None`). Raised by the Simulation Studio's Excitations rows, and taken
/// straight after the page that raised it has drawn.
#[derive(Clone, Debug)]
pub struct OpenPropertyEditor {
    pub component_id: u64,
    pub occurrence: Option<crate::state::InstancePath>,
}

impl Request for OpenPropertyEditor {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// A component as listed by the configured Monte Carlo run. The occurrence
/// locates a particular placement. Editing writes the cell definition, so
/// the shell also verifies the number of placements the reader reviewed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToleranceTarget {
    pub cell_view: crate::state::CellViewRef,
    /// None names the configured top sheet, even from inside a subcircuit.
    pub occurrence: Option<crate::state::InstancePath>,
    pub component_id: u64,
    pub name: String,
    pub params: String,
    pub placements: usize,
}

/// One row of a tolerance transaction. Clearing removes both parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct ToleranceEdit {
    pub target: ToleranceTarget,
    pub tolerance: Option<rspice_design::schematic::tolerance::PartTolerance>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToleranceRequest {
    Locate(ToleranceTarget),
    /// One undoable change across all selected cell definitions.
    Apply(Vec<ToleranceEdit>),
}

impl Request for ToleranceRequest {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Show placed instance `component_id` of `occurrence`, which is not the
/// occurrence on screen: descend the hierarchy to it, then select and centre
/// the instance there. Raised by the reveal every list that names an
/// instance comes through, and taken straight after the call that raised it.
#[derive(Clone, Debug)]
pub struct ShowPlacedInstance {
    pub occurrence: crate::state::InstancePath,
    pub component_id: u64,
}

impl Request for ShowPlacedInstance {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Show the net or part a saved output reads on the drawing: `name` is the
/// output's own, and `expression` what it saves. Raised by a row of
/// Simulate's Outputs, and taken straight after the page that raised it.
#[derive(Clone, Debug)]
pub struct ShowSavedOutput {
    pub name: String,
    pub expression: String,
}

impl Request for ShowSavedOutput {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Show the named definition in the Stimulus Library workspace. Raised by the
/// Simulation Studio's Excitations rows, and taken straight after the page
/// that raised it has drawn.
#[derive(Clone, Debug)]
pub struct OpenStimulusDefinition(pub String);

impl Request for OpenStimulusDefinition {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Make a trace of a run a stimulus of the project: a PWL File stimulus
/// named after the trace, `name`, holding `table`, the trace's times and
/// values, of a current when `current` says so. Raised by Results' Save
/// trace as stimulus, and taken straight after the command that raised it.
#[derive(Clone, Debug)]
pub struct SaveTraceAsStimulus {
    pub name: String,
    pub current: bool,
    pub table: Vec<u8>,
}

impl Request for SaveTraceAsStimulus {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Show these waveforms in the waveform viewer: each revealed where its
/// dataset hides it, `selected` made the selected trace, and the cursors
/// cleared. Raised by a hand-off that opens the viewer on them, just before
/// it runs the viewer's command, and taken straight after that command
/// returns.
#[derive(Clone, Debug)]
pub struct ShowWaveforms {
    /// Each waveform, and whether its dataset shows it.
    pub visibility: Vec<(
        rspice_results::result_presentation::SourceWaveformPresentationKey,
        bool,
    )>,
    /// The trace to select, where the hand-off names a single one.
    pub selected: Option<rspice_results_ui::selection::SelectedResultTrace>,
}

impl Request for ShowWaveforms {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Show one value of the shown analysis's family on the sheet that draws it:
/// against the swept quantity on the Sweep sheet, or over the trials on the
/// Histogram. Raised by every hand-off that opens Results on a value of a
/// sweep, a corner table or a Monte Carlo analysis, as it runs the command
/// that brings the run forward, and taken straight after that command
/// returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShowFamilyValue {
    /// The value, by the name the sheet lists it under; `None` leaves the
    /// sheet on the one it draws.
    pub output: Option<String>,
    /// The point to mark, by its row in the sweep, or the trial to select, by
    /// its place among the trials the run kept; `None` marks none.
    pub row: Option<usize>,
}

impl Request for ShowFamilyValue {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Show the shown analysis's own curves alone where its plot draws it among
/// the other points, corners or trials of its run, which are hidden as if by
/// hand. Raised by every hand-off that opens Results on a point that is an
/// analysis of its own, as it runs the command that brings the run forward,
/// and taken straight after that command returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShowPointAlone;

impl Request for ShowPointAlone {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Put this answer on the status bar once the commands the same call raised
/// have run. Raised by a gesture that runs a command and then says what it
/// did, so its answer is the one the bar shows, over anything the command's
/// prologue said on the way, as when the command ran in place.
#[derive(Clone, Debug)]
pub struct PromptAfterCommands(pub String);

impl Request for PromptAfterCommands {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Show these annotations on the schematic. Raised by a result viewer that
/// locates what it reports on the schematic, as it opens Design, and taken
/// straight after the call that raised it, before the schematic draws.
#[derive(Clone, Copy, Debug)]
pub struct ShowSchematicAnnotations(
    pub rspice_schematic_editor::session::visibility::SchematicAnnotationVisibility,
);

impl Request for ShowSchematicAnnotations {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Mark on the schematic the objects the failed analysis on display was
/// attributed to, and, when the marking lands, record it as the marking of
/// this run. Raised by the Results failure banner's control, and taken
/// straight after the call that raised it.
#[derive(Clone, Copy, Debug)]
pub struct MarkFailureSites(pub Option<u64>);

impl Request for MarkFailureSites {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Bring the drawing sheet's inspector section into view, and put the
/// cursor in the title field `focus` names, where it names one. Raised by a
/// feature that shows the open sheet's properties from its own surface,
/// once it has cleared the selection and opened the inspector; the section
/// takes it as it next draws.
#[derive(Clone, Debug)]
pub struct RevealSheetSection {
    pub focus: Option<crate::state::DrawingSheetTitleFieldId>,
}

impl Request for RevealSheetSection {
    const DRAIN: Drain = Drain::SheetSection;
}

/// What a sheet's row in the Navigator or the canvas's path chip asks of
/// one sheet of the open drawing. The sheets feature carries it out through
/// the same actions as Design > Sheet, once the part that raised it has
/// drawn, so each states its outcome on the status bar as a command does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SheetRequest {
    /// Show the sheet on the canvas.
    Open(crate::state::SheetId),
    /// Add a sheet directly after this one and show it.
    NewAfter(crate::state::SheetId),
    /// Name the sheet `name`.
    Rename {
        sheet: crate::state::SheetId,
        name: String,
    },
    /// Put the sheet at `to_index` of the drawing's page order.
    Move {
        sheet: crate::state::SheetId,
        to_index: usize,
    },
    /// Move what the canvas has selected onto the sheet.
    MoveSelectionTo(crate::state::SheetId),
    /// Delete the sheet; one that holds objects asks what becomes of them.
    Delete(crate::state::SheetId),
}

impl Request for SheetRequest {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Open the page that a notice of the cloud feature told of.
#[derive(Clone, Copy, Debug)]
pub struct OpenPublishedPage {
    pub page: usize,
}

impl Request for OpenPublishedPage {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Open the project of somebody's page, which the cloud feature has loaded,
/// in place of the open one.
#[derive(Clone, Copy, Debug)]
pub struct OpenSharedProject;

impl Request for OpenSharedProject {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Open the file that a project of the cloud has on this computer, in place of
/// the open one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenCloudFile(pub std::path::PathBuf);

impl Request for OpenCloudFile {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Let a version from the cloud take the place of the open project, as far as
/// it is on its way.
#[derive(Clone, Copy, Debug)]
pub struct TakeCloudVersion;

impl Request for TakeCloudVersion {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Put this text on the platform clipboard.
#[derive(Clone, Debug)]
pub struct ClipboardText(pub String);

impl Request for ClipboardText {
    const DRAIN: Drain = Drain::AfterLiveSession;
}

/// Ask the platform clipboard for its text, for a Paste no key brought.
#[derive(Clone, Debug)]
pub struct ReadClipboard;

impl Request for ReadClipboard {
    const DRAIN: Drain = Drain::AfterLiveSession;
}

/// Put this picture on the platform clipboard, and leave in `taken` whether
/// it went there, or why it did not.
#[derive(Clone, Debug)]
pub struct ClipboardImage {
    pub image: egui::ColorImage,
    pub taken: ClipboardTaken,
}

/// What the platform clipboard did with a picture, once it has answered.
pub type ClipboardTaken = std::sync::Arc<std::sync::OnceLock<Result<(), String>>>;

impl Request for ClipboardImage {
    const DRAIN: Drain = Drain::AfterLiveSession;
}

/// Open this web page in a new tab of the reader's browser: a page of the
/// RSpice site the Help menu names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenWebPage(pub String);

impl Request for OpenWebPage {
    const DRAIN: Drain = Drain::AfterLiveSession;
}

/// Enter (`true`) or leave platform full screen. Taken once, so the web
/// backend is not sent the same viewport command every frame, and the
/// session's own full-screen state is left to say what the host is doing.
#[derive(Clone, Debug)]
pub struct FullScreen(pub bool);

impl Request for FullScreen {
    const DRAIN: Drain = Drain::AfterChrome;
}

/// Minimize the window, or zoom it between the size its reader gave it and
/// the screen's: the macOS Window menu's Minimize and Zoom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowFrame {
    Minimize,
    Zoom,
}

impl Request for WindowFrame {
    const DRAIN: Drain = Drain::AfterChrome;
}

/// Open the project of the live session's host. Raised once the project that
/// was open is closed, or at once when none was.
#[derive(Clone, Debug)]
pub struct OpenHostsProject;

impl Request for OpenHostsProject {
    const DRAIN: Drain = Drain::LiveSessionPump;
}

/// Close the open project, with the questions that Close project asks, to
/// open that of the live session's host. Taken straight after the dialog step
/// that raised it.
#[derive(Clone, Debug)]
pub struct CloseForHostsProject;

impl Request for CloseForHostsProject {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Get a result of the live session's host that waits to be asked for. It
/// names the document that holds the result.
#[derive(Clone, Debug)]
pub struct GetHostsResult(pub String);

impl Request for GetHostsResult {
    const DRAIN: Drain = Drain::LiveSessionPump;
}

/// A project file command, carried out by the shell's file workflow as the
/// File menu carries it out: the edit typed into the inspector lands, the
/// project's unsaved work is reviewed where the command would lose it, and
/// then the dialog, the save or the close runs. Raised by the project
/// feature's file commands, and taken straight after the command returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectFileAction {
    NewProject,
    OpenProject,
    #[cfg(target_arch = "wasm32")]
    OpenProjectCopy,
    OpenSchematic,
    Save,
    SaveAs,
    SaveCopy,
    PackWithResults,
    CloseProject,
}

impl Request for ProjectFileAction {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Go to the schematic with a part a model library holds on the cursor.
/// Raised by the models feature, and taken straight after the call that
/// raised it.
#[derive(Clone, Debug)]
pub struct ArmPartPlacement(pub rspice_app_state::state::part_placement::PartPlacement);

impl Request for ArmPartPlacement {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Open a cell view in the Design workspace and show that workspace.
/// Raised by the models feature's symbol pages, and taken straight after
/// the call that raised it.
#[derive(Clone, Debug)]
pub struct OpenInDesign(pub crate::state::CellViewRef);

impl Request for OpenInDesign {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Show one place of a schematic: open its cell view in Design, bring the
/// sheet that draws it forward, select what it names and centre the canvas
/// on it. Raised by the surfaces outside Design that locate an object (the
/// result tables), and taken straight after the call
/// that raised it.
#[derive(Clone, Debug)]
pub struct ShowOnSchematic {
    pub cell_view: crate::state::CellViewRef,
    /// The sheet that draws the place; `None` where the drawing has no
    /// sheets.
    pub sheet: Option<crate::state::SheetId>,
    /// Where the canvas centres.
    pub point: crate::state::Point,
    /// What is selected on arrival, in place of what was.
    pub selection: rspice_design::schematic::selection::Selection,
}

impl Request for ShowOnSchematic {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Show the project's deck in front of the Netlist workspace. Raised by the
/// overview of a project its deck drives, and taken straight after the call
/// that raised it.
#[derive(Clone, Debug)]
pub struct ShowProjectDeck;

impl Request for ShowProjectDeck {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// What is done to one cell from where the reader is drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellHousekeepingAction {
    Rename,
    Copy,
    Move,
    Delete,
}

/// Rename, copy, move or delete cell `cell` of `library`, through the
/// project's own reviewed transactions, which remap or count every
/// placement. Raised by the menu of a placed block and of a cell on the
/// Component shelf, and taken straight after the call that raised it.
#[derive(Clone, Debug)]
pub struct CellHousekeeping {
    pub library: String,
    pub cell: String,
    pub action: CellHousekeepingAction,
}

impl Request for CellHousekeeping {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Make the cells of each Verilog-A file in `files` in its design library,
/// with every top module it declares, as File > Import makes them. Raised by
/// Add model files for the Verilog-A files on its sheet, which has asked the
/// library, and taken straight after the call that raised it.
#[derive(Clone, Debug)]
pub struct ImportVerilogAFiles {
    pub files: Vec<VerilogAFileToImport>,
}

/// One Verilog-A file to make cells of, and the design library to make them
/// in.
#[derive(Clone, Debug)]
pub struct VerilogAFileToImport {
    pub path: std::path::PathBuf,
    pub library: String,
    /// Whether the project takes a copy of the file and the files beside it
    /// that it includes, rather than reading them where they are.
    pub copy: bool,
    /// What becomes of the copy where the project folder has another file of
    /// its name.
    pub when_taken: WhenTaken,
    /// The files of the project folder the reader was told a copy that
    /// replaces them takes the places of. It writes over no other.
    pub told_of: Vec<std::path::PathBuf>,
    /// The file's text and that of each file it includes, by name, when a
    /// browser or a drop handed them over: no path reads them. Empty for a
    /// file on this computer.
    pub handed_sources: Vec<(String, String)>,
}

impl Request for ImportVerilogAFiles {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Ask where to copy the Verilog-A model `registry_name`, one RSpice is
/// built with, in the Copy cell dialog of the Library page. Raised by the
/// Models workspace, and taken straight after the call that raised it.
#[derive(Clone, Copy, Debug)]
pub struct CopyVerilogAModel {
    pub registry_name: &'static str,
}

impl Request for CopyVerilogAModel {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Point the project's model file `library` at the file where it now is,
/// the one way the Models workspace's Locate… does. Raised by Locate… on
/// Simulate's Models page and in Project > Dependencies, and taken straight
/// after the call that raised it.
#[derive(Clone, Debug)]
pub struct LocateModelFile {
    pub library: String,
}

impl Request for LocateModelFile {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Show the catalog model `model` of `library` on the Models workspace's
/// catalog. Raised by the schematic's component inspector, and taken
/// straight after the call that raised it.
#[derive(Clone, Debug)]
pub struct RevealModel {
    pub library: String,
    pub model: String,
}

impl Request for RevealModel {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Show the name `model`, which the design gives and no model file
/// defines, under Used in this design on the Models page. Raised by the
/// schematic's component inspector and canvas menu, and taken straight
/// after the call that raised it.
#[derive(Clone, Debug)]
pub struct RevealUndefinedModel {
    pub model: String,
}

impl Request for RevealUndefinedModel {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Open Choose model… for the users of a part, in whichever cell views they
/// are drawn; the model chosen there goes to every one of them, as one undo
/// step of the project. Raised by the Models page's Replace with…, and taken
/// straight after the call that raised it.
#[derive(Clone, Debug)]
pub struct ReplaceModel {
    pub users: Vec<rspice_app_state::workbench::app_state::parts_index::PartUser>,
}

impl Request for ReplaceModel {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Edit the model `model` of `library` in the Models workspace's editor,
/// whose Back returns to the Design workspace. Raised by the schematic's
/// component inspector and canvas menu, and taken straight after the call
/// that raised it.
#[derive(Clone, Debug)]
pub struct EditModel {
    pub library: String,
    pub model: String,
}

impl Request for EditModel {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Leave no model selected in the Models workspace's catalog: a project
/// design history step took away, or put back without it, the library the
/// selected model was in. Raised by the step, and taken straight after the
/// call that took it.
#[derive(Clone, Debug)]
pub struct ClearSelectedModel;

impl Request for ClearSelectedModel {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Drop what the last Verilog-A compile proved, and stop a compile still
/// running: a project design history step put back a source that compile
/// was not of. Raised by the step, and taken straight after the call that
/// took it.
#[derive(Clone, Debug)]
pub struct VoidVerilogAEvidence;

impl Request for VoidVerilogAEvidence {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Have the open netlists go by the files that the project keeps them in now.
/// Raised by a change of the project that took a copy in the place of a file,
/// or the file in the place of its copy.
#[derive(Clone, Debug)]
pub struct FollowDeckFiles;

impl Request for FollowDeckFiles {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Focus the navigator's filter field the next time a navigator draws it.
#[derive(Clone, Debug)]
pub struct FocusNavigatorSearch;

impl Request for FocusNavigatorSearch {
    const DRAIN: Drain = Drain::NavigatorFilter;
}

/// Focus the component shelf's search field the next time it is drawn.
#[derive(Clone, Debug)]
pub struct FocusPlacementSearch;

impl Request for FocusPlacementSearch {
    const DRAIN: Drain = Drain::ShelfSearch;
}

/// Focus the project launcher's search field, raised as the launcher opens.
#[derive(Clone, Debug)]
pub struct FocusProjectLauncherSearch;

impl Request for FocusProjectLauncherSearch {
    const DRAIN: Drain = Drain::LauncherSearch;
}

#[derive(Debug)]
struct Waiting {
    drain: Drain,
    request: Box<dyn Queued>,
}

impl Waiting {
    fn holds<R: Request>(&self) -> bool {
        self.request.as_any().is::<R>()
    }
}

impl Clone for Waiting {
    fn clone(&self) -> Self {
        Self {
            drain: self.drain,
            request: self.request.clone_queued(),
        }
    }
}

/// A request with its type erased, so requests of every type wait in one
/// list in the order they were raised.
trait Queued: fmt::Debug {
    fn as_any(&self) -> &dyn Any;
    fn into_any(self: Box<Self>) -> Box<dyn Any>;
    fn clone_queued(&self) -> Box<dyn Queued>;
}

impl<R: Request> Queued for R {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }

    fn clone_queued(&self) -> Box<dyn Queued> {
        Box::new(self.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    struct Early(u32);
    impl Request for Early {
        const DRAIN: Drain = Drain::EndOfPrepare;
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Late;
    impl Request for Late {
        const DRAIN: Drain = Drain::BeforeToasts;
    }

    fn order(outbox: &Outbox) -> Vec<Drain> {
        outbox.waiting.iter().map(|waiting| waiting.drain).collect()
    }

    #[derive(Default)]
    struct Host {
        outbox: Outbox,
        answered: Vec<u32>,
    }

    fn outbox(host: &mut Host) -> &mut Outbox {
        &mut host.outbox
    }

    #[test]
    fn requests_wait_in_the_order_raised_and_a_second_raise_replaces_the_first() {
        let mut outbox = Outbox::default();
        outbox.push(Early(1));
        outbox.push(Late);
        assert_eq!(order(&outbox), [Drain::EndOfPrepare, Drain::BeforeToasts]);

        outbox.push(Early(2));
        assert_eq!(order(&outbox), [Drain::BeforeToasts, Drain::EndOfPrepare]);
        assert_eq!(outbox.peek::<Early>(), Some(&Early(2)));
        assert_eq!(outbox.take::<Early>(), Some(Early(2)));
        assert_eq!(outbox.take::<Late>(), Some(Late));
    }

    #[test]
    fn a_take_empties_its_type_and_leaves_every_other_waiting() {
        let mut outbox = Outbox::default();
        outbox.push(Early(7));
        outbox.push(Late);

        assert_eq!(outbox.take::<Early>(), Some(Early(7)));
        assert_eq!(outbox.take::<Early>(), None);
        assert_eq!(outbox.peek::<Early>(), None);
        assert_eq!(outbox.peek::<Late>(), Some(&Late));
        assert!(outbox.waits_at(Drain::BeforeToasts));
        assert!(!outbox.waits_at(Drain::EndOfPrepare));
    }

    #[test]
    fn a_request_is_held_across_frames_while_its_consumer_does_not_run() {
        let mut host = Host::default();
        host.outbox.push(Early(3));
        // Frames in which other points drain and other requests come and go,
        // but the consumer of `Early` is not drawn.
        for _ in 0..5 {
            host.outbox.push(Late);
            drain(&mut host, outbox, |_, Late| {});
        }
        assert_eq!(host.outbox.peek::<Early>(), Some(&Early(3)));

        drain(&mut host, outbox, |host, Early(value)| {
            host.answered.push(value)
        });
        assert_eq!(host.answered, [3]);
        assert_eq!(host.outbox.peek::<Early>(), None);
    }

    #[test]
    fn a_request_raised_after_its_drain_waits_for_the_next_frame() {
        fn frame(host: &mut Host, raise: Option<u32>) {
            drain(host, outbox, |host, Early(value)| host.answered.push(value));
            if let Some(value) = raise {
                host.outbox.push(Early(value));
            }
        }
        let mut host = Host::default();
        frame(&mut host, Some(5));
        assert!(host.answered.is_empty());
        assert_eq!(host.outbox.peek::<Early>(), Some(&Early(5)));

        frame(&mut host, None);
        assert_eq!(host.answered, [5]);
        assert_eq!(host.outbox.peek::<Early>(), None);
    }

    #[test]
    fn a_drain_answers_what_its_answer_raises_again_in_the_same_pass() {
        let mut host = Host::default();
        host.outbox.push(Early(0));
        drain(&mut host, outbox, |host, Early(value)| {
            host.answered.push(value);
            if value < 3 {
                host.outbox.push(Early(value + 1));
            }
        });
        assert_eq!(host.answered, [0, 1, 2, 3]);
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "raised itself again in answer 64 times in one drain")]
    fn a_drain_whose_answer_always_raises_again_trips_the_round_cap() {
        let mut host = Host::default();
        host.outbox.push(Early(0));
        drain(&mut host, outbox, |host, Early(value)| {
            host.outbox.push(Early(value + 1));
        });
    }

    #[test]
    fn a_declined_point_drops_only_its_own_requests() {
        let mut outbox = Outbox::default();
        outbox.push(Early(1));
        outbox.push(Late);
        outbox.decline_at(Drain::BeforeToasts);
        assert_eq!(outbox.peek::<Late>(), None);
        assert_eq!(outbox.peek::<Early>(), Some(&Early(1)));
    }

    #[test]
    fn a_cloned_outbox_carries_what_is_waiting() {
        let mut outbox = Outbox::default();
        outbox.push(Early(9));
        let mut copy = outbox.clone();
        assert_eq!(copy.take::<Early>(), Some(Early(9)));
        assert_eq!(outbox.peek::<Early>(), Some(&Early(9)));
    }
}

/// An Edit menu command as the focused source editor carries it out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StandardCommand {
    #[default]
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    /// What the Delete key does: the selection, or the character after the
    /// caret.
    Delete,
    SelectAll,
}

impl StandardCommand {
    pub const fn mutates_source(self) -> bool {
        matches!(
            self,
            Self::Undo | Self::Redo | Self::Cut | Self::Paste | Self::Delete
        )
    }
}

/// A command on whole source lines, which every source language's editor
/// applies alike.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StructuralCommand {
    #[default]
    Indent,
    Outdent,
    ToggleComment,
    DuplicateLine,
    DeleteLine,
    MoveLineUp,
    MoveLineDown,
    MatchBracket,
    /// Wrap the selection in a block comment, or take away the one that
    /// wraps it; only a language that writes block comments has it.
    ToggleBlockComment,
}

/// A command that folds or unfolds the source editor's view of its text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EditorViewCommand {
    #[default]
    FoldSelection,
    UnfoldAtCaret,
    FoldAll,
    UnfoldAll,
}

impl StructuralCommand {
    pub const fn mutates_source(self) -> bool {
        !matches!(self, Self::MatchBracket)
    }
}

/// What the application asks of the active source editor. Each one is
/// exactly what its shortcut does with the editor focused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceEditorRequest {
    Standard(StandardCommand),
    Structural(StructuralCommand),
    View(EditorViewCommand),
    GoToLine,
    /// Format the whole document; the page that owns the editor applies it.
    FormatDocument,
    /// Put the caret at the start of a one-based line and scroll it into view.
    RevealLine(usize),
    /// Open the editor's find bar with the keyboard in its search field;
    /// `replace` opens its replace row too, where the text may change.
    Find {
        replace: bool,
    },
    /// Go to the next match of the editor's last search, or to the one
    /// before it, with its find bar open or closed.
    FindStep {
        forward: bool,
    },
}

impl SourceEditorRequest {
    pub const fn mutates_source(self) -> bool {
        match self {
            Self::Standard(command) => command.mutates_source(),
            Self::Structural(command) => command.mutates_source(),
            Self::FormatDocument => true,
            Self::Find { replace } => replace,
            Self::View(_) | Self::GoToLine | Self::RevealLine(_) | Self::FindStep { .. } => false,
        }
    }
}

/// The menus, palette, shortcuts and language tools raise these; the page
/// that draws the active source editor hands it over just before drawing it.
impl Request for SourceEditorRequest {
    const DRAIN: Drain = Drain::SourceEditor;
}
