//! Where the Analyses editor states what it refuses: each refusal on the
//! line under the field it is about, several at once; a finding about the
//! analysis it uses under Uses; and a Check finding, followed, with its field
//! in view and the keyboard in it.
//!
//! Driven through the route, with the fields and the refusal lines found by
//! what they announce: the field by its label, a refusal by its "Error:"
//! sentence.

use super::stage::show_on_stage;
use crate::workbench::RSpiceApp;
use crate::workbench::diagnostic_routes::apply_remediation;
use egui::accesskit::{NodeId, Role};
use egui::{Pos2, Rect, pos2, vec2};
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_state::product::AnalysisInstanceId;
use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisInstance, AnalysisKind};
use rspice_app_state::state::{PreflightRemediation, SimulationPage};
use rspice_ui_kit::raster::HeadlessContext as _;

const SURFACE: (f32, f32) = (1280.0, 1400.0);

/// One node of a frame's accessibility tree: what it is, what it says and
/// where.
struct Shown {
    id: NodeId,
    role: Role,
    label: String,
    rect: Rect,
}

/// The Analyses page, driven a frame at a time.
struct Editor {
    ctx: egui::Context,
    app: RSpiceApp,
    shown: Vec<Shown>,
    focus: Option<NodeId>,
}

impl Editor {
    /// The page with the analysis `seed` returns selected, after `seed` has
    /// shaped the plan.
    fn open(seed: impl FnOnce(&mut RSpiceApp) -> AnalysisInstanceId) -> Self {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        app.state.simulate.simulation_page = SimulationPage::Analyses;
        let selected = seed(&mut app);
        app.state.simulate.active_analysis_instance = Some(selected);
        let mut editor = Self {
            ctx,
            app,
            shown: Vec::new(),
            focus: None,
        };
        editor.settle();
        editor
    }

    /// Frames enough for the surface to resolve its width and the form to
    /// state what it refuses.
    fn settle(&mut self) {
        for _ in 0..3 {
            self.pass();
        }
    }

    fn pass(&mut self) {
        let app = &mut self.app;
        let output = self.ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(SURFACE.0, SURFACE.1))),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| show_on_stage(ui, app));
            },
        );
        let update = output.platform_output.accesskit_update;
        self.focus = update.as_ref().map(|update| update.focus);
        self.shown = update
            .map(|update| {
                update
                    .nodes
                    .iter()
                    .filter_map(|(id, node)| {
                        let bounds = node.bounds()?;
                        // A label's words are its value; a control's, its
                        // label.
                        let words = match node.role() {
                            Role::Label => node.value(),
                            _ => node.label(),
                        };
                        Some(Shown {
                            id: *id,
                            role: node.role(),
                            label: words?.to_owned(),
                            rect: Rect::from_min_max(
                                pos2(bounds.x0 as f32, bounds.y0 as f32),
                                pos2(bounds.x1 as f32, bounds.y1 as f32),
                            ),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
    }

    /// The text field labelled `label`.
    fn field(&self, label: &str) -> &Shown {
        self.shown
            .iter()
            .find(|shown| shown.role == Role::TextInput && shown.label == label)
            .unwrap_or_else(|| {
                panic!(
                    "the form announces no field called {label:?}; it announces {:?}",
                    self.fields()
                )
            })
    }

    fn fields(&self) -> Vec<&str> {
        self.shown
            .iter()
            .filter(|shown| shown.role == Role::TextInput)
            .map(|shown| shown.label.as_str())
            .collect()
    }

    /// The refusal whose sentence holds `words`.
    fn refusal(&self, words: &str) -> &Shown {
        self.refusals()
            .into_iter()
            .find(|shown| shown.label.contains(words))
            .unwrap_or_else(|| {
                panic!(
                    "no refusal says {words:?}; the page states {:?}",
                    self.refusals()
                        .iter()
                        .map(|shown| shown.label.as_str())
                        .collect::<Vec<_>>()
                )
            })
    }

    /// The editor's refusals: those across the column its Name field stands
    /// in, not the list's rows beside it.
    fn refusals(&self) -> Vec<&Shown> {
        let column = self.field("Name").rect.center().x;
        self.shown
            .iter()
            .filter(|shown| shown.role == Role::Label && shown.label.starts_with("Error: "))
            .filter(|shown| shown.rect.x_range().contains(column))
            .collect()
    }
}

/// A new analysis of `kind` added to the test's plan, edited by `edit`.
fn added(
    app: &mut RSpiceApp,
    kind: AnalysisKind,
    edit: impl FnOnce(&mut AnalysisDraft),
) -> AnalysisInstanceId {
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a test instance owns a stable plan");
    let (id, _) = plan.insert(kind).expect("the plan takes the analysis");
    plan.edit(id, edit).expect("the analysis takes the edit");
    id
}

/// An AC whose Stop is below its Start and whose points per decade is 0.
fn two_wrong_fields(app: &mut RSpiceApp) -> AnalysisInstanceId {
    added(app, AnalysisKind::Ac, |draft| {
        if let AnalysisDraft::Ac(ac) = draft {
            ac.fstart = "10k".to_owned();
            ac.fstop = "1k".to_owned();
            ac.points = "0".to_owned();
        }
    })
}

/// Whether `line` stands on the row right under `field`.
fn stands_under(line: &Shown, field: &Shown) -> bool {
    let gap = line.rect.top() - field.rect.bottom();
    (-1.0..=field.rect.height()).contains(&gap)
}

/// Two wrong fields each say why on the line under them, at once, and
/// nothing about them stands in the band above the form.
#[test]
fn two_wrong_fields_each_state_their_reason_on_the_line_under_them() {
    let editor = Editor::open(two_wrong_fields);

    let below = editor.refusal("below Start");
    assert!(
        stands_under(below, editor.field("Stop")),
        "Stop's refusal at {:?} is not under Stop at {:?}",
        below.rect,
        editor.field("Stop").rect
    );
    let points = editor.refusal("whole number above 0");
    assert!(
        stands_under(points, editor.field("Points per decade")),
        "the point count's refusal at {:?} is not under its field at {:?}",
        points.rect,
        editor.field("Points per decade").rect
    );
    let name = editor.field("Name").rect;
    assert!(
        editor
            .refusals()
            .iter()
            .all(|refusal| refusal.rect.top() > name.top()),
        "a refusal stands above the Name row: {:?}",
        editor
            .refusals()
            .iter()
            .map(|shown| &shown.label)
            .collect::<Vec<_>>()
    );
}

/// The steady state a periodic AC uses, gone from the saved test, is stated
/// under Uses, where another is picked, and not in the band above the form.
#[test]
fn a_removed_steady_state_is_stated_under_uses() {
    let editor = Editor::open(|app| {
        let plan = app
            .state
            .model
            .sim_setup
            .stable_analysis_plan_mut()
            .expect("a test instance owns a stable plan");
        let (pss, _) = plan
            .insert(AnalysisKind::Pss)
            .expect("the plan takes a PSS");
        plan.edit(pss, |draft| {
            if let AnalysisDraft::Pss(setup) = draft {
                setup.tone_sources = "VIN".to_owned();
            }
        })
        .expect("the PSS takes its tone");
        let (pac, _) = plan
            .insert(AnalysisKind::Pac)
            .expect("the plan takes a periodic AC");
        plan.edit(pac, |draft| {
            if let AnalysisDraft::Pac(setup) = draft {
                setup.input_source = "VIN".to_owned();
                setup.output_node = "out".to_owned();
            }
        })
        .expect("the periodic AC takes its probes");
        plan.bind_dependency(pac, AnalysisKind::Pss, pss)
            .expect("the periodic AC uses the PSS");
        // The PSS taken out of the stored test, as a project saved with it
        // gone reads back: the periodic AC is left bound to nothing.
        let mut stored = serde_json::to_value(&*plan).expect("the plan is stored");
        let pss_key = serde_json::to_value(pss).expect("an identity is stored");
        stored
            .get_mut("instances")
            .and_then(serde_json::Value::as_array_mut)
            .expect("the stored plan lists its analyses")
            .retain(|instance| instance.get("id") != Some(&pss_key));
        *plan = serde_json::from_value(stored).expect("the plan reads back without the PSS");
        // What serde skips is restored, as a project load restores it.
        plan.prepare_after_restore();
        pac
    });

    let gone = editor.refusal("needs a periodic steady state before it");
    let name = editor.field("Name").rect;
    let start = editor.field("Start").rect;
    assert!(
        gone.rect.top() > name.bottom() && gone.rect.bottom() <= start.top(),
        "the refusal at {:?} is not between Name at {name:?} and Start at {start:?}, where Uses \
         stands",
        gone.rect
    );
    assert!(
        editor
            .refusals()
            .iter()
            .all(|refusal| refusal.rect.top() > name.top()),
        "a refusal stands above the Name row"
    );
}

/// Check lists each refused field, and following one opens the analysis
/// with that field in view and the keyboard in it.
#[test]
fn a_followed_check_finding_gives_its_field_the_keyboard() {
    let mut editor = Editor::open(two_wrong_fields);
    let ac = editor
        .app
        .state
        .simulate
        .active_analysis_instance
        .expect("the AC is selected");
    editor.app.execute_command_key(SimulateCommand::Check.key());
    editor.app.settle_preflight();
    let report = editor
        .app
        .state
        .runs
        .preflight
        .report
        .as_ref()
        .expect("Check keeps what it found");
    let at = |field: &str| PreflightRemediation::AnalysisField {
        analysis: ac,
        field: field.to_owned(),
    };
    for field in ["Stop", "Points per decade"] {
        assert!(
            report
                .blockers
                .iter()
                .any(|issue| issue.remediation == at(field)),
            "Check names no finding at {field}: {:?}",
            report.blockers
        );
    }

    // Another analysis in front, as the reader left the page.
    editor.app.state.simulate.active_analysis_instance = editor
        .app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .ok()
        .and_then(|plan| {
            plan.instances()
                .iter()
                .find(|instance| instance.kind() == AnalysisKind::Transient)
                .map(AnalysisInstance::id)
        });
    editor.settle();

    apply_remediation(&mut editor.app, at("Points per decade"));
    editor.settle();
    assert_eq!(editor.app.state.simulate.active_analysis_instance, Some(ac));
    let field = editor.field("Points per decade");
    assert_eq!(
        editor.focus,
        Some(field.id),
        "the keyboard is not in Points per decade"
    );
    assert!(
        field.rect.bottom() <= SURFACE.1 && field.rect.top() >= 0.0,
        "Points per decade at {:?} is out of view",
        field.rect
    );
}
