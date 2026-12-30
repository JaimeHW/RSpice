//! What the grid actually paints, measured.
//!
//! Every assertion here reads a position, a width or a role out of one frame's
//! output. "It painted something" is not a test: the defects this page has
//! shipped before were a column clipped at eight characters, a cell printed on
//! top of its neighbour, and a direction mark that rendered as a tofu box, and
//! none of those would fail an assertion about the presence of ink.

use rspice_ui_kit::raster::HeadlessContext as _;
use std::sync::Arc;

use egui::accesskit::Role;

use crate::workbench::AppState;
use rspice_app_state::state::netlist_diagnostics::{
    Diagnostic, DiagnosticFix, NetlistDiagnosticCollection,
};
use rspice_app_state::state::{ComponentType, Point};
use rspice_app_state::workbench::app_state::diagnostic_store::listing::{
    DiagnosticRow, RowStanding, listing,
};
use rspice_app_state::workbench::app_state::diagnostic_store::{
    DiagnosticInputs, DiagnosticLevel, DiagnosticRecord, DiagnosticRoute, DiagnosticSubject,
};
use rspice_app_workbench::workbench::docks::console::CONSOLE_ROW_MIN_HEIGHT;
use rspice_app_workbench::workbench::docks::console::problems::arrange::{Arrangement, Line};
use rspice_app_workbench::workbench::docks::console::problems::*;
use rspice_app_workbench::workbench::state::problems_view::{
    ProblemColumn, ProblemGrouping, ProblemsView,
};
use rspice_design::drc::{DrcLocation, DrcResult, DrcViolation, DrcViolationType};

mod row_actions;
mod waivers;

const WIDTH: f32 = 900.0;
const HEIGHT: f32 = 420.0;

fn open_state() -> AppState {
    let mut state = AppState::default();
    state.open_project_session();
    state
}

/// A waiver of a finding of `rule`, recorded at review.
fn waiver(rule: &str) -> rspice_vocabulary::diagnostics::DiagnosticSuppression {
    rspice_vocabulary::diagnostics::DiagnosticSuppression {
        rule: rule.to_owned(),
        reason: "accepted at review".to_owned(),
        author: "ana".to_owned(),
        waived_at_ms: 1_760_000_000_000,
    }
}

/// One finding from the test producer, about one node, saying `message`.
fn record(state: &AppState, code: &str, level: DiagnosticLevel, message: &str) -> DiagnosticRecord {
    DiagnosticRecord::new(
        rspice_vocabulary::diagnostics::CanonicalDiagnosticMetadata::current(
            "rspice.test",
            code,
            "doc",
            None,
            0,
            "validation",
            message,
        ),
        level,
        DiagnosticSubject::new(state.model.workspace.content.project.id(), "Node 'n1'"),
        message,
    )
}

fn publish(state: &mut AppState, records: Vec<DiagnosticRecord>) {
    state
        .publish_diagnostics(DiagnosticInputs::Dispatch, records)
        .expect("the dispatch digest is available");
}

/// `count` findings with nowhere to go, reported in the order of their
/// messages: "finding 00", "finding 01", and on.
fn state_with_findings(count: usize) -> AppState {
    let mut state = open_state();
    publish_findings(&mut state, count);
    state
}

fn publish_findings(state: &mut AppState, count: usize) {
    let records = (0..count)
        .map(|index| {
            record(
                state,
                &format!("T-{index:02}"),
                DiagnosticLevel::Warning,
                &format!("finding {index:02}"),
            )
        })
        .collect();
    publish(state, records);
}

/// One finding each from two rules of the live drawing: an error on an object
/// the drawing carries, and a warning on a wire.
fn state_with_design_findings() -> AppState {
    let mut state = open_state();
    publish_design_findings(&mut state);
    state
}

/// The two findings of [`state_with_design_findings`], on `state`'s own
/// drawing. Returns the resistor the error is about.
fn publish_design_findings(state: &mut AppState) -> u64 {
    let resistor = state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(40, 40));
    state.sync_active_schematic_to_workspace();
    let mut result = DrcResult::new();
    result.add_violation(DrcViolation::new(
        1,
        DrcViolationType::MissingParameter,
        "R1 has no resistance",
        DrcLocation::Component {
            id: resistor,
            name: "R1".to_owned(),
        },
    ));
    result.add_violation(DrcViolation::new(
        2,
        DrcViolationType::DanglingWire,
        "Wire ends open",
        DrcLocation::Point { x: 10.0, y: 0.0 },
    ));
    result.completed = true;
    state
        .publish_active_design_check_result(result)
        .expect("the fixture publishes a current receipt");
    resistor
}

/// A netlist finding that carries the fix its producer offered.
fn netlist_finding_with_a_fix(state: &mut AppState) {
    let mut diagnostic = Diagnostic::error("unknown model nchh");
    diagnostic.fix = Some(DiagnosticFix {
        label: "Replace with nch".to_owned(),
        span: 0..4,
        replacement: "nch".to_owned(),
        add_file: None,
    });
    // The canonical quick fixes are derived when the location is bound, so the
    // fix is attached before the line is.
    let diagnostic = diagnostic.with_line(Some(1));
    state.code.netlist.diagnostics = Arc::new(
        NetlistDiagnosticCollection::try_new(vec![diagnostic], "nchh\n")
            .expect("the fixture collection is well formed"),
    );
}

/// The listed findings' identities, in the order their producers reported
/// them.
fn reported(state: &AppState) -> Vec<uuid::Uuid> {
    let listed = listing(state);
    (0..listed.len())
        .filter_map(|index| listed.facet(index))
        .map(|facet| facet.id)
        .collect()
}

/// One node of the access tree, in the terms these tests read.
///
/// egui puts a label widget's text in the node's *value* and a control's in
/// its name, so a test that read only `label()` would miss every label.
struct Announced {
    role: Role,
    label: Option<String>,
    value: Option<String>,
    toggled: Option<egui::accesskit::Toggled>,
    selected: Option<bool>,
    expanded: Option<bool>,
    description: Option<String>,
    bounds: Option<egui::Rect>,
}

impl Announced {
    fn says(&self) -> Option<&str> {
        self.label.as_deref().or(self.value.as_deref())
    }

    fn selected(&self) -> bool {
        self.selected == Some(true)
    }
}

/// Everything one frame put on the screen, in the forms these tests measure.
struct Render {
    /// Every painted text, with the rectangle its laid-out galley covers.
    texts: Vec<(String, egui::Rect)>,
    /// Filled rectangles, with the colour they were filled in.
    fills: Vec<(egui::Rect, egui::Color32)>,
    /// Three-point paths: the painted direction and chevron marks.
    triangles: Vec<Vec<egui::Pos2>>,
    /// Straight strokes, with their colour: the strokes of a problem mark
    /// among them.
    segments: Vec<([egui::Pos2; 2], egui::Color32)>,
    /// Outlined rectangles, with their stroke: the focus ring among them.
    outlines: Vec<(egui::Rect, egui::Stroke)>,
    nodes: Vec<Announced>,
    /// What the frame put on the clipboard.
    copied: Option<String>,
}

impl Render {
    fn cell(&self, needle: &str) -> Option<egui::Rect> {
        self.texts
            .iter()
            .find(|(text, _)| text.contains(needle))
            .map(|(_, rect)| *rect)
    }

    fn text(&self, needle: &str) -> Option<egui::Pos2> {
        self.cell(needle).map(|rect| rect.min)
    }

    fn exact(&self, text: &str) -> Option<egui::Pos2> {
        self.exact_cell(text).map(|rect| rect.min)
    }

    fn exact_cell(&self, text: &str) -> Option<egui::Rect> {
        self.texts
            .iter()
            .find(|(painted, _)| painted == text)
            .map(|(_, rect)| *rect)
    }

    /// The row tooltip on screen: the one painted text that runs to more
    /// than one paragraph.
    fn tooltip(&self) -> Option<&str> {
        self.texts
            .iter()
            .map(|(text, _)| text.as_str())
            .find(|text| text.contains("\n\n"))
    }

    fn has(&self, needle: &str) -> bool {
        self.text(needle).is_some()
    }

    fn node(&self, says: &str) -> Option<&Announced> {
        self.nodes.iter().find(|node| node.says() == Some(says))
    }
}

/// The row a printed cell sits in: a row height, centred on the cell.
fn row_of(cell: egui::Rect) -> egui::Rect {
    egui::Rect::from_center_size(
        cell.center(),
        egui::vec2(cell.width(), CONSOLE_ROW_MIN_HEIGHT),
    )
}

/// One egui context, held across frames.
///
/// Focus, scroll position and the arrangement the page keeps between frames
/// all live in the context, so a test that clicks a row and then keys it has
/// to send both through the same one. A fresh context per frame would have no
/// focus to key against, and the keyboard tests would pass by doing nothing.
struct Harness {
    ctx: egui::Context,
    /// The identity of the panel the page was last drawn in, which the body's
    /// scroll position is kept under.
    page: std::cell::Cell<Option<egui::Id>>,
}

impl Harness {
    fn new() -> Self {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        Self {
            ctx,
            page: std::cell::Cell::new(None),
        }
    }

    fn frame(&self, state: &mut AppState, input: egui::RawInput) -> Render {
        if self.ctx.cumulative_pass_nr() == 0 {
            // This context counts passes from zero; a memo another harness
            // took of the same session must not answer for them.
            state.model.diagnostics.forget_pass();
        }
        let output = self.ctx.run_headless(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                self.page.set(Some(ui.id()));
                problems(ui, state);
            });
        });
        collect(output)
    }

    /// Scroll the body to `offset`, as the reader's own scrolling would.
    fn scroll_body_to(&self, offset: f32) {
        let id = self.body_scroll_id();
        let mut scroll =
            egui::scroll_area::State::load(&self.ctx, id).expect("the body has been drawn");
        scroll.offset.y = offset;
        scroll.store(&self.ctx, id);
    }

    /// Where the body is scrolled to.
    fn body_offset(&self) -> f32 {
        egui::scroll_area::State::load(&self.ctx, self.body_scroll_id())
            .expect("the body has been drawn")
            .offset
            .y
    }

    fn body_scroll_id(&self) -> egui::Id {
        self.page
            .get()
            .expect("the page has been drawn")
            .with(egui::IdSalt::new("workbench.problems"))
    }

    /// Draw a frame with nothing happening, which is what settles the sizing
    /// and the scroll position a previous frame asked for.
    fn settle(&self, state: &mut AppState) {
        let _ = self.frame(state, sized(egui::RawInput::default()));
    }

    /// Right-click the row printing `message`, and return the frame that
    /// draws its menu: a menu is laid out unseen on the frame it opens, and
    /// drawn after.
    fn open_menu(&self, state: &mut AppState, message: &str) -> Render {
        let render = self.frame(state, sized(egui::RawInput::default()));
        let _ = self.frame(state, right_click_on(&render, message));
        self.settle(state);
        self.frame(state, sized(egui::RawInput::default()))
    }

    /// Rest the pointer on the row printing `message` for longer than a
    /// tooltip waits, and return the frame that shows the row's tooltip.
    fn hover(&self, state: &mut AppState, message: &str) -> Render {
        let render = self.frame(state, sized(egui::RawInput::default()));
        let at = render
            .cell(message)
            .unwrap_or_else(|| panic!("{message:?} is printed"))
            .center();
        let now = self.ctx.input(|input| input.time);
        let _ = self.frame(
            state,
            sized(egui::RawInput {
                events: vec![egui::Event::PointerMoved(at)],
                time: Some(now + 0.1),
                ..Default::default()
            }),
        );
        let _ = self.frame(
            state,
            sized(egui::RawInput {
                time: Some(now + 2.0),
                ..Default::default()
            }),
        );
        self.frame(
            state,
            sized(egui::RawInput {
                time: Some(now + 2.1),
                ..Default::default()
            }),
        )
    }

    /// Give the table keyboard focus, as Tab does.
    fn focus_table(&self) {
        self.ctx
            .memory_mut(|memory| memory.request_focus(grid::body_id()));
    }

    fn focused(&self) -> Option<egui::Id> {
        self.ctx.memory(|memory| memory.focused())
    }

    /// Where the table's rows are shown, between the header and whatever is
    /// under the body.
    fn table(&self) -> egui::Rect {
        self.ctx
            .read_response(grid::body_id())
            .expect("the table was drawn")
            .rect
    }

    /// Whether the row printing `message` is shown whole in the table.
    fn shows_whole(&self, render: &Render, message: &str) -> bool {
        let table = self.table();
        render.cell(message).is_some_and(|cell| {
            let row = row_of(cell);
            row.top() >= table.top() - 0.5 && row.bottom() <= table.bottom() + 0.5
        })
    }
}

fn render(state: &mut AppState, input: egui::RawInput) -> Render {
    let harness = Harness::new();
    harness.settle(state);
    harness.frame(state, input)
}

fn collect(output: egui::FullOutput) -> Render {
    fn walk(shape: &egui::epaint::Shape, render: &mut Render) {
        match shape {
            egui::epaint::Shape::Text(text) => render.texts.push((
                text.galley.job.text.clone(),
                egui::Rect::from_min_size(text.pos, text.galley.size()),
            )),
            egui::epaint::Shape::Rect(rect) => {
                render.fills.push((rect.rect, rect.fill));
                if rect.stroke.width > 0.0 {
                    render.outlines.push((rect.rect, rect.stroke));
                }
            }
            egui::epaint::Shape::Path(path) if path.points.len() == 3 => {
                render.triangles.push(path.points.clone());
            }
            egui::epaint::Shape::LineSegment { points, stroke } => {
                render.segments.push((*points, stroke.color));
            }
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    walk(shape, render);
                }
            }
            _ => {}
        }
    }

    let mut render = Render {
        texts: Vec::new(),
        fills: Vec::new(),
        triangles: Vec::new(),
        segments: Vec::new(),
        outlines: Vec::new(),
        nodes: Vec::new(),
        copied: output
            .platform_output
            .commands
            .iter()
            .find_map(|command| match command {
                egui::OutputCommand::CopyText(text) => Some(text.clone()),
                _ => None,
            }),
    };
    for clipped in &output.shapes {
        walk(&clipped.shape, &mut render);
    }
    if let Some(update) = output.platform_output.accesskit_update {
        render.nodes = update
            .nodes
            .iter()
            .map(|(_, node)| Announced {
                role: node.role(),
                label: node.label().map(str::to_owned),
                value: node.value().map(str::to_owned),
                toggled: node.toggled(),
                selected: node.is_selected(),
                expanded: node.is_expanded(),
                description: node.description().map(str::to_owned),
                bounds: node.bounds().map(|bounds| {
                    egui::Rect::from_min_max(
                        egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                        egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                    )
                }),
            })
            .collect();
    }
    render
}

fn sized(input: egui::RawInput) -> egui::RawInput {
    sized_to(input, HEIGHT)
}

fn sized_to(input: egui::RawInput, height: f32) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(WIDTH, height),
        )),
        ..input
    }
}

fn keyed_with(key: egui::Key, modifiers: egui::Modifiers) -> egui::RawInput {
    sized(egui::RawInput {
        events: vec![
            egui::Event::ModifiersChanged(modifiers),
            egui::Event::Key {
                key,
                physical_key: Some(key),
                pressed: true,
                repeat: false,
                modifiers,
            },
        ],
        ..Default::default()
    })
}

fn keyed(key: egui::Key) -> egui::RawInput {
    keyed_with(key, egui::Modifiers::NONE)
}

fn clicked(pos: egui::Pos2) -> egui::RawInput {
    sized(egui::RawInput {
        events: vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ],
        ..Default::default()
    })
}

/// A click on the middle of the printed cell that says `message`.
fn click_on(render: &Render, message: &str) -> egui::RawInput {
    let cell = render
        .cell(message)
        .unwrap_or_else(|| panic!("{message:?} is printed"));
    clicked(cell.center())
}

/// A click on the middle of the text painted exactly `text`: a menu row or a
/// button, told apart from a longer text that holds it.
fn click_exact(render: &Render, text: &str) -> egui::RawInput {
    let cell = render
        .exact_cell(text)
        .unwrap_or_else(|| panic!("{text:?} is painted: {:?}", render.texts));
    clicked(cell.center())
}

/// A right-click on the middle of the printed cell that says `message`.
fn right_click_on(render: &Render, message: &str) -> egui::RawInput {
    let cell = render
        .cell(message)
        .unwrap_or_else(|| panic!("{message:?} is printed: {:?}", render.texts));
    let pressed = |pressed| egui::Event::PointerButton {
        pos: cell.center(),
        button: egui::PointerButton::Secondary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    sized(egui::RawInput {
        events: vec![
            egui::Event::PointerMoved(cell.center()),
            pressed(true),
            pressed(false),
        ],
        ..Default::default()
    })
}

/// The ordered column says which way it is read, in words a reader can hear
/// and in a mark that is drawn rather than typed — the bundled face has no
/// arrow glyphs and would print a tofu box.
#[test]
fn the_ordered_column_says_which_way_and_draws_its_mark() {
    let mut state = state_with_design_findings();
    let says = |render: &Render, words: &str| {
        render
            .nodes
            .iter()
            .any(|node| node.role == Role::Button && node.says() == Some(words))
    };
    let ascending = render(&mut state, sized(egui::RawInput::default()));
    assert!(
        says(&ascending, "Severity, sorted worst first"),
        "a page opens worst first, and its heading says so",
    );
    assert!(
        says(&ascending, "Sort by Rule"),
        "an unordered heading offers to order by itself",
    );

    state.workbench.problems_view.sort = ProblemColumn::Code;
    let by_rule = render(&mut state, sized(egui::RawInput::default()));
    assert!(says(&by_rule, "Rule, sorted ascending"));
    assert!(says(&by_rule, "Sort by Severity"));
    assert_eq!(
        by_rule.triangles.len(),
        ascending.triangles.len(),
        "the mark moves with the order: one column carries it at a time",
    );

    state.workbench.problems_view.sort = ProblemColumn::Severity;
    state.workbench.problems_view.descending = true;
    let descending = render(&mut state, sized(egui::RawInput::default()));
    assert!(descending.nodes.iter().any(|node| node.role == Role::Button
        && node.says() == Some("Severity, sorted least severe first")),);
    // The mark itself, found in the header band rather than among the rows'
    // own problem marks, and read for which way it points: ascending draws its
    // apex up, descending draws it down.
    let apex_down = |render: &Render| {
        let heading = render.exact("Severity").expect("the heading is painted");
        let mark = render
            .triangles
            .iter()
            .find(|points| {
                points
                    .iter()
                    .all(|point| (point.y - heading.y).abs() < grid::HEADER_HEIGHT)
            })
            .unwrap_or_else(|| {
                panic!(
                    "the ordered column carries a painted mark on the header row at {}: {:?}",
                    heading.y, render.triangles
                )
            });
        mark[2].y > mark[0].y
    };
    assert!(!apex_down(&ascending), "ascending points its apex up");
    assert!(apex_down(&descending), "descending points its apex down");
}

/// A page opens worst first, whatever order its producers reported in, and
/// reversing the order puts the worst finding last. The fixture reports the
/// warning first, so a page listing in reported order would fail the first
/// assertion.
#[test]
fn a_page_opens_with_the_worst_finding_first() {
    let mut state = open_state();
    let warning = record(&state, "T-WARN", DiagnosticLevel::Warning, "the warning");
    let error = record(&state, "T-ERROR", DiagnosticLevel::Error, "the error");
    publish(&mut state, vec![warning, error]);
    assert_eq!(
        listing(&state).row(0).map(|row| row.message),
        Some("the warning"),
        "precondition: the producer reported the warning first",
    );
    let positions = |render: &Render| {
        (
            render.text("the error").expect("the error is listed").y,
            render.text("the warning").expect("the warning is listed").y,
        )
    };

    let (error, warning) = positions(&render(&mut state, sized(egui::RawInput::default())));
    assert!(
        error < warning,
        "the error at {error} must be listed above the warning at {warning}",
    );

    state.workbench.problems_view.descending = true;
    let (error, warning) = positions(&render(&mut state, sized(egui::RawInput::default())));
    assert!(warning < error, "reversing the order reverses the rows");
}

/// Findings of one severity are listed by rule, then by subject, then by
/// location, whichever order they were reported in — and in that same order
/// whichever way the severity is read.
#[test]
fn findings_of_one_severity_are_listed_by_rule_subject_and_location() {
    use rspice_app_state::state::CellViewRef;

    let mut state = open_state();
    let finding = |state: &AppState, code: &str, subject: &str, cell: &str, message: &str| {
        let mut record = record(state, code, DiagnosticLevel::Warning, message);
        record.subject.object = subject.to_owned();
        record.subject.cell_view = Some(CellViewRef::new("work", cell, "schematic"));
        record
    };
    let records = vec![
        finding(&state, "T-B", "Net 'a'", "top", "rule b"),
        finding(&state, "T-A", "Net 'b'", "top", "subject b"),
        finding(&state, "T-A", "Net 'a'", "top", "location top"),
        finding(&state, "T-A", "Net 'a'", "amp", "location amp"),
        record(&state, "T-Z", DiagnosticLevel::Error, "the error"),
    ];
    publish(&mut state, records);

    let messages = |descending: bool| {
        let view = ProblemsView {
            descending,
            ..ProblemsView::default()
        };
        let listed = listing(&state);
        let arrangement = Arrangement::build(&listed, &view);
        arrangement
            .listed_rows()
            .filter_map(|index| listed.row(index).map(|row| row.message.to_owned()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        messages(false),
        [
            "the error",
            "location amp",
            "location top",
            "subject b",
            "rule b"
        ],
    );
    assert_eq!(
        messages(true),
        [
            "location amp",
            "location top",
            "subject b",
            "rule b",
            "the error"
        ],
    );
}

/// Findings in a source text are listed by file, then by line and column, as
/// the text is read, whatever their rules are called, and before those of
/// the same severity on a drawing.
#[test]
fn findings_in_a_source_are_listed_by_file_line_and_column() {
    use rspice_app_state::state::code_diagnostics::SourceDiagnosticCollection;
    use rspice_vocabulary::diagnostics::{DiagnosticSeverity, SourceDiagnostic};

    let mut state = open_state();
    let drawn = record(&state, "A-DRAWN", DiagnosticLevel::Error, "on the drawing");
    publish(&mut state, vec![drawn]);
    let code = |code: &str, severity, file: &str, line, column, message: &str| {
        SourceDiagnostic::current(
            "rspice.test",
            code,
            severity,
            message,
            "",
            Some(file.to_owned()),
            None,
            None,
            Some(line),
            Some(column),
        )
    };
    let error = DiagnosticSeverity::Error;
    state.code.source_editing.veriloga.compiles.list_for_test(
        rspice_app_state::state::ProjectSourceId::new(),
        Arc::new(
            SourceDiagnosticCollection::try_new(vec![
                code("T-A", error, "gain.va", 30, 1, "gain 30"),
                code("T-A", error, "stage.va", 2, 1, "stage 2"),
                code("T-C", error, "gain.va", 4, 9, "gain 4, column 9"),
                code("T-D", error, "gain.va", 4, 2, "gain 4, column 2"),
                code("T-B", error, "gain.va", 21, 1, "gain 21"),
                code("T-A", DiagnosticSeverity::Info, "gain.va", 1, 1, "info"),
            ])
            .expect("the fixture collection is well formed"),
        ),
        true,
    );

    let listed = listing(&state);
    let arrangement = Arrangement::build(&listed, &ProblemsView::default());
    let messages = arrangement
        .listed_rows()
        .filter_map(|index| listed.row(index).map(|row| row.message.to_owned()))
        .collect::<Vec<_>>();
    assert_eq!(
        messages,
        [
            "gain 4, column 2",
            "gain 4, column 9",
            "gain 21",
            "gain 30",
            "stage 2",
            "on the drawing",
            "info",
        ],
    );
}

/// Findings with equal keys keep the order their producer reported them in,
/// whichever way the column is read.
#[test]
fn findings_with_equal_keys_keep_their_reported_order_either_way() {
    let mut state = open_state();
    let records = vec![
        record(&state, "T-B", DiagnosticLevel::Warning, "b reported first"),
        record(&state, "T-A", DiagnosticLevel::Warning, "a reported first"),
        record(&state, "T-B", DiagnosticLevel::Warning, "b reported second"),
        record(&state, "T-A", DiagnosticLevel::Warning, "a reported second"),
    ];
    publish(&mut state, records);

    let messages = |descending: bool| {
        let mut view = state.workbench.problems_view.clone();
        view.sort = ProblemColumn::Code;
        view.descending = descending;
        let listed = listing(&state);
        let arrangement = Arrangement::build(&listed, &view);
        arrangement
            .listed_rows()
            .filter_map(|index| listed.row(index).map(|row| row.message.to_owned()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        messages(false),
        [
            "a reported first",
            "a reported second",
            "b reported first",
            "b reported second"
        ],
    );
    assert_eq!(
        messages(true),
        [
            "b reported first",
            "b reported second",
            "a reported first",
            "a reported second"
        ],
    );
}

/// The location column orders by line and then column, as numbers: line 9
/// comes before line 10.
#[test]
fn locations_order_by_line_number_not_by_spelling() {
    let mut state = open_state();
    let tenth = Diagnostic::error("on the tenth line").with_line(Some(9));
    let ninth = Diagnostic::error("on the ninth line").with_line(Some(8));
    state.code.netlist.diagnostics = Arc::new(
        NetlistDiagnosticCollection::try_new(vec![tenth, ninth], "")
            .expect("the fixture collection is well formed"),
    );
    state.workbench.problems_view.sort = ProblemColumn::Location;

    let render = render(&mut state, sized(egui::RawInput::default()));
    let ninth = render.text("on the ninth line").expect("listed").y;
    let tenth = render.text("on the tenth line").expect("listed").y;
    assert!(
        ninth < tenth,
        "line 9 at {ninth} is listed above line 10 at {tenth}",
    );
}

/// A count beside a toggle describes what that toggle would list under the
/// other filters, not what the whole list holds.
#[test]
fn a_severity_count_describes_what_its_toggle_would_list() {
    let mut state = state_with_design_findings();
    netlist_finding_with_a_fix(&mut state);

    let view = state.workbench.problems_view.clone();
    let listed = listing(&state);
    let arrangement = Arrangement::build(&listed, &view);
    assert_eq!(
        arrangement.tally.severity(DiagnosticLevel::Error),
        2,
        "one rule error and one netlist error",
    );
    assert_eq!(arrangement.tally.severity(DiagnosticLevel::Warning), 1);
    assert_eq!(arrangement.listed, 3);
    drop(listed);

    // Narrowed to one producer, the error count describes what the severity
    // toggle would list *there* — not the two errors the whole list holds.
    state.workbench.problems_view.producer = Some("rspice.design.rules".to_owned());
    let view = state.workbench.problems_view.clone();
    let listed = listing(&state);
    let arrangement = Arrangement::build(&listed, &view);
    assert_eq!(arrangement.tally.severity(DiagnosticLevel::Error), 1);
    assert_eq!(arrangement.listed, 2);
    assert_eq!(
        arrangement.tally.producers.len(),
        2,
        "the producer control still offers every producer present",
    );
}

/// The waiver toggle says how many waived findings it would list under the
/// other filters, and keeps saying so while it is hiding them.
#[test]
fn the_waiver_toggle_counts_what_it_would_list() {
    let mut state = open_state();
    let mut waived = record(
        &state,
        "T-WAIVED",
        DiagnosticLevel::Error,
        "a waived finding",
    );
    waived.canonical.suppression = Some(waiver("T-WAIVED"));
    let open = record(
        &state,
        "T-OPEN",
        DiagnosticLevel::Warning,
        "an open finding",
    );
    publish(&mut state, vec![waived, open]);

    let listed = render(&mut state, sized(egui::RawInput::default()));
    assert!(listed.exact("1 Waived").is_some(), "{:?}", listed.texts);
    assert!(listed.has("a waived finding"));

    state.workbench.problems_view.waived = false;
    let hidden = render(&mut state, sized(egui::RawInput::default()));
    assert!(
        hidden.exact("1 Waived").is_some(),
        "hiding waived findings leaves the toggle saying what it would list",
    );
    assert!(!hidden.has("a waived finding"));

    state
        .workbench
        .problems_view
        .severities
        .toggle(DiagnosticLevel::Error);
    let narrowed = render(&mut state, sized(egui::RawInput::default()));
    assert!(
        narrowed.exact("0 Waived").is_some(),
        "with errors hidden too, the toggle would list nothing: {:?}",
        narrowed.texts,
    );
}

/// The text filter matches the rule, the subject and the message, and lists
/// nothing else.
#[test]
fn the_text_filter_lists_only_what_it_matches() {
    let mut state = state_with_design_findings();
    state.workbench.problems_view.text = "resistance".to_owned();
    let render = render(&mut state, sized(egui::RawInput::default()));
    assert!(render.has("R1 has no resistance"));
    assert!(
        !render.has("Wire ends open"),
        "a finding the filter excludes is not listed",
    );
    assert!(
        render.has("of 2 findings listed"),
        "the page says how much of the list it is showing: {:?}",
        render.texts,
    );
}

/// Grouping prints one header per group, announced with the group's own
/// counts and whether it is expanded, and the header collapses it.
#[test]
fn grouping_prints_a_header_that_carries_its_counts_and_collapses() {
    let mut state = state_with_design_findings();
    netlist_finding_with_a_fix(&mut state);
    state.workbench.problems_view.grouping = ProblemGrouping::Producer;
    let header = "Design rules · 1 error · 1 warning";

    let grouped = render(&mut state, sized(egui::RawInput::default()));
    let node = grouped
        .node(header)
        .unwrap_or_else(|| panic!("the group header is announced as {header:?}"));
    assert_eq!(node.role, Role::Button);
    assert_eq!(
        node.expanded,
        Some(true),
        "an open group says it is expanded"
    );
    assert_eq!(node.toggled, None, "and not that it is a toggle pressed");
    assert!(grouped.has("R1 has no resistance"));

    state.workbench.problems_view.collapse("Design rules", true);
    let collapsed = render(&mut state, sized(egui::RawInput::default()));
    let node = collapsed
        .node(header)
        .expect("a collapsed group still states what it holds");
    assert_eq!(node.expanded, Some(false));
    assert!(
        !collapsed.has("R1 has no resistance"),
        "a collapsed group lists none of its rows",
    );
}

/// Copy copies what the count on it says: every listed finding, a collapsed
/// group's included.
#[test]
fn copying_what_is_listed_includes_collapsed_groups() {
    let mut state = state_with_design_findings();
    netlist_finding_with_a_fix(&mut state);
    state.workbench.problems_view.grouping = ProblemGrouping::Producer;
    state.workbench.problems_view.collapse("Design rules", true);

    let listed = listing(&state);
    let arrangement = Arrangement::build(&listed, &state.workbench.problems_view);
    assert_eq!(arrangement.listed, 3);
    let printed = (0..arrangement.lines())
        .filter(|line| matches!(arrangement.line(*line), Some(Line::Row(_))))
        .count();
    assert!(
        printed < arrangement.listed,
        "precondition: the collapsed group's findings are not printed",
    );
    let copied = copy_of_listed(&listed, &arrangement);
    assert_eq!(
        copied.lines().count(),
        arrangement.listed + 1,
        "a heading and one line per listed finding: {copied}",
    );
    assert!(copied.contains("R1 has no resistance"));
    assert!(copied.contains("Wire ends open"));
}

/// A message holding a tab, a line break and quotes stays one cell when it is
/// pasted into a sheet: the field is quoted and its quotes doubled.
#[test]
fn a_copied_row_keeps_tabs_and_line_breaks_inside_their_cell() {
    let mut state = open_state();
    let message = record(
        &state,
        "T-1",
        DiagnosticLevel::Error,
        "two\tcolumns\nand \"two\" lines",
    );
    publish(&mut state, vec![message]);
    let listed = listing(&state);
    let row = listed.row(0).expect("listed");
    assert_eq!(
        copy_of(&row),
        "Error\tT-1\tNode 'n1'\ttest\t\t\"two\tcolumns\nand \"\"two\"\" lines\"\t",
    );
}

/// The canvas tour and the grid stand on one finding. Before this the page had
/// no selection and the tour kept an index nothing else could read.
#[test]
fn the_canvas_tour_and_the_grid_stand_on_one_finding() {
    let mut state = state_with_design_findings();
    state.navigation().cycle_violation(1);
    let standing = state
        .model
        .diagnostics
        .current_finding()
        .expect("the tour stands on a finding");

    let message = state
        .model
        .diagnostics
        .batches()
        .flat_map(|batch| batch.records.iter())
        .find(|record| record.canonical.diagnostic_id == standing)
        .map(|record| record.message.clone())
        .expect("the finding the tour stands on is a published record");

    let render = render(&mut state, sized(egui::RawInput::default()));
    // The rows, told apart from any other text that names the findings by the
    // role only a row carries.
    let rows: Vec<&Announced> = render
        .nodes
        .iter()
        .filter(|node| {
            node.role == Role::ListBoxOption
                && node.says().is_some_and(|says| {
                    says.contains("R1 has no resistance") || says.contains("Wire ends open")
                })
        })
        .collect();
    assert_eq!(
        rows.len(),
        2,
        "both findings are reachable: {:?}",
        rows.iter().map(|node| node.says()).collect::<Vec<_>>(),
    );
    let selected: Vec<&&Announced> = rows.iter().filter(|node| node.selected()).collect();
    assert_eq!(
        selected.len(),
        1,
        "exactly one row is the current row: {:?}",
        rows.iter()
            .map(|node| (node.says(), node.selected()))
            .collect::<Vec<_>>(),
    );
    assert!(
        selected[0]
            .says()
            .is_some_and(|says| says.contains(&message)),
        "the selected row is the finding the tour stands on: {message:?}",
    );

    // And the selection is painted, not merely announced.
    let accent = rspice_app_workbench::ui::tokens::Tokens::default()
        .color
        .accent
        .linear_multiply(0.14);
    assert!(
        render
            .fills
            .iter()
            .any(|(rect, fill)| *fill == accent
                && (rect.height() - CONSOLE_ROW_MIN_HEIGHT).abs() < 0.5),
        "the current row carries the selection fill",
    );
}

/// Clicking a row that leads somewhere follows it and hands the keyboard on:
/// the table does not keep focus, so the shortcuts of the surface the route
/// lands on are not held off by it. Next finding is the one checked: a key
/// pressed alone, it is held off whenever anything outside the canvas holds
/// focus.
#[test]
fn following_a_row_with_a_click_leaves_the_shortcuts_working() {
    use rspice_app_design::workbench::design::commands::DesignCommand;
    use rspice_app_workbench::workbench::app_state::session::shortcuts::{
        KeyFocus, ShortcutEnvironment, ShortcutInputSnapshot, runtime_command_platform,
    };

    let mut state = state_with_design_findings();
    let harness = Harness::new();
    harness.settle(&mut state);
    let render = harness.frame(&mut state, sized(egui::RawInput::default()));
    let _ = harness.frame(&mut state, click_on(&render, "R1 has no resistance"));
    assert!(
        state.model.diagnostics.take_pending_route().is_some(),
        "precondition: the click followed the finding",
    );
    harness.settle(&mut state);
    assert_eq!(harness.focused(), None, "nothing on the page kept focus");

    // The frame loop resolves shortcuts before it draws, with "something
    // other than the canvas has focus" read exactly as here.
    let next_finding = |harness: &Harness, state: &mut AppState| {
        let mut command = None;
        let _ = harness
            .ctx
            .run_headless(keyed(egui::Key::CloseBracket), |ui| {
                let ctx = ui.ctx().clone();
                let focus = if ctx.memory(|memory| memory.focused().is_some()) {
                    KeyFocus::Widget { takes: &[] }
                } else {
                    KeyFocus::None
                };
                let snapshot =
                    ctx.input(|input| ShortcutInputSnapshot::from_input_state(input, focus));
                let profile = state.model.preferences.shortcuts().clone();
                command = state
                    .shortcut_resolver
                    .resolve(
                        &snapshot,
                        &profile,
                        &crate::workbench::commands::vocabulary::CommandRegistry,
                        runtime_command_platform(&ctx),
                        ShortcutEnvironment {
                            workspace: rspice_app_state::workbench::workspace::Workspace::Design,
                            active_view: Some(rspice_app_state::state::ViewType::Schematic),
                            canvas_focus: false,
                            source_editor_focus: false,
                        },
                        std::time::Duration::from_secs(1),
                        |_| true,
                    )
                    .command;
                egui::CentralPanel::default().show(ui, |ui| problems(ui, state));
            });
        command
    };
    assert_eq!(
        next_finding(&harness, &mut state),
        Some(DesignCommand::NextViolation.key()),
        "the next-finding shortcut works straight after the click",
    );

    // The same key while the table holds focus is held off, which is why the
    // table must not keep it.
    harness.focus_table();
    harness.settle(&mut state);
    assert_eq!(next_finding(&harness, &mut state), None);
}

/// The application root with a project open on the Design workspace and an
/// empty drawing, as the frame loop finds it.
fn design_app() -> crate::workbench::RSpiceApp {
    let mut app = crate::workbench::RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state
        .workbench
        .activate(rspice_app_state::workbench::workspace::Workspace::Design);
    app.state.model.schematic = rspice_app_state::state::SchematicState::default();
    app.state.model.schematic.session.editor.needs_fit = false;
    app.state
        .model
        .schematic
        .session
        .editor
        .needs_drawing_sheet_fit = false;
    app
}

/// One frame in the order the frame loop runs it: shortcuts first, then the
/// dock, then the central canvas, and last the route the dock asked for.
fn app_frame(
    ctx: &egui::Context,
    app: &mut crate::workbench::RSpiceApp,
    input: egui::RawInput,
) -> Render {
    collect(ctx.run_headless(input, |ui| {
        app.handle_shortcuts(ui.ctx());
        let whole = ui.max_rect();
        let (canvas, dock) = whole.split_top_bottom_at_y(whole.top() + 160.0);
        ui.scope_builder(egui::UiBuilder::new().max_rect(dock), |ui| {
            problems(ui, &mut app.state);
        });
        ui.scope_builder(egui::UiBuilder::new().max_rect(canvas), |ui| {
            rspice_app_design::schematic::view::render_schematic_view(
                ui,
                &mut app.state.canvas_frame(),
                None,
            );
        });
        crate::workbench::diagnostic_routes::apply_pending(ui.ctx(), app);
    }))
}

/// Following a finding to the drawing gives the canvas the keyboard, so the
/// canvas's own keys act on what the finding named straight away rather than
/// after a click on the canvas the reader was just taken to.
#[test]
fn following_a_finding_to_the_drawing_gives_the_canvas_the_keyboard() {
    use rspice_app_workbench::workbench::app_state::session::shortcuts::engineering_canvas_has_focus;

    let mut app = design_app();
    let resistor = publish_design_findings(&mut app.state);
    let harness = Harness::new();
    let _ = app_frame(&harness.ctx, &mut app, sized(egui::RawInput::default()));
    let render = app_frame(&harness.ctx, &mut app, sized(egui::RawInput::default()));
    let _ = app_frame(
        &harness.ctx,
        &mut app,
        click_on(&render, "R1 has no resistance"),
    );
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_component(resistor),
        "precondition: the route was followed to the resistor",
    );

    let _ = app_frame(&harness.ctx, &mut app, sized(egui::RawInput::default()));
    assert!(
        engineering_canvas_has_focus(
            &harness.ctx,
            rspice_app_state::workbench::workspace::Workspace::Design,
            Some(rspice_app_state::state::ViewType::Schematic),
        ),
        "the canvas the finding led to holds the keyboard",
    );
    let _ = app_frame(&harness.ctx, &mut app, keyed(egui::Key::Delete));
    assert!(
        app.state
            .model
            .schematic
            .document()
            .components
            .iter()
            .all(|component| component.id != resistor),
        "Delete acts on the object the finding named",
    );
}

/// Escape on the first frame the table holds focus clears the row in the
/// application too. The frame loop resolves shortcuts before any dock is
/// drawn, and on that frame egui has already let go of the table, so without
/// the table's claim the Escape would be taken as Cancel and never reach it.
#[test]
fn escape_on_the_first_focused_frame_is_the_tables_and_not_cancel() {
    let mut app = design_app();
    publish_findings(&mut app.state, 3);
    let order = reported(&app.state);
    let harness = Harness::new();

    let mut taken = false;
    let _ = harness.ctx.run_headless(keyed(egui::Key::Escape), |ui| {
        app.handle_shortcuts(ui.ctx());
        taken = !ui.input(|input| input.key_pressed(egui::Key::Escape));
    });
    assert!(
        taken,
        "precondition: with nothing focused, Escape is a shortcut's"
    );

    let _ = app_frame(&harness.ctx, &mut app, sized(egui::RawInput::default()));
    let render = app_frame(&harness.ctx, &mut app, sized(egui::RawInput::default()));
    // A row with nowhere to go gives the table focus on the frame it is
    // clicked, which leaves the next frame its first focused one.
    let _ = app_frame(&harness.ctx, &mut app, click_on(&render, "finding 01"));
    assert_eq!(
        app.state.model.diagnostics.current_finding(),
        Some(order[1])
    );
    assert_eq!(harness.focused(), Some(grid::body_id()));

    let _ = app_frame(&harness.ctx, &mut app, keyed(egui::Key::Escape));
    assert_eq!(
        app.state.model.diagnostics.current_finding(),
        None,
        "the Escape cleared the row",
    );
}

/// A row with nowhere to go keeps the reader in the table: the click makes it
/// current and gives the table the keyboard, so the arrows go on from it.
#[test]
fn clicking_a_row_with_nowhere_to_go_keeps_the_keyboard_in_the_table() {
    let mut state = state_with_findings(4);
    let order = reported(&state);
    let harness = Harness::new();
    harness.settle(&mut state);
    let render = harness.frame(&mut state, sized(egui::RawInput::default()));
    let _ = harness.frame(&mut state, click_on(&render, "finding 01"));
    assert_eq!(state.model.diagnostics.current_finding(), Some(order[1]));
    assert_eq!(harness.focused(), Some(grid::body_id()));
    assert!(state.model.diagnostics.take_pending_route().is_none());

    harness.settle(&mut state);
    let _ = harness.frame(&mut state, keyed(egui::Key::ArrowDown));
    assert_eq!(state.model.diagnostics.current_finding(), Some(order[2]));
}

/// The arrows move the one shared selection, Enter follows the current row —
/// the row the keys moved to, not the one first clicked — and Escape clears
/// it.
#[test]
fn the_keyboard_moves_follows_and_clears_the_current_finding() {
    let mut state = state_with_design_findings();
    let order = reported(&state);
    assert_eq!(order.len(), 2, "the fixture publishes two findings");
    let route_of = |state: &AppState, finding: uuid::Uuid| {
        let listed = listing(state);
        (0..listed.len())
            .filter_map(|index| listed.row(index))
            .find(|row| row.id == finding)
            .and_then(|row| row.route)
    };
    let second_route = route_of(&state, order[1]).expect("the wire finding leads somewhere");

    let harness = Harness::new();
    harness.settle(&mut state);
    harness.focus_table();
    let _ = harness.frame(&mut state, keyed(egui::Key::ArrowDown));
    assert_eq!(
        state.model.diagnostics.current_finding(),
        Some(order[0]),
        "Down from nothing current stands on the first listed finding",
    );
    let _ = harness.frame(&mut state, keyed(egui::Key::ArrowDown));
    assert_eq!(state.model.diagnostics.current_finding(), Some(order[1]));
    let _ = harness.frame(&mut state, keyed(egui::Key::ArrowUp));
    assert_eq!(state.model.diagnostics.current_finding(), Some(order[0]));
    let _ = harness.frame(&mut state, keyed(egui::Key::ArrowDown));

    let _ = harness.frame(&mut state, keyed(egui::Key::Enter));
    assert_eq!(
        state.model.diagnostics.take_pending_route(),
        Some(second_route),
        "Enter follows the finding the keys stand on",
    );
    assert_eq!(
        harness.focused(),
        None,
        "and hands the keyboard to where it leads",
    );

    harness.focus_table();
    harness.settle(&mut state);
    let _ = harness.frame(&mut state, keyed(egui::Key::Escape));
    assert_eq!(
        state.model.diagnostics.current_finding(),
        None,
        "Escape clears the current finding",
    );
    assert_eq!(harness.focused(), None, "and lets the table go");
}

/// Escape on the very first frame the table holds focus still clears the
/// row, though egui lets go of focus on that frame before the page runs.
#[test]
fn escape_straight_after_focusing_the_table_clears_the_row() {
    let mut state = state_with_findings(3);
    let order = reported(&state);
    state.model.diagnostics.set_current_finding(Some(order[1]));
    let harness = Harness::new();
    harness.settle(&mut state);
    harness.focus_table();
    let _ = harness.frame(&mut state, keyed(egui::Key::Escape));
    assert_eq!(state.model.diagnostics.current_finding(), None);
}

/// Arrows on consecutive frames, the first of them on the frame the table
/// gained focus, each move exactly one row, and the table keeps focus
/// throughout: egui's own focus never moves past a row.
#[test]
fn arrows_on_consecutive_frames_move_one_row_each() {
    let mut state = state_with_findings(6);
    let order = reported(&state);
    let harness = Harness::new();
    harness.settle(&mut state);
    harness.focus_table();
    for expected in &order[..4] {
        let _ = harness.frame(&mut state, keyed(egui::Key::ArrowDown));
        assert_eq!(state.model.diagnostics.current_finding(), Some(*expected));
        assert_eq!(harness.focused(), Some(grid::body_id()));
    }
}

/// Home and End go to the ends of the list; the page keys move by what the
/// body shows and stop at the ends rather than wrapping.
#[test]
fn home_end_and_the_page_keys_move_through_the_list() {
    let mut state = state_with_findings(60);
    let order = reported(&state);
    let harness = Harness::new();
    harness.settle(&mut state);
    harness.focus_table();

    let _ = harness.frame(&mut state, keyed(egui::Key::End));
    assert_eq!(
        state.model.diagnostics.current_finding(),
        order.last().copied()
    );
    let _ = harness.frame(&mut state, keyed(egui::Key::PageDown));
    assert_eq!(
        state.model.diagnostics.current_finding(),
        order.last().copied(),
        "a page key stops at the end of the list",
    );
    let _ = harness.frame(&mut state, keyed(egui::Key::Home));
    assert_eq!(state.model.diagnostics.current_finding(), Some(order[0]));
    let _ = harness.frame(&mut state, keyed(egui::Key::PageUp));
    assert_eq!(state.model.diagnostics.current_finding(), Some(order[0]));

    let _ = harness.frame(&mut state, keyed(egui::Key::PageDown));
    let paged = order
        .iter()
        .position(|finding| state.model.diagnostics.current_finding() == Some(*finding))
        .expect("a listed finding is current");
    assert!(
        paged > 1 && paged < order.len() - 1,
        "a page moves by more than a row and less than the list: {paged}",
    );
    let render = harness.frame(&mut state, sized(egui::RawInput::default()));
    assert!(
        harness.shows_whole(&render, &format!("finding {paged:02}")),
        "and the row it lands on is shown",
    );
}

/// The groups `state` lists under its own reading position, by label, in the
/// order they are printed.
fn group_labels(state: &AppState) -> Vec<String> {
    let listed = listing(state);
    let arrangement = Arrangement::build(&listed, &state.workbench.problems_view);
    (0..arrangement.lines())
        .filter_map(|line| match arrangement.line(line) {
            Some(Line::Group(group)) => arrangement.group(group).map(|group| group.label.clone()),
            Some(Line::Row(_)) | None => None,
        })
        .collect()
}

/// A group closed with the mouse opens again from the keyboard alone, as a
/// tree does: the header is a line the arrows stand on, Right opens it and
/// goes into it, Left comes back out to it and closes it, and Enter and Space
/// open and close it.
#[test]
fn a_group_closed_with_the_mouse_opens_again_from_the_keyboard() {
    let mut state = state_with_design_findings();
    netlist_finding_with_a_fix(&mut state);
    state.workbench.problems_view.grouping = ProblemGrouping::Producer;
    let label = "Design rules";
    let first_of_group = {
        let listed = listing(&state);
        (0..listed.len())
            .filter_map(|index| listed.row(index))
            .find(|row| row.message == "R1 has no resistance")
            .map(|row| row.id)
            .expect("the resistor's finding is listed")
    };
    let harness = Harness::new();
    harness.settle(&mut state);
    let render = harness.frame(&mut state, sized(egui::RawInput::default()));
    let header = render
        .nodes
        .iter()
        .find(|node| {
            node.expanded.is_some() && node.says().is_some_and(|says| says.starts_with(label))
        })
        .and_then(|node| node.bounds)
        .expect("the group's header is drawn");

    let _ = harness.frame(&mut state, clicked(header.center()));
    assert!(
        state.workbench.problems_view.is_collapsed(label),
        "the click closed it"
    );
    assert_eq!(
        harness.focused(),
        Some(grid::body_id()),
        "and left the keyboard in the table",
    );
    assert_eq!(
        state.workbench.problems_view.current_group.as_deref(),
        Some(label)
    );
    assert_eq!(state.model.diagnostics.current_finding(), None);

    harness.settle(&mut state);
    let _ = harness.frame(&mut state, keyed(egui::Key::ArrowRight));
    assert!(
        !state.workbench.problems_view.is_collapsed(label),
        "Right opens it"
    );
    harness.settle(&mut state);
    let _ = harness.frame(&mut state, keyed(egui::Key::ArrowRight));
    assert_eq!(
        state.model.diagnostics.current_finding(),
        Some(first_of_group),
        "Right on an open header goes to its first finding",
    );
    assert_eq!(state.workbench.problems_view.current_group, None);

    let _ = harness.frame(&mut state, keyed(egui::Key::ArrowLeft));
    assert_eq!(
        state.workbench.problems_view.current_group.as_deref(),
        Some(label),
        "Left on a finding goes to its header",
    );
    assert_eq!(state.model.diagnostics.current_finding(), None);
    assert!(!state.workbench.problems_view.is_collapsed(label));
    let _ = harness.frame(&mut state, keyed(egui::Key::ArrowLeft));
    assert!(
        state.workbench.problems_view.is_collapsed(label),
        "Left on an open header closes it",
    );

    harness.settle(&mut state);
    let _ = harness.frame(&mut state, keyed(egui::Key::Enter));
    assert!(
        !state.workbench.problems_view.is_collapsed(label),
        "Enter opens it"
    );
    harness.settle(&mut state);
    let _ = harness.frame(&mut state, keyed(egui::Key::Space));
    assert!(
        state.workbench.problems_view.is_collapsed(label),
        "Space closes it"
    );
    assert_eq!(harness.focused(), Some(grid::body_id()));
}

/// With every group closed the lines are the headers alone, and the arrows,
/// Home and End still move over them.
#[test]
fn with_every_group_closed_the_arrows_still_move() {
    let mut state = state_with_design_findings();
    netlist_finding_with_a_fix(&mut state);
    state.workbench.problems_view.grouping = ProblemGrouping::Producer;
    let labels = group_labels(&state);
    assert_eq!(labels.len(), 2, "precondition: two groups: {labels:?}");
    for label in &labels {
        state.workbench.problems_view.collapse(label, true);
    }
    let standing = |state: &AppState| state.workbench.problems_view.current_group.clone();

    let harness = Harness::new();
    harness.settle(&mut state);
    harness.focus_table();
    let _ = harness.frame(&mut state, keyed(egui::Key::ArrowDown));
    assert_eq!(standing(&state).as_ref(), Some(&labels[0]));
    let _ = harness.frame(&mut state, keyed(egui::Key::ArrowDown));
    assert_eq!(standing(&state).as_ref(), Some(&labels[1]));
    let _ = harness.frame(&mut state, keyed(egui::Key::ArrowDown));
    assert_eq!(
        standing(&state).as_ref(),
        Some(&labels[0]),
        "the arrows wrap as they do over findings",
    );
    let _ = harness.frame(&mut state, keyed(egui::Key::End));
    assert_eq!(standing(&state).as_ref(), Some(&labels[1]));
    let _ = harness.frame(&mut state, keyed(egui::Key::Home));
    assert_eq!(standing(&state).as_ref(), Some(&labels[0]));
    assert_eq!(state.model.diagnostics.current_finding(), None);
    assert_eq!(harness.focused(), Some(grid::body_id()));
}

/// ArrowUp on the frame the table gains focus moves within the table. egui
/// reads that arrow as a move to the widget above before any page runs, and
/// above the table are the column headings.
#[test]
fn arrow_up_on_the_first_focused_frame_stays_in_the_table() {
    let mut state = state_with_findings(4);
    let order = reported(&state);
    let harness = Harness::new();
    harness.settle(&mut state);
    harness.focus_table();
    let _ = harness.frame(&mut state, keyed(egui::Key::ArrowUp));
    assert_eq!(
        harness.focused(),
        Some(grid::body_id()),
        "the arrow did not carry the keyboard to a heading",
    );
    assert_eq!(
        state.model.diagnostics.current_finding(),
        order.last().copied(),
        "Up from nothing stands on the last line",
    );
}

/// Tab into the table frames the line it stands on with the focus ring; a
/// pointer press that gives the table focus frames nothing.
#[test]
fn the_focus_ring_shows_after_tab_and_not_after_a_press() {
    let mut state = state_with_findings(5);
    let order = reported(&state);
    state.model.diagnostics.set_current_finding(Some(order[2]));
    let focus = rspice_app_workbench::ui::theme::focus_ring_stroke(
        &rspice_app_workbench::ui::tokens::Tokens::default(),
    );
    let ring = |render: &Render| {
        render
            .outlines
            .iter()
            .find(|(_, stroke)| *stroke == focus)
            .map(|(rect, _)| *rect)
    };

    let harness = Harness::new();
    harness.settle(&mut state);
    let last_heading = egui::Id::new(("workbench.problems.header", ProblemColumn::Message.label()));
    harness
        .ctx
        .memory_mut(|memory| memory.request_focus(last_heading));
    harness.settle(&mut state);
    let _ = harness.frame(&mut state, keyed(egui::Key::Tab));
    let tabbed = harness.frame(&mut state, sized(egui::RawInput::default()));
    assert_eq!(harness.focused(), Some(grid::body_id()));
    let framed = ring(&tabbed).expect("Tab shows the focus ring");
    let row = row_of(tabbed.cell("finding 02").expect("the current row is drawn"));
    assert!(
        framed.contains(row.center()) && framed.height() < 2.0 * CONSOLE_ROW_MIN_HEIGHT,
        "the ring frames the current row: {framed:?} around {row:?}",
    );

    harness
        .ctx
        .memory_mut(|memory| memory.surrender_focus(grid::body_id()));
    harness.settle(&mut state);
    let _ = harness.frame(&mut state, click_on(&tabbed, "finding 01"));
    let pressed = harness.frame(&mut state, sized(egui::RawInput::default()));
    assert_eq!(
        harness.focused(),
        Some(grid::body_id()),
        "precondition: the press gave the table the keyboard",
    );
    assert_eq!(ring(&pressed), None, "a press shows no ring");
}

/// With the table unfocused the page takes no keys: a reader typing in the
/// canvas does not move the findings list.
#[test]
fn the_table_takes_no_keys_while_it_is_unfocused() {
    let mut state = state_with_design_findings();
    let order = reported(&state);
    state.model.diagnostics.set_current_finding(Some(order[0]));
    let harness = Harness::new();
    harness.settle(&mut state);
    for key in [
        egui::Key::ArrowDown,
        egui::Key::End,
        egui::Key::Enter,
        egui::Key::Escape,
    ] {
        let _ = harness.frame(&mut state, keyed(key));
        assert_eq!(
            state.model.diagnostics.current_finding(),
            Some(order[0]),
            "{key:?}"
        );
    }
    assert!(state.model.diagnostics.take_pending_route().is_none());
}

/// The table is one Tab stop. Tab from the last heading lands on it, the next
/// Tab leaves it, and neither changes the current finding — Tab moves the
/// keyboard, not the selection the canvas shares.
#[test]
fn the_table_is_one_tab_stop() {
    let mut state = state_with_findings(5);
    let order = reported(&state);
    state.model.diagnostics.set_current_finding(Some(order[2]));
    let harness = Harness::new();
    harness.settle(&mut state);
    let last_heading = egui::Id::new(("workbench.problems.header", ProblemColumn::Message.label()));
    harness
        .ctx
        .memory_mut(|memory| memory.request_focus(last_heading));
    harness.settle(&mut state);

    let _ = harness.frame(&mut state, keyed(egui::Key::Tab));
    assert_eq!(harness.focused(), Some(grid::body_id()));
    assert_eq!(state.model.diagnostics.current_finding(), Some(order[2]));

    harness.settle(&mut state);
    let _ = harness.frame(&mut state, keyed(egui::Key::Tab));
    let after = harness.focused();
    assert_ne!(
        after,
        Some(grid::body_id()),
        "the next Tab leaves the table"
    );
    assert!(
        order
            .iter()
            .all(|finding| after != Some(grid::row_id(*finding))),
        "and does not stop on a row",
    );
    assert_eq!(state.model.diagnostics.current_finding(), Some(order[2]));

    harness.settle(&mut state);
    let _ = harness.frame(
        &mut state,
        keyed_with(egui::Key::Tab, egui::Modifiers::SHIFT),
    );
    // egui hands focus back a frame later, so `gained_focus` can fire.
    harness.settle(&mut state);
    assert_eq!(
        harness.focused(),
        Some(grid::body_id()),
        "Shift+Tab comes back to it",
    );
}

/// A finding the canvas tour makes current is brought into view, as one the
/// keys move to is.
#[test]
fn a_finding_made_current_elsewhere_is_scrolled_into_view() {
    let mut state = state_with_findings(60);
    let order = reported(&state);
    let harness = Harness::new();
    harness.settle(&mut state);
    let render = harness.frame(&mut state, sized(egui::RawInput::default()));
    assert!(
        !harness.shows_whole(&render, "finding 45"),
        "precondition: the finding starts out of view",
    );

    state.model.diagnostics.set_current_finding(Some(order[45]));
    harness.settle(&mut state);
    let render = harness.frame(&mut state, sized(egui::RawInput::default()));
    assert!(harness.shows_whole(&render, "finding 45"));
}

/// A row the body's edge cuts in half is out of view: made current, it is
/// scrolled until it shows whole.
#[test]
fn a_half_shown_row_made_current_is_scrolled_whole() {
    let mut state = state_with_findings(60);
    let order = reported(&state);
    // The body holds whole rows, so standing on a finding far down leaves no
    // row cut at rest. A reader's scrolling can stop anywhere: scrolled back
    // by less than a row, the body's top edge cuts one.
    let harness = Harness::new();
    state.model.diagnostics.set_current_finding(Some(order[45]));
    harness.settle(&mut state);
    harness.settle(&mut state);
    harness.scroll_body_to(harness.body_offset() - 7.0);
    let render = harness.frame(&mut state, sized(egui::RawInput::default()));
    let table = harness.table();
    let cut = (0..order.len())
        .map(|index| format!("finding {index:02}"))
        .find(|message| {
            render.cell(message).is_some_and(|cell| {
                let row = row_of(cell);
                row.top() < table.top() - 0.5 && row.bottom() > table.top() + 0.5
            })
        })
        .expect("precondition: the body's top edge cuts a row");

    let index: usize = cut["finding ".len()..].parse().expect("a numbered finding");
    state
        .model
        .diagnostics
        .set_current_finding(Some(order[index]));
    harness.settle(&mut state);
    let render = harness.frame(&mut state, sized(egui::RawInput::default()));
    assert!(harness.shows_whole(&render, &cut), "{cut} shows whole");
}

/// Clicking a row leaves the table the whole page: nothing opens under it to
/// take height from the rows, at the dock's full height or a short one. The
/// clicked row stays in view, and the table keeps the keyboard it gave it.
#[test]
fn a_clicked_row_leaves_the_table_the_whole_page() {
    for height in [HEIGHT, 160.0] {
        let mut state = state_with_findings(60);
        let harness = Harness::new();
        let at = |input| sized_to(input, height);
        let _ = harness.frame(&mut state, at(egui::RawInput::default()));
        let render = harness.frame(&mut state, at(egui::RawInput::default()));
        let table = harness.table();
        assert!(
            (table.bottom() - height).abs() <= CONSOLE_ROW_MIN_HEIGHT,
            "precondition: the rows run to the foot of a {height} pt page: {table:?}",
        );
        let lowest = render
            .texts
            .iter()
            .filter(|(text, cell)| {
                text.starts_with("finding ") && row_of(*cell).bottom() <= table.bottom() + 0.5
            })
            .max_by(|left, right| left.1.min.y.total_cmp(&right.1.min.y))
            .map(|(text, _)| text.clone())
            .expect("rows are shown");

        let cell = render.cell(&lowest).expect("the row is printed");
        let _ = harness.frame(&mut state, at(clicked(cell.center())));
        let _ = harness.frame(&mut state, at(egui::RawInput::default()));
        let render = harness.frame(&mut state, at(egui::RawInput::default()));
        assert!(
            state.model.diagnostics.current_finding().is_some(),
            "precondition: the click made the row current",
        );
        assert_eq!(
            harness.table(),
            table,
            "a {height} pt page keeps every point of its table after a click",
        );
        assert!(
            harness.shows_whole(&render, &lowest),
            "{lowest} stays in view"
        );
        assert_eq!(harness.focused(), Some(grid::body_id()));
    }
}

/// The lowest message the body shows whole.
fn lowest_whole_row(harness: &Harness, render: &Render) -> String {
    let table = harness.table();
    render
        .texts
        .iter()
        .filter(|(text, cell)| {
            text.starts_with("finding ")
                && row_of(*cell).top() >= table.top() - 0.5
                && row_of(*cell).bottom() <= table.bottom() + 0.5
        })
        .max_by(|left, right| left.1.min.y.total_cmp(&right.1.min.y))
        .map(|(text, _)| text.clone())
        .expect("rows are shown")
}

/// A dock that loses height brings back a current row the lost height hid.
#[test]
fn a_shrinking_body_brings_back_the_current_row_it_hid() {
    let mut state = state_with_findings(60);
    let order = reported(&state);
    // A finding is current throughout, so the only height the body
    // loses is the dock's own.
    state.model.diagnostics.set_current_finding(Some(order[0]));
    let harness = Harness::new();
    harness.settle(&mut state);
    let render = harness.frame(&mut state, sized(egui::RawInput::default()));
    let lowest = lowest_whole_row(&harness, &render);
    let index: usize = lowest["finding ".len()..]
        .parse()
        .expect("a numbered finding");
    state
        .model
        .diagnostics
        .set_current_finding(Some(order[index]));
    harness.settle(&mut state);

    let smaller = || {
        sized_to(
            egui::RawInput::default(),
            HEIGHT - 3.0 * CONSOLE_ROW_MIN_HEIGHT,
        )
    };
    let _ = harness.frame(&mut state, smaller());
    let render = harness.frame(&mut state, smaller());
    assert!(
        harness.shows_whole(&render, &lowest),
        "{lowest} is brought back into view",
    );
}

/// A dock that loses height leaves the reader where they scrolled to when the
/// current row was not in view: the reader had left it, and the lost height
/// hid nothing they were looking at.
#[test]
fn a_shrinking_body_keeps_the_readers_place_away_from_the_current_row() {
    let mut state = state_with_findings(60);
    let order = reported(&state);
    state.model.diagnostics.set_current_finding(Some(order[2]));
    let harness = Harness::new();
    harness.settle(&mut state);
    harness.settle(&mut state);
    let away = 30.0 * CONSOLE_ROW_MIN_HEIGHT;
    harness.scroll_body_to(away);
    let render = harness.frame(&mut state, sized(egui::RawInput::default()));
    assert!(
        !harness.shows_whole(&render, "finding 02"),
        "precondition: the reader scrolled away from the current row",
    );
    let offset = harness.body_offset();

    let smaller = || {
        sized_to(
            egui::RawInput::default(),
            HEIGHT - 3.0 * CONSOLE_ROW_MIN_HEIGHT,
        )
    };
    let _ = harness.frame(&mut state, smaller());
    let render = harness.frame(&mut state, smaller());
    assert!(
        !harness.shows_whole(&render, "finding 02"),
        "the current row is not pulled back",
    );
    assert!(
        (harness.body_offset() - offset).abs() < 0.5,
        "the body stays where the reader scrolled it: {} then {}",
        offset,
        harness.body_offset(),
    );
}

/// Every row is an option of the list the table is, whether or not it leads
/// anywhere, and says whether it is the current one as a list does: selected,
/// rather than a toggle pressed or not. One role for both kinds of row, so the
/// row that leads nowhere says so in its description.
#[test]
fn every_row_announces_as_an_option_of_the_list() {
    let mut state = state_with_design_findings();
    let nowhere = record(
        &state,
        "TEST-NOWHERE",
        DiagnosticLevel::Error,
        "a finding with nowhere to go",
    );
    publish(&mut state, vec![nowhere]);
    let listed = listing(&state);
    let followed = (0..listed.len())
        .filter_map(|index| listed.row(index))
        .find(|row| row.message == "R1 has no resistance")
        .map(|row| row.id);
    state.model.diagnostics.set_current_finding(followed);

    let render = render(&mut state, sized(egui::RawInput::default()));
    for (message, selected, description) in [
        ("R1 has no resistance", true, None),
        (
            "a finding with nowhere to go",
            false,
            Some("Has no location to go to"),
        ),
    ] {
        let row = render
            .nodes
            .iter()
            .find(|node| {
                node.role == Role::ListBoxOption
                    && node.says().is_some_and(|says| says.contains(message))
            })
            .unwrap_or_else(|| panic!("{message:?} is an option of the list"));
        assert_eq!(
            row.selected,
            Some(selected),
            "{message:?} says whether it is the current row",
        );
        assert_eq!(row.toggled, None, "{message:?} is not a toggle");
        assert_eq!(
            row.description.as_deref(),
            description,
            "{message:?} says whether it leads anywhere",
        );
    }
}

/// Closing the project, or replacing it with another, forgets how the last
/// one's findings were being read: the next project's findings came from
/// somewhere else, and a filter carried over would hide conditions nobody
/// there chose to hide.
#[test]
fn closing_or_replacing_the_project_forgets_the_reading_position() {
    use rspice_app_workbench::workbench::state::problems_view::ProblemsView;

    fn read_narrowly(state: &mut AppState) {
        let view = &mut state.workbench.problems_view;
        view.text = "ground".to_owned();
        view.producer = Some("rspice.design.rules".to_owned());
        view.waived = false;
        view.severities.toggle(DiagnosticLevel::Hint);
        view.order_by(ProblemColumn::Code);
        view.grouping = ProblemGrouping::Code;
        view.collapse("DRC-FLOATING-NODE", true);
    }

    let mut state = AppState::default();
    read_narrowly(&mut state);
    assert!(state.close_project_discard(
        rspice_app_services::workbench::lifecycle::project_lifecycle::ProjectCloseDestination::EmptyWorkbench,
    ));
    assert_eq!(state.workbench.problems_view, ProblemsView::default());

    read_narrowly(&mut state);
    state.create_new_project();
    assert_eq!(state.workbench.problems_view, ProblemsView::default());
}

/// The page is not a severity filter over the session log.
///
/// Before the canonical store it read the log buffer, so every refusal,
/// engine warning and system notice that had ever been printed stood here
/// as a permanent problem — about 715 refusal sites' worth.
#[test]
fn a_logged_failure_is_not_a_problem() {
    let mut state = open_state();
    state.model.log_buffer.log(
        rspice_app_state::diagnostics::LogSeverity::Error,
        rspice_app_state::diagnostics::LogSource::Engine,
        "the engine printed a failure",
    );

    assert_eq!(active_problem_count(&state, 0), ProblemCount::default());
    let render = render(&mut state, sized(egui::RawInput::default()));
    assert!(
        !render.has("the engine printed a failure"),
        "the page lists records, not log entries: {:?}",
        render.texts,
    );
}

#[test]
fn counts_name_their_severities_separately() {
    let count = ProblemCount {
        errors: 1,
        warnings: 12,
        notes: 0,
    };
    assert_eq!(count.total(), 13);
    assert_eq!(count.announcement(), "1 error \u{b7} 12 warnings");
    let noted = ProblemCount { notes: 2, ..count };
    assert_eq!(noted.total(), 15);
    assert_eq!(
        noted.announcement(),
        "1 error \u{b7} 12 warnings \u{b7} 2 info"
    );
}

/// A row that says nothing but its severity, standing and waiver.
fn bare_row(
    level: DiagnosticLevel,
    standing: RowStanding,
    suppression: Option<&rspice_vocabulary::diagnostics::DiagnosticSuppression>,
) -> DiagnosticRow<'_> {
    DiagnosticRow {
        id: uuid::Uuid::nil(),
        code: "T-1",
        producer: "rspice.test",
        level,
        standing,
        subject: String::new(),
        location: String::new(),
        message: "",
        details: "",
        related: &[],
        related_places: &[],
        log_place: None,
        quick_fixes: &[],
        suppression,
        route: None,
        verbs: &[],
        waiver_action: None,
        dismissible: false,
    }
}

/// A finding whose inputs moved says it is stale. One whose inputs cannot be
/// read at all is not known to be stale, and says it cannot be evaluated.
#[test]
fn the_severity_cell_tells_an_unreadable_finding_from_a_stale_one() {
    let cell = |standing| severity_cell(&bare_row(DiagnosticLevel::Error, standing, None));
    assert_eq!(cell(RowStanding::Current), "Error");
    assert_eq!(
        cell(RowStanding::Stale("the drawing changed".to_owned())),
        "Stale Error",
    );
    assert_eq!(
        cell(RowStanding::Unavailable(
            "the receipt cannot be read".to_owned()
        )),
        "Unavailable Error",
    );
}

/// A frame whose listing and reading position match the last one reuses the
/// arrangement built for it, and a change to either rebuilds it.
#[test]
fn the_arrangement_is_rebuilt_only_when_what_it_was_built_from_changes() {
    let mut state = state_with_findings(5);
    state.workbench.problems_view.sort = ProblemColumn::Message;
    let ctx = egui::Context::default();
    let arranged = |state: &AppState| {
        let listed = listing(state);
        arrange::arrange(&ctx, &listed, &state.workbench.problems_view, None).0
    };

    let first = arranged(&state);
    assert!(
        Arc::ptr_eq(&first, &arranged(&state)),
        "an unchanged frame reuses the arrangement",
    );

    state.workbench.problems_view.current_group = Some("T-1".to_owned());
    assert!(
        Arc::ptr_eq(&first, &arranged(&state)),
        "where the keyboard stands arranges nothing",
    );

    state.workbench.problems_view.descending = true;
    let reversed = arranged(&state);
    assert!(!Arc::ptr_eq(&first, &reversed), "a new order rebuilds it");

    let extra = record(&state, "T-99", DiagnosticLevel::Error, "finding 99");
    let mut records: Vec<DiagnosticRecord> = state
        .model
        .diagnostics
        .batches()
        .flat_map(|batch| batch.records.iter().cloned())
        .collect();
    records.push(extra);
    publish(&mut state, records);
    let republished = arranged(&state);
    assert!(
        !Arc::ptr_eq(&reversed, &republished),
        "a republished list rebuilds it",
    );
    assert_eq!(republished.listed, 6);
}

/// A row that changes in place — same identity, same number of rows — still
/// rebuilds the arrangement when what changed is something the arrangement
/// reads: the waiver, the severity and the standing always, and the message
/// and subject where the reading position reads them. A count of rows would
/// see none of these.
#[test]
fn the_arrangement_is_rebuilt_when_a_row_changes_in_place() {
    let ctx = egui::Context::default();
    let arranged = |state: &AppState| {
        let listed = listing(state);
        arrange::arrange(&ctx, &listed, &state.workbench.problems_view, None).0
    };
    let republish = |state: &mut AppState, change: &dyn Fn(&mut DiagnosticRecord)| {
        let mut records: Vec<DiagnosticRecord> = state
            .model
            .diagnostics
            .batches()
            .flat_map(|batch| batch.records.iter().cloned())
            .collect();
        change(&mut records[0]);
        let identities = reported(state);
        publish(state, records);
        assert_eq!(
            reported(state),
            identities,
            "precondition: the same rows, under the same identities",
        );
    };

    let mut state = state_with_findings(5);
    let built = arranged(&state);
    republish(&mut state, &|_| {});
    assert!(
        Arc::ptr_eq(&built, &arranged(&state)),
        "the same rows republished reuse the arrangement",
    );

    republish(&mut state, &|record| {
        record.canonical.suppression = Some(waiver("T-00"));
    });
    let waived = arranged(&state);
    assert!(!Arc::ptr_eq(&built, &waived), "a new waiver rebuilds it");

    republish(&mut state, &|record| record.level = DiagnosticLevel::Error);
    let raised = arranged(&state);
    assert!(!Arc::ptr_eq(&waived, &raised), "a new severity rebuilds it");

    state.workbench.problems_view.text = "finding".to_owned();
    let filtered = arranged(&state);
    republish(&mut state, &|record| {
        record.message = "finding 00, restated".to_owned();
    });
    assert!(
        !Arc::ptr_eq(&filtered, &arranged(&state)),
        "under a text filter, a new message rebuilds it",
    );

    state.workbench.problems_view.text.clear();
    state.workbench.problems_view.sort = ProblemColumn::Subject;
    let by_subject = arranged(&state);
    republish(&mut state, &|record| {
        record.subject.object = "Node 'n9'".to_owned();
    });
    assert!(
        !Arc::ptr_eq(&by_subject, &arranged(&state)),
        "ordered by subject, a new subject rebuilds it",
    );

    let mut design = state_with_design_findings();
    let current = arranged(&design);
    let rows = listing(&design).len();
    design
        .model
        .workspace
        .content
        .design_rules
        .set_severity(
            rspice_design::drc::DrcViolationType::SymbolPinOffGrid,
            rspice_design::drc::DrcSeverity::Warning,
        )
        .expect("a severity the rule allows");
    assert_eq!(listing(&design).len(), rows, "precondition: no row left");
    assert!(
        !Arc::ptr_eq(&current, &arranged(&design)),
        "a batch gone stale rebuilds it",
    );
}

/// A frame in which nothing was edited — the page, the canvas and the routes
/// all drawn — digests no batch and no document, and the next edit is seen
/// on the frame after it.
#[test]
fn a_frame_with_no_edit_digests_nothing_and_an_edit_is_seen_next_frame() {
    use rspice_app_state::workbench::app_state::diagnostic_store::digest_memo::{
        computed_digests, reset_computed_digests,
    };
    use rspice_design::projection::{document_digest_counts, reset_document_digest_counts};

    let mut app = design_app();
    publish_design_findings(&mut app.state);
    let harness = Harness::new();
    let _ = app_frame(&harness.ctx, &mut app, sized(egui::RawInput::default()));
    let _ = app_frame(&harness.ctx, &mut app, sized(egui::RawInput::default()));
    reset_computed_digests();
    reset_document_digest_counts();
    let _ = app_frame(&harness.ctx, &mut app, sized(egui::RawInput::default()));
    assert_eq!(computed_digests(), 0, "no batch was digested");
    assert_eq!(document_digest_counts(), (0, 0), "no document was digested");
    assert_eq!(listing(&app.state).counts().stale, 0);

    app.state
        .model
        .schematic
        .add_component(ComponentType::Capacitor, Point::new(400, 400));
    let _ = app_frame(&harness.ctx, &mut app, sized(egui::RawInput::default()));
    assert!(computed_digests() > 0, "the edit was looked at");
    assert_eq!(
        listing(&app.state).counts().stale,
        listing(&app.state).len(),
        "the findings of the edited view went stale at once"
    );
}
