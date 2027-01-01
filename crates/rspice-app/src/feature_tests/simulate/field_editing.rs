//! What an analysis form's fields hold after they are typed into.
//!
//! Driven through the route rather than through the row functions: the rule
//! under test is about focus, and focus only exists once the field is a real
//! widget on a real surface. The fields are found by the name they announce,
//! which is the same name the accessibility sweep next door asserts they have.

use super::stage::show_on_stage;
use crate::workbench::RSpiceApp;
use egui::{Pos2, Rect, pos2, vec2};
use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisInstance, AnalysisKind};
use rspice_app_state::state::SimulationPage;
use rspice_ui_kit::raster::HeadlessContext as _;

const SURFACE: (f32, f32) = (1280.0, 1400.0);

/// One studio route, driven a frame at a time with real input events.
struct Route {
    ctx: egui::Context,
    app: RSpiceApp,
    fields: Vec<(String, Rect)>,
}

impl Route {
    fn analyses(kind: AnalysisKind) -> Self {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut app = RSpiceApp::test_instance();
        app.state.simulate.simulation_page = SimulationPage::Analyses;
        let selected = app
            .state
            .model
            .sim_setup
            .stable_analysis_plan()
            .ok()
            .and_then(|plan| {
                plan.instances()
                    .iter()
                    .find(|instance| instance.kind() == kind)
                    .map(AnalysisInstance::id)
            })
            .unwrap_or_else(|| panic!("the test plan holds a {kind:?}"));
        app.state.simulate.active_analysis_instance = Some(selected);
        let mut route = Self {
            ctx,
            app,
            fields: Vec::new(),
        };
        // Two settling passes: the surface resolves its content width against
        // the scrollbar track it reserves, which it only knows on a second.
        route.pass(Vec::new());
        route.pass(Vec::new());
        route
    }

    fn pass(&mut self, events: Vec<egui::Event>) {
        let app = &mut self.app;
        let output = self.ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(SURFACE.0, SURFACE.1))),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| show_on_stage(ui, app));
            },
        );
        self.fields = output
            .platform_output
            .accesskit_update
            .map(|update| {
                update
                    .nodes
                    .iter()
                    .filter(|(_, node)| node.role() == egui::accesskit::Role::TextInput)
                    .filter_map(|(_, node)| {
                        let label = node.label()?.to_owned();
                        let bounds = node.bounds()?;
                        Some((
                            label,
                            Rect::from_min_max(
                                pos2(bounds.x0 as f32, bounds.y0 as f32),
                                pos2(bounds.x1 as f32, bounds.y1 as f32),
                            ),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
    }

    fn click(&mut self, at: Pos2) {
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
        self.pass(Vec::new());
    }

    /// Select the whole of the named field, replace it with `text`, and move
    /// focus off it the way Tab does.
    fn retype(&mut self, field: &str, text: &str) {
        let rect = self
            .fields
            .iter()
            .find(|(label, _)| label == field)
            .map(|(_, rect)| *rect)
            .unwrap_or_else(|| {
                panic!(
                    "the form announces no field called {field:?}; it announces {:?}",
                    self.fields
                        .iter()
                        .map(|(label, _)| label.as_str())
                        .collect::<Vec<_>>()
                )
            });
        self.click(rect.center());
        self.pass(vec![
            egui::Event::Key {
                key: egui::Key::A,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            },
            egui::Event::Text(text.to_owned()),
        ]);
        self.pass(vec![egui::Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::default(),
        }]);
        self.pass(Vec::new());
    }

    fn transient_stop(&self) -> String {
        let plan = self
            .app
            .state
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("the plan resolves");
        let instance = plan
            .instances()
            .iter()
            .find(|instance| instance.kind() == AnalysisKind::Transient)
            .expect("the plan holds a transient");
        match instance.draft() {
            AnalysisDraft::Transient(setup) => setup.stop.clone(),
            other => panic!("a transient instance holds {other:?}"),
        }
    }
}

#[test]
fn transient_save_state_every_edit_reaches_the_authored_plan() {
    let mut route = Route::analyses(AnalysisKind::Transient);
    let selected = route.app.state.simulate.active_analysis_instance.unwrap();
    route.pass(Vec::new());
    route.pass(Vec::new());
    route.retype("Save state every", "7n");
    let plan = route
        .app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .unwrap();
    let instance = plan
        .instances()
        .iter()
        .find(|instance| instance.id() == selected)
        .unwrap();
    let AnalysisDraft::Transient(draft) = instance.draft() else {
        unreachable!()
    };
    let interval = draft
        .checkpoint
        .as_ref()
        .unwrap()
        .capture_interval()
        .unwrap()
        .unwrap();
    assert!((interval - 7e-9).abs() < 1e-23);
}

/// A spelling only the form understands is rewritten — in the deck's own
/// notation, never a 17-digit exponent.
///
/// The field holds the text the deck is generated from, and
/// `parse_spice_value_checked` does not know the unit letters the form accepts:
/// `5ms` reaches it as an unsupported suffix, so a field left holding it reads
/// one value and runs none.
#[test]
fn a_spelling_the_deck_cannot_read_is_rewritten_in_engineering_notation() {
    let mut route = Route::analyses(AnalysisKind::Transient);
    route.retype("Stop time", "5ms");
    let rewritten = route.transient_stop();
    assert_eq!(
        rewritten,
        rspice_app_state::state::format_engineering(5.0e-3),
        "the rewrite goes through the deck's own formatter"
    );
    assert!(
        !rewritten.contains('e'),
        "a 17-digit exponent is not engineering notation: {rewritten}"
    );
    assert!(
        rspice_app_state::quantity::spice_value::parse_spice_value_checked(&rewritten).is_ok(),
        "whatever is left behind has to be a value the deck can read: {rewritten}"
    );
}

/// A name or an expression typed for a time is stored in braces, as a part's
/// value is, and the analysis runs to what it is worth; a name the test does
/// not have yet is taken too, and the field says it has no value.
#[test]
fn a_name_typed_for_a_time_is_stored_in_braces_and_read_at_its_value() {
    use rspice_simulation_contract::design_variable::DesignVariable;
    use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;

    let mut route = Route::analyses(AnalysisKind::Transient);
    let refusals = |route: &Route| {
        let model = &route.app.state.model;
        let selected = route.app.state.simulate.active_analysis_instance.unwrap();
        model
            .settings_in_force()
            .refusals(selected)
            .into_iter()
            .map(|refusal| (refusal.field, refusal.reason))
            .collect::<Vec<_>>()
    };
    route.retype("Stop time", "tend");
    assert_eq!(route.transient_stop(), "{tend}");
    assert_eq!(
        refusals(&route),
        [(
            Some("Stop time"),
            "tend is not defined in the active test.".to_owned()
        )]
    );

    let model = &mut route.app.state.model;
    let plan = model.sim_setup.stable_analysis_plan().unwrap().id();
    model
        .workspace
        .content
        .add_design_variable(
            plan,
            DesignVariable::new(
                "tend",
                "40u",
                DesignVariableQuantity::Dimensionless,
                "",
                None,
                false,
            )
            .unwrap(),
        )
        .unwrap();
    assert_eq!(refusals(&route), []);

    route.retype("Stop time", "2*tend");
    assert_eq!(route.transient_stop(), "{2*tend}");
    // What does not read as one stays in the field, and the test keeps what
    // it held.
    route.retype("Stop time", "{3*tend");
    assert_eq!(route.transient_stop(), "{2*tend}");
}
