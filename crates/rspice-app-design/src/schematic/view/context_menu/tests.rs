//! What the schematic selection context menu promises, and to whom.
//!
//! The catalog, its availability predicates, the keyboard contract, and the
//! destination each row hands off to. Split from `context_menu.rs` because a
//! command contract and the evidence that it holds are separate concerns.

use super::*;
use crate::schematic::view::schematic_symbol_context;
use crate::workbench::design::test_host::{DesignTestHost, canvas_facts, canvas_parts};
use egui::{Context, Rect, pos2, vec2};

use crate::state::{
    Bus, BusDeclaration, BusSlice, BusTap, BusTapOrientation, Component, ComponentType, Junction,
    LibraryCellInstance, NetLabel, Wire,
};
use rspice_design::schematic::selection::Selection;

// The menu answers over the canvas's facts and acts over its parts. These
// lend both from a test's state under the menu's own names, and answer what
// the menu asked of another workspace as the shell does.

fn action_availability(action: ContextAction, state: &DesignTestHost) -> (bool, &'static str) {
    super::action_availability(action, &canvas_facts(state))
}

fn menu_entries(state: &DesignTestHost, target: ContextTarget) -> Vec<ContextEntry> {
    super::menu_entries(&canvas_facts(state), target)
}

fn menu_summary(state: &DesignTestHost, target: ContextTarget) -> Option<String> {
    super::menu_summary(&canvas_facts(state), target)
}

fn selection_summary(state: &DesignTestHost, target: ContextTarget) -> String {
    super::selection_summary(&canvas_facts(state), target)
}

fn select_pointer_target(
    state: &mut DesignTestHost,
    hit: PointerHit,
    hit_radius: i32,
    symbol_context: &SchematicSymbolContext,
    ctx: &Context,
    viewport: &Viewport,
    pointer_pos: egui::Pos2,
) -> ContextTarget {
    super::select_pointer_target(
        &mut canvas_parts(state),
        hit,
        hit_radius,
        symbol_context,
        ctx,
        viewport,
        pointer_pos,
    )
}

fn pointer_viewport() -> Viewport {
    Viewport {
        offset: egui::Pos2::ZERO,
        zoom: 1.0,
        bounds: Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 400.0)),
    }
}

fn labels_of(entries: &[ContextEntry]) -> Vec<&'static str> {
    entries
        .iter()
        .filter_map(|entry| match entry {
            ContextEntry::Command(command) => Some(command.label),
            ContextEntry::Separator => None,
        })
        .collect()
}

fn separators_in(entries: &[ContextEntry]) -> usize {
    entries
        .iter()
        .filter(|entry| matches!(entry, ContextEntry::Separator))
        .count()
}

/// One placed sine source, selected, in a project whose library holds
/// `sensor_drive`, following it or not.
fn state_with_selected_source(follows: bool) -> DesignTestHost {
    use crate::state::stimulus_library::definition::StimulusDefinition;

    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .clear();
    let mut definition = StimulusDefinition::new("sensor_drive", ComponentType::VoltageSourceSin)
        .expect("a definition");
    definition.value = "0".to_owned();
    definition.params = "va=1 freq=1k".to_owned();
    let mut source = Component::new(7, ComponentType::VoltageSourceSin, Point::origin());
    source.name = "V1".to_owned();
    if follows {
        definition.use_on(&mut source).expect("use");
    }
    state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(definition)
        .expect("insert");
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(source);
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(7);
    state
}

/// One Verilog-A instance of `behavioral/gain/veriloga`, whose view owns its
/// module's source, selected.
fn state_with_selected_veriloga_instance() -> (DesignTestHost, u64, crate::state::CellViewRef) {
    let mut state = DesignTestHost::default();
    let (id, reference) = select_a_veriloga_instance(&mut state);
    (state, id, reference)
}

/// Place one Verilog-A instance of `behavioral/gain/veriloga` on `state`'s
/// otherwise empty schematic and select it.
pub(crate) fn select_a_veriloga_instance(
    state: &mut DesignTestHost,
) -> (u64, crate::state::CellViewRef) {
    use crate::state::{
        Cell, CellViewRef, Library, PortDirection, PortSpec, ProjectSourceBundle,
        ProjectSourceOwner, View, ViewType,
    };

    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .clear();
    let reference = CellViewRef::new("behavioral", "gain", "veriloga");
    let mut view = View::new("veriloga", ViewType::VerilogA);
    view.metadata
        .insert("veriloga.module".to_owned(), "gain".to_owned());
    view.metadata
        .insert("veriloga.ports".to_owned(), r#"["p","n"]"#.to_owned());
    let mut cell = Cell::new("gain");
    cell.add_view(view);
    let mut library = Library::new("behavioral");
    library.add_cell(cell);
    state.model.library_manager.add_library(library);
    state
        .model
        .workspace
        .content
        .project_sources
        .insert_bundle(
            ProjectSourceBundle::try_new(
                ProjectSourceOwner::cell_view(reference.clone()),
                "gain.va",
                "module gain(p, n);\n  inout p, n;\n  electrical p, n;\nendmodule\n",
                [],
                [],
            )
            .expect("a cell-view bundle"),
        )
        .expect("one bundle per cell view");
    let mut binding = LibraryCellInstance::new("behavioral", "gain", "veriloga");
    binding.bind_interface(&[
        PortSpec {
            name: "p".to_owned(),
            direction: PortDirection::InOut,
        },
        PortSpec {
            name: "n".to_owned(),
            direction: PortDirection::InOut,
        },
    ]);
    let id = state
        .model
        .schematic
        .add_library_cell_component(Point::new(100, 0), binding);
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(id);
    (id, reference)
}

fn catalog_of(entries: &[ContextEntry]) -> Vec<(&'static str, Option<CommandKey>)> {
    entries
        .iter()
        .filter_map(|entry| match entry {
            ContextEntry::Command(command) => Some((command.label, command.shortcut_command)),
            ContextEntry::Separator => None,
        })
        .collect()
}

/// Each target's menu, row for row and rule for rule. The empty canvas offers
/// what can be started on a sheet and the sheet's own verbs; an instance its
/// edits, the clipboard, its master's rows and its signal, with a Verilog-A
/// instance's "Open Verilog-A view" in place of Descend; a wire none of the
/// master rows, which could never apply to it. A part's menu, with every row
/// it can take, is 22 rows and 3 rules under its 47 px header, 595 px: whole
/// in a window 607 px tall, it scrolls 7 px at the 600 px minimum. A selected
/// Verilog-A instance, with no number to sweep, has no Sweep value.
#[test]
fn each_target_gets_the_catalog_its_kind_calls_for() {
    let head = [
        ("Properties…", Some(DesignCommand::ObjectProperties.key())),
        (
            "Rotate clockwise",
            Some(DesignCommand::RotateSelection.key()),
        ),
        (
            "Mirror about vertical axis",
            Some(DesignCommand::MirrorSelectionHorizontal.key()),
        ),
        (
            "Mirror about horizontal axis",
            Some(DesignCommand::MirrorSelectionVertical.key()),
        ),
        // G-12: the Arrange page, which a phone reaches only from here.
        ("Arrange", None),
        ("Exclude from simulation", None),
        ("Cut", Some(ids::CUT)),
        ("Copy", Some(ids::COPY)),
        ("Duplicate", Some(ids::DUPLICATE)),
        ("Delete", Some(ids::DELETE)),
        // A page of the ways the part can be matched.
        ("Select same", None),
    ];
    let tail = [
        (
            "Create hierarchy…",
            Some(DesignCommand::CreateHierarchy.key()),
        ),
        ("Show in netlist", Some(ids::SHOW_IN_NETLIST)),
        ("Probe", Some(DesignCommand::PlaceProbe.key())),
        ("Operating-point table", Some(ids::RESULT_OPERATING_POINT)),
    ];
    let menu = |slot: &[(&'static str, Option<CommandKey>)]| {
        head.iter()
            .chain(slot)
            .chain(tail.iter())
            .copied()
            .collect::<Vec<_>>()
    };
    let master_rows = [
        (
            "Edit symbol in place",
            Some(DesignCommand::EditSymbolInPlace.key()),
        ),
        (
            "Update instance interface",
            Some(DesignCommand::UpdateInstanceInterface.key()),
        ),
        (
            "Replace instance…",
            Some(DesignCommand::ReplaceInstance.key()),
        ),
    ];
    let descend = ("Descend", Some(DesignCommand::DescendHierarchyDirect.key()));
    let open_veriloga = (
        "Open Verilog-A view",
        Some(DesignCommand::DescendHierarchyDirect.key()),
    );

    // The bare canvas offers what can be started on a sheet and none of the
    // selection's verbs; the zoom box is here alone because a finger has no Z.
    let state = DesignTestHost::default();
    let canvas = menu_entries(&state, ContextTarget::Canvas);
    assert_eq!(
        catalog_of(&canvas),
        vec![
            ("Place instance…", Some(DesignCommand::PlaceInstance.key())),
            ("Draw wire", Some(DesignCommand::PlaceWire.key())),
            ("Place net label", Some(DesignCommand::PlaceLabel.key())),
            ("Place text or note…", Some(DesignCommand::PlaceText.key())),
            ("Paste here", Some(ids::PASTE)),
            ("New Verilog-A device…", Some(ids::NEW_VERILOGA_DEVICE)),
            (
                "Create symbol from schematic",
                Some(ids::CREATE_SYMBOL_FROM_SCHEMATIC)
            ),
            ("Sheet properties", Some(ids::SHEET_PROPERTIES)),
            (
                "Fit content",
                Some(DesignCommand::FitSchematicContent.key())
            ),
            ("Zoom box", Some(ids::ZOOM_BOX)),
            ("Operating-point table", Some(ids::RESULT_OPERATING_POINT)),
        ],
    );
    assert_eq!((catalog_of(&canvas).len(), separators_in(&canvas)), (11, 4));

    // A schematic instance: its edits, its master's rows, Descend first.
    let mut resistor = DesignTestHost::default();
    resistor
        .model
        .schematic
        .document_mut_for_test()
        .components
        .clear();
    let id = resistor
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(40, 0));
    let entries = menu_entries(&resistor, ContextTarget::Component(id));
    assert_eq!(
        catalog_of(&entries),
        menu(&[descend, master_rows[0], master_rows[1], master_rows[2]]),
    );
    assert_eq!(
        (catalog_of(&entries).len(), separators_in(&entries)),
        (19, 3)
    );

    // A wire: what a wire takes, and no master row.
    resistor
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::new(17, vec![Point::new(0, 10), Point::new(20, 10)]));
    assert_eq!(
        catalog_of(&menu_entries(&resistor, ContextTarget::Wire(17))),
        vec![
            ("Draw wire from here", None),
            ("Name this net…", None),
            ("Cut", Some(ids::CUT)),
            ("Copy", Some(ids::COPY)),
            ("Duplicate", Some(ids::DUPLICATE)),
            ("Delete", Some(ids::DELETE)),
            (
                "Select same net",
                Some(DesignCommand::SelectSame(SameCriterion::Net).key())
            ),
            ("Highlight net", Some(DesignCommand::HighlightNet.key())),
            ("Probe", Some(DesignCommand::PlaceProbe.key())),
        ],
    );

    // A Verilog-A instance: its Descend row opens the module's view.
    let (veriloga, id, _) = state_with_selected_veriloga_instance();
    let entries = menu_entries(&veriloga, ContextTarget::Component(id));
    assert_eq!(
        catalog_of(&entries),
        menu(&[
            open_veriloga,
            master_rows[0],
            master_rows[1],
            master_rows[2]
        ])
    );
    assert_eq!(
        (catalog_of(&entries).len(), separators_in(&entries)),
        (19, 3)
    );
}

/// A right-click on empty sheet lets go of the selection, so the menu it
/// opens is the sheet's and no row acts on a part across the sheet.
#[test]
fn a_right_click_on_empty_sheet_lets_go_of_the_selection() {
    let mut state = state_with_selected_source(false);
    assert!(labels_of(&menu_entries(&state, ContextTarget::Canvas)).contains(&"Cut"));

    let target = super::select_context_target(&mut canvas_parts(&mut state), None);

    assert_eq!(target, ContextTarget::Canvas);
    assert!(state.model.schematic.session.editor.selection.is_empty());
    let labels = labels_of(&menu_entries(&state, target));
    assert!(labels.contains(&"Draw wire"));
    assert!(!labels.contains(&"Cut"));
    assert!(!labels.contains(&"Rotate clockwise"));
}

/// Each annotation's menu holds what applies to it: its form where it has
/// one, the turns where it turns, and the clipboard. None offers the empty
/// canvas's placement rows, and none a master's.
#[test]
fn an_annotation_menu_holds_only_what_applies_to_it() {
    use crate::state::{DesignNote, DesignNoteKind, SchematicProbe};

    let mut state = DesignTestHost::default();
    let document = state.model.schematic.document_mut_for_test();
    document.components.clear();
    document
        .net_labels
        .push(NetLabel::new(73, Point::new(40, 40), "out"));
    document.junctions.push(Junction::new(81, Point::new(0, 0)));
    document.probes.push(
        SchematicProbe::new(77, Point::new(10, 20), "V(OUT)", Some("V(OUT)".to_owned())).unwrap(),
    );
    document.design_notes.push(
        DesignNote::new(
            74,
            Point::new(80, 80),
            DesignNoteKind::PlainText,
            "Bias path",
        )
        .unwrap(),
    );
    let clipboard = ["Cut", "Copy", "Duplicate", "Delete"];
    let turns = [
        "Rotate clockwise",
        "Mirror about vertical axis",
        "Mirror about horizontal axis",
        "Arrange",
    ];
    let menu = |state: &mut DesignTestHost, select: &dyn Fn(&mut Selection)| {
        let selection = &mut state.model.schematic.session.editor.selection;
        selection.clear();
        select(selection);
        labels_of(&menu_entries(state, ContextTarget::Canvas))
    };

    let label = menu(&mut state, &|selection| selection.select_only_net_label(73));
    let expected: Vec<&str> = ["Properties…"]
        .into_iter()
        .chain(turns)
        .chain(clipboard)
        .collect();
    assert_eq!(label[..label.len() - 2], expected);
    assert_eq!(label[label.len() - 2..], ["Select same", "Highlight net"]);

    let note = menu(&mut state, &|selection| {
        selection.select_only_design_note(74)
    });
    assert_eq!(note[..note.len() - 1], expected);
    assert_eq!(note.last(), Some(&"Select same kind"));

    // A probe opens in the Inspector as Q does, so its menu offers its form.
    let probe = menu(&mut state, &|selection| selection.select_only_probe(77));
    assert_eq!(
        probe,
        ["Properties…"]
            .into_iter()
            .chain(clipboard)
            .collect::<Vec<_>>()
    );
    assert!(action_availability(ContextAction::Properties, &state).0);

    // A junction alone has nowhere to be duplicated to.
    let junction = menu(&mut state, &|selection| {
        selection.select_only_junction(Point::new(0, 0))
    });
    assert_eq!(
        junction,
        vec![
            "Draw wire from here",
            "Name this net…",
            "Cut",
            "Copy",
            "Delete"
        ]
    );

    for labels in [label, note, probe, junction] {
        for absent in ["Place instance…", "Draw wire", "Zoom box", "Descend"] {
            assert!(!labels.contains(&absent), "{absent} in {labels:?}");
        }
    }
}

/// Select same stands where its object can be matched: a page of the rows a
/// part has (its cell, its value, its model where it names one) and a
/// label's name, each with Find same in design; a wire's net and a note's
/// kind as one row in the menu itself. With several parts selected, the
/// page is the clicked part's.
#[test]
fn select_same_offers_the_rows_its_object_has() {
    use crate::state::{DesignNote, DesignNoteKind};

    let mut state = DesignTestHost::default();
    let document = state.model.schematic.document_mut_for_test();
    document.components = vec![
        Component::new(1, ComponentType::Resistor, Point::new(0, 0)).with_name_value("R1", "1k"),
        Component::new(2, ComponentType::NpnBjt, Point::new(200, 0))
            .with_name_value("Q1", "2N2222"),
    ];
    document
        .net_labels
        .push(NetLabel::new(73, Point::new(40, 40), "OUT"));
    document
        .design_notes
        .push(DesignNote::new(74, Point::new(80, 80), DesignNoteKind::PlainText, "Bias").unwrap());
    let page = |state: &DesignTestHost, target| {
        labels_of(&super::select_same_entries(&canvas_facts(state), target))
    };
    fn selection(state: &mut DesignTestHost) -> &mut Selection {
        &mut state.model.schematic.session.editor.selection
    }

    selection(&mut state).select_only_component(1);
    assert_eq!(
        page(&state, ContextTarget::Component(1)),
        [
            "Select same cell",
            "Select same value",
            "Find same in design"
        ]
    );
    selection(&mut state).select_component(2);
    assert!(labels_of(&menu_entries(&state, ContextTarget::Component(2))).contains(&"Select same"));
    assert_eq!(
        page(&state, ContextTarget::Component(2)),
        [
            "Select same cell",
            "Select same value",
            "Select same model",
            "Find same in design"
        ]
    );
    // A box of several objects opened on none of them has no one to match.
    assert!(page(&state, ContextTarget::Canvas).is_empty());
    assert!(!labels_of(&menu_entries(&state, ContextTarget::Canvas)).contains(&"Select same"));

    selection(&mut state).select_only_net_label(73);
    assert_eq!(
        page(&state, ContextTarget::Canvas),
        ["Select same name", "Find same in design"]
    );
    selection(&mut state).select_only_design_note(74);
    assert!(page(&state, ContextTarget::Canvas).is_empty());
}

/// A part's menu with every row it can take: its standard value to snap, its
/// moved name to put back and its value to sweep. It stands whole in a window
/// 607 px tall.
#[test]
fn a_parts_fullest_menu_fits_without_scrolling() {
    use rspice_design::schematic::label_layout::TextEdge;
    use rspice_design::schematic::label_position::LabelPosition;

    let mut state = DesignTestHost::default();
    let mut moved =
        Component::new(1, ComponentType::Resistor, Point::new(0, 0)).with_name_value("R1", "1k");
    moved.name_label_pos = LabelPosition::Placed {
        offset: Point::new(60, -40),
        horizontal: TextEdge::Start,
        vertical: TextEdge::End,
        upward: false,
        size_percent: 100,
    };
    state.model.schematic.document_mut_for_test().components = vec![moved];
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(1);
    let entries = menu_entries(&state, ContextTarget::Component(1));
    let labels = labels_of(&entries);
    assert!(labels.contains(&"Snap to standard value"));
    assert!(labels.contains(&"Reset label position"));
    assert_eq!(labels.last(), Some(&"Sweep value\u{2026}"));
    // The header, 22 rows of 24 px and 3 rules of 6 px in a 2 px border: 595 px.
    assert_eq!((labels.len(), separators_in(&entries)), (22, 3));
}

/// A placed source's menu states the stimulus verbs what it follows calls
/// for, in a group of their own, in place of the three rows about a cell
/// instance's master.
#[test]
fn a_placed_source_gets_the_stimulus_verbs_what_it_follows_calls_for() {
    let group = |state: &DesignTestHost| -> Vec<&'static str> {
        labels_of(&menu_entries(state, ContextTarget::Component(7)))
            .into_iter()
            .filter(|label| {
                label.contains("timulus") || label.contains("library") || label.contains("copy")
            })
            .collect()
    };

    // A local source: use one, or save this one as one.
    let local = state_with_selected_source(false);
    assert_eq!(group(&local), vec!["Use stimulus…", "Save as stimulus…"]);
    // A follower: its stimulus can also be opened, or its values made its own.
    let follower = state_with_selected_source(true);
    assert_eq!(
        group(&follower),
        vec![
            "Use stimulus…",
            "Open in Stimulus Library",
            "Make local copy",
            "Save as stimulus…",
        ]
    );

    for state in [&local, &follower] {
        // The source is the menu's subject whether it was right-clicked or
        // is what the canvas menu acts on.
        for target in [ContextTarget::Component(7), ContextTarget::Canvas] {
            let entries = menu_entries(state, target);
            assert!(labels_of(&entries).len() <= 20, "{target:?}");
            assert_eq!(separators_in(&entries), 4, "{target:?}");
        }
        let entries = menu_entries(state, ContextTarget::Component(7));
        let labels = labels_of(&entries);
        for master_row in [
            "Descend",
            "Open Verilog-A view",
            "New Verilog-A device…",
            "Update instance interface",
            "Replace instance…",
        ] {
            assert!(!labels.contains(&master_row), "{labels:?}");
        }
        assert_eq!(separators_in(&entries), 4);
        assert!(labels.len() <= 20);
        assert!(
            !matches!(entries.first(), Some(ContextEntry::Separator))
                && !matches!(entries.last(), Some(ContextEntry::Separator))
        );
    }
}

/// The verbs are the editor's: the same entry points, so the same outcomes.
#[test]
fn a_stimulus_verb_goes_where_component_properties_sends_it() {
    let mut follower = state_with_selected_source(true);
    assert!(action_availability(ContextAction::MakeLocalCopy, &follower).0);
    stimulus::execute(
        ContextAction::MakeLocalCopy,
        &mut canvas_parts(&mut follower),
    );
    let source = &follower.model.schematic.document().components[0];
    assert_eq!(source.follows, None);
    assert!(source.params.contains("freq=1k"), "{}", source.params);

    let mut local = state_with_selected_source(false);
    stimulus::execute(ContextAction::SaveStimulus, &mut canvas_parts(&mut local));
    assert!(local.design.stimulus_link.open);

    let mut follower = state_with_selected_source(true);
    stimulus::execute(
        ContextAction::OpenStimulusDefinition,
        &mut canvas_parts(&mut follower),
    );
    assert_eq!(
        follower.design.selected_stimulus_definition.as_deref(),
        Some("sensor_drive")
    );

    // With nothing in the library there is nothing to use, and the row says
    // what to do about it rather than opening a dialog that refuses.
    let mut empty = state_with_selected_source(false);
    empty.model.workspace.content.stimulus_library = crate::state::StimulusLibrary::default();
    let (enabled, reason) = action_availability(ContextAction::UseStimulus, &empty);
    assert!(!enabled);
    assert!(
        reason.contains("no voltage stimulus yet; save a voltage source as one"),
        "{reason}"
    );
}

/// Five sources selected together: the menu offers the stimulus group on
/// all of them (Save as stimulus makes one stimulus from one source, so it is
/// left out), and using a stimulus on them is one step that one undo takes
/// back whole.
#[test]
fn using_a_stimulus_on_five_selected_sources_is_one_undo_step() {
    let mut state = state_with_selected_source(false);
    state.model.schematic.init_undo_history();
    let template = state.model.schematic.document().components[0].clone();
    for index in 1..5_u64 {
        let mut source = template.clone();
        source.id = 7 + index;
        source.name = format!("V{}", index + 1);
        source.pos = Point::new(0, 80 * index as i32);
        source.params = format!("va={index} freq=2k rs=1");
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(source);
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(7 + index);
    }
    let before = state.model.schematic.document().components.clone();
    let labels: Vec<_> = labels_of(&menu_entries(&state, ContextTarget::Component(7)))
        .into_iter()
        .filter(|label| label.contains("timulus") || label.contains("library"))
        .collect();
    assert_eq!(labels, ["Use stimulus…"]);
    assert!(action_availability(ContextAction::UseStimulus, &state).0);

    stimulus::execute(ContextAction::UseStimulus, &mut canvas_parts(&mut state));
    let link = state.design.stimulus_link.clone();
    assert!(link.open, "the Use dialog opens over the whole selection");
    let held = state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name("sensor_drive")
        .cloned()
        .expect("held");
    assert_eq!(link.sources(), [7, 8, 9, 10, 11]);
    let line = crate::workbench::app::dialogs::stimulus_link::commit_use(
        &mut state.model,
        &link.sources(),
        &held,
    )
    .expect("the use commits");
    assert_eq!(line, "V1, V2, V3, V4 and V5 follow sensor_drive.");
    let after = &state.model.schematic.document().components;
    assert!(
        after.iter().all(|source| source.follows == Some(held.id())),
        "{after:?}"
    );
    assert!(
        after[1..].iter().all(|source| source.params == "rs=1"),
        "each keeps only its own fields: {after:?}"
    );

    assert!(state.model.schematic.undo());
    assert_eq!(
        state.model.schematic.document().components,
        before,
        "one undo takes back the use on all five"
    );
}

#[test]
fn a_bare_canvas_menu_offers_paste_from_the_system_or_schematic_clipboard() {
    let mut state = state_with_selected_source(false);
    assert!(
        menu_summary(&state, ContextTarget::Canvas).is_some(),
        "a menu on a selection keeps its header"
    );

    state.model.schematic.session.editor.selection = Default::default();
    assert_eq!(menu_summary(&state, ContextTarget::Canvas), None);
    // The system clipboard is read only once the user asks to paste.
    assert!(labels_of(&menu_entries(&state, ContextTarget::Canvas)).contains(&"Paste here"));

    state
        .design
        .schematic_clipboard
        .components
        .push(Component::new(1, ComponentType::Resistor, Point::origin()));
    assert!(labels_of(&menu_entries(&state, ContextTarget::Canvas)).contains(&"Paste here"));
}

#[test]
fn header_summary_uses_the_selected_instance_identity_and_master() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .clear();
    let mut component =
        Component::new(7, ComponentType::CellInstance, Point::origin()).with_library_cell(
            LibraryCellInstance::new("vendor_analog", "OPA189_A", "schematic"),
        );
    component.name = "U1".to_owned();
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(component);
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(7);

    let summary = selection_summary(&state, ContextTarget::Canvas);

    assert!(summary.starts_with("U1 · OPA189_A · /"));
}

#[test]
fn actions_are_truthfully_disabled_without_a_compatible_selection() {
    let mut state = DesignTestHost::default();
    assert!(!action_availability(ContextAction::Properties, &state).0);
    assert!(!action_availability(ContextAction::Rotate, &state).0);
    assert!(!action_availability(ContextAction::Copy, &state).0);
    assert!(!action_availability(ContextAction::Delete, &state).0);
    assert!(action_availability(ContextAction::Probe, &state).0);
    assert!(!action_availability(ContextAction::OperatingPoint, &state).0);

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_wire_segment(17, 0);
    assert!(!action_availability(ContextAction::Copy, &state).0);
    assert!(!action_availability(ContextAction::Duplicate, &state).0);
    assert!(!action_availability(ContextAction::Delete, &state).0);

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(999);
    assert!(!action_availability(ContextAction::Copy, &state).0);
    // A probe plots what a run holds, so a read-only view still offers it.
    state.model.schematic.session.read_only = true;
    assert!(action_availability(ContextAction::Probe, &state).0);

    let mut junction_state = DesignTestHost::default();
    let point = Point::new(4, 4);
    junction_state
        .model
        .schematic
        .document_mut_for_test()
        .junctions
        .push(Junction::new(81, point));
    junction_state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_junction(point);
    assert!(action_availability(ContextAction::Delete, &junction_state).0);
    assert!(action_availability(ContextAction::Copy, &junction_state).0);
    assert!(!action_availability(ContextAction::Duplicate, &junction_state).0);
}

/// On a read-only view, the rows that would change it say that the view is
/// read-only. They said the part was not selected while it was, and that
/// nothing had been copied while the clipboard was full.
#[test]
fn a_read_only_view_is_why_its_edit_rows_are_off() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .clear();
    let id = state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(40, 0));
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(id);
    assert!(copy_active_schematic_selection(
        &mut state.design.schematic_clipboard,
        &state.model
    ));
    state.model.schematic.session.read_only = true;
    for action in [
        ContextAction::Rotate,
        ContextAction::Mirror,
        ContextAction::Arrange,
        ContextAction::Cut,
        ContextAction::Paste,
        ContextAction::Duplicate,
        ContextAction::Delete,
        ContextAction::PlaceWire,
    ] {
        assert_eq!(
            action_availability(action, &state),
            (false, READ_ONLY_VIEW),
            "{action:?}"
        );
    }
    assert!(
        action_availability(ContextAction::Copy, &state).0,
        "copying leaves the view as it was"
    );

    // Delete names every kind it takes, documentation shapes too.
    state.model.schematic.session.read_only = false;
    state.model.schematic.session.editor.selection.clear();
    assert!(
        action_availability(ContextAction::Delete, &state)
            .1
            .ends_with("design note, or documentation shape")
    );
}

#[test]
fn properties_context_action_is_available_for_one_live_bus_or_tap() {
    let mut state = DesignTestHost::default();
    let bus = Bus::segment(
        31,
        Point::new(0, 0),
        Point::new(20, 0),
        Some(BusDeclaration::parse("DATA[7:0]").unwrap()),
    )
    .unwrap();
    let tap = BusTap::new(
        32,
        &bus,
        Point::new(5, 0),
        Point::new(5, 5),
        BusSlice::parse("DATA[3]").unwrap(),
        BusTapOrientation::Down,
    )
    .unwrap();
    state
        .model
        .schematic
        .document_mut_for_test()
        .buses
        .push(bus);
    state
        .model
        .schematic
        .document_mut_for_test()
        .bus_taps
        .push(tap);

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_bus(31);
    assert!(action_availability(ContextAction::Properties, &state).0);
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_bus_tap(32);
    assert!(action_availability(ContextAction::Properties, &state).0);

    state.model.schematic.session.read_only = true;
    assert!(!action_availability(ContextAction::Properties, &state).0);
}

#[test]
fn pointer_target_prefers_a_junction_over_its_underlying_wire() {
    let mut state = DesignTestHost::default();
    let point = Point::new(10, 10);
    state.model.schematic.document_mut_for_test().wires =
        vec![Wire::new(17, vec![Point::new(0, 10), Point::new(20, 10)])];
    state.model.schematic.document_mut_for_test().junctions = vec![Junction::new(18, point)];
    let symbol_context = schematic_symbol_context(&state);
    let ctx = Context::default();
    let viewport = pointer_viewport();

    let target = select_pointer_target(
        &mut state,
        PointerHit::new(point, point),
        1,
        &symbol_context,
        &ctx,
        &viewport,
        pos2(point.x as f32, point.y as f32),
    );

    assert!(matches!(target, ContextTarget::Canvas));
    assert_eq!(
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .single_junction(),
        Some(point)
    );
    assert!(
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .wires
            .is_empty()
    );
}

#[test]
fn duplicate_and_delete_rows_run_the_real_undoable_commands() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .clear();
    state.model.schematic.document_mut_for_test().wires.clear();
    let mut component = Component::new(41, ComponentType::Resistor, Point::new(20, 30));
    component.name = "R1".to_owned();
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(component);
    state.sync_active_schematic_to_workspace();
    state.model.schematic.init_undo_history();
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(41);

    duplicate_schematic_selection_at(
        state.design.floating_copy_parts(),
        &mut state.model,
        &mut state.workbench,
        Point::new(22, 32),
    );
    assert!(crate::workbench::app::place_floating_paste(
        &mut state.design.floating_paste,
        &mut state.model,
        &mut state.workbench
    ));
    assert_eq!(state.model.schematic.document().components.len(), 2);
    assert!(state.model.schematic.can_undo());
    assert!(state.model.schematic.undo());
    assert_eq!(state.model.schematic.document().components.len(), 1);

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(41);
    delete_schematic_selection(&mut state.model, &mut state.workbench);
    assert!(state.model.schematic.document().components.is_empty());
    assert!(state.model.schematic.undo());
    assert_eq!(state.model.schematic.document().components.len(), 1);

    let label = NetLabel::new(73, Point::new(40, 40), "sense_out");
    state
        .model
        .schematic
        .document_mut_for_test()
        .net_labels
        .push(label.clone());
    state.sync_active_schematic_to_workspace();
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_net_label(label.id);

    duplicate_schematic_selection_at(
        state.design.floating_copy_parts(),
        &mut state.model,
        &mut state.workbench,
        Point::new(42, 42),
    );
    assert!(crate::workbench::app::place_floating_paste(
        &mut state.design.floating_paste,
        &mut state.model,
        &mut state.workbench
    ));
    assert_eq!(state.model.schematic.document().net_labels.len(), 2);
    assert!(state.model.schematic.can_undo());
    assert!(state.model.schematic.undo());
    assert_eq!(
        state.model.schematic.document().net_labels,
        vec![label.clone()]
    );

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_net_label(label.id);
    delete_schematic_selection(&mut state.model, &mut state.workbench);
    assert!(state.model.schematic.document().net_labels.is_empty());
    assert!(state.model.schematic.undo());
    assert_eq!(state.model.schematic.document().net_labels, vec![label]);
}

/// A paste on Sheet 1 joins its wire to Sheet 1's wiring only. Sheet 2 has
/// a wire through the very point where the pasted wire ends: it keeps its
/// id and points and gets no dot, while Sheet 1's wire there is split and
/// dotted, and one undo takes the paste and its wiring back.
#[test]
fn a_paste_joins_wiring_on_its_own_sheet_only() {
    use crate::workbench::app::dialogs::selection::commands::paste_schematic_clipboard_at;
    use rspice_design::schematic::clipboard::ClipboardData;

    let mut state = DesignTestHost::default();
    crate::schematic::view::sheet_visibility::seed_two_sheets(&mut state.model, &[1], &[2]);
    let here = Wire::segment(1, Point::new(0, 100), Point::new(200, 100));
    let there = Wire::segment(2, Point::new(100, 0), Point::new(100, 200));
    state.model.schematic.document_mut_for_test().wires = vec![here.clone(), there.clone()];
    state.model.schematic.init_undo_history();
    let stub = Wire::segment(9, Point::new(0, 0), Point::new(0, 50));
    state.design.schematic_clipboard =
        ClipboardData::from_selection(Vec::new(), vec![stub], Vec::new());

    assert_eq!(
        paste_schematic_clipboard_at(
            state.design.floating_copy_parts(),
            &mut state.model,
            &mut state.workbench,
            Point::new(100, 50)
        ),
        Ok(true)
    );
    assert_eq!(
        state.model.schematic.document().wires,
        vec![here.clone(), there.clone()],
        "a floating paste changes nothing until it is placed"
    );
    assert!(crate::workbench::app::place_floating_paste(
        &mut state.design.floating_paste,
        &mut state.model,
        &mut state.workbench
    ));

    let document = state.model.schematic.document();
    assert_eq!(
        document.wires.iter().find(|wire| wire.id == 2),
        Some(&there),
        "Sheet 2's wire was touched"
    );
    let tee = Point::new(100, 100);
    let sheet_one_ends = document
        .wires
        .iter()
        .filter(|wire| wire.id != 2)
        .flat_map(|wire| [wire.points[0], *wire.points.last().expect("end")])
        .filter(|point| *point == tee)
        .count();
    assert_eq!(
        sheet_one_ends, 3,
        "Sheet 1's T was not split: {:?}",
        document.wires
    );
    assert_eq!(
        document
            .junctions
            .iter()
            .filter(|junction| junction.pos == tee)
            .count(),
        1
    );

    assert!(state.model.schematic.undo());
    assert_eq!(state.model.schematic.document().wires, vec![here, there]);
    assert!(state.model.schematic.document().junctions.is_empty());
}

/// Reset label position is a row only in the menu of a selection that holds
/// a part whose name or value was moved, and it raises the command the
/// Design menu runs.
#[test]
fn reset_label_position_is_offered_for_a_moved_name_and_raises_its_command() {
    use rspice_design::schematic::label_layout::TextEdge;
    use rspice_design::schematic::label_position::LabelPosition;

    let placed = LabelPosition::Placed {
        offset: Point::new(60, -40),
        horizontal: TextEdge::Start,
        vertical: TextEdge::End,
        upward: false,
        size_percent: 100,
    };
    let mut state = DesignTestHost::default();
    let mut moved =
        Component::new(1, ComponentType::Resistor, Point::new(0, 0)).with_name_value("R1", "1k");
    moved.name_label_pos = placed;
    moved.value_label_pos = placed;
    let unmoved =
        Component::new(2, ComponentType::Resistor, Point::new(200, 0)).with_name_value("R2", "2k");
    state.model.schematic.document_mut_for_test().components = vec![moved, unmoved];
    let reset = "Reset label position";

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(2);
    assert!(
        !labels_of(&menu_entries(&state, ContextTarget::Component(2))).contains(&reset),
        "a part whose texts stand where the layout puts them has no use for the row"
    );

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(1);
    assert!(labels_of(&menu_entries(&state, ContextTarget::Component(1))).contains(&reset));
    assert!(action_availability(ContextAction::ResetLabelPosition, &state).0);

    let symbol_context = schematic_symbol_context(&state);
    execute_context_action(
        ContextAction::ResetLabelPosition,
        &mut canvas_parts(&mut state),
        Point::new(0, 0),
        &symbol_context,
    );
    assert_eq!(
        state
            .workbench
            .outbox
            .take::<Execute>()
            .map(|Execute(command)| command),
        Some(DesignCommand::ResetLabelPosition.key())
    );
}

/// A right-click while a wire is being drawn offers the route's own rows,
/// Enter, Backspace and Escape as rows, and nothing about the selection.
/// Each does what its key does: Remove last point takes back the last
/// vertex, Finish lays the wire down, Cancel lets the route go and keeps
/// the tool.
#[test]
fn a_right_click_while_routing_finishes_shortens_or_cancels_the_route() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().wires.clear();
    let wires_before = state.model.schematic.document().wires.len();
    state.model.schematic.arm_tool(crate::state::Tool::Wire);
    state.model.schematic.start_wire(Point::new(0, 0));
    state.model.schematic.extend_wire(Point::new(100, 0));
    state.model.schematic.extend_wire(Point::new(100, 80));
    state.design.interaction.context_target = Some((ContextTarget::Canvas, (100, 80)));

    let entries = menu_entries(&state, ContextTarget::Canvas);
    assert_eq!(
        labels_of(&entries),
        vec!["Finish", "Remove last point", "Cancel"]
    );
    assert_eq!(
        menu_summary(&state, ContextTarget::Canvas).as_deref(),
        Some("Wire being drawn")
    );
    let symbol_context = schematic_symbol_context(&state);
    let run = |state: &mut DesignTestHost, action| {
        let binding = context_menu_binding(&canvas_facts(state)).expect("the menu is open");
        super::apply_context_request(
            &mut canvas_parts(state),
            ContextMenuRequest { binding, action },
            &symbol_context,
            &Context::default(),
        );
    };

    run(&mut state, ContextAction::RemoveRoutePoint);
    let drawing = &state.model.schematic.session.editor.wire_drawing;
    assert!(drawing.active);
    assert_eq!(drawing.points, vec![Point::new(0, 0), Point::new(100, 0)]);

    run(&mut state, ContextAction::FinishRoute);
    assert!(!state.model.schematic.session.editor.wire_drawing.active);
    assert_eq!(
        state.model.schematic.document().wires.len(),
        wires_before + 1,
        "the route was laid down"
    );

    state.model.schematic.start_wire(Point::new(0, 200));
    assert_eq!(
        action_availability(ContextAction::FinishRoute, &state),
        (false, "Click a second point to finish the route")
    );
    run(&mut state, ContextAction::CancelRoute);
    assert!(!state.model.schematic.session.editor.wire_drawing.active);
    assert_eq!(
        state.model.schematic.document().wires.len(),
        wires_before + 1
    );
    assert_eq!(
        state.model.schematic.session.editor.tool,
        crate::state::Tool::Wire,
        "Cancel lets the route go and keeps the tool, as Escape does"
    );
}

/// A right-click on a wire or a pin end, the places a wire or a label is
/// started from, offers both there: Draw wire from here starts the route at
/// the point of the wire nearest the click, or at the pin end, and Name this
/// net opens the label entry anchored there. Both were rows of the empty
/// canvas only, and only armed the tool.
#[test]
fn a_wire_or_a_pin_end_starts_a_wire_or_a_label_where_it_was_clicked() {
    let mut state = DesignTestHost::default();
    let document = state.model.schematic.document_mut_for_test();
    document.components.clear();
    document.wires.clear();
    document
        .wires
        .push(Wire::new(5, vec![Point::new(0, 0), Point::new(200, 0)]));
    let part = state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(400, 0));
    let symbol_context = schematic_symbol_context(&state);
    let run = |state: &mut DesignTestHost, action| {
        let binding = context_menu_binding(&canvas_facts(state)).expect("the menu is open");
        super::apply_context_request(
            &mut canvas_parts(state),
            ContextMenuRequest { binding, action },
            &symbol_context,
            &Context::default(),
        );
    };

    // The wire, right-clicked a little above it at x 100.
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_wire(5);
    state.design.interaction.context_target = Some((ContextTarget::Wire(5), (100, -10)));
    let labels = labels_of(&menu_entries(&state, ContextTarget::Wire(5)));
    assert_eq!(&labels[..2], ["Draw wire from here", "Name this net…"]);
    run(&mut state, ContextAction::NameNet);
    assert!(state.design.net_label_placement.open);
    assert_eq!(
        state.design.net_label_placement.anchor,
        Some(Point::new(100, 0))
    );
    state.design.net_label_placement = Default::default();
    run(&mut state, ContextAction::DrawWireFromHere);
    let editor = &state.model.schematic.session.editor;
    assert_eq!(editor.tool, crate::state::Tool::Wire);
    assert!(editor.wire_drawing.active);
    assert_eq!(editor.wire_drawing.points, vec![Point::new(100, 0)]);
    state.model.schematic.cancel_tool();

    // A pin end of the part: the pin's rows, and the route starts on it.
    let component = state.model.schematic.document().components[0].clone();
    let pin = symbol_context.terminal_points(&component)[0];
    let near = Point::new(pin.x + 2, pin.y - 2);
    assert_eq!(
        super::pin_end_near(&canvas_facts(&state), &symbol_context, part, near, 6),
        Some(pin)
    );
    assert_eq!(
        super::pin_end_near(
            &canvas_facts(&state),
            &symbol_context,
            part,
            component.pos,
            6
        ),
        None,
        "the part's middle is the part's"
    );
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(part);
    state.design.interaction.context_target = Some((ContextTarget::Pin(part), (pin.x, pin.y)));
    assert_eq!(
        labels_of(&menu_entries(&state, ContextTarget::Pin(part))),
        vec![
            "Draw wire from here",
            "Name this net…",
            "No connection",
            "Probe current",
            "Probe voltage"
        ]
    );
    run(&mut state, ContextAction::DrawWireFromHere);
    assert_eq!(
        state.model.schematic.session.editor.wire_drawing.points,
        vec![pin]
    );
}

/// Exclude from simulation leaves the selected parts out as one step of the
/// history each time. Ticked while every selected part is out; on a set that
/// is partly out, a press leaves them all out. Undo puts each step back.
#[test]
fn exclude_from_simulation_leaves_the_selection_out_and_undo_puts_it_back() {
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().components = vec![
        Component::new(1, ComponentType::Resistor, Point::new(0, 0)).with_name_value("R1", "1k"),
        Component::new(2, ComponentType::Resistor, Point::new(200, 0)).with_name_value("R2", "2k"),
    ];
    let excluded = |state: &DesignTestHost| -> Vec<bool> {
        state
            .model
            .schematic
            .document()
            .components
            .iter()
            .map(Component::is_excluded_from_simulation)
            .collect()
    };
    let press = |state: &mut DesignTestHost| {
        assert!(action_availability(ContextAction::ExcludeFromSimulation, state).0);
        let symbol_context = schematic_symbol_context(state);
        execute_context_action(
            ContextAction::ExcludeFromSimulation,
            &mut canvas_parts(state),
            Point::new(0, 0),
            &symbol_context,
        );
    };
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(1);
    assert!(
        labels_of(&menu_entries(&state, ContextTarget::Component(1)))
            .contains(&"Exclude from simulation")
    );
    press(&mut state);
    assert_eq!(excluded(&state), [true, false]);
    assert_eq!(state.prompt_text(), Some("R1 is excluded from simulation."));

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(2);
    assert_eq!(
        crate::schematic::view::simulation_exclusion::exclusion_state(
            &state.model.schematic,
            &[1, 2]
        ),
        rspice_ui_kit::widgets::CheckState::Mixed
    );
    press(&mut state);
    assert_eq!(excluded(&state), [true, true]);
    assert_eq!(state.prompt_text(), Some("R2 is excluded from simulation."));

    press(&mut state);
    assert_eq!(excluded(&state), [false, false]);
    assert_eq!(
        state.prompt_text(),
        Some("2 parts are included in simulation.")
    );

    assert!(state.model.schematic.undo());
    assert_eq!(excluded(&state), [true, true]);
    assert!(state.model.schematic.undo());
    assert_eq!(excluded(&state), [true, false]);
    assert!(state.model.schematic.undo());
    assert_eq!(excluded(&state), [false, false]);
}

/// A part that takes a model card has a Model row, whose page offers Choose
/// model…; Edit model… and Show in Models join it once a model file holds
/// the model the part names. A part whose value is its size has no Model
/// row.
#[test]
fn a_part_that_takes_a_model_offers_its_model_rows() {
    let page = |state: &DesignTestHost| labels_of(&super::model_entries(&canvas_facts(state)));
    let has_model_row =
        |state: &DesignTestHost, target| labels_of(&menu_entries(state, target)).contains(&"Model");
    let mut state = DesignTestHost::default();
    state.model.model_library_manager.clear();
    let document = state.model.schematic.document_mut_for_test();
    document.components = vec![
        Component::new(1, ComponentType::Diode, Point::new(0, 0)).with_name_value("D1", "fast"),
        Component::new(2, ComponentType::Inductor, Point::new(200, 0)).with_name_value("L1", "10u"),
    ];
    let selection = |state: &mut DesignTestHost, id| {
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(id);
    };

    selection(&mut state, 1);
    assert!(has_model_row(&state, ContextTarget::Component(1)));
    assert!(
        rspice_schematic_editor::view::context_menu::MenuAction::turns_page(ContextAction::Model),
        "the Model row turns the menu to its page"
    );
    assert_eq!(
        page(&state),
        ["Choose model\u{2026}", "Show in Models"],
        "no file defines the model the diode names: Show in Models lists the name"
    );
    state
        .model
        .model_library_manager
        .load_library_bytes("vendor.lib", b".model fast D(Is=1n)\n".to_vec(), None)
        .expect("the fixture source parses");
    assert_eq!(
        page(&state),
        [
            "Choose model\u{2026}",
            "Edit model\u{2026}",
            "Show in Models"
        ]
    );

    selection(&mut state, 2);
    assert!(!has_model_row(&state, ContextTarget::Component(2)));
    assert!(page(&state).is_empty());
}
