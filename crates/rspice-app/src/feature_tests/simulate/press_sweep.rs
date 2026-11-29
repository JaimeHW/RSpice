//! Every control the studio publishes, pressed.
//!
//! The rest of this suite presses controls it names: a case knows which button
//! it wants, finds it by the string it announces, and checks the one
//! transition that button is for. That leaves the surface's *other* controls —
//! the ones no case happens to name — entirely unexercised. A control wired to
//! nothing renders, announces itself, lays out inside its pane, comes to rest,
//! and passes every gate this crate has.
//!
//! So this sweeps. Every route and every overlay is opened, every node that
//! advertises a press and is not disabled is enumerated, and each one is
//! pressed on a fixture of its own.
//!
//! # What counts as handled
//!
//! A press is handled when at least one of these differs from the same
//! surface, settled, immediately before it:
//!
//! 1. **What the surface publishes** — every node's role, name, value, toggle,
//!    enabled state and bounds. A control appearing, vanishing, renaming,
//!    changing value or moving all count.
//! 2. **Which control holds focus**, as the tree update reports it.
//! 3. **What the frame asked the platform for** — clipboard writes, opened
//!    URLs, an IME region. This is the whole visible product of a control
//!    whose effect leaves the application.
//! 4. **The studio's own state** — `sim_setup` (the plan, the run space, the
//!    solver options), `workbench` (route, selections, open overlays, every
//!    receipt), `dialogs` (the reviews), and the project workspace that holds
//!    each plan's variables, outputs, groups and specifications. This is the
//!    term that catches a press whose effect the current route does not paint.
//!
//! Explicitly *not* accepted: a repaint request, a hover highlight, or a
//! handler that ran and wrote nothing. "It did not panic" is not handled.
//!
//! # How a press is delivered
//!
//! By AccessKit action request, not by a synthetic pointer. It is the exact
//! action the node advertises — a control publishing a press a reader can
//! request has to answer it — and it addresses the control by identity, so
//! the sweep cannot silently press whatever happens to be painted over the
//! rectangle it aimed at.
//!
//! Text fields are the one exception, and not by choice: egui strips
//! `FAKE_PRIMARY_CLICKED` from a `TextEdit` response and gates the focus
//! request behind `response.interact_pointer_pos()`, so an AccessKit click on
//! a text field is inert *by egui's design* rather than by anything RSpice
//! did. Those are pressed with a pointer at the rectangle they announced, and
//! judged on the one thing a click on a field is for: focus has to land on
//! exactly that node. Focus landing somewhere else means the press reached a
//! different widget, which is a finding of its own.
//!
//! # What is swept
//!
//! Roles a reader acts on. Not `Role::Label`: egui gives selectable text a
//! click sense so a pointer can place a caret in it, so the studio's prose
//! advertises a press by the dozen. Those are sentences, not controls.
//!
//! Each distinct control is pressed once. Node identity is egui's own widget
//! identity, so the plan toolbar drawn on all nine routes is one control, not
//! nine — and a per-surface tally counts a control on the first surface that
//! publishes it.
//!
//! # One case per surface
//!
//! The presses are independent of one another — each opens its own fixture —
//! so putting all of them in one case bought nothing and cost the whole crate's
//! test run: the studio's surfaces were swept end to end on one thread while
//! every other core stood idle. There is a case per surface instead. Each holds
//! that surface's share of the frozen tallies, [`SWEPT_SURFACES`] records which
//! surface each case covers, and
//! [`every_swept_surface_has_a_case_that_presses_it`] is what keeps a surface
//! the studio grows from having no case at all.
//!
//! What the cases share is the enumeration — thirty-two surfaces built and
//! settled — and that is run once for the whole binary by
//! [`studio_enumeration`]. What it caches is identities, names and rectangles.
//! No `egui::Context` and no application outlive the pass that made them, and
//! every press still starts from a fixture nothing else has touched.

use super::workflow_dialogs;
use std::collections::BTreeSet;
use std::fmt::Write as _;

use egui::accesskit::{Action, ActionRequest, Node, NodeId, Role, TreeId};
use egui::{Rect, vec2};

use super::accessibility::{studio_overlays, studio_route, studio_routes};
use super::stage::show_on_stage;
use crate::workbench::{AppState, RSpiceApp};

/// The surface size every sweep lays out at.
///
/// Measured, not guessed: [`the_sweep_viewport_reaches_every_control`] holds
/// it at the plateau where widening the surface publishes no further control
/// and nothing is drawn outside it.
const SWEEP_SIZE: (f32, f32) = (1400.0, 2600.0);

/// How many passes a surface is given to reach a fixed point.
const SETTLE_PASSES: usize = 8;

/// The stack a sweep renders the studio on.
///
/// One sweep pass is a whole studio frame — a route, its overlays and the
/// workflow dialogs — and in a debug build that needs more than the 2 MiB
/// libtest gives a test thread. It overflowed there, and the abort took every
/// test still running in the crate's binary with it. Production never runs
/// the studio on less than 8 MiB: that is the Linux and macOS main thread and
/// the browser build's `-zstack-size`, and `build.rs` reserves 64 MiB for the
/// Windows executable. So the sweep renders on that floor rather than on
/// libtest's default.
const STUDIO_STACK_BYTES: usize = 8 << 20;

/// Run `body` on a thread with the studio's production stack floor.
///
/// Everything the body needs is built inside it — the fixture, the context and
/// any scripted picker answer, whose queue is per thread — so nothing but the
/// result crosses back.
fn on_studio_stack<R: Send>(body: impl FnOnce() -> R + Send) -> R {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STUDIO_STACK_BYTES)
            .spawn_scoped(scope, body)
            .expect("the sweep's render thread starts")
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

/// Roles a reader acts on.
const CONTROL_ROLES: [Role; 9] = [
    Role::Button,
    Role::CheckBox,
    Role::ComboBox,
    Role::Link,
    Role::TextInput,
    Role::MultilineTextInput,
    Role::RadioButton,
    Role::SpinButton,
    Role::Slider,
];

/// Whether this node is a control a reader can press right now.
fn is_pressable(node: &Node) -> bool {
    CONTROL_ROLES.contains(&node.role())
        && node.supports_action(Action::Click)
        && !node.is_disabled()
        && node.bounds().is_some()
}

/// Whether egui will refuse an AccessKit press on this node.
///
/// A `TextEdit` response has its fake-click flag stripped inside egui, so the
/// request reaches the widget and the widget ignores it. Pressing these with a
/// pointer is not a weaker test, it is the only one available.
fn is_text_field(node: &Node) -> bool {
    matches!(node.role(), Role::TextInput | Role::MultilineTextInput)
}

/// What a control announces, for a failure message a reader can act on.
fn describe(node: &Node) -> String {
    format!("{:?} {:?}", node.role(), announced(node))
}

/// The centre of the rectangle a node announced.
fn centre(node: &Node) -> egui::Pos2 {
    let bounds = node.bounds().expect("a pressable node carries bounds");
    egui::pos2(
        ((bounds.x0 + bounds.x1) / 2.0) as f32,
        ((bounds.y0 + bounds.y1) / 2.0) as f32,
    )
}

/// Everything observable of one rendered pass.
///
/// The four terms of the handled predicate, kept apart so a failure can say
/// which of them a press failed to move.
#[derive(PartialEq, Eq)]
struct Observation {
    tree: String,
    focus: NodeId,
    platform: String,
    state: String,
}

impl Observation {
    /// Whether anything a reader could observe moved between these two.
    fn moved_from(&self, before: &Self) -> bool {
        self != before
    }
}

/// The studio held open on one surface, pressed one control at a time.
///
/// Owns the application rather than borrowing one: a helper that took the
/// whole application mutably would be one more of exactly the parameter the
/// layering ratchet counts, and nothing outside this harness needs the fixture
/// afterwards.
struct Sweep {
    ctx: egui::Context,
    app: RSpiceApp,
}

impl Sweep {
    fn open(app: RSpiceApp) -> Self {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        Self { ctx, app }
    }

    /// One rendered pass: what it published, and what could be observed of it.
    fn pass(&mut self, events: Vec<egui::Event>) -> (Observation, Vec<(NodeId, Node)>) {
        let app = &mut self.app;
        let output = self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(SWEEP_SIZE.0, SWEEP_SIZE.1),
                )),
                events,
                ..egui::RawInput::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| show_on_stage(ui, app));
                // The analysis catalogue and the workflow dialogs are hosted by
                // the frame, not by the surface. A sweep that ran only the
                // surface would watch every control that opens one of them
                // produce nothing at all.
                workflow_dialogs::show_workflow_dialogs_on_stage(ctx, app);
            },
        );
        let platform = &output.platform_output;
        // `platform_output.events` is deliberately not read: egui pushes an
        // `OutputEvent::Clicked` for whatever widget a press reached, so a
        // fingerprint holding it would report every press as handled by the
        // bare fact of having been dispatched.
        let observed_platform = format!(
            "{:?}|{:?}|{}",
            platform.commands, platform.ime, platform.mutable_text_under_cursor
        );
        let update = platform.accesskit_update.as_ref();
        let focus = update.map_or(NodeId(0), |update| update.focus);
        let mut nodes = update
            .map(|update| update.nodes.clone())
            .unwrap_or_default();
        nodes.sort_by_key(|(id, _)| *id);
        let mut tree = String::new();
        for (id, node) in &nodes {
            let bounds = node.bounds().unwrap_or(egui::accesskit::Rect {
                x0: 0.0,
                y0: 0.0,
                x1: 0.0,
                y1: 0.0,
            });
            let _ = writeln!(
                tree,
                "{}|{:?}|{}|{}|{:?}|{}|{:.1},{:.1},{:.1},{:.1}",
                id.0,
                node.role(),
                node.label().unwrap_or_default(),
                node.value().unwrap_or_default(),
                node.toggled(),
                node.is_disabled(),
                bounds.x0,
                bounds.y0,
                bounds.x1,
                bounds.y1
            );
        }
        let observation = Observation {
            tree,
            focus,
            platform: observed_platform,
            state: studio_state(&self.app),
        };
        (observation, nodes)
    }

    /// Render until the surface stops changing, and report the rest it came
    /// to.
    ///
    /// A surface that never reaches a fixed point is refused rather than
    /// swept: every press on it would read as handled by its own drift.
    fn settle(&mut self, surface: &str) -> (Observation, Vec<(NodeId, Node)>) {
        let mut previous = None;
        for pass in 1..=SETTLE_PASSES {
            let (observation, nodes) = self.pass(Vec::new());
            if previous.as_ref() == Some(&observation) {
                return (observation, nodes);
            }
            assert!(
                pass < SETTLE_PASSES,
                "{surface} never came to rest in {SETTLE_PASSES} passes; every press on it \
                 would read as handled by its own drift"
            );
            previous = Some(observation);
        }
        unreachable!("the loop returns or the assertion fires")
    }

    /// Request the press this node advertises, then let the frame that answers
    /// it complete.
    ///
    /// Two passes: the first dispatches the request, and the second is the one
    /// a two-frame handshake — a control that stages an answer for the next
    /// frame to apply — needs in order to have happened at all.
    fn press(&mut self, node: NodeId) -> Observation {
        self.pass(vec![egui::Event::AccessKitActionRequest(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: node,
            data: None,
        })]);
        self.pass(Vec::new()).0
    }

    /// Press with a pointer, for the fields egui refuses an AccessKit press
    /// on.
    fn pointer_press(&mut self, at: egui::Pos2) -> Observation {
        self.pass(vec![
            egui::Event::PointerMoved(at),
            egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::default(),
            },
            egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::default(),
            },
        ]);
        self.pass(Vec::new()).0
    }

    /// Answer whatever is open the way Escape answers it.
    fn escape(&mut self) -> Observation {
        self.pass(vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        self.pass(Vec::new()).0
    }

    fn modal_open(&self) -> bool {
        self.app.state.application_modal_open()
    }
}

/// Everything of the studio's own state a press could move.
///
/// Rendered whole rather than compared field by field: a hand-written list is
/// a list of the fields somebody thought of, and the point of a sweep is the
/// controls nobody thought of.
fn studio_state(app: &RSpiceApp) -> String {
    let state: &AppState = &app.state;
    format!(
        "{:?}\n{:?}\n{:?}\n{:?}\n{:?}",
        state.model.sim_setup,
        state.model.analysis_lifecycle_status,
        state.workbench,
        (
            &state.shell,
            &state.platform,
            &state.design,
            &state.code,
            &state.simulate,
            &state.project,
            &state.results,
            &state.hardcopy,
            &state.settings,
            &state.cloud,
            &state.sheets,
        ),
        state.model.workspace
    )
}

/// A voltage source on the sheet.
///
/// The Excitations route reads the schematic rather than the plan, so on the
/// empty design every fixture in this suite starts from it publishes no
/// control at all — only the note saying no source is placed. A source gives
/// it its ledger, and each row that hops to the placed instance is a control
/// like any other.
fn place_a_source(state: &mut AppState) {
    use rspice_app_state::state::{Component, ComponentType, Point};
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(Component::new(
            1,
            ComponentType::VoltageSource,
            Point::new(120, 120),
        ));
}

/// One surface, rebuilt.
///
/// By index rather than from a list held across presses, because every press
/// starts from a fixture of its own: a route rebuilt here is the route as a
/// reader finds it, not as the previous press left it. The routes are built
/// singly; the overlays share one construction, so that one builds them all
/// and takes the one asked for.
fn sweep_surface(index: usize) -> (String, RSpiceApp) {
    let routes = studio_routes();
    if let Some((page, kind)) = routes.get(index).copied() {
        let name = kind.map_or_else(|| format!("{page:?}"), |kind| format!("{page:?}/{kind:?}"));
        let mut app = studio_route(page, kind);
        place_a_source(&mut app.state);
        return (name, app);
    }
    studio_overlays()
        .into_iter()
        .nth(index - routes.len())
        .expect("the surface index is in range")
}

/// How many surfaces the sweep covers.
fn surface_count() -> usize {
    studio_routes().len() + studio_overlays().len()
}

/// One control the sweep will press: its identity, and the name it announced.
type Target = (NodeId, String);

/// One surface's controls, as it publishes them at rest.
struct SurfacePlan {
    /// Where the surface sits in sweep order, which is how a case rebuilds it.
    index: usize,
    /// What the surface calls itself.
    surface: String,
    /// Every pressable control the surface publishes — including the ones an
    /// earlier surface published first — with what it announced and the
    /// rectangle it announced it at.
    published: Vec<(String, egui::accesskit::Rect)>,
    /// The controls this surface is the first to publish, which are the ones
    /// its case presses.
    targets: Vec<Target>,
}

/// Every distinct control the studio publishes, grouped by the surface that
/// first publishes it, enumerated once for the whole test binary.
///
/// Enumeration only — nothing is pressed here, so the gates that read the tally
/// do not pay for the sweep. It is also the one thing every case in this module
/// needs and none of them can narrow: a control is counted on the first surface
/// that publishes it, so learning which controls one surface owns means
/// settling every surface before it. Thirty-five cases each doing that would
/// cost several times what the presses do.
///
/// Caching it shares no fixture. What survives the enumeration is a list of
/// identities, names and rectangles; every `egui::Context` and every
/// application it opened is dropped with the pass that made it, and each press
/// still builds its own.
fn studio_enumeration() -> &'static [SurfacePlan] {
    static ENUMERATION: std::sync::OnceLock<Vec<SurfacePlan>> = std::sync::OnceLock::new();
    ENUMERATION.get_or_init(|| on_studio_stack(enumerate_studio))
}

/// The enumeration [`studio_enumeration`] caches, computed once.
fn enumerate_studio() -> Vec<SurfacePlan> {
    let mut seen: BTreeSet<u64> = BTreeSet::new();
    let mut plan = Vec::new();
    for index in 0..surface_count() {
        let (surface, app) = sweep_surface(index);
        let mut sweep = Sweep::open(app);
        let (_, nodes) = sweep.settle(&surface);
        let published = nodes
            .iter()
            .filter(|(_, node)| is_pressable(node))
            .map(|(_, node)| {
                (
                    describe(node),
                    node.bounds().expect("a pressable node carries bounds"),
                )
            })
            .collect();
        let targets = nodes
            .iter()
            .filter(|(_, node)| is_pressable(node))
            .filter(|(id, _)| seen.insert(id.0))
            .map(|(id, node)| (*id, announced(node)))
            .collect();
        plan.push(SurfacePlan {
            index,
            surface,
            published,
            targets,
        });
    }
    plan
}

/// The name a node announces, which is what a reader reaches it by.
fn announced(node: &Node) -> String {
    let name = node.label().unwrap_or_default();
    if name.trim().is_empty() {
        node.value().unwrap_or_default().to_owned()
    } else {
        name.to_owned()
    }
}

// -------------------------------------------------------------- the tallies
//
// Measured on the branch that introduced this module, by running the sweep and
// reading its own report. Every count is a floor the studio may rise above and
// never fall below; every list is exact, so an entry that stops being true has
// to be deleted rather than left standing and none of them can rot into a
// record of problems that no longer exist.

/// Distinct controls the sweep presses, per surface, in sweep order.
///
/// A control is counted on the first surface that publishes it: identity here
/// is egui's own widget identity, so the plan toolbar drawn on all nine setup
/// routes is one control and not nine. The zeroes are honest — nine of the ten
/// analysis-catalogue fixtures open the same window the tenth already
/// contributed, and the Outputs registry's own actions are all disabled over an
/// empty registry, so its enabled controls are the toolbar's.
///
/// The saved output and capture group dialogs each lost their stored precision
/// picker, which changed nothing a run kept: one control apiece.
///
/// The Options page became one form over two grids, its Reset to defaults
/// off while every field holds its default, as it does on the swept plan: 33.
const PRESSED_PER_SURFACE: &[(&str, usize)] = &[
    ("Analyses/Transient", 36),
    ("Analyses/Ac", 4),
    ("Analyses/DcSweep", 13),
    ("Analyses/Noise", 10),
    ("Analyses/Stb", 7),
    ("Analyses/Pss", 30),
    ("Excitations", 2),
    ("Variables", 2),
    ("Outputs", 0),
    ("RunSet", 24),
    ("Models", 0),
    ("ConnectRules", 2),
    ("Solver", 33),
    ("Save", 6),
    ("analysis catalogue · Analyses", 7),
    ("analysis catalogue · Excitations", 0),
    ("analysis catalogue · Variables", 0),
    ("analysis catalogue · Outputs", 0),
    ("analysis catalogue · RunSet", 0),
    ("analysis catalogue · Models", 0),
    ("analysis catalogue · ConnectRules", 0),
    ("analysis catalogue · Solver", 0),
    ("analysis catalogue · Save", 0),
    ("analysis catalogue · Results workspace", 0),
    ("analysis options · Operating point", 12),
    ("plan manager", 11),
    ("saved output", 7),
    ("clone plan", 8),
    ("capture group", 5),
    ("design variable import", 12),
];

/// Distinct controls the sweep presses in total.
///
/// Re-measured when the per-analysis advanced options stopped being a panel on
/// the Solver page and became fields of the analysis's own form. Three things
/// moved: the Solver page lost `Add override…` and its single-row editor, every
/// analysis form gained the option fields its kind owns, and the sweep's
/// "advanced options" surface became `analysis options · Operating point` — the
/// one form the routes do not open, carrying the authored override that is the
/// only way a global option's legacy field appears at all.
///
/// Re-measured again when the PSS form gained its five shooting controls and
/// transient noise became addable from the catalogue. A surface's tally counts
/// only the controls it is the first to publish, and an option field's identity
/// is its label and grid cell, so the longer PSS form also moved two identities
/// to Temperature and one to the operating-point options, and took one from
/// Corner, whose own form did not change.
///
/// And again when the transient-Newton, output and harmonic-balance option
/// packages became form fields: the time-domain forms gained their sections,
/// the same identity sharing moved one control each away from DC sweep and
/// Corner, and the Excitations page gained the Stimulus Library's entry.
///
/// And once more for the HB and PSS Verbose switches: two controls in all,
/// with the PSS form's extra row handing three shared identities on to Corner.
///
/// And the catalogue gained the frequency-table AC kind: one more row to add.
/// Then DC mismatch became addable, which is one more again.
/// And the FFT spectrum kind, for the same one row.
/// The typed DC-axis editor adds a sweep-mode selector. Its new grid position
/// also makes DC the first publisher of two shared option widgets previously
/// first seen under Temperature and Operating point. Their forms are unchanged;
/// the reviewed enumeration grows by one distinct control overall (295).
///
/// Then the sharing itself went: each analysis kind's form now draws under its
/// own widget identity. Sharing by grid position had stopped meaning "the same
/// control" — the transient form's checkpoint switch and the temperature form's
/// Stop field were one node, and six of Temperature's seven controls went
/// unpressed because an earlier form had published their identities under
/// other names. Every form's controls are now its own: no surface's tally
/// fell, Temperature is back to its seven, and the option fields each kind owns
/// are pressed on that kind's form (354). The transient form's two new
/// controls — checkpoint retention and import — are among them.
///
/// The plan manager's Compare and Export then moved behind its More menu
/// button, which is one control here; the sweep presses the button and not
/// the menu's rows (353).
///
/// The Connect rules page added a route between Models and Solver with two
/// controls of its own, and a catalogue fixture that opens the window the
/// first one contributed (355).
///
/// The specifications page's four acceptance settings moved to Verify's
/// inspector, which edits them beside the specifications they judge, and
/// the AC form, the solver page and the analysis catalogue each publish one
/// more control than was recorded (354).
///
/// The Run Set page's Maximum storage field went: what a run may store is
/// the plan's storage budget on the Save page, which the store holds it to
/// as it writes, and the Run Set page only forecasts it (353).
///
/// A new design variable opens with nothing written in, so its dialog's
/// Create variable is disabled until a name and a value are typed, and a
/// disabled control is not pressed; the tests that create a variable fill
/// the draft in first (352).
///
/// The Models page lost its model-qualification gate card, and with it the
/// card's one button, the only control the sweep pressed there (351).
///
/// No analysis form offers a plan-wide solver option any more, even one the
/// analysis states, so the operating point's options fixture lost the
/// conductance-floor field it carried for exactly that case; an AC or noise
/// analysis no longer needs an operating point before it, so their forms lost
/// the prerequisite row and its bind control, three presses between them; and
/// a design variable is plan-wide and nothing implemented its override
/// policy, so the add-variable dialog's scope and policy selects went;
/// and the saved output and capture group dialogs each lost their stored
/// precision picker, which changed nothing a run kept (343).
///
/// A run-set axis over temperature or process sections names nothing, so
/// its card no longer draws the field that named a variable or a source
/// (342).
///
/// The run set stopped asking for a cost model and for a refusal it already
/// makes: its Execution budgets card went with its Maximum tasks, cost per
/// task and storage per task fields, and so did the Invalid-value policy
/// select and the toolbar's Validate and preview, since the run set is
/// checked as it is edited (337).
///
/// Temperature and corners stopped being analyses — the run set is their one
/// home — so the two forms and their twenty-eight controls left the sweep,
/// and with them the fixture's two disabled rows in the plan list (three
/// controls where the Transient form first publishes them, two under the
/// operating-point options) and their two catalogue rows (302).
///
/// Transient noise became a block of the transient: the catalogue lost its
/// row and the transient form gained the block's switch (302).
///
/// SOA became a check of every transient, set up in Verify: the catalogue
/// lost its row (301).
///
/// The catalogue became one table: its thirty-one kinds are the rows of a kit
/// table, which a reader selects and opens like every other table's rows and
/// this sweep does not press, where they were card buttons; what it presses
/// there is the search and the dialog's own controls (274).
///
/// Then the frame changed: the toolbar's plan check went into the one Check
/// command on the menu and its key, every page opened with one bar naming
/// the test, which the Analyses page's Plans and Clone plan left and its Add
/// analysis came onto, and the rail lost its Add analysis slab. The
/// Transient surface, where they are first published, presses 44 (271).
///
/// Then the Analyses list became one kit table, whose rows a reader selects
/// like every other table's and this sweep does not press, where each was a
/// card with a select button; the editor's Clone, Earlier, Later, Remove and
/// Name… went, and the page bar gained Duplicate and Remove, which act on
/// the list's selection. The rename dialog left with its four controls
/// (255).
///
/// Then the editor's Points row lost its Choose… button: the row's Chosen
/// opens the point table, so the Stability surface, where it was first
/// published, presses seven (254).
///
/// Then the point table stopped being a dialog: it opens from the Points
/// row over the editor, and the run points dialog left with its twelve
/// controls (242).
///
/// The Create design variable dialog went with its eight controls: a
/// variable is added in a row of the Variables table (234).
///
/// The saved output dialog's kind, save policy and streaming selects became
/// its Plot and Save switches, and the capture group's points and streaming
/// one Save select (232).
///
/// The Options page became one form over two grids; its Reset to defaults
/// is off on the swept default plan (231).
const PRESSED_FLOOR: usize = 231;

/// Controls that are wired to nothing.
///
/// Empty, and still a list rather than a boolean, because the list is what
/// makes this a gate a reader can act on: each surface's case compares its own
/// findings against the entries naming that surface, so a control the studio
/// grows and wires to nothing fails under its own name instead of moving a
/// tally.
///
/// It held twelve entries when the sweep was first measured, and all twelve
/// were one defect rather than twelve. `page_kit::ledger_row` used
/// `Sense::click` and published
/// `WidgetInfo::selected(WidgetType::SelectableLabel, …)` for every row it
/// drew, whether or not the caller read the click — so nine solver policy rows,
/// a refused advanced option, the capture ledger's fallback group and the
/// models gate's "nothing to gate" placeholder each announced themselves to a
/// screen reader as a selectable button whose press did nothing. The row now
/// takes a `page_kit::RowPress` from its caller: a row whose click nothing
/// reads senses hover and announces itself as a label, so it advertises no
/// press to answer and this sweep no longer enumerates it at all. The twelve
/// left together, which is why four surfaces' press counts fell with them.
const DEAD_CONTROLS: &[&str] = &[];

/// How many presses the segmented-selection arm excuses.
///
/// Four: the analysis stack's selected instance on each of the two Analyses
/// fixtures that select one the other does not, the plan manager's active plan,
/// and the Options page's Moderate accuracy. A stack row announces a fresh identity per
/// fixture, so the operating point's own selected row is a second control of the
/// same shape rather than the same control seen twice — it arrived with the
/// analysis-options surface, which moved from the Solver route, where no stack
/// rail is drawn, to the Analyses route, where one is. The Options entry is also
/// asserted by name below: reselecting the accuracy the tolerances already
/// match changes nothing.
///
/// Five since the operating point's temperature became three side-by-side
/// choices: its selected "Follow run set" holds its selection like the
/// Options page's accuracy does.
const HELD_SELECTION_CEILING: usize = 5;

/// Presses whose whole product leaves this process.
///
/// `page_variables.rs`'s import opens a spec-sheet picker through
/// `io::file_exchange::open_file`, and the picker's answer is delivered into
/// egui's own data store rather than into the application state. In a test
/// build the picker is answered by the scripted seam rather than by a desktop
/// dialog, and an unscripted press is a cancellation — which a reader's own
/// cancellation is too, and which by design leaves nothing behind. The press
/// reaches its handler; nothing this sweep can read records that it did.
///
/// [`the_sweep_press_that_starts_a_picker_answers_without_a_dialog`] is the
/// evidence behind that sentence, and shows that a scripted sheet does come
/// back through it. The transient form's checkpoint import is the same shape —
/// a binary picker through the same seam — and its product, an imported
/// checkpoint in the run's retained results, is outside what the sweep
/// compares; [`the_transient_checkpoint_import_press_answers_without_a_dialog`]
/// is its evidence. The Corners & sweeps page's Import… and Export… go through
/// the same seam, a sheet in and a sheet out;
/// [`the_run_set_sheet_presses_answer_without_a_dialog`] is theirs. Exact,
/// like the others: if the harness ever grows a way to see any of them, its
/// entry has to go.
const PRESSES_THIS_HARNESS_CANNOT_SEE: &[&str] = &[
    "Analyses/Transient: Button \"Import…\"",
    "RunSet: Button \"Export…\"",
    "RunSet: Button \"Import…\"",
    "Variables: Button \"Import…\"",
];

/// How many sweep presses open a modal.
///
/// Six, down from seven: the check no longer draws a report over the design.
/// It states a finding on the status line and files its findings on the
/// Problems page, so starting it opens nothing.
///
/// Five, down from six: the Analyses page's Plans, which opened the test
/// manager, left the page's bar; Tests… on the menu and the run chip open
/// it.
///
/// Four, down from five: the editor's Name…, which opened the rename
/// dialog, went; an analysis is renamed on its row and in the editor's
/// Name field.
///
/// Three, down from four: the Points row's Choose…, which opened the point
/// table, went; the row's Chosen opens it, through a select the sweep
/// presses open rather than through a choice.
///
/// Two, down from three: Add variable appends a row to the Variables table
/// rather than opening a dialog over it.
const MODAL_OPENERS_FLOOR: usize = 2;

/// The two whole-sweep numbers above, split by the surface that produced them:
/// segments excused for holding their selection, and presses that opened a
/// modal.
///
/// A surface absent from this table excuses nothing and opens nothing, which is
/// what makes the split stronger than the totals it replaced rather than weaker
/// — an excused press that migrates to another surface now fails on both
/// surfaces instead of cancelling out.
/// [`every_swept_surface_has_a_case_that_presses_it`] holds the two columns to
/// summing to [`HELD_SELECTION_CEILING`] and [`MODAL_OPENERS_FLOOR`], so
/// neither total can be quietly re-cut.
const SEGMENTS_AND_MODALS_PER_SURFACE: &[(&str, usize, usize)] = &[
    ("Analyses/Transient", 1, 1),
    ("Solver", 1, 0),
    ("Save", 0, 1),
    ("analysis options · Operating point", 2, 0),
    ("plan manager", 1, 0),
];

/// Modals a sweep press opened that Escape does not close here.
///
/// None. The one entry was "Validate plan", whose preflight report used to be
/// drawn by `workbench::frame` — which these surface-and-overlay passes do
/// not run, so there was no dialog on screen for Escape to reach. The pass
/// draws no report at all now, so the exemption has nothing to cover.
const MODALS_ESCAPE_DOES_NOT_CLOSE: &[&str] = &[];

/// How many destructive controls the sweep finds.
///
/// One, and the number is small for a reason worth stating: the fixtures the
/// sweep opens seed no design variables, saved outputs or capture groups, so
/// each of those registries draws its `Remove` disabled and the sweep never
/// enumerates it. Those four routes are pressed exhaustively by
/// `plan_removal`, which seeds a record precisely so it can remove one. The
/// Corners & sweeps page deletes a row or a corner from its menu, which the
/// sweep does not open; the page's own tests delete both. This floor guards the destructive controls a *default* plan reaches, and is not
/// a claim to cover the registries.
const DESTRUCTIVE_FLOOR: usize = 1;

// ----------------------------------------------------------------- one press

/// What one press did.
enum Answer {
    /// Something a reader could observe moved.
    Handled,
    /// The control already announced itself as its group's chosen option, and
    /// the press left it chosen. A live segment of a segmented control is not
    /// dead for declining to change what it already says — clearing the
    /// selection would be the defect, and this is the arm that says so.
    HeldItsSelection,
    /// Nothing a reader could observe moved.
    Dead,
    /// A pointer press on a text field put focus somewhere else, which means it
    /// reached a different widget than the one it aimed at.
    Misdirected(NodeId),
}

/// One press, and what the studio did about it.
struct Press {
    described: String,
    answer: Answer,
    opened_a_modal: bool,
    escaped: bool,
}

/// Press one control on a fixture of its own, and report what it did.
///
/// A modal the press raised is answered with Escape here rather than in a
/// sweep of its own, because it is the same press: opening a second fixture to
/// press the same control again would double the cost of the sweep to learn
/// something this pass already knows.
fn press_one(index: usize, surface: &str, target: NodeId) -> Press {
    let (name, app) = sweep_surface(index);
    assert_eq!(
        name, surface,
        "the surface order must be stable across rebuilds, or a press lands on another route"
    );
    let mut sweep = Sweep::open(app);
    let (before, nodes) = sweep.settle(surface);
    let (_, node) = nodes
        .iter()
        .find(|(id, _)| *id == target)
        .expect("a rebuilt surface republishes the control the plan enumerated");
    let described = describe(node);
    // A toggle button or a segment of the kit's segmented group, which
    // announces each option as a radio button.
    let holds_a_selection = matches!(node.role(), Role::Button | Role::RadioButton)
        && node.toggled() == Some(egui::accesskit::Toggled::True);
    if is_text_field(node) {
        let at = centre(node);
        let after = sweep.pointer_press(at);
        let answer = if after.focus == target {
            Answer::Handled
        } else {
            Answer::Misdirected(after.focus)
        };
        return Press {
            described,
            answer,
            opened_a_modal: false,
            escaped: true,
        };
    }
    let modal_before = sweep.modal_open();
    let after = sweep.press(target);
    let answer = if after.moved_from(&before) {
        Answer::Handled
    } else if holds_a_selection {
        Answer::HeldItsSelection
    } else {
        Answer::Dead
    };
    let opened_a_modal = !modal_before && sweep.modal_open();
    let escaped = if opened_a_modal {
        sweep.escape();
        !sweep.modal_open()
    } else {
        true
    };
    Press {
        described,
        answer,
        opened_a_modal,
        escaped,
    }
}

// -------------------------------------------------------------------- sweeps

/// The frozen tallies one surface's case holds itself to: the controls it
/// pressed when the sweep was measured, how many of those it may excuse as a
/// segment holding its selection, and how many of them opened a modal.
fn frozen_tallies_for(surface: &str) -> (usize, usize, usize) {
    let pressed = PRESSED_PER_SURFACE
        .iter()
        .find(|&&(name, _)| name == surface)
        .map_or_else(
            || panic!("{surface} is swept and is not in PRESSED_PER_SURFACE"),
            |&(_, count)| count,
        );
    let (held, modals) = SEGMENTS_AND_MODALS_PER_SURFACE
        .iter()
        .find(|&&(name, _, _)| name == surface)
        .map_or((0, 0), |&(_, held, modals)| (held, modals));
    (pressed, held, modals)
}

/// The entries of one frozen list that name this surface.
///
/// Every entry leads with the surface that produced it and the lists are sorted
/// whole, so one surface's entries are contiguous and already in order: a case
/// comparing its own sorted findings against this slice is making exactly the
/// claim the undivided list made. An entry naming a surface nothing sweeps
/// would go unchecked, which is what
/// [`every_swept_surface_has_a_case_that_presses_it`] refuses.
fn frozen_entries_for(list: &[&'static str], surface: &str) -> Vec<&'static str> {
    let prefix = format!("{surface}: ");
    list.iter()
        .copied()
        .filter(|entry| entry.starts_with(&prefix))
        .collect()
}

/// Every control one surface publishes answers the press it advertises, and
/// every modal one of those presses raises can be escaped again.
///
/// This is the gate SS-20 exists for. Around a hundred and fifty of the
/// studio's controls had never been pressed by anything: they were rendered,
/// named, measured for overflow and watched for drift, and no test asked
/// whether pressing one reached a handler.
///
/// Both claims are measured from the one press, the way the accessibility
/// sweep measures naming and overflow from the one fixture — a control that
/// raises a modal has to be pressed to find out, and pressing it again on a
/// second fixture to ask the second question would double a sweep that already
/// knows the answer.
///
/// The body one case per surface runs. A case names its own surface as well as
/// its index so that a reordered sweep fails here rather than pressing another
/// route's controls under this one's tallies.
fn press_every_control_on(index: usize, surface: &str) {
    let plan = studio_enumeration()
        .get(index)
        .unwrap_or_else(|| panic!("the sweep no longer reaches surface {index}, {surface}"));
    assert_eq!(
        plan.surface, surface,
        "the surface order must be stable across the binary, or this case is pressing another \
         route's controls"
    );

    let mut dead = Vec::new();
    let mut misdirected = Vec::new();
    let mut unseeable = Vec::new();
    let mut stuck = Vec::new();
    let mut held = Vec::new();
    let mut opened = 0usize;
    let mut pressed = 0usize;
    for (target, _) in &plan.targets {
        let press = press_one(index, surface, *target);
        let entry = format!("{surface}: {}", press.described);
        pressed += 1;
        match press.answer {
            Answer::Handled => {}
            Answer::HeldItsSelection => held.push(entry.clone()),
            Answer::Dead => {
                if PRESSES_THIS_HARNESS_CANNOT_SEE.contains(&entry.as_str()) {
                    unseeable.push(entry.clone());
                } else {
                    dead.push(entry.clone());
                }
            }
            Answer::Misdirected(landed) => {
                misdirected.push(format!(
                    "{entry} was pressed and focus landed on {landed:?}"
                ));
            }
        }
        if press.opened_a_modal {
            opened += 1;
            if !press.escaped {
                stuck.push(entry);
            }
        }
    }

    misdirected.sort();
    assert!(
        misdirected.is_empty(),
        "text fields whose press reached another widget:\n{}",
        misdirected.join("\n")
    );

    dead.sort();
    let dead: Vec<&str> = dead.iter().map(String::as_str).collect();
    assert_eq!(
        dead,
        frozen_entries_for(DEAD_CONTROLS, surface),
        "{surface}'s dead controls changed.\nA control listed in DEAD_CONTROLS is wired to \
         nothing: pressing it moves no state, opens nothing, stages no receipt, moves no focus \
         and asks the platform for nothing. A control that has left the list has been repaired \
         — delete its line."
    );

    unseeable.sort();
    let unseeable: Vec<&str> = unseeable.iter().map(String::as_str).collect();
    assert_eq!(
        unseeable,
        frozen_entries_for(PRESSES_THIS_HARNESS_CANNOT_SEE, surface),
        "a press this harness declared it could not see is now visible to it, or has stopped \
         being reachable; either way the exemption has to go"
    );

    stuck.sort();
    let stuck: Vec<&str> = stuck.iter().map(String::as_str).collect();
    assert_eq!(
        stuck,
        frozen_entries_for(MODALS_ESCAPE_DOES_NOT_CLOSE, surface),
        "modals a sweep press opened and Escape did not close"
    );

    let (pressed_floor, held_ceiling, modal_floor) = frozen_tallies_for(surface);
    assert!(
        pressed >= pressed_floor,
        "{surface} pressed {pressed} controls, against {pressed_floor} when it was measured; it \
         has stopped reaching controls it claims to cover"
    );
    if surface == "Solver" {
        assert_eq!(
            held,
            ["Solver: RadioButton \"Moderate\""],
            "only the already-selected accuracy may hold its selection without mutation"
        );
    }
    assert!(
        held.len() <= held_ceiling,
        "{} of {surface}'s presses were excused as a live segment holding its selection, \
         against a measured {held_ceiling}; that arm is a carve-out for segmented controls, not \
         a place for dead ones to hide: {held:?}",
        held.len()
    );
    assert!(
        opened >= modal_floor,
        "only {opened} of {surface}'s presses opened a modal, against a measured {modal_floor}; \
         this gate is no longer reaching the controls that raise one"
    );
}

/// One case per surface, and the record of which surface each case covers.
///
/// Spelled out rather than generated, because a test function has to exist at
/// compile time and nothing here can read the enumeration before the binary is
/// built. A surface the studio grows and this list does not is a surface
/// nothing presses, which is the hole
/// [`every_swept_surface_has_a_case_that_presses_it`] stands in.
macro_rules! surface_press_cases {
    ($(($index:expr, $surface:expr, $case:ident),)*) => {
        /// Every surface a case presses, in sweep order.
        const SWEPT_SURFACES: &[(usize, &str)] = &[$(($index, $surface),)*];

        $(
            #[test]
            fn $case() {
                on_studio_stack(|| press_every_control_on($index, $surface));
            }
        )*
    };
}

surface_press_cases! {
    (0, "Analyses/Transient", every_control_on_the_transient_form_answers_its_press),
    (1, "Analyses/Ac", every_control_on_the_ac_form_answers_its_press),
    (2, "Analyses/DcSweep", every_control_on_the_dc_sweep_form_answers_its_press),
    (3, "Analyses/Noise", every_control_on_the_noise_form_answers_its_press),
    (4, "Analyses/Stb", every_control_on_the_stability_form_answers_its_press),
    (5, "Analyses/Pss", every_control_on_the_pss_form_answers_its_press),
    (6, "Excitations", every_control_on_the_excitations_route_answers_its_press),
    (7, "Variables", every_control_on_the_variables_route_answers_its_press),
    (8, "Outputs", every_control_on_the_outputs_route_answers_its_press),
    (9, "RunSet", every_control_on_the_run_set_route_answers_its_press),
    (10, "Models", every_control_on_the_models_route_answers_its_press),
    (11, "ConnectRules", every_control_on_the_connect_rules_route_answers_its_press),
    (12, "Solver", every_control_on_the_solver_route_answers_its_press),
    (13, "Save", every_control_on_the_save_route_answers_its_press),
    (14, "analysis catalogue · Analyses",
        every_control_on_the_catalogue_over_analyses_answers_its_press),
    (15, "analysis catalogue · Excitations",
        every_control_on_the_catalogue_over_excitations_answers_its_press),
    (16, "analysis catalogue · Variables",
        every_control_on_the_catalogue_over_variables_answers_its_press),
    (17, "analysis catalogue · Outputs",
        every_control_on_the_catalogue_over_outputs_answers_its_press),
    (18, "analysis catalogue · RunSet",
        every_control_on_the_catalogue_over_the_run_set_answers_its_press),
    (19, "analysis catalogue · Models",
        every_control_on_the_catalogue_over_models_answers_its_press),
    (20, "analysis catalogue · ConnectRules",
        every_control_on_the_catalogue_over_connect_rules_answers_its_press),
    (21, "analysis catalogue · Solver",
        every_control_on_the_catalogue_over_the_solver_answers_its_press),
    (22, "analysis catalogue · Save", every_control_on_the_catalogue_over_save_answers_its_press),
    (23, "analysis catalogue · Results workspace",
        every_control_on_the_catalogue_over_the_results_workspace_answers_its_press),
    (24, "analysis options · Operating point",
        every_control_on_the_operating_point_options_answers_its_press),
    (25, "plan manager", every_control_on_the_plan_manager_answers_its_press),
    (26, "saved output", every_control_on_the_saved_output_dialog_answers_its_press),
    (27, "clone plan", every_control_on_the_clone_plan_dialog_answers_its_press),
    (28, "capture group", every_control_on_the_capture_group_dialog_answers_its_press),
    (29, "design variable import",
        every_control_on_the_design_variable_import_dialog_answers_its_press),
}

/// The sweep is divided into cases and nothing falls between them.
///
/// Splitting one case into thirty-seven moved three things that used to be
/// checked once into places that are only checked if something reaches them, so
/// each is re-made here as a claim about the division itself:
///
/// 1. Every surface the studio enumerates has a case, at the index and under
///    the name that case declares. A surface with no case would be swept by
///    nothing at all, and the frozen coverage tally would go on passing.
/// 2. Every entry of every frozen list of names belongs to a surface some case
///    presses. An entry naming a surface nothing sweeps is an exemption no
///    case can ever refuse.
/// 3. The per-surface numbers still add up to the whole-sweep numbers they were
///    cut from, so the division cannot quietly relax a total.
///
/// Enumeration only, and it shares the enumeration every case shares, so it is
/// the cheap gate a newly added surface trips first.
#[test]
fn every_swept_surface_has_a_case_that_presses_it() {
    let enumerated: Vec<(usize, &str)> = studio_enumeration()
        .iter()
        .map(|plan| (plan.index, plan.surface.as_str()))
        .collect();
    assert_eq!(
        enumerated, SWEPT_SURFACES,
        "the studio's surfaces and the cases that press them have come apart. A surface listed \
         here and not enumerated no longer exists; a surface enumerated and not listed is swept \
         by nothing."
    );

    let swept: Vec<&str> = SWEPT_SURFACES.iter().map(|&(_, name)| name).collect();
    for (list, name) in [
        (DEAD_CONTROLS, "DEAD_CONTROLS"),
        (
            PRESSES_THIS_HARNESS_CANNOT_SEE,
            "PRESSES_THIS_HARNESS_CANNOT_SEE",
        ),
        (MODALS_ESCAPE_DOES_NOT_CLOSE, "MODALS_ESCAPE_DOES_NOT_CLOSE"),
    ] {
        let partitioned: usize = swept
            .iter()
            .map(|surface| frozen_entries_for(list, surface).len())
            .sum();
        assert_eq!(
            partitioned,
            list.len(),
            "an entry of {name} names a surface no case presses, so no case can ever refuse it"
        );
    }

    let pressed: usize = PRESSED_PER_SURFACE.iter().map(|&(_, count)| count).sum();
    assert_eq!(
        pressed, PRESSED_FLOOR,
        "the per-surface press tally no longer adds up to the whole sweep's floor"
    );
    let held: usize = SEGMENTS_AND_MODALS_PER_SURFACE
        .iter()
        .map(|&(_, held, _)| held)
        .sum();
    assert_eq!(
        held, HELD_SELECTION_CEILING,
        "the per-surface segment ceilings no longer add up to the whole sweep's ceiling"
    );
    let modals: usize = SEGMENTS_AND_MODALS_PER_SURFACE
        .iter()
        .map(|&(_, _, modals)| modals)
        .sum();
    assert_eq!(
        modals, MODAL_OPENERS_FLOOR,
        "the per-surface modal floors no longer add up to the whole sweep's floor"
    );
    for &(surface, _, _) in SEGMENTS_AND_MODALS_PER_SURFACE {
        assert!(
            swept.contains(&surface),
            "{surface} carries a segment or modal tally and no case presses it"
        );
    }
}

/// Nothing in the studio removes a record without saying so.
///
/// Wave 2 put a review in front of every removal that orphans something, and
/// the four registries commit an orphan-free one on the click that asks for
/// it. Both are legitimate; committing in silence is not. So each destructive
/// control is pressed and required to have done one of the two — staged a
/// review, or written the receipt that names what it removed. A staged review
/// is then cancelled, and the plan has to be exactly what it was.
#[test]
fn every_destructive_press_is_reviewed_or_receipted() {
    on_studio_stack(press_every_destructive_control);
}

fn press_every_destructive_control() {
    let mut silent = Vec::new();
    let mut cost = Vec::new();
    let mut destructive = 0usize;
    for plan in studio_enumeration() {
        for (target, label) in &plan.targets {
            if !is_destructive(label) {
                continue;
            }
            let (name, app) = sweep_surface(plan.index);
            let mut sweep = Sweep::open(app);
            let (_, nodes) = sweep.settle(&name);
            let Some((_, node)) = nodes.iter().find(|(id, _)| id == target) else {
                continue;
            };
            let entry = format!("{}: {}", plan.surface, describe(node));
            destructive += 1;
            let plan_before = sweep.plan_records();
            let receipt_before = sweep.receipt();
            sweep.press(*target);
            let staged = sweep.review_open();
            if !staged && sweep.receipt() == receipt_before {
                silent.push(entry.clone());
            }
            if staged {
                sweep.cancel_review();
                if sweep.plan_records() != plan_before {
                    cost.push(entry);
                }
            }
        }
    }
    silent.sort();
    assert!(
        silent.is_empty(),
        "destructive controls that neither staged a review nor receipted what they did:\n{}",
        silent.join("\n")
    );
    cost.sort();
    assert!(
        cost.is_empty(),
        "removals that cost the plan something even though the review was cancelled:\n{}",
        cost.join("\n")
    );
    assert!(
        destructive >= DESTRUCTIVE_FLOOR,
        "the sweep found {destructive} destructive controls, against a measured \
         {DESTRUCTIVE_FLOOR}; it is not reaching the registries it claims to cover"
    );
}

/// The sweep press that starts the spec-sheet picker answers inside the frame.
///
/// `page_variables.rs`'s "Import…" is one of the two controls any surface this
/// sweep opens reaches `rfd` from; the transient form's checkpoint import,
/// below, is the other. Every other picker in the studio is behind a route the
/// sweep's fixtures do not stand on — the plan manager's package import and
/// export are drawn only in its exchange mode, and its draft opens in Browse.
/// This control used to raise a real Open dialog on the developer's desktop
/// and hold the test thread until a person closed it, so an unattended sweep
/// hung and an attended one recorded whichever file the person picked.
///
/// Both halves are checked from the press itself. Scripting a cancellation and
/// finding the script consumed is what says the press reached the seam rather
/// than a dialog; scripting a sheet and finding the guided import open on it is
/// what says the seam is the whole path, and not a stub that swallows the
/// press.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn the_sweep_press_that_starts_a_picker_answers_without_a_dialog() {
    on_studio_stack(spec_sheet_import_answers_without_a_dialog);
}

#[cfg(not(target_arch = "wasm32"))]
fn spec_sheet_import_answers_without_a_dialog() {
    use rspice_app_services::io::file_exchange::{
        ScriptedChoice, script_next_choice, scripted_choices_remaining, take_pickers_opened,
    };
    use rspice_app_simulate::workbench::state::workflow_drafts::SimulationWorkflowDialog;

    let index = (0..surface_count())
        .find(|&index| sweep_surface(index).0 == "Variables")
        .expect("the sweep covers the Variables route");
    fn import_control(nodes: &[(NodeId, Node)]) -> NodeId {
        nodes
            .iter()
            .find(|(_, node)| is_pressable(node) && announced(node) == "Import…")
            .map(|(id, _)| *id)
            .expect("the Variables route publishes the import control")
    }

    // A cancellation, which is what a reader who closes the picker gives.
    let (name, app) = sweep_surface(index);
    let mut sweep = Sweep::open(app);
    let (_, nodes) = sweep.settle(&name);
    let import = import_control(&nodes);
    take_pickers_opened();
    script_next_choice(ScriptedChoice::Cancelled);
    sweep.press(import);
    assert_eq!(
        take_pickers_opened(),
        ["Design variable spec sheet"],
        "the press did not reach the picker seam, so on a desktop build it reached a dialog"
    );
    assert_eq!(
        scripted_choices_remaining(),
        0,
        "the picker took the answer"
    );
    assert!(
        sweep.app.state.simulate.simulation_workflow.is_none(),
        "a cancelled pick opened a dialog"
    );

    // And a sheet, on a fixture of its own, which is the whole point of the
    // control.
    let directory =
        std::env::temp_dir().join(format!("rspice-press-sweep-picker-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("the scratch directory is made");
    let sheet = directory.join("variables.csv");
    std::fs::write(&sheet, "Name,Value\nvdd,1.8\n").expect("the scratch sheet is written");

    let (name, app) = sweep_surface(index);
    let mut sweep = Sweep::open(app);
    let (_, nodes) = sweep.settle(&name);
    let import = import_control(&nodes);
    script_next_choice(ScriptedChoice::Chose(sheet));
    sweep.press(import);
    assert_eq!(
        scripted_choices_remaining(),
        0,
        "the picker took the answer"
    );
    assert!(
        matches!(
            sweep.app.state.simulate.simulation_workflow,
            Some(SimulationWorkflowDialog::DesignVariableImport(_))
        ),
        "the picked sheet did not open the guided import"
    );

    std::fs::remove_dir_all(&directory).ok();
}

/// The transient form's checkpoint import answers inside the frame too.
///
/// The second control the sweep reaches a picker from, since the transient form
/// gained checkpoint capture and resume. Its whole product is a checkpoint in
/// the run's retained results, which none of the four terms the sweep compares
/// can see, so an unscripted press — a cancellation — reads as dead there and
/// is listed in [`PRESSES_THIS_HARNESS_CANNOT_SEE`]. This is the evidence for
/// that entry, checked the same two ways as the spec-sheet import: a scripted
/// cancellation is consumed by the seam and imports nothing, and a scripted
/// checkpoint file is imported.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn the_transient_checkpoint_import_press_answers_without_a_dialog() {
    on_studio_stack(transient_checkpoint_import_answers_without_a_dialog);
}

#[cfg(not(target_arch = "wasm32"))]
fn transient_checkpoint_import_answers_without_a_dialog() {
    use rspice_app_services::io::file_exchange::{
        ScriptedChoice, script_next_choice, scripted_choices_remaining, take_pickers_opened,
    };
    use rspice_core::engine::{TransientCheckpointEncoding, TransientStartupMode};

    const SURFACE: &str = "Analyses/Transient";
    const IMPORT: &str = "Import\u{2026}";
    let index = (0..surface_count())
        .find(|&index| sweep_surface(index).0 == SURFACE)
        .expect("the sweep covers the transient form");
    fn import_control(nodes: &[(NodeId, Node)]) -> NodeId {
        nodes
            .iter()
            .find(|(_, node)| is_pressable(node) && announced(node) == IMPORT)
            .map(|(id, _)| *id)
            .expect("the transient form publishes the checkpoint import")
    }
    fn imported(sweep: &Sweep) -> usize {
        sweep
            .app
            .state
            .model
            .simulation
            .retained
            .imported_transient_checkpoints
            .iter()
            .count()
    }

    // A cancellation.
    let (name, app) = sweep_surface(index);
    let mut sweep = Sweep::open(app);
    let (_, nodes) = sweep.settle(&name);
    let import = import_control(&nodes);
    take_pickers_opened();
    script_next_choice(ScriptedChoice::Cancelled);
    sweep.press(import);
    assert_eq!(
        take_pickers_opened(),
        ["RSpice transient checkpoint"],
        "the press did not reach the picker seam, so on a desktop build it reached a dialog"
    );
    assert_eq!(
        scripted_choices_remaining(),
        0,
        "the picker took the answer"
    );
    assert_eq!(
        imported(&sweep),
        0,
        "a cancelled pick imported a checkpoint"
    );

    // And a checkpoint file, on a fixture of its own.
    let deck = rspice_core::Netlist::parse(
        "Sweep checkpoint\nV1 in 0 1\nR1 in out 1k\nC1 out 0 1p\n.tran 1n 20n\n.end\n",
    )
    .expect("the checkpoint deck parses");
    let (_, images) = rspice_core::Engine::default()
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &deck,
            20e-9,
            1e-9,
            TransientStartupMode::OperatingPoint,
            &[7e-9],
            &rspice_core::NoAbort,
        )
        .expect("the checkpoint deck solves");
    let bytes = images[0]
        .checkpoint
        .to_bytes(TransientCheckpointEncoding::Packed)
        .expect("the checkpoint packs");
    let directory = std::env::temp_dir().join(format!(
        "rspice-press-sweep-checkpoint-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).expect("the scratch directory is made");
    let file = directory.join("accepted.rspice-tran");
    std::fs::write(&file, bytes).expect("the scratch checkpoint is written");

    let (name, app) = sweep_surface(index);
    let mut sweep = Sweep::open(app);
    let (_, nodes) = sweep.settle(&name);
    let import = import_control(&nodes);
    script_next_choice(ScriptedChoice::Chose(file));
    sweep.press(import);
    assert_eq!(
        scripted_choices_remaining(),
        0,
        "the picker took the answer"
    );
    assert_eq!(
        imported(&sweep),
        1,
        "the picked checkpoint was not imported"
    );

    std::fs::remove_dir_all(&directory).ok();
}

/// The Corners & sweeps page's Import… and Export… answer inside the frame.
///
/// Both reach a picker through the same seam as the spec-sheet import, and
/// neither product — a sheet written outside the process, or nothing after a
/// cancellation — is anything the sweep compares, so both are listed in
/// [`PRESSES_THIS_HARNESS_CANNOT_SEE`]. This is the evidence for those
/// entries: a scripted cancellation is consumed by the seam, a scripted
/// destination receives the sheet, and a scripted sheet replaces the rows —
/// or, while an analysis runs at points it would drop, is refused with
/// those points named.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn the_run_set_sheet_presses_answer_without_a_dialog() {
    on_studio_stack(run_set_sheet_presses_answer_without_a_dialog);
}

#[cfg(not(target_arch = "wasm32"))]
fn run_set_sheet_presses_answer_without_a_dialog() {
    use rspice_app_services::io::file_exchange::{
        ScriptedChoice, script_next_choice, scripted_choices_remaining, take_pickers_opened,
    };
    use rspice_simulation_contract::analysis_run_at::AnalysisRunAt;
    use rspice_simulation_contract::run_set::WrittenValues;

    const SURFACE: &str = "RunSet";
    const IMPORT: &str = "Import\u{2026}";
    const EXPORT: &str = "Export\u{2026}";
    let index = (0..surface_count())
        .find(|&index| sweep_surface(index).0 == SURFACE)
        .expect("the sweep covers the Corners & sweeps page");
    fn control(nodes: &[(NodeId, Node)], label: &str) -> NodeId {
        nodes
            .iter()
            .find(|(_, node)| is_pressable(node) && announced(node) == label)
            .map(|(id, _)| *id)
            .unwrap_or_else(|| panic!("the page publishes {label}"))
    }

    // A cancellation.
    let (name, app) = sweep_surface(index);
    let mut sweep = Sweep::open(app);
    let (_, nodes) = sweep.settle(&name);
    let rows_before = sweep.app.state.model.sim_setup.run_set.dimensions.len();
    take_pickers_opened();
    script_next_choice(ScriptedChoice::Cancelled);
    sweep.press(control(&nodes, IMPORT));
    assert_eq!(
        take_pickers_opened(),
        ["Corners and sweeps"],
        "the press did not reach the picker seam, so on a desktop build it reached a dialog"
    );
    assert_eq!(
        scripted_choices_remaining(),
        0,
        "the picker took the answer"
    );
    assert_eq!(
        sweep.app.state.model.sim_setup.run_set.dimensions.len(),
        rows_before,
        "a cancelled pick changed the rows"
    );

    // A destination, which receives the sheet.
    let directory =
        std::env::temp_dir().join(format!("rspice-press-sweep-run-set-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("the scratch directory is made");
    let written = directory.join("written.csv");
    let (_, nodes) = sweep.settle(&name);
    script_next_choice(ScriptedChoice::Chose(written.clone()));
    sweep.press(control(&nodes, EXPORT));
    assert_eq!(
        scripted_choices_remaining(),
        0,
        "the picker took the answer"
    );
    let text = std::fs::read_to_string(&written).expect("the sheet was written");
    assert!(
        text.starts_with("Row,Kind,Sets,Values,On"),
        "the written sheet does not read back:\n{text}"
    );

    // A sheet, over a test with an analysis that runs at chosen points: it
    // would leave that analysis running nowhere, and says so by naming the
    // points, never by their keys.
    let sheet = directory.join("read.csv");
    std::fs::write(
        &sheet,
        "Row,Kind,Sets,Values,On\nTemperature,Temperature,,\"-10, 50\",yes\n",
    )
    .expect("the scratch sheet is written");
    let import = |sweep: &mut Sweep| {
        let (_, nodes) = sweep.settle(&name);
        script_next_choice(ScriptedChoice::Chose(sheet.clone()));
        sweep.press(control(&nodes, IMPORT));
        assert_eq!(
            scripted_choices_remaining(),
            0,
            "the picker took the answer"
        );
        // The page reads the picked sheet on a frame after the one it was
        // picked on.
        sweep.settle(&name);
    };
    import(&mut sweep);
    let refusal = sweep.receipt().1;
    assert!(
        refusal.contains("running nowhere") && !refusal.contains("dimension-"),
        "the refusal names the points the sheet would drop: {refusal:?}"
    );
    assert_eq!(
        sweep.app.state.model.sim_setup.run_set.dimensions.len(),
        rows_before,
        "a refused sheet changed the rows"
    );

    // With every analysis running at every point, the sheet replaces the
    // rows.
    let plan = sweep
        .app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the sweep's plan resolves");
    let scoped: Vec<_> = plan
        .instances()
        .iter()
        .filter(|instance| matches!(instance.run_at(), AnalysisRunAt::SelectedPoints(_)))
        .map(|instance| instance.id())
        .collect();
    for id in scoped {
        plan.set_run_at(id, AnalysisRunAt::AllPoints)
            .expect("the plan runs the analysis at every point");
    }
    import(&mut sweep);
    let rows: Vec<_> = sweep
        .app
        .state
        .model
        .sim_setup
        .run_set
        .dimensions
        .iter()
        .map(|dimension| (dimension.name.clone(), dimension.written().clone()))
        .collect();
    assert_eq!(
        rows,
        [(
            "Temperature".to_owned(),
            WrittenValues::List {
                values: vec!["-10".to_owned(), "50".to_owned()],
            }
        )],
        "the picked sheet did not replace the rows; the plan says {:?}",
        sweep.receipt().1
    );

    std::fs::remove_dir_all(&directory).ok();
}

// ----------------------------------------------------------------- the gates

/// The sweep still covers every control it covered when it was measured.
///
/// Per surface, because a total alone hides a route that stopped rendering
/// behind another that grew. Enumeration only — this presses nothing, so it
/// stays cheap enough to be the gate a newly added control trips first.
///
/// It also holds the premise the tally rests on: that a node identity means
/// one control. egui derives a widget's automatic identity from where it sits
/// in its layout, so two routes drawn into the same panel could in principle
/// give their nth control the same identity under different names, and the
/// sweep would press one of them and count the other as covered. Every
/// identity the studio publishes has to answer to exactly one name.
#[test]
fn the_press_sweep_covers_every_control_it_covered_before() {
    let plan = studio_enumeration();
    let mut names: std::collections::BTreeMap<u64, BTreeSet<String>> =
        std::collections::BTreeMap::new();
    for surface in plan {
        for (id, label) in &surface.targets {
            names.entry(id.0).or_default().insert(label.clone());
        }
    }
    let shared: Vec<String> = names
        .iter()
        .filter(|(_, labels)| labels.len() > 1)
        .map(|(id, labels)| format!("{id} answers to {labels:?}"))
        .collect();
    assert!(
        shared.is_empty(),
        "one widget identity is announcing more than one name, so the sweep is pressing one \
         control and counting another as covered:\n{}",
        shared.join("\n")
    );

    let measured: Vec<(&str, usize)> = plan
        .iter()
        .map(|surface| (surface.surface.as_str(), surface.targets.len()))
        .collect();
    let mut shortfalls = Vec::new();
    for &(surface, floor) in PRESSED_PER_SURFACE {
        match measured
            .iter()
            .find(|&&(name, _)| name == surface)
            .map(|&(_, count)| count)
        {
            None => shortfalls.push(format!(
                "{surface} is in the tally and the studio no longer publishes it"
            )),
            Some(count) if count < floor => shortfalls.push(format!(
                "{surface} publishes {count} controls, and {floor} were pressed when this was \
                 measured"
            )),
            Some(_) => {}
        }
    }
    for &(surface, count) in &measured {
        if !PRESSED_PER_SURFACE.iter().any(|&(name, _)| name == surface) {
            shortfalls.push(format!(
                "{surface} publishes {count} controls and is not in the tally at all"
            ));
        }
    }
    assert!(
        shortfalls.is_empty(),
        "the press sweep's coverage moved:\n{}\n\nA new surface, or a new control on an old one, \
         is recorded in PRESSED_PER_SURFACE with the count the sweep now presses. A count that \
         fell means controls stopped being reachable.",
        shortfalls.join("\n")
    );
    let total: usize = measured.iter().map(|(_, count)| count).sum();
    assert!(
        total >= PRESSED_FLOOR,
        "the sweep enumerates {total} distinct controls, against a measured {PRESSED_FLOOR}"
    );
}

/// The surface the sweep lays out at draws every control inside itself.
///
/// The evidence behind [`SWEEP_SIZE`], kept as a test rather than as a comment
/// so a layout change that starts clipping a control at the sweep's own width
/// fails here rather than quietly narrowing what the sweep can see. A clipped
/// control is one the sweep would go on pressing by identity while no reader
/// could reach it at all, which is a worse answer than a red gate.
///
/// Measured from the rectangles [`studio_enumeration`] already recorded, which
/// are the ones the presses are aimed at: re-rendering the studio to measure
/// them again would cost a second full enumeration to answer a question the
/// first one has the answer to.
#[test]
fn the_sweep_viewport_reaches_every_control() {
    // Sub-pixel: a control resting exactly on the edge is inside it.
    const TOLERANCE: f64 = 0.5;

    let mut outside = Vec::new();
    let mut measured = 0usize;
    for plan in studio_enumeration() {
        for (described, bounds) in &plan.published {
            measured += 1;
            if bounds.x1 > f64::from(SWEEP_SIZE.0) + TOLERANCE
                || bounds.x0 < -TOLERANCE
                || bounds.y1 > f64::from(SWEEP_SIZE.1) + TOLERANCE
            {
                outside.push(format!(
                    "{}: {described} spans {:.1}..{:.1} x {:.1}..{:.1}",
                    plan.surface, bounds.x0, bounds.x1, bounds.y0, bounds.y1
                ));
            }
        }
    }
    outside.sort();
    assert!(
        outside.is_empty(),
        "controls the sweep's own surface cuts off:\n{}",
        outside.join("\n")
    );
    assert!(
        measured >= PRESSED_FLOOR,
        "the sweep laid out {measured} controls, against a measured {PRESSED_FLOOR}"
    );
}

// ------------------------------------------------------ destructive controls

/// Whether this control removes a record from the plan.
///
/// By what it announces, because that is what a reader goes by too. The four
/// registries all name the action `Remove`; the other verbs are here so a
/// route that spells it differently is swept rather than skipped.
fn is_destructive(label: &str) -> bool {
    const VERBS: [&str; 5] = ["Remove", "Delete", "Archive", "Discard", "Clear"];
    VERBS
        .iter()
        .any(|verb| label == *verb || label.starts_with(&format!("{verb} ")))
}

impl Sweep {
    /// Whether a removal review is staged.
    fn review_open(&self) -> bool {
        self.app.state.simulate.plan_removal_review.target.is_some()
    }

    /// Answer a staged review the way Cancel answers it, then run the frame the
    /// answer produces. The dialog itself is drawn by the application shell,
    /// which these surface-and-overlay passes do not run.
    fn cancel_review(&mut self) {
        self.app.state.simulate.plan_removal_review.close();
        self.pass(Vec::new());
    }

    /// The lifecycle receipt the studio last wrote, with how many plan
    /// outcomes the Console has recorded, so a new outcome that repeats an
    /// earlier message is still told from no outcome at all.
    fn receipt(&self) -> (usize, String) {
        let recorded = self
            .app
            .state
            .model
            .log_buffer
            .entries()
            .filter(|entry| entry.source == rspice_app_state::diagnostics::LogSource::Plan)
            .count();
        let status = &self.app.state.model.analysis_lifecycle_status;
        (recorded, status.message().to_owned())
    }

    /// Everything a removal could take: the plan, and the payload the project
    /// workspace holds for it.
    fn plan_records(&self) -> String {
        format!(
            "{:?}\n{:?}",
            self.app.state.model.sim_setup, self.app.state.model.workspace
        )
    }
}
