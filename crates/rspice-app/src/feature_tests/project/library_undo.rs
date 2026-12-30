//! Library operations as steps of the one Undo: each create, copy, move,
//! rename, delete and properties edit, at library, cell and view level, and
//! a cell copied with the cells it instantiates, undoes as one step that puts
//! the saved project, the tabs and the drawing in front back exactly as
//! they stood, redoes to exactly what it made, and leaves the steps taken
//! before it undoable.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::workbench::RSpiceApp;
use rspice_app_project::workbench::project::ProjectFeature;
use rspice_app_project::workbench::project::library_dialogs::new_cell::create_new_cell;
use rspice_app_project::workbench::project::library_dialogs::new_view::create_new_view;
use rspice_app_project::workbench::project::workspace_state::{
    DeletionInstanceResolution, LibraryDeletionTarget,
};
use rspice_app_state::state::{
    Cell, CellViewRef, ComponentType, Library, LibraryCellInstance, OpenCellView, Point,
    SchematicState, View, ViewType,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;

use super::with_cx;

/// A project whose top places a master from a library of parts, with that
/// master's drawing placing another, three drawings open in tabs, a
/// configuration rooted on the master and a Verilog-A source it owns, and a
/// library of its own that nothing else uses.
pub(super) fn app_with_parts() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    let state = &mut app.state;

    let mut parts = Library::new("parts");
    let mut amp = Cell::new("amp");
    amp.add_view(View::new("schematic", ViewType::Schematic));
    amp.add_view(View::new("symbol", ViewType::Symbol));
    amp.add_view(View::new("model", ViewType::VerilogA));
    parts.add_cell(amp);
    for name in ["leaf", "spare"] {
        let mut cell = Cell::new(name);
        cell.add_view(View::new("schematic", ViewType::Schematic));
        parts.add_cell(cell);
    }
    state.model.library_manager.add_library(parts);
    let mut scratch = Library::new("scratch");
    let mut note = Cell::new("note");
    note.add_view(View::new("schematic", ViewType::Schematic));
    scratch.add_cell(note);
    state.model.library_manager.add_library(scratch);

    let top = CellViewRef::new("user", "top", "schematic");
    let amp = CellViewRef::new("parts", "amp", "schematic");
    let leaf = CellViewRef::new("parts", "leaf", "schematic");
    let spare = CellViewRef::new("parts", "spare", "schematic");
    let note = CellViewRef::new("scratch", "note", "schematic");

    let mut top_drawing = SchematicState::default();
    top_drawing.add_library_cell_component(
        Point::new(10, 10),
        LibraryCellInstance::new("parts", "amp", "schematic"),
    );
    let mut amp_drawing = SchematicState::default();
    amp_drawing.add_component(ComponentType::Resistor, Point::new(0, 0));
    amp_drawing.add_library_cell_component(
        Point::new(40, 0),
        LibraryCellInstance::new("parts", "leaf", "schematic"),
    );
    let mut leaf_drawing = SchematicState::default();
    leaf_drawing.add_component(ComponentType::Resistor, Point::new(20, 20));
    let workspace = &mut state.model.workspace;
    workspace.insert_schematic_editor(top.key(), top_drawing.clone());
    workspace.insert_schematic_editor(amp.key(), amp_drawing);
    workspace.insert_schematic_editor(leaf.key(), leaf_drawing);
    workspace.insert_schematic_editor(spare.key(), SchematicState::default());
    workspace.insert_schematic_editor(note.key(), SchematicState::default());
    workspace.content.open_views = [&top, &amp, &leaf, &note]
        .into_iter()
        .map(|reference| OpenCellView::new(reference.clone(), ViewType::Schematic))
        .collect();
    workspace.content.active_view = top;
    workspace.content.reroot_active_occurrence();
    workspace.content.no_schematic_yet = false;
    state.model.schematic = top_drawing;

    state
        .model
        .workspace
        .content
        .configuration_sets
        .create(rspice_app_state::state::ConfigurationSetDefinition {
            name: "amp bench".to_owned(),
            root: amp,
            dut_path: "/".to_owned(),
            executable_view_policy: vec!["schematic".to_owned()],
            stop_views: Vec::new(),
            unresolved_policy: rspice_app_state::state::UnresolvedBindingPolicy::BlockNetlist,
            black_box_policy:
                rspice_app_state::state::ConfigurationBlackBoxPolicy::MaterializedSourceBoundariesOnly,
            overrides: Vec::new(),
            cell_bindings: Vec::new(),
            model_profile: rspice_app_state::state::ConfigurationModelProfile::ProjectRunSetSections,
            owner: "Library undo test".to_owned(),
        })
        .expect("a valid configuration root");
    let bundle = rspice_app_state::state::ProjectSourceBundle::try_new(
        rspice_app_state::state::ProjectSourceOwner::cell_view(CellViewRef::new(
            "parts", "amp", "model",
        )),
        "model.va".to_owned(),
        "module model(p, n); inout p, n; endmodule".to_owned(),
        std::iter::empty(),
        std::iter::empty(),
    )
    .expect("a valid source bundle");
    state
        .model
        .workspace
        .content
        .project_sources
        .insert_bundle(bundle)
        .expect("a unique source owner");

    // As just saved: no drawing differs from the project file.
    state.model.workspace.mark_all_clean();
    state.model.schematic.session.is_dirty = false;
    state.open_project_session();
    state.workbench.activate(Workspace::Project);
    app
}

/// What a library operation and its Undo are held to: the project as Save
/// writes it, every drawing it holds, the tabs with the one in front, and
/// the drawing the editor shows. Which tabs are marked unsaved is held
/// apart: a drawing an Undo puts back is unsaved, since the file may hold
/// the version the operation left.
struct Standing {
    saved: Value,
    drawings: BTreeMap<String, Value>,
    tabs: Value,
    open: BTreeSet<String>,
    unsaved: BTreeSet<String>,
    editor: Value,
}

impl Standing {
    fn of(app: &RSpiceApp) -> Self {
        let snapshot =
            rspice_app_services::workbench::lifecycle::project_lifecycle::snapshot(&app.state)
                .expect("the project is captured");
        let text = rspice_app_services::io::project_io::serialize_project_file(&snapshot)
            .expect("the project is written");
        let mut saved = serde_json::from_str(&text).expect("the project file is JSON");
        forget_counters(&mut saved);
        let content = &app.state.model.workspace.content;
        let front = content.active_schematic_reference().key();
        let drawings = content
            .schematic_buffers
            .iter()
            .map(|(key, stored)| {
                let document = if *key == front {
                    app.state.model.schematic.document()
                } else {
                    stored.document()
                };
                let document = serde_json::to_value(document).expect("the drawing is written");
                (key.clone(), document)
            })
            .collect();
        let mut tabs = serde_json::json!({
            "open": content.open_views,
            "front": content.active_view,
        });
        if let Some(Value::Array(open)) = tabs.get_mut("open") {
            for tab in open {
                if let Value::Object(fields) = tab {
                    fields.remove("dirty");
                }
            }
        }
        Self {
            saved,
            drawings,
            tabs,
            open: content
                .open_views
                .iter()
                .map(|open| open.reference.key())
                .collect(),
            unsaved: content
                .open_views
                .iter()
                .filter(|open| open.dirty)
                .map(|open| open.reference.key())
                .collect(),
            editor: serde_json::to_value(app.state.model.schematic.document())
                .expect("the drawing in front is written"),
        }
    }

    /// The drawings that are not the same in `self` and `other`.
    fn rewritten(&self, other: &Self) -> BTreeSet<String> {
        self.drawings
            .keys()
            .chain(other.drawings.keys())
            .filter(|key| self.drawings.get(*key) != other.drawings.get(*key))
            .cloned()
            .collect()
    }

    /// Every place where `self` is not `expected`, by path.
    fn differences(&self, expected: &Self) -> Vec<String> {
        let mut found = Vec::new();
        differences(&expected.saved, &self.saved, "file", &mut found);
        differences(&expected.editor, &self.editor, "editor", &mut found);
        differences(&expected.tabs, &self.tabs, "tabs", &mut found);
        for key in self.rewritten(expected) {
            found.push(format!("drawing {key}"));
        }
        found
    }
}

/// Take out what only ever moves forward: the governed revisions an Undo
/// advances like any other change, and the library audit trail, which
/// records the Undo as a change of its own.
fn forget_counters(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|key, _| {
                key != "revision" && !key.ends_with("_revision") && !key.contains("audit")
            });
            fields.values_mut().for_each(forget_counters);
        }
        Value::Array(items) => items.iter_mut().for_each(forget_counters),
        _ => {}
    }
}

fn differences(expected: &Value, found: &Value, path: &str, out: &mut Vec<String>) {
    match (expected, found) {
        (Value::Object(expected), Value::Object(found)) => {
            let keys = expected
                .keys()
                .chain(found.keys())
                .collect::<std::collections::BTreeSet<_>>();
            for key in keys {
                match (expected.get(key), found.get(key)) {
                    (Some(left), Some(right)) => {
                        differences(left, right, &format!("{path}.{key}"), out);
                    }
                    _ => out.push(format!("{path}.{key}")),
                }
            }
        }
        (Value::Array(expected), Value::Array(found)) if expected.len() == found.len() => {
            for (index, (left, right)) in expected.iter().zip(found).enumerate() {
                differences(left, right, &format!("{path}[{index}]"), out);
            }
        }
        _ if expected != found => out.push(path.to_owned()),
        _ => {}
    }
}

/// The reference process and temperature the setup states.
fn reference_pvt(app: &RSpiceApp) -> String {
    let setup = &app.state.model.sim_setup;
    format!("{:?}", setup.reference_pvt)
}

/// Take an earlier setup step, then `operation`. The operation is one step
/// of Undo: Undo puts back exactly what stood before it, with a catalog
/// stamp no earlier catalog had, Redo makes exactly what it made, and once
/// it is undone the earlier setup step still undoes.
fn one_step(mut app: RSpiceApp, description: &str, operation: impl FnOnce(&mut RSpiceApp)) {
    let pvt = reference_pvt(&app);
    assert!(
        rspice_app_simulate::workbench::simulate::chrome::commit_reference_pvt(
            &mut crate::workbench::features::cx(&mut app),
            -40.0,
        )
        .expect("the reference PVT commits")
    );
    assert!(app.state.model.can_undo_simulation_setup());
    assert!(!app.state.model.can_undo_project_design());

    let before = Standing::of(&app);
    let mut stamps = vec![app.state.model.library_manager.content_stamp()];
    operation(&mut app);
    let after = Standing::of(&app);
    stamps.push(app.state.model.library_manager.content_stamp());
    assert!(
        !after.differences(&before).is_empty(),
        "{description} changed nothing"
    );
    assert!(
        app.state.model.can_undo_simulation_setup(),
        "{description} emptied the setup's history"
    );
    assert!(
        app.command_key_enabled(ids::UNDO),
        "{description} is not a step of Undo"
    );

    app.execute_command_key(ids::UNDO);
    let undone = app.state.model.library_manager.content_stamp();
    assert!(
        !stamps.contains(&undone),
        "the catalog {description} undid to reuses an earlier stamp"
    );
    stamps.push(undone);
    let undone = Standing::of(&app);
    let found = undone.differences(&before);
    assert!(
        found.is_empty(),
        "Undo of {description} left these unlike before: {found:#?}"
    );
    let rewritten = after.rewritten(&before);
    assert_eq!(
        undone.unsaved,
        before
            .unsaved
            .iter()
            .chain(rewritten.intersection(&before.open))
            .cloned()
            .collect::<BTreeSet<_>>(),
        "Undo of {description} marks unsaved exactly the open drawings it put back"
    );
    assert!(
        !app.state.model.can_undo_project_design(),
        "{description} took more than one step to undo"
    );
    assert!(app.command_key_enabled(ids::REDO));

    app.execute_command_key(ids::REDO);
    assert!(!stamps.contains(&app.state.model.library_manager.content_stamp()));
    let found = Standing::of(&app).differences(&after);
    assert!(
        found.is_empty(),
        "Redo of {description} left these unlike it made them: {found:#?}"
    );

    app.execute_command_key(ids::UNDO);
    let found = Standing::of(&app).differences(&before);
    assert!(
        found.is_empty(),
        "a second Undo of {description} left these unlike before: {found:#?}"
    );
    assert_eq!(
        app.state
            .model
            .undo_simulation_setup()
            .expect("the setup step is still there")
            .map(|_| ()),
        Ok(()),
        "the setup step taken before {description} no longer undoes"
    );
    assert_eq!(reference_pvt(&app), pvt);
}

/// Carry out a confirmed deletion review and what it raised, as the dialog
/// walk does.
pub(super) fn delete(app: &mut RSpiceApp) {
    with_cx(app, ProjectFeature::process_pending_library_deletions);
    app.after_contribution();
}

#[test]
fn creating_a_library_undoes_as_one_step() {
    one_step(app_with_parts(), "creating a library", |app| {
        app.state
            .model
            .create_library("extra")
            .expect("the library is created");
    });
}

#[test]
fn renaming_a_library_undoes_as_one_step() {
    one_step(app_with_parts(), "renaming a library", |app| {
        app.state
            .rename_library("parts", "blocks")
            .expect("the library is renamed");
    });
}

#[test]
fn deleting_a_library_undoes_as_one_step() {
    one_step(app_with_parts(), "deleting a library", |app| {
        app.state
            .delete_library("scratch")
            .expect("the library is deleted");
    });
}

/// A library of behavioural models takes its Verilog, Verilog-A and
/// Verilog-AMS views and the sources they own with it in one deletion, which
/// one step of Undo puts back.
#[test]
fn deleting_a_library_of_source_views_takes_their_sources_and_undoes_as_one_step() {
    let mut app = app_with_parts();
    let mut models = Library::new("models");
    let languages = [
        ("cmp", ViewType::VerilogA, "cmp.va"),
        ("sar", ViewType::Verilog, "sar.v"),
        ("pll", ViewType::VerilogAms, "pll.vams"),
        ("doubler", ViewType::SystemVerilog, "doubler.sv"),
    ];
    for (cell, view_type, _) in languages {
        let mut entry = Cell::new(cell);
        entry.add_view(View::new("behaviour", view_type));
        models.add_cell(entry);
    }
    app.state.model.library_manager.add_library(models);
    for (cell, _, root) in languages {
        let bundle = rspice_app_state::state::ProjectSourceBundle::try_new(
            rspice_app_state::state::ProjectSourceOwner::cell_view(CellViewRef::new(
                "models",
                cell,
                "behaviour",
            )),
            root.to_owned(),
            format!("module {cell}(p, n); inout p, n; endmodule"),
            std::iter::empty(),
            std::iter::empty(),
        )
        .expect("a valid source bundle");
        app.state
            .model
            .workspace
            .content
            .project_sources
            .insert_bundle(bundle)
            .expect("a unique source owner");
    }
    assert_eq!(app.state.model.library_deletion_blocker("models"), None);
    let owned = |app: &RSpiceApp| {
        app.state
            .model
            .workspace
            .content
            .project_sources
            .iter_bundles()
            .filter(|bundle| {
                matches!(
                    bundle.owner(),
                    rspice_app_state::state::ProjectSourceOwner::CellView { reference }
                        if reference.library == "models"
                )
            })
            .count()
    };
    assert_eq!(owned(&app), languages.len());

    one_step(app, "deleting a library of source views", |app| {
        app.state
            .delete_library("models")
            .expect("the library is deleted with its sources");
        assert!(
            app.state
                .model
                .library_manager
                .get_library("models")
                .is_none()
        );
        assert_eq!(owned(app), 0, "the sources its views owned go with it");
    });
}

#[test]
fn creating_a_cell_undoes_as_one_step() {
    one_step(app_with_parts(), "creating a cell", |app| {
        let project = &mut app.state.project;
        project.new_cell_library = "parts".to_owned();
        project.new_cell_name = "fresh".to_owned();
        project.new_cell_create_schematic = true;
        app.state.project.new_cell_library_revision = app.state.model.library_manager.revision();
        assert!(with_cx(app, create_new_cell), "the cell is created");
        app.after_contribution();
    });
}

#[test]
fn copying_a_cell_undoes_as_one_step() {
    one_step(app_with_parts(), "copying a cell", |app| {
        app.state
            .copy_cell("parts", "amp", "scratch", "amp_copy")
            .expect("the cell is copied");
    });
}

#[test]
fn copying_a_cell_with_the_cells_it_instantiates_undoes_as_one_step() {
    one_step(app_with_parts(), "copying a cell's hierarchy", |app| {
        let hierarchy = rspice_app_state::workbench::app_state::model::HierarchyCopy {
            include_children: true,
            child_suffix: String::new(),
            repoint: true,
        };
        let (outcome, _) = app
            .state
            .model
            .copy_cell_hierarchy("parts", "amp", "scratch", "amp", hierarchy);
        assert_eq!(outcome.map(|(cells, _)| cells), Ok(2), "amp and leaf");
    });
}

#[test]
fn copying_a_library_undoes_as_one_step() {
    one_step(app_with_parts(), "copying a library", |app| {
        let (outcome, _) = app.state.model.copy_library("parts", "parts_copy");
        assert_eq!(outcome, Ok(3));
    });
}

#[test]
fn moving_a_cell_undoes_as_one_step() {
    one_step(app_with_parts(), "moving a cell", |app| {
        app.state
            .move_cell("parts", "leaf", "scratch", "leaf")
            .expect("the cell is moved");
    });
}

#[test]
fn editing_library_and_cell_properties_undoes_as_one_step() {
    one_step(app_with_parts(), "describing a library", |app| {
        app.state
            .model
            .edit_library_properties("parts", "Parts the top places", false)
            .expect("the library is described");
    });
    one_step(app_with_parts(), "making a library read-only", |app| {
        app.state
            .model
            .edit_library_properties("scratch", "", true)
            .expect("the library is made read-only");
    });
    one_step(app_with_parts(), "describing a cell", |app| {
        app.state
            .model
            .edit_cell_properties("parts", "amp", "The first stage")
            .expect("the cell is described");
    });
}

#[test]
fn renaming_a_cell_undoes_as_one_step() {
    one_step(app_with_parts(), "renaming a cell", |app| {
        app.state
            .rename_cell("parts", "leaf", "twig")
            .expect("the cell is renamed");
    });
}

#[test]
fn deleting_a_cell_with_its_placements_undoes_as_one_step() {
    one_step(app_with_parts(), "deleting a cell", |app| {
        app.state.project.pending_delete_cell = Some(("parts".to_owned(), "leaf".to_owned()));
        app.state.project.library_deletion_review.resolution =
            Some(DeletionInstanceResolution::RemoveInstances);
        delete(app);
        assert!(
            app.state
                .model
                .library_manager
                .get_library("parts")
                .and_then(|library| library.get_cell("leaf"))
                .is_none(),
            "the cell is deleted"
        );
    });
}

#[test]
fn creating_a_view_undoes_as_one_step() {
    one_step(app_with_parts(), "creating a view", |app| {
        let project = &mut app.state.project;
        project.new_view_library = "parts".to_owned();
        project.new_view_cell = "spare".to_owned();
        project.new_view_name = "alternate".to_owned();
        project.new_view_type = ViewType::Schematic;
        app.state.project.new_view_library_revision = app.state.model.library_manager.revision();
        assert!(with_cx(app, create_new_view), "the view is created");
        app.after_contribution();
    });
}

#[test]
fn renaming_a_view_undoes_as_one_step() {
    one_step(app_with_parts(), "renaming a view", |app| {
        app.state
            .rename_view("parts", "amp", "model", "behaviour")
            .expect("the view is renamed");
    });
}

#[test]
fn copying_a_view_undoes_as_one_step() {
    one_step(app_with_parts(), "copying a view", |app| {
        let (outcome, _) = app.state.model.copy_view(
            &CellViewRef::new("parts", "amp", "schematic"),
            &CellViewRef::new("scratch", "amp", "schematic"),
        );
        outcome.expect("the view is copied into a new cell");
    });
}

#[test]
fn deleting_a_view_undoes_as_one_step() {
    one_step(app_with_parts(), "deleting a view", |app| {
        app.state.project.pending_delete_view =
            Some(("parts".to_owned(), "amp".to_owned(), "model".to_owned()));
        delete(app);
        assert!(
            app.state
                .model
                .library_manager
                .get_library("parts")
                .and_then(|library| library.get_cell("amp"))
                .and_then(|cell| cell.get_view("model"))
                .is_none(),
            "the view is deleted"
        );
    });
}

/// Twelve cells chosen together are deleted by one review, and one step of
/// Undo puts every one of them back.
#[test]
fn deleting_twelve_cells_at_once_undoes_as_one_step() {
    let mut app = app_with_parts();
    let mut bulk = Library::new("bulk");
    let names = (1..=12).map(|n| format!("cell{n:02}")).collect::<Vec<_>>();
    for name in &names {
        let mut cell = Cell::new(name.as_str());
        cell.add_view(View::new("schematic", ViewType::Schematic));
        bulk.add_cell(cell);
    }
    app.state.model.library_manager.add_library(bulk);
    let targets = names
        .iter()
        .map(|cell| LibraryDeletionTarget::Cell {
            library: "bulk".to_owned(),
            cell: cell.clone(),
        })
        .collect::<Vec<_>>();
    one_step(app, "deleting twelve cells", |app| {
        let state = &mut app.state;
        state
            .project
            .open_library_deletions_review(&state.model, targets)
            .expect("one review opens on all twelve");
        assert_eq!(state.project.library_deletion_review.targets().len(), 12);
        state
            .project
            .confirm_library_deletion_review(
                &state.model,
                DeletionInstanceResolution::KeepUnresolved,
            )
            .expect("the review confirms");
        delete(app);
        assert_eq!(
            app.state
                .model
                .library_manager
                .get_library("bulk")
                .map(|library| library.cell_count()),
            Some(0),
            "every cell is deleted"
        );
    });
}

/// A step that was edited past refuses with its reason and changes nothing,
/// rather than putting back a catalog over the edit.
#[test]
fn an_operation_edited_since_refuses_to_undo() {
    let mut app = app_with_parts();
    app.state
        .rename_cell("parts", "spare", "extra")
        .expect("the cell is renamed");
    app.state
        .rename_cell("parts", "extra", "again")
        .expect("the renamed cell is renamed again");
    let edited = app
        .state
        .model
        .library_manager
        .get_library_mut("parts")
        .expect("the parts library");
    edited
        .get_cell_mut("again")
        .expect("the renamed cell")
        .add_view(View::new("notes", ViewType::Schematic));
    let standing = Standing::of(&app);

    let refusal = app
        .state
        .undo_project_design()
        .expect_err("the step's cell was edited since");

    assert!(
        refusal.contains("rename cell parts/extra to parts/again"),
        "{refusal}"
    );
    assert!(refusal.contains("edited since"), "{refusal}");
    assert!(Standing::of(&app).differences(&standing).is_empty());
}

/// Put `text` in the Verilog-A source the cell `parts/<cell>` owns.
fn write_source(app: &mut RSpiceApp, cell: &str, text: &str) {
    let sources = &mut app.state.model.workspace.content.project_sources;
    let (id, file) = sources
        .iter_bundles()
        .find(|bundle| {
            matches!(
                bundle.owner(),
                rspice_app_state::state::ProjectSourceOwner::CellView { reference }
                    if reference.cell == cell
            )
        })
        .map(|bundle| (bundle.id(), bundle.root().file_name().to_owned()))
        .expect("the cell owns a source");
    sources
        .replace_bundle_file_content(id, &file, text.to_owned())
        .expect("the source takes the text");
}

/// What the Verilog-A source of the cell `parts/<cell>` reads, or `None`
/// where the cell owns none.
fn source_text(app: &RSpiceApp, cell: &str) -> Option<String> {
    app.state
        .model
        .workspace
        .content
        .project_sources
        .iter_bundles()
        .find(|bundle| {
            matches!(
                bundle.owner(),
                rspice_app_state::state::ProjectSourceOwner::CellView { reference }
                    if reference.cell == cell
            )
        })
        .map(|bundle| bundle.root().content().to_owned())
}

/// Deleting a cell takes its Verilog-A source with it. An edit of another
/// cell's source since is no change of what the deletion took, so Undo puts
/// the cell and its source back and keeps the edit.
#[test]
fn deleting_a_verilog_a_cell_undoes_after_another_source_was_edited() {
    let mut app = app_with_parts();
    let mut filter = Cell::new("filter");
    filter.add_view(View::new("model", ViewType::VerilogA));
    app.state
        .model
        .library_manager
        .get_library_mut("parts")
        .expect("the parts library")
        .add_cell(filter);
    let bundle = rspice_app_state::state::ProjectSourceBundle::try_new(
        rspice_app_state::state::ProjectSourceOwner::cell_view(CellViewRef::new(
            "parts", "filter", "model",
        )),
        "filter.va".to_owned(),
        "module filter(p, n); inout p, n; endmodule".to_owned(),
        std::iter::empty(),
        std::iter::empty(),
    )
    .expect("a valid source bundle");
    app.state
        .model
        .workspace
        .content
        .project_sources
        .insert_bundle(bundle)
        .expect("a unique source owner");
    let taken = source_text(&app, "filter").expect("the deleted cell's source");
    app.state.project.pending_delete_cell = Some(("parts".to_owned(), "filter".to_owned()));
    delete(&mut app);
    assert_eq!(source_text(&app, "filter"), None);

    let edit = "module model(a, b); inout a, b; endmodule";
    write_source(&mut app, "amp", edit);
    app.state
        .undo_project_design()
        .expect("the deletion undoes")
        .expect("the deletion is one step");

    assert_eq!(source_text(&app, "filter"), Some(taken));
    assert_eq!(source_text(&app, "amp").as_deref(), Some(edit));
}

/// Renaming a cell moves its source. Undo would put the source back as it
/// was, so it refuses once the source was edited, and keeps the edit.
#[test]
fn renaming_a_cell_whose_source_was_edited_since_refuses_to_undo() {
    let mut app = app_with_parts();
    app.state
        .rename_cell("parts", "amp", "gain")
        .expect("the cell is renamed");
    let edit = "module gain(a, b); inout a, b; endmodule";
    write_source(&mut app, "gain", edit);
    let standing = Standing::of(&app);

    let refusal = app
        .state
        .undo_project_design()
        .expect_err("the moved source was edited since");

    assert!(refusal.contains("edited since"), "{refusal}");
    assert!(Standing::of(&app).differences(&standing).is_empty());
    assert_eq!(source_text(&app, "gain").as_deref(), Some(edit));
}

/// Undoing the rename of a library of 5,000 cells takes all 5,000 out of the
/// project in one step, and revalidates each drawing against the catalog
/// once rather than once for every cell that went.
#[test]
fn undoing_a_five_thousand_cell_library_rename_revalidates_each_drawing_once() {
    let mut app = app_with_parts();
    let mut bulk = Library::new("bulk");
    for n in 0..5_000 {
        let mut cell = Cell::new(format!("cell{n:04}").as_str());
        cell.add_view(View::new("schematic", ViewType::Schematic));
        bulk.add_cell(cell);
    }
    app.state.model.library_manager.add_library(bulk);
    app.state
        .rename_library("bulk", "blocks")
        .expect("the library is renamed");
    let drawings = app.state.model.workspace.content.schematic_buffers.len() + 1;

    rspice_design::schematic::owned::reset_binding_revalidation_count();
    app.execute_command_key(ids::UNDO);
    let revalidations = rspice_design::schematic::owned::binding_revalidation_count();

    let library_manager = &app.state.model.library_manager;
    assert!(library_manager.get_library("blocks").is_none());
    assert_eq!(
        library_manager
            .get_library("bulk")
            .map(|library| library.cell_count()),
        Some(5_000),
        "Undo puts the library back under its name"
    );
    assert_eq!(
        revalidations, drawings as u64,
        "each of the {drawings} drawings is revalidated once"
    );
}

/// A library operation takes whole, for its step, only the drawings it can
/// change: those of the cells it names and those placing one of them. The
/// rest it holds by name, and its Undo still puts back exactly what stood.
#[test]
fn a_library_operation_takes_only_the_drawings_it_can_change() {
    use rspice_app_state::workbench::app_state::design_history::DRAWINGS_TAKEN;
    let taken = |app: &mut RSpiceApp, operation: fn(&mut RSpiceApp)| {
        DRAWINGS_TAKEN.with(|taken| taken.set(0));
        operation(app);
        DRAWINGS_TAKEN.with(std::cell::Cell::get)
    };
    let mut app = app_with_parts();
    let before = Standing::of(&app);

    let created = taken(&mut app, |app| {
        app.state
            .model
            .create_library("extra")
            .expect("the library is created");
    });
    let renamed_note = taken(&mut app, |app| {
        app.state
            .rename_cell("scratch", "note", "memo")
            .expect("the cell is renamed");
    });
    // The top places parts/amp, whose own drawing places parts/leaf; the
    // scratch library's drawing places nothing of parts.
    let renamed_parts = taken(&mut app, |app| {
        app.state
            .rename_library("parts", "blocks")
            .expect("the library is renamed");
    });
    assert_eq!(
        (created, renamed_note, renamed_parts),
        (0, 1, 4),
        "drawings taken by: creating a library, renaming a cell, renaming a library"
    );

    for _ in 0..3 {
        app.execute_command_key(ids::UNDO);
    }
    let found = Standing::of(&app).differences(&before);
    assert!(
        found.is_empty(),
        "three Undos left these unlike before: {found:#?}"
    );
}
