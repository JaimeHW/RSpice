//! One search in every list of parts: the Models page, the Component shelf
//! and Choose model… find the same parts and put them in the same order.

use crate::feature_tests::replay::{Control, Replay, controls};
use crate::workbench::RSpiceApp;
use egui::accesskit::Role;
use rspice_app_design::workbench::design::navigator::shelf::{ShelfCells, shelf_hits};
use rspice_app_state::state::ComponentType;
use rspice_app_state::workbench::app_state::parts_index::{Catalog, SourceKey};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::ui::widgets::table::{Sort, SortDirection};
use rspice_app_workbench::workbench::app::dialogs::choose_model::{
    ChooseModelState, render_choose_model,
};
use rspice_model_library::shipped::device_record;
use rspice_ui_kit::raster::HeadlessContext as _;

/// Two files of bipolar transistors: the first read holds names close to the
/// second's 2N9904, and a 140 V part beside the 40 V ones. No maker sells a
/// 2N9904, so the library will never have one beside it.
const FILES: [(&str, &str); 2] = [
    (
        "first.lib",
        ".model MMBT2N9904 NPN(Is=1f Bf=100 Vceo=40 Icrating=200m)\n\
         .model 2N9904A NPN(Is=1f Bf=100 Vceo=60 Icrating=200m)\n\
         .model BC140 NPN(Is=1f Bf=100 Vceo=140 Icrating=1)\n",
    ),
    (
        "second.lib",
        ".model 2N9904 NPN(Is=1f Bf=100 Vceo=40 Icrating=200m)\n\
         .model 2N5089 NPN(Is=1f Bf=400 Vceo=25 Icrating=50m)\n\
         .model 2N9906 PNP(Is=1f Bf=100 Vceo=40 Icrating=200m)\n",
    ),
];

fn app() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    let manager = &mut app.state.model.model_library_manager;
    manager.clear();
    for (name, text) in FILES {
        manager
            .load_library_bytes(name, text.as_bytes().to_vec(), None)
            .expect("the fixture file reads");
    }
    app
}

/// The parts a drawn table lists, from the top, but for the named devices of
/// the library, which grow in number.
fn listed(shown: &[Control]) -> Vec<String> {
    let mut rows = shown
        .iter()
        .filter(|control| control.role == Role::Row)
        .filter_map(|control| {
            let (name, _) = control.label.strip_prefix("Name: ")?.split_once(',')?;
            Some((control.center.y, name.to_owned()))
        })
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| left.0.total_cmp(&right.0));
    rows.into_iter()
        .map(|(_, name)| name)
        .filter(|name| device_record(name).is_none())
        .collect()
}

/// What the Models page lists for `typed`.
fn on_the_page(typed: &str) -> Vec<String> {
    let mut replay = Replay::of(app()).sized(egui::vec2(1600.0, 900.0));
    replay.app.state.workbench.activate(Workspace::Models);
    typed.clone_into(&mut replay.app.state.models.workspace.filter);
    listed(&replay.frames(Vec::new()))
}

/// What the Component shelf lists for `typed`, of the project's files.
fn in_the_shelf(typed: &str) -> Vec<String> {
    let app = app();
    let index = app.state.model.parts_index();
    let of_a_file = |index: &Catalog, name: &str| {
        index
            .in_scope(&SourceKey::All)
            .any(|(_, part)| part.library.is_some() && part.name == name)
    };
    shelf_hits(&app.state.model, typed, &ShelfCells::default())
        .into_iter()
        .map(|hit| hit.label)
        .filter(|label| of_a_file(&index, label) && device_record(label).is_none())
        .collect()
}

/// A press and release at `at`.
fn click(at: egui::Pos2) -> Vec<egui::Event> {
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    vec![egui::Event::PointerMoved(at), button(true), button(false)]
}

/// What Choose model… lists for an NPN once `typed` is typed in it.
fn in_choose_model(typed: &str) -> Vec<String> {
    let app = app();
    let model = &app.state.model;
    let index = model.parts_index();
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut state = ChooseModelState::default();
    state.open_for("Q1", ComponentType::NpnBjt, None, None);
    let mut shown: Vec<Control> = Vec::new();
    for frame in 0..8 {
        let events = match frame {
            3 => shown
                .iter()
                .find(|control| control.role == Role::TextInput)
                .map(|filter| click(filter.center))
                .expect("the dialog has a filter"),
            5 => vec![egui::Event::Text(typed.to_owned())],
            _ => Vec::new(),
        };
        let input = egui::RawInput {
            events,
            focused: true,
            ..Default::default()
        };
        let output = ctx.run_headless(input, |ui| {
            let ctx = ui.ctx().clone();
            let _ = render_choose_model(&ctx, &mut state, &index, &model.model_library_manager);
        });
        let tree = output.platform_output.accesskit_update;
        shown = controls(&tree.expect("AccessKit is on"));
    }
    listed(&shown)
}

#[test]
fn a_search_lists_the_same_parts_in_the_same_order_everywhere() {
    for (typed, expected) in [
        ("npn 40V", &["MMBT2N9904", "2N9904"][..]),
        ("npn 40 V", &["MMBT2N9904", "2N9904"]),
        ("2N9904", &["2N9904", "2N9904A", "MMBT2N9904"]),
        ("npn 200mA", &["2N9904A", "MMBT2N9904", "2N9904"]),
    ] {
        assert_eq!(on_the_page(typed), expected, "the page for {typed:?}");
        assert_eq!(in_the_shelf(typed), expected, "the shelf for {typed:?}");
        assert_eq!(
            in_choose_model(typed),
            expected,
            "Choose model\u{2026} for {typed:?}"
        );
    }
}

/// With nothing typed the parts stand file by file, in lookup order. What a
/// search finds stands best first, and a column sorted by comes before that,
/// by its values and not their spelling, wherever it stands in the table.
#[test]
fn a_sorted_column_comes_before_the_rank() {
    use rspice_app_models::workbench::surfaces::workspace::DeviceClass;

    let mut replay = Replay::of(app()).sized(egui::vec2(1600.0, 900.0));
    replay.app.state.workbench.activate(Workspace::Models);
    replay.app.state.models.workspace.class = Some(DeviceClass::Bipolar);
    let shown = replay.frames(Vec::new());
    assert_eq!(listed(&shown)[..3], ["2N9904A", "BC140", "MMBT2N9904"]);
    let heads = |shown: &[Control]| {
        shown
            .iter()
            .filter_map(|control| control.label.strip_prefix("Sort by "))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let column = heads(&shown)
        .iter()
        .position(|head| head.starts_with("Vceo"))
        .expect("the ratings have columns");
    replay.app.state.models.workspace.table.sort = Some(Sort {
        column,
        direction: SortDirection::Descending,
    });
    replay.frames(Vec::new());

    replay.app.state.models.workspace.filter = "npn".to_owned();
    let shown = replay.frames(Vec::new());
    assert!(
        heads(&shown).iter().any(|head| head.starts_with("Source")),
        "what a search finds names each part's file"
    );
    assert_eq!(
        listed(&shown),
        ["BC140", "2N9904A", "MMBT2N9904", "2N9904", "2N5089", "NPN"],
        "from 140 V down, and the bare device states none"
    );
}

/// The part in hand that a search leaves out of the list is let go for the
/// first part the list shows, as the page holds one with nothing in hand.
#[test]
fn a_part_the_filter_leaves_out_leaves_the_hand() {
    let mut replay = Replay::of(app()).sized(egui::vec2(1600.0, 900.0));
    replay.app.state.workbench.activate(Workspace::Models);
    replay.frames(Vec::new());
    let first =
        rspice_app_state::workbench::app_state::parts_index::SourceKey::File("first".to_owned());
    let key = replay
        .app
        .state
        .model
        .parts_index()
        .in_scope(&first)
        .find(|(_, part)| part.name == "2N9904A")
        .map(|(_, part)| part.key.clone());
    replay.app.state.models.workspace.selected = key.clone();
    replay.frames(Vec::new());
    assert_eq!(replay.app.state.models.workspace.selected, key);

    replay.app.state.models.workspace.filter = "npn 40V".to_owned();
    let shown = replay.frames(Vec::new());
    assert_eq!(listed(&shown), ["MMBT2N9904", "2N9904"]);
    let held = replay.app.state.models.workspace.selected.clone();
    let index = replay.app.state.model.parts_index();
    let held = held
        .and_then(|key| index.part(&key))
        .map(|part| part.name.clone());
    assert_eq!(held.as_deref(), Some("MMBT2N9904"));
}
