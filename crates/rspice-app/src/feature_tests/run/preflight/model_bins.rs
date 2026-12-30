//! The bin a drawn transistor runs as, stated in the Design inspector, and
//! the run check's finding about one no bin holds, which its row's hover names.

use super::engine::{add_operating_point, binned_library, enable_only, step_sections};
use super::*;
use rspice_ui_kit::raster::HeadlessContext as _;

use rspice_app_design::workbench::design::inspector::component::component_panel;
use rspice_app_design::workbench::design::inspector::model_bin::{
    WORKING_OUT_THE_BIN, is_working_out_design_bins, wait_for_design_bins,
};
use rspice_app_design::workbench::design::inspector::sheet_connectivity;
use rspice_app_state::state::part_placement::PartPlacement;
use rspice_app_state::state::{CellViewRef, ComponentType, Point};
use rspice_simulation_contract::run_set::RunSetDimensionKind;

/// The id of the open drawing's transistor `name`.
fn drawn(app: &RSpiceApp, name: &str) -> u64 {
    app.state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == name)
        .unwrap_or_else(|| panic!("the drawing has {name}"))
        .id
}

/// Size the open drawing's transistor `name`.
fn size(app: &mut RSpiceApp, name: &str, params: &str) {
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.name == name)
        .unwrap_or_else(|| panic!("the drawing has {name}"))
        .params = params.to_owned();
    app.state.sync_active_schematic_to_workspace();
}

/// Bind the open drawing's transistors to the families `nch` and `pch`.
fn bind_families(app: &mut RSpiceApp) {
    for component in &mut app.state.model.schematic.document_mut_for_test().components {
        match component.kind {
            ComponentType::Nmos => component.value = "nch".to_owned(),
            ComponentType::Pmos => component.value = "pch".to_owned(),
            _ => {}
        }
    }
    app.state.sync_active_schematic_to_workspace();
}

/// Read `models` as the project's model file `binned.lib`, stepped over its
/// sections SS, TT and FF.
fn read_models(app: &mut RSpiceApp, models: Vec<u8>) {
    let file = app
        .state
        .model
        .model_library_manager
        .load_library_bytes("binned.lib", models, None)
        .expect("the binned model file reads");
    step_sections(&mut app.state, &file, &["SS", "TT", "FF"]);
    enable_only(&mut app.state, &[RunSetDimensionKind::ModelSection]);
}

/// The CMOS inverter example, its transistors standing for themselves.
fn inverter() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    rspice_app_state::workbench::examples::load_example(
        "CMOS Inverter",
        &mut app.state.model.schematic,
    );
    add_operating_point(&mut app.state);
    app.state.sync_active_schematic_to_workspace();
    app
}

/// The inverter with its transistors bound to the families of `models`.
fn inverter_on(models: Vec<u8>) -> RSpiceApp {
    let mut app = inverter();
    bind_families(&mut app);
    read_models(&mut app, models);
    app
}

/// What the inspector paints for the open drawing's component `id`, once
/// the design's bins are worked out.
fn inspected(app: &mut RSpiceApp, id: u64) -> String {
    let ctx = themed();
    panel_frame(&ctx, app, id, Vec::new());
    wait_for_design_bins(&ctx);
    panel_frame(&ctx, app, id, Vec::new())
        .into_iter()
        .map(|(text, _)| text + "\n")
        .collect()
}

/// The value painted after the row label `label`.
fn row<'a>(painted: &'a str, label: &str) -> Option<&'a str> {
    let mut lines = painted.lines();
    lines.find(|line| *line == label)?;
    lines.next()
}

/// The inspector names the bin each transistor of the inverter runs, and the
/// lengths and widths that bin holds. The pull-down's 1 µm width is the edge
/// two bins share, and it runs the bin that edge starts, as the engine does.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_inspector_names_the_bin_each_transistor_runs() {
    let mut app = inverter_on(binned_library(None));

    let pull_down = drawn(&app, "MN");
    let painted = inspected(&mut app, pull_down);
    assert_eq!(row(&painted, "Bin"), Some("nch.3"), "{painted}");
    assert_eq!(
        row(&painted, "Bin length"),
        Some("0.15\u{2013}0.25 \u{b5}m"),
        "{painted}"
    );
    assert_eq!(
        row(&painted, "Bin width"),
        Some("1\u{2013}2 \u{b5}m"),
        "{painted}"
    );
    assert_eq!(row(&painted, "Bin fins"), None, "no card bounds fins");

    let pull_up = drawn(&app, "MP");
    let painted = inspected(&mut app, pull_up);
    assert_eq!(row(&painted, "Bin"), Some("pch.4"), "{painted}");
}

/// The bins are worked out off the frame: until the first answer arrives,
/// a transistor bound to a binned family says its bin is being worked out.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_bin_row_says_the_bin_is_being_worked_out_until_it_is() {
    let mut app = inverter_on(binned_library(None));
    let pull_down = drawn(&app, "MN");
    let ctx = themed();
    let first = panel_frame(&ctx, &mut app, pull_down, Vec::new());
    assert_eq!(row_in(&first, "Bin").as_deref(), Some(WORKING_OUT_THE_BIN));
    assert_eq!(row_in(&first, "Bin length"), None);

    wait_for_design_bins(&ctx);
    let answered = panel_frame(&ctx, &mut app, pull_down, Vec::new());
    assert_eq!(row_in(&answered, "Bin").as_deref(), Some("nch.3"));
}

/// A transistor whose model is not binned has no bin rows.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_transistor_whose_model_is_not_binned_has_no_bin_row() {
    let mut app = inverter();
    let pull_down = drawn(&app, "MN");
    let first = panel_frame(&themed(), &mut app, pull_down, Vec::new());
    assert_eq!(
        row_in(&first, "Bin"),
        None,
        "nothing is said of bins while they are worked out"
    );
    let painted = inspected(&mut app, pull_down);
    assert!(painted.contains("MN"), "{painted}");
    assert_eq!(row(&painted, "Bin"), None, "{painted}");
}

/// A pull-down shorter than every bin reads as outside every bin, with no
/// action on its row. Its one tooltip names the nearest bin and says the
/// run check lists it in Problems, and the check does, filed on the
/// transistor as drawn.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_transistor_outside_every_bin_says_so_and_the_check_lists_it() {
    let mut app = inverter_on(binned_library(None));
    size(&mut app, "MN", "w=1u l=0.1u");
    let pull_down = drawn(&app, "MN");
    let painted = inspected(&mut app, pull_down);
    assert_eq!(row(&painted, "Bin"), Some("Outside every bin"), "{painted}");
    assert_eq!(row(&painted, "Bin length"), None, "{painted}");

    let controls = control_names(&mut app, pull_down);
    assert!(
        controls.iter().any(|name| name == "Choose model\u{2026}"),
        "{controls:?}"
    );
    assert!(
        !controls.iter().any(|name| name.contains("Problems")),
        "{controls:?}"
    );

    let hovered = hovering_row(&mut app, pull_down, "Bin");
    let tooltip = hovered
        .lines()
        .find(|text| text.starts_with("At L = 0.1"))
        .unwrap_or_else(|| panic!("the row's tooltip opens: {hovered}"));
    assert!(
        tooltip.contains(
            "The nearest bin, nch.2, holds L 0.15\u{2013}0.25 \u{b5}m, W 0.5\u{2013}1 \u{b5}m."
        ),
        "{tooltip}"
    );
    assert!(
        tooltip.ends_with("The run check lists it in Problems."),
        "{tooltip}"
    );
    assert!(!hovered.contains("Bin: Outside every bin"), "{hovered}");

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();
    let root = app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference();
    assert!(
        rspice_app_runs::workbench::model_bins::uncovered_bin_finding(
            &app.state.model,
            &root,
            pull_down,
        )
        .is_some(),
        "the check lists MN in Problems: {:#?}",
        preflight_blockers(&app)
    );
}

/// The bins of [`binned_library`] as a foundry kit holds them: each family
/// inside a subcircuit of its own, `kit_nch` or `kit_pch`, its cards reading
/// the width of the instance they are kept for.
fn kit_of_binned_transistors() -> Vec<u8> {
    let text = String::from_utf8(binned_library(None)).expect("the library is text");
    let mut kit = String::new();
    let mut inside: Option<&str> = None;
    for line in text.lines() {
        let family = ["nch", "pch"]
            .into_iter()
            .find(|family| line.starts_with(&format!(".model {family}.")));
        if family != inside {
            if inside.is_some() {
                kit.push_str(".ends\n");
            }
            if let Some(family) = family {
                kit.push_str(&format!(
                    ".subckt kit_{family} d g s b w=1u l=0.15u\n\
                     m0 d g s b {family} w={{w}} l={{l}}\n"
                ));
            }
            inside = family;
        }
        kit.push_str(&line.replace(" lambda=0.02", " lambda={0.02+0*w}"));
        kit.push('\n');
    }
    kit.into_bytes()
}

/// A transistor that is an instance of a kit's subcircuit, a built-in one or
/// a part placed from the kit's file, runs a bin of the family inside it, and
/// the inspector and the run check say so on the transistor drawn, in the
/// names the kit's file writes.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_kits_transistor_is_binned_and_checked_at_the_part_that_is_an_instance_of_it() {
    let mut app = inverter();
    for component in &mut app.state.model.schematic.document_mut_for_test().components {
        match component.kind {
            ComponentType::Nmos => component.value = "kit_nch".to_owned(),
            ComponentType::Pmos => component.value = "kit_pch".to_owned(),
            _ => {}
        }
    }
    app.state.sync_active_schematic_to_workspace();
    read_models(&mut app, kit_of_binned_transistors());

    let pull_down = drawn(&app, "MN");
    let painted = inspected(&mut app, pull_down);
    assert_eq!(row(&painted, "Model"), Some("kit_nch"), "{painted}");
    assert_eq!(row(&painted, "Bin"), Some("nch.3"), "{painted}");
    assert_eq!(
        row(&painted, "Bin width"),
        Some("1\u{2013}2 \u{b5}m"),
        "{painted}"
    );

    let model = &mut app.state.model;
    let catalog = model.parts_index();
    let Some(Ok(PartPlacement::CellInstance(binding))) = catalog
        .parts
        .iter()
        .find(|part| part.name == "kit_nch")
        .expect("the kit's transistors are listed")
        .placement(&model.model_library_manager)
    else {
        panic!("a subcircuit is placed as an instance");
    };
    model
        .schematic
        .add_library_cell_component(Point::new(800, 100), *binding);
    app.state.sync_active_schematic_to_workspace();
    let placed = drawn(&app, "X1");
    let painted = inspected(&mut app, placed);
    assert_eq!(row(&painted, "Bin"), Some("nch.3"), "{painted}");
    let components = &mut app.state.model.schematic.document_mut_for_test().components;
    components.retain(|component| component.id != placed);

    size(&mut app, "MN", "w=1u l=0.1u");
    let painted = inspected(&mut app, pull_down);
    assert_eq!(row(&painted, "Bin"), Some("Outside every bin"), "{painted}");

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();
    let blockers = preflight_blockers(&app);
    let uncovered = blockers
        .iter()
        .find(|issue| issue.check == "Model-bin coverage")
        .unwrap_or_else(|| panic!("the check refuses MN: {blockers:#?}"));
    assert!(
        uncovered
            .observed
            .to_lowercase()
            .starts_with("'mn' at l=0.1 \u{b5}m, w=1 \u{b5}m falls in no bin of model nch; "),
        "{uncovered:?}"
    );
    let root = app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference();
    assert!(
        rspice_app_runs::workbench::model_bins::uncovered_bin_finding(
            &app.state.model,
            &root,
            pull_down,
        )
        .is_some()
    );
}

/// A transistor drawn on a cell the root places is found where it is
/// drawn: the inspector over that cell names its bin, and the run check
/// refuses it there when no bin holds it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_transistor_inside_a_placed_cell_is_binned_and_checked_where_it_is_drawn() {
    let (mut app, cell) = inverter_placed_in_the_root(binned_library(None));
    app.state.open_workspace_view(cell.clone());
    let pull_down = drawn(&app, "MN");
    let painted = inspected(&mut app, pull_down);
    assert_eq!(row(&painted, "Bin"), Some("nch.3"), "{painted}");

    size(&mut app, "MN", "w=1u l=0.1u");
    let painted = inspected(&mut app, pull_down);
    assert_eq!(row(&painted, "Bin"), Some("Outside every bin"), "{painted}");

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();
    let blockers = preflight_blockers(&app);
    let uncovered = blockers
        .iter()
        .find(|issue| issue.check == "Model-bin coverage")
        .unwrap_or_else(|| panic!("the check refuses MN in the cell: {blockers:#?}"));
    assert!(uncovered.observed.contains("/XINV"), "{uncovered:?}");
    assert_eq!(
        uncovered.remediation,
        PreflightRemediation::Drawing {
            cell_view: cell.clone(),
            object: rspice_app_state::state::DrawnObject::Component {
                id: pull_down,
                name: "MN".to_owned(),
            },
        }
    );
    assert!(
        rspice_app_runs::workbench::model_bins::uncovered_bin_finding(
            &app.state.model,
            &cell,
            pull_down
        )
        .is_some()
    );
}

/// The inverter drawn on a cell `inv` of the project's library, its
/// transistors bound to the families of `models`, placed once in the
/// configured root as `XINV`. The root is left open.
fn inverter_placed_in_the_root(models: Vec<u8>) -> (RSpiceApp, CellViewRef) {
    use rspice_app_state::state::{Cell, LibraryCellInstance, Point, View, ViewType};

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    add_operating_point(&mut app.state);
    let root = app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference();
    let inv = CellViewRef::new(&root.library, "inv", "schematic");
    let mut cell = Cell::new("inv");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    app.state
        .model
        .library_manager
        .edit_library(&root.library)
        .expect("the root's library is the project's")
        .add_cell(cell);

    app.state.open_workspace_view(inv.clone());
    rspice_app_state::workbench::examples::load_example(
        "CMOS Inverter",
        &mut app.state.model.schematic,
    );
    bind_families(&mut app);
    // The inverter drives its own input and supply: `inv` has no ports.
    let ports = app
        .state
        .model
        .workspace
        .content
        .schematic_buffers
        .get(&inv.key())
        .expect("inv is saved to the workspace")
        .document()
        .interface_ports();

    app.state.open_workspace_view(root);
    let schematic = &mut app.state.model.schematic;
    let mut binding = LibraryCellInstance::new(&inv.library, &inv.cell, &inv.view);
    binding.bind_interface(&ports);
    let instance = schematic.add_library_cell_component(Point::new(300, 0), binding);
    schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == instance)
        .expect("XINV is placed")
        .name = "XINV".to_owned();
    app.state.sync_active_schematic_to_workspace();
    read_models(&mut app, models);
    (app, inv)
}

/// One frame of the inspector over the component `id`, in `ctx`, carrying
/// `events`.
fn inspector_frame(
    ctx: &egui::Context,
    app: &mut RSpiceApp,
    id: u64,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    let sheet = sheet_connectivity(&app.state.model, &[id]);
    ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(312.0, 2000.0),
            )),
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    component_panel(ui, &mut app.design_cx(), id, &sheet);
                });
        },
    )
}

/// [`inspector_frame`]: every text it painted, and where.
fn panel_frame(
    ctx: &egui::Context,
    app: &mut RSpiceApp,
    id: u64,
    events: Vec<egui::Event>,
) -> Vec<(String, egui::Rect)> {
    fn walk(shape: &egui::epaint::Shape, into: &mut Vec<(String, egui::Rect)>) {
        match shape {
            egui::epaint::Shape::Text(text) => into.push((
                text.galley.text().to_owned(),
                egui::Rect::from_min_size(text.pos, text.galley.size()),
            )),
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    walk(shape, into);
                }
            }
            _ => {}
        }
    }
    let output = inspector_frame(ctx, app, id, events);
    let mut painted = Vec::new();
    for clipped in &output.shapes {
        walk(&clipped.shape, &mut painted);
    }
    painted
}

/// A context in the application's theme, kept across frames as the
/// window keeps it.
fn themed() -> egui::Context {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx
}

/// The value painted after the row label `label` in a frame's texts.
fn row_in(painted: &[(String, egui::Rect)], label: &str) -> Option<String> {
    let mut texts = painted.iter().map(|(text, _)| text);
    texts.find(|text| *text == label)?;
    texts.next().cloned()
}

/// The bin row follows an edit of the transistor's length made the way the
/// inspector makes it, in a window that keeps what it drew before: until the
/// edited design's answer arrives it states no bin of the older length.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_bin_row_follows_an_edit_of_the_length() {
    use rspice_app_design::workbench::design::inspector::inline_instance::{
        begin_edit, update_edit,
    };
    use rspice_app_workbench::workbench::state::console_views::InlineEditField;

    let mut app = inverter_on(binned_library(None));
    app.state.model.schematic.init_undo_history();
    let pull_down = drawn(&app, "MN");
    let ctx = themed();
    panel_frame(&ctx, &mut app, pull_down, Vec::new());
    wait_for_design_bins(&ctx);
    let before = panel_frame(&ctx, &mut app, pull_down, Vec::new());
    assert_eq!(row_in(&before, "Bin").as_deref(), Some("nch.3"));

    let length = InlineEditField::Parameter("l".to_owned());
    assert!(begin_edit(&mut app.design_cx(), pull_down, length));
    update_edit(&mut app.design_cx(), "0.1u".to_owned());
    assert!(app.state.commit_inline_component_edit().unwrap());

    let edited = panel_frame(&ctx, &mut app, pull_down, Vec::new());
    assert_eq!(row_in(&edited, "Bin").as_deref(), Some(WORKING_OUT_THE_BIN));
    wait_for_design_bins(&ctx);
    let after = panel_frame(&ctx, &mut app, pull_down, Vec::new());
    assert_eq!(row_in(&after, "Bin").as_deref(), Some("Outside every bin"));
}

/// A drag of a transistor asks for no bin at any of its steps and keeps the
/// one it runs in view. The drop asks once.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_dragged_transistor_keeps_its_bin_and_asks_at_the_drop() {
    let mut app = inverter_on(binned_library(None));
    app.state.model.schematic.init_undo_history();
    let pull_down = drawn(&app, "MN");
    let ctx = themed();
    panel_frame(&ctx, &mut app, pull_down, Vec::new());
    wait_for_design_bins(&ctx);
    let bin = |app: &mut RSpiceApp| {
        let painted = panel_frame(&ctx, app, pull_down, Vec::new());
        (row_in(&painted, "Bin"), is_working_out_design_bins(&ctx))
    };
    let stated = Some("nch.3".to_owned());
    assert_eq!(bin(&mut app), (stated.clone(), false));

    let step = |app: &mut RSpiceApp| {
        let document = app.state.model.schematic.document_mut_for_test();
        let part = document
            .components
            .iter_mut()
            .find(|part| part.id == pull_down);
        part.expect("the pull-down").pos.x += 10;
    };
    app.state
        .model
        .schematic
        .begin_operation("move the pull-down");
    for _ in 0..3 {
        step(&mut app);
        assert_eq!(bin(&mut app), (stated.clone(), false), "a step");
    }
    app.state.model.schematic.end_operation();
    assert_eq!(bin(&mut app), (stated, true), "the drop");
}

/// The names of the buttons the inspector over the component `id` offers
/// assistive technology, once the design's bins are worked out.
fn control_names(app: &mut RSpiceApp, id: u64) -> Vec<String> {
    let ctx = themed();
    ctx.enable_accesskit();
    panel_frame(&ctx, app, id, Vec::new());
    wait_for_design_bins(&ctx);
    inspector_frame(&ctx, app, id, Vec::new())
        .platform_output
        .accesskit_update
        .expect("the inspector's accessibility tree")
        .nodes
        .iter()
        .filter(|(_, node)| node.role() == egui::accesskit::Role::Button)
        .filter_map(|(_, node)| node.label().map(str::to_owned))
        .collect()
}

/// Every text the inspector over the component `id` paints once the
/// pointer has rested on the value of its row `label` until a tooltip
/// opens: the rows, and the tooltip.
fn hovering_row(app: &mut RSpiceApp, id: u64, label: &str) -> String {
    let ctx = themed();
    panel_frame(&ctx, app, id, Vec::new());
    wait_for_design_bins(&ctx);
    let rows = panel_frame(&ctx, app, id, Vec::new());
    let value = rows
        .iter()
        .skip_while(|(text, _)| text != label)
        .nth(1)
        .map(|(_, rect)| rect.center())
        .unwrap_or_else(|| panic!("the inspector has a {label} row"));
    let mut painted = panel_frame(&ctx, app, id, vec![egui::Event::PointerMoved(value)]);
    for _ in 0..240 {
        if painted.len() > rows.len() {
            break;
        }
        painted = panel_frame(&ctx, app, id, Vec::new());
    }
    painted.into_iter().map(|(text, _)| text + "\n").collect()
}
