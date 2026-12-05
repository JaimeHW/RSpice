//! Connectivity manager tests: the report, its repairs, and how a repair is
//! validated and revealed.

use super::*;
use crate::state::{NetLabel, NetNamingPolicy, Wire};
use crate::workbench::design::test_host::DesignTestHost;

#[test]
fn global_alias_repairs_are_derived_from_real_label_ids() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .net_labels
        .push(NetLabel::new(10, Point::new(0, 0), "VDD!"));
    state
        .model
        .schematic
        .document_mut_for_test()
        .net_labels
        .push(NetLabel::new(11, Point::new(1, 0), "VDD"));
    state.sync_active_schematic_to_workspace();
    let policy = ConnectivityPolicy::default();
    let projection = preview_projection(&state.model, &policy).expect("a design projection");
    let globals = build_global_rows(&state.model, &policy, &projection);
    let repairs = build_global_repairs(&state.model, &policy, &globals);
    assert_eq!(repairs.len(), 1);
    match repairs[0].action.as_ref().expect("action") {
        ConnectivityRepairAction::RenameLabels { canonical, labels } => {
            assert_eq!(canonical, "VDD!");
            assert_eq!(labels, &vec![(11, "VDD".to_owned())]);
        }
    }
}

/// A local `VDD` beside a global `VDD!`, whose alias repair Apply carries
/// out.
fn aliased_rail() -> DesignTestHost {
    let mut state = DesignTestHost::default();
    for (id, x, name) in [(10, 0, "VDD!"), (11, 1, "VDD")] {
        state
            .model
            .schematic
            .document_mut_for_test()
            .net_labels
            .push(NetLabel::new(id, Point::new(x, 0), name));
    }
    state.sync_active_schematic_to_workspace();
    state
}

/// Changing a policy refreshes the report and keeps the ticks on the repairs
/// it still offers, rather than clearing every one without a word.
#[test]
fn a_policy_change_keeps_the_repair_ticks() {
    let mut state = aliased_rail();
    let mut dialog = ConnectivityManagerDialogState {
        report: build_report(&state.model, &ConnectivityPolicy::default()).unwrap(),
        ..ConnectivityManagerDialogState::default()
    };
    let rename = dialog
        .report
        .repairs
        .iter()
        .find(|repair| repair_takes_apply(repair))
        .expect("the alias repair")
        .id
        .clone();
    dialog.selected_repairs.insert(rename.clone());
    dialog.policy.width_mismatch = BundleWidthMismatchPolicy::ALL
        .into_iter()
        .find(|policy| *policy != dialog.policy.width_mismatch)
        .unwrap();
    let ctx = egui::Context::default();
    ConnectivityManager {
        dialog: &mut dialog,
        model: &mut state.model,
        workbench: &mut state.workbench,
    }
    .handle_connectivity_body_action(&ctx, ConnectivityBodyAction::Refresh);

    assert!(dialog.selected_repairs.contains(&rename));
    assert_eq!(dialog.selected_actionable_count(), 1, "Apply counts it");
}

/// The design host with the run controller Apply and Undo drop a prepared
/// run through.
struct PolicyHost {
    state: DesignTestHost,
    run_controller: SimulationController,
}

/// What Undo and Redo read and write of [`PolicyHost`], as the design
/// feature lends them.
fn policy_history_parts(
    host: &mut PolicyHost,
) -> crate::workbench::app::actions::workspace::HistoryStepParts<'_> {
    let state = &mut host.state;
    crate::workbench::app::actions::workspace::HistoryStepParts {
        design: state.design.history_parts(&state.model),
        model: &mut state.model,
        wb: &mut state.workbench,
        runs: &mut state.runs,
        run_controller: &mut host.run_controller,
        selected_model: None,
    }
}

/// Apply's repairs and its policy change are one step of Undo: one press
/// puts the renamed label back and the policy back, and one Redo takes both
/// forward again.
#[test]
fn one_undo_takes_back_the_repairs_and_the_policy_together() {
    use crate::workbench::app::actions::workspace::{HistoryDirection, take_history_step};

    let mut host = PolicyHost {
        state: aliased_rail(),
        run_controller: SimulationController::new(),
    };
    let contract = (*host.state.model.workspace.content.connectivity).clone();
    let mut dialog = ConnectivityManagerDialogState {
        report: build_report(&host.state.model, &contract.policy).unwrap(),
        policy: contract.policy.clone(),
        contract_at_open: contract.clone(),
        ..ConnectivityManagerDialogState::default()
    };
    let rename = dialog
        .report
        .repairs
        .iter()
        .find(|repair| repair_takes_apply(repair))
        .expect("the alias repair")
        .id
        .clone();
    dialog.selected_repairs.insert(rename);
    let changed_policy = BundleWidthMismatchPolicy::ALL
        .into_iter()
        .find(|policy| *policy != contract.policy.width_mismatch)
        .unwrap();
    dialog.policy.width_mismatch = changed_policy;
    let label_name = |host: &PolicyHost| {
        host.state
            .model
            .schematic
            .document()
            .net_labels
            .iter()
            .find(|label| label.id == 11)
            .expect("the local label")
            .name
            .clone()
    };
    let width_policy = |host: &PolicyHost| {
        host.state
            .model
            .workspace
            .content
            .connectivity
            .policy
            .width_mismatch
    };

    apply_selected_connectivity_repairs(
        &mut dialog,
        &mut host.state.model,
        &mut host.state.workbench,
        &mut host.state.runs,
        &mut host.run_controller,
        SchematicReviewMarkerVisibility::default(),
    )
    .expect("the repair and the policy apply");
    assert_eq!(label_name(&host), "VDD!");
    assert_eq!(width_policy(&host), changed_policy);

    take_history_step(
        &mut host,
        policy_history_parts,
        None,
        HistoryDirection::Undo,
    );
    assert_eq!(label_name(&host), "VDD", "the label is back");
    assert_eq!(
        width_policy(&host),
        contract.policy.width_mismatch,
        "and the policy with it"
    );
    assert_eq!(
        *host.state.model.workspace.content.connectivity, contract,
        "the whole contract is the one Apply found"
    );

    take_history_step(
        &mut host,
        policy_history_parts,
        None,
        HistoryDirection::Redo,
    );
    assert_eq!(label_name(&host), "VDD!");
    assert_eq!(width_policy(&host), changed_policy);
}

/// Two resistors, nothing wired: every pin is open.
fn open_pins() -> DesignTestHost {
    let mut state = DesignTestHost::default();
    for x in [0, 400] {
        state
            .model
            .schematic
            .add_component(crate::state::ComponentType::Resistor, Point::new(x, 0));
    }
    state.sync_active_schematic_to_workspace();
    state
}

/// An open pin's repair is a wire only the reader can draw: its row offers a
/// destination and no Apply tick, while a repair Apply carries out keeps its
/// tick.
#[test]
fn an_open_pin_repair_row_offers_a_destination_and_no_apply_tick() {
    let state = open_pins();
    let mut dialog = ConnectivityManagerDialogState {
        report: build_report(&state.model, &ConnectivityPolicy::default()).unwrap(),
        active_tab: ConnectivityManagerTab::RepairPreview,
        ..ConnectivityManagerDialogState::default()
    };
    assert!(
        dialog
            .report
            .repairs
            .iter()
            .any(|repair| !repair.endpoint_choices.is_empty()),
        "an open pin offers destinations"
    );
    let applicable = dialog
        .report
        .repairs
        .iter()
        .filter(|repair| repair_takes_apply(repair))
        .count();
    let nodes = crate::workbench::design::inspector::tests::accesskit_nodes(|ui| {
        repair_preview_tab(ui, &mut dialog, true, true);
    });
    let ticks = nodes
        .iter()
        .filter(|(_, node)| node.role() == egui::accesskit::Role::CheckBox)
        .count();
    assert_eq!(ticks, applicable);
}

/// A pin's destinations are the nets and pins near it, named as the reader
/// knows them, nearest first, however many the drawing holds.
#[test]
fn route_destinations_are_named_nets_and_pins_nearest_first_without_a_cut_off() {
    let mut state = open_pins();
    for row in 0..600 {
        state
            .model
            .schematic
            .add_wire(vec![Point::new(1000, row * 20), Point::new(1100, row * 20)])
            .unwrap();
    }
    state.sync_active_schematic_to_workspace();
    let report = build_report(&state.model, &ConnectivityPolicy::default()).unwrap();
    let choices = &report
        .repairs
        .iter()
        .find(|repair| !repair.endpoint_choices.is_empty())
        .expect("an open pin")
        .endpoint_choices;
    assert!(choices.len() > 600, "{} destinations", choices.len());
    let distance = |choice: &EndpointChoice| {
        let dx = f64::from(choice.destination.x - choice.start.x);
        let dy = f64::from(choice.destination.y - choice.start.y);
        dx.hypot(dy)
    };
    assert!(
        choices
            .windows(2)
            .all(|pair| distance(&pair[0]) <= distance(&pair[1])),
        "nearest first"
    );
    for choice in choices {
        assert!(
            choice.label.starts_with("Net ") || choice.label.starts_with("Pin "),
            "{}",
            choice.label
        );
        assert!(choice.label.ends_with(" mm"), "{}", choice.label);
        assert!(!choice.label.contains('#'), "{}", choice.label);
    }
    assert!(
        choices[0].label.starts_with("Pin R"),
        "{}",
        choices[0].label
    );
}

/// An op-amp's output drives the net it is on and a resistor there is
/// passive, as their pins declare, where every pin but a source's used to
/// count as a load.
#[test]
fn a_device_output_drives_its_net_and_a_resistor_is_passive() {
    use crate::state::ComponentType;
    let mut state = DesignTestHost::default();
    let amp = state
        .model
        .schematic
        .add_component(ComponentType::OpAmp, Point::new(0, 0));
    let resistor = state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(200, 0));
    let pins = |id: u64| {
        state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == id)
            .unwrap()
            .terminal_positions()
    };
    let out = pins(amp)
        .into_iter()
        .find_map(|(name, point)| (name == "out").then_some(point))
        .unwrap();
    let end = pins(resistor)[0].1;
    let mut path = vec![out, Point::new(end.x, out.y), end];
    path.dedup();
    state.model.schematic.add_wire(path).unwrap();
    state.sync_active_schematic_to_workspace();

    let report = build_report(&state.model, &ConnectivityPolicy::default()).unwrap();
    let row = report
        .nets
        .iter()
        .find(|net| net.component_ids.contains(&amp) && net.component_ids.contains(&resistor))
        .expect("the output net");
    assert_eq!((row.drivers, row.loads, row.passive), (1, 0, 1));
}

/// A supply symbol declares its rail global, so the Global nets tab lists
/// it, beside a `!` label of the same rail, as one resolved global with
/// nothing to rename.
#[test]
fn a_supply_symbol_is_a_global_declaration() {
    let mut state = DesignTestHost::default();
    let labels = &mut state.model.schematic.document_mut_for_test().net_labels;
    labels.push(NetLabel::supply(
        10,
        Point::new(0, 0),
        "VDD",
        rspice_design::schematic::net_label::SupplyGlyph::Bar,
    ));
    labels.push(NetLabel::supply(
        11,
        Point::new(40, 0),
        "VIO",
        rspice_design::schematic::net_label::SupplyGlyph::Bar,
    ));
    state.sync_active_schematic_to_workspace();
    let policy = ConnectivityPolicy::default();
    let projection = preview_projection(&state.model, &policy).expect("a design projection");
    let globals = build_global_rows(&state.model, &policy, &projection);
    let mut listed = globals
        .iter()
        .map(|row| (row.canonical.as_str(), row.state.as_str()))
        .collect::<Vec<_>>();
    listed.sort_unstable();
    assert_eq!(listed, [("VDD", "resolved"), ("VIO", "resolved")]);

    state
        .model
        .schematic
        .document_mut_for_test()
        .net_labels
        .push(NetLabel::new(12, Point::new(80, 0), "VDD!"));
    state.sync_active_schematic_to_workspace();
    let projection = preview_projection(&state.model, &policy).expect("a design projection");
    let globals = build_global_rows(&state.model, &policy, &projection);
    let vdd = globals
        .iter()
        .find(|row| row.canonical == "VDD")
        .expect("the VDD rail");
    assert_eq!(vdd.declarations.len(), 2);
    assert_eq!(vdd.state, "resolved");
    assert!(build_global_repairs(&state.model, &policy, &globals).is_empty());
}

#[test]
fn technology_catalog_promotes_exact_declared_aliases() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .net_labels
        .push(NetLabel::new(10, Point::new(0, 0), "VCC"));
    state
        .model
        .workspace
        .content
        .connectivity
        .technology_global_nets = Some(crate::state::TechnologyGlobalNetCatalog {
        authority: "demo-pdk@1.0".to_owned(),
        nets: vec![crate::state::ConnectivityAliasGroup {
            canonical_name: "VDD".to_owned(),
            aliases: vec!["VCC".to_owned()],
        }],
    });
    state.sync_active_schematic_to_workspace();
    let policy = ConnectivityPolicy {
        global_promotion: GlobalNetPromotionPolicy::TechnologyDefinedOnly,
        ..ConnectivityPolicy::default()
    };
    validate_policy_authority(&policy, &state.model.workspace.content.connectivity).unwrap();
    let projection = preview_projection(&state.model, &policy).expect("a design projection");
    let globals = build_global_rows(&state.model, &policy, &projection);
    assert_eq!(globals.len(), 1);
    assert_eq!(globals[0].canonical, "VDD");
    assert_eq!(globals[0].state, "resolved");
    assert!(globals[0].scope.contains("demo-pdk@1.0"));
}

#[test]
fn dialect_alias_policy_uses_the_project_owned_table() {
    let mut contract = ConnectivityContract {
        dialect_aliases: Some(crate::state::DialectAliasCatalog {
            authority: "dialect-2026".to_owned(),
            groups: vec![crate::state::ConnectivityAliasGroup {
                canonical_name: "0".to_owned(),
                aliases: vec!["GND".to_owned()],
            }],
        }),
        ..ConnectivityContract::default()
    };
    contract.policy.alias_comparison = GlobalAliasComparisonPolicy::DialectCompatibility;
    validate_policy_authority(&contract.policy, &contract).unwrap();
    assert!(alias_matches(
        "0",
        "GND!",
        GlobalAliasComparisonPolicy::DialectCompatibility,
        &contract
    ));
}

#[test]
fn alias_candidate_rejects_stale_label_identity() {
    let mut state = SchematicState::default();
    state.document_mut_for_test().document_policy.net_naming = NetNamingPolicy::StrictCaseSensitive;
    state
        .document_mut_for_test()
        .net_labels
        .push(NetLabel::new(3, Point::origin(), "OLD"));
    let repair = ConnectivityRepair {
        id: "global-alias:1".to_owned(),
        object: "VDD!".to_owned(),
        before: "VDD".to_owned(),
        proposed: String::new(),
        identity_effect: String::new(),
        validation: String::new(),
        action: Some(ConnectivityRepairAction::RenameLabels {
            canonical: "VDD!".to_owned(),
            labels: vec![(3, "VDD".to_owned())],
        }),
        endpoint_choices: Vec::new(),
        reveal: RevealTarget::Label {
            view_key: "user/top/schematic".to_owned(),
            id: 3,
        },
    };
    assert!(apply_repair_to_candidate(&mut state, &repair).is_err());
    assert_eq!(state.document().net_labels[0].name, "OLD");
}

/// Nothing is proposed: the manager opens with no declaration, so placement
/// cannot begin on a vector the user never wrote.
#[test]
fn the_bus_declaration_opens_empty_and_placement_waits_for_one() {
    let dialog = ConnectivityManagerDialogState::default();
    assert_eq!(dialog.bus_declaration, "");
    assert!(
        validate_bus_draft(&dialog).is_err(),
        "an empty declaration does not arm bus placement"
    );
}

#[test]
fn bus_draft_accepts_the_authored_declaration_and_rejects_a_malformed_one() {
    let mut dialog = ConnectivityManagerDialogState::default();
    dialog.bus_declaration = "DATA[0:7]".to_owned();
    let declaration = validate_bus_draft(&dialog).expect("the authored declaration parses");
    assert_eq!(declaration.direction(), BusDirection::Ascending);
    assert_eq!(declaration.width(), 8);

    dialog.bus_declaration = "DATA[7".to_owned();
    assert!(validate_bus_draft(&dialog).is_err());
}

/// Drawing a bus from Create bus changes no policy: a Width mismatch chosen
/// on the Buses tab reaches the project only through Apply.
#[test]
fn creating_a_bus_leaves_the_project_policy_alone() {
    let mut state = DesignTestHost::default();
    let before = (*state.model.workspace.content.connectivity).clone();
    let mut dialog = ConnectivityManagerDialogState::default();
    dialog.bus_declaration = "DATA[7:0]".to_owned();
    dialog.policy.width_mismatch = BundleWidthMismatchPolicy::ALL
        .into_iter()
        .find(|policy| *policy != before.policy.width_mismatch)
        .expect("a second width policy");
    ConnectivityManager {
        dialog: &mut dialog,
        model: &mut state.model,
        workbench: &mut state.workbench,
    }
    .commit_connectivity_bus()
    .expect("the bus tool arms");

    assert_eq!(*state.model.workspace.content.connectivity, before);
    assert!(!state.model.workspace.content.project_metadata_dirty);
    assert_eq!(state.model.schematic.session.editor.tool, Tool::Bus);
}

/// The line under the declaration says what placement waits for, what the
/// declaration declares, or why it is refused, and nothing true of every bus.
#[test]
fn the_declaration_line_reads_off_the_declaration() {
    assert_eq!(
        bus_declaration_line("  "),
        Ok(BUS_DECLARATION_MISSING.to_owned())
    );
    assert_eq!(
        bus_declaration_line("DATA[7:0]"),
        Ok("8 members, descending".to_owned())
    );
    assert!(bus_declaration_line("DATA[7").is_err());
}

/// The buses tab reports the schematic's own vector geometry. Nothing in a
/// project-level catalog adds a row to it.
#[test]
fn the_bus_report_is_exactly_the_schematics_typed_buses() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .net_labels
        .push(NetLabel::new(10, Point::origin(), "SENSE_P"));
    state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::segment(11, Point::origin(), Point::new(20, 0)));
    state.sync_active_schematic_to_workspace();

    let report =
        build_report(&state.model, &ConnectivityPolicy::default()).expect("a resolved design");

    assert_eq!(
        report.buses.len(),
        state.model.schematic.document().buses.len()
    );
}

/// Give the workspace an active configuration that cannot resolve: its DUT
/// path names an instance the expanded hierarchy has not got. The design
/// projection refuses such a configuration, so a report produced
/// afterwards would be a report on the editor buffer.
fn unresolve_configuration(state: &mut DesignTestHost) {
    let root = state.model.workspace.content.active_view.clone();
    state
        .model
        .workspace
        .content
        .configuration_sets
        .create(crate::state::ConfigurationSetDefinition {
            name: "Unresolvable DUT".to_owned(),
            root,
            dut_path: "/XABSENT".to_owned(),
            executable_view_policy: vec!["schematic".to_owned()],
            stop_views: Vec::new(),
            unresolved_policy: crate::state::UnresolvedBindingPolicy::BlockNetlist,
            black_box_policy:
                crate::state::ConfigurationBlackBoxPolicy::MaterializedSourceBoundariesOnly,
            overrides: Vec::new(),
            cell_bindings: Vec::new(),
            model_profile: crate::state::ConfigurationModelProfile::ProjectRunSetSections,
            owner: "projection consumer test".to_owned(),
        })
        .expect("the fixture configuration is well formed");
}

#[test]
fn the_report_states_an_unresolved_configuration_instead_of_buffer_connectivity() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::segment(1, Point::origin(), Point::new(20, 0)));
    state
        .model
        .schematic
        .document_mut_for_test()
        .net_labels
        .push(NetLabel::new(2, Point::origin(), "VOUT"));
    state.sync_active_schematic_to_workspace();
    let resolved = build_report(&state.model, &ConnectivityPolicy::default())
        .expect("the fixture configuration resolves");
    assert!(
        resolved.nets.iter().any(|row| row.name == "VOUT"),
        "the fixture sheet reports its net while the configuration resolves"
    );

    unresolve_configuration(&mut state);

    let reason = build_report(&state.model, &ConnectivityPolicy::default())
        .expect_err("an unresolvable configuration has no report");
    assert!(
        reason.contains("XABSENT"),
        "the dialog must show the projection's own reason: {reason}"
    );
}

/// An open pin is listed on the net row it stands on, and is offered as a
/// repair here. A defect inside a placed cell is neither: it is on none of
/// this view's nets, and no wire drawn here repairs it — so it is not
/// offered once per occurrence as a row with nothing to choose and nowhere
/// to go.
#[test]
fn only_this_views_findings_are_net_issues_and_repairs() {
    let mut state = DesignTestHost::default();
    let mut work = crate::state::Library::new("work");
    let mut pad = crate::state::Cell::new("pad");
    pad.add_view(crate::state::View::new(
        "schematic",
        crate::state::ViewType::Schematic,
    ));
    work.add_cell(pad);
    state.model.library_manager.add_library(work);
    let mut master = SchematicState::default();
    master.add_component(crate::state::ComponentType::Resistor, Point::new(30, 0));
    state
        .model
        .workspace
        .insert_schematic_editor("work/pad/schematic".to_owned(), master);
    for x in [400, 600] {
        let mut binding = crate::state::LibraryCellInstance::new("work", "pad", "schematic");
        binding.bind_interface(&[]);
        state
            .model
            .schematic
            .add_library_cell_component(Point::new(x, 400), binding);
    }
    let resistor = state
        .model
        .schematic
        .add_component(crate::state::ComponentType::Resistor, Point::new(30, 0));
    state.sync_active_schematic_to_workspace();

    let report =
        build_report(&state.model, &ConnectivityPolicy::default()).expect("a resolved design");

    assert!(
        report
            .drc
            .violations()
            .iter()
            .any(|finding| matches!(finding.location, DrcLocation::InsideInstance { .. })),
        "the fixture's cell carries findings of its own: {:?}",
        report.drc.violations()
    );
    let open_rows = report
        .nets
        .iter()
        .filter(|row| row.component_ids == vec![resistor])
        .collect::<Vec<_>>();
    assert_eq!(open_rows.len(), 2, "one row per open leg");
    assert!(
        open_rows
            .iter()
            .all(|row| row.issue.contains("is not connected")),
        "{open_rows:?}"
    );
    assert!(
        report.repairs.iter().all(|repair| !matches!(
            &repair.reveal,
            RevealTarget::Violation(DrcLocation::InsideInstance { .. })
        )),
        "{:?}",
        report
            .repairs
            .iter()
            .map(|repair| &repair.object)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        report
            .repairs
            .iter()
            .filter(|repair| matches!(
                &repair.reveal,
                RevealTarget::Violation(DrcLocation::Terminal { component_id, .. })
                    if *component_id == resistor
            ))
            .count(),
        2,
        "both open legs of the view's own resistor are offered"
    );
}

/// A repair is judged by the design check the report states. On a root
/// whose configuration runs `amp/fixed` in place of the placed
/// `amp/schematic`, the error drawn in `amp/schematic` is in neither the
/// design nor the repaired design, so it must not refuse the repair.
#[test]
fn a_repair_candidate_is_checked_as_the_configuration_runs_it() {
    let mut state = DesignTestHost::default();
    let mut work = crate::state::Library::new("work");
    let mut amp = crate::state::Cell::new("amp");
    for view in ["schematic", "fixed"] {
        amp.add_view(crate::state::View::new(
            view,
            crate::state::ViewType::Schematic,
        ));
    }
    work.add_cell(amp);
    state.model.library_manager.add_library(work);

    // Two sources across one pair of nodes: a loop, which is an Error.
    let mut drawn = SchematicState::default();
    let sources = [
        drawn.add_component(
            crate::state::ComponentType::VoltageSource,
            Point::new(30, 0),
        ),
        drawn.add_component(
            crate::state::ComponentType::VoltageSource,
            Point::new(90, 0),
        ),
    ];
    let terminal = |master: &SchematicState, id: u64, pin: &str| {
        master
            .document()
            .components
            .iter()
            .find(|component| component.id == id)
            .and_then(|component| {
                component
                    .terminal_positions()
                    .into_iter()
                    .find_map(|(name, point)| (name == pin).then_some(point))
            })
            .expect("a voltage source has both terminals")
    };
    for pin in ["+", "-"] {
        let from = terminal(&drawn, sources[0], pin);
        let to = terminal(&drawn, sources[1], pin);
        drawn
            .add_wire(vec![from, to])
            .expect("the two terminals are joined");
    }
    state
        .model
        .workspace
        .insert_schematic_editor("work/amp/schematic".to_owned(), drawn);
    state
        .model
        .workspace
        .insert_schematic_editor("work/amp/fixed".to_owned(), SchematicState::default());

    let mut binding = crate::state::LibraryCellInstance::new("work", "amp", "schematic");
    binding.bind_interface(&[]);
    let placed = state
        .model
        .schematic
        .add_library_cell_component(Point::new(400, 400), binding);
    let dut = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == placed)
        .map(|component| format!("/{}", component.name))
        .expect("the instance is placed");
    // An alias the manager offers to repair.
    for (id, x, name) in [(10, 0, "VDD!"), (11, 1, "VDD")] {
        state
            .model
            .schematic
            .document_mut_for_test()
            .net_labels
            .push(NetLabel::new(id, Point::new(x, 0), name));
    }
    state.sync_active_schematic_to_workspace();
    let root = state.model.workspace.content.active_view.clone();
    state
        .model
        .workspace
        .content
        .configuration_sets
        .create(crate::state::ConfigurationSetDefinition {
            name: "Fixed amplifier".to_owned(),
            root,
            dut_path: dut,
            executable_view_policy: vec!["fixed".to_owned(), "schematic".to_owned()],
            stop_views: Vec::new(),
            unresolved_policy: crate::state::UnresolvedBindingPolicy::BlockNetlist,
            black_box_policy:
                crate::state::ConfigurationBlackBoxPolicy::MaterializedSourceBoundariesOnly,
            overrides: Vec::new(),
            cell_bindings: Vec::new(),
            model_profile: crate::state::ConfigurationModelProfile::ProjectRunSetSections,
            owner: "connectivity manager test".to_owned(),
        })
        .expect("the fixture configuration is well formed");

    let policy = state.model.workspace.content.connectivity.policy.clone();
    let report = build_report(&state.model, &policy).expect("the configuration resolves");
    assert!(
        report
            .drc
            .violations()
            .iter()
            .all(|finding| finding.violation_type != DrcViolationType::SourceToSource),
        "the configured design runs amp/fixed: {:?}",
        report.drc.violations()
    );
    let repair = report
        .repairs
        .iter()
        .find(|repair| repair.action.is_some())
        .expect("the alias is offered as a repair");
    let mut candidate = state.model.schematic.clone();
    apply_repair_to_candidate(&mut candidate, repair).expect("the repair applies");
    candidate.recalculate_runtime_state();

    // The candidate as its own buffer follows the placed binding into the
    // master the configuration replaced, which is the reading that
    // refused every repair here.
    let projection = preview_projection(&state.model, &policy).expect("a design projection");
    let hierarchy =
        HierarchySource::from_design_projection(state.model.library_manager.catalog(), &projection);
    let drawn = rspice_design::drc::run_check_with_hierarchy(
        &candidate,
        &hierarchy,
        state
            .model
            .design_check_config(&state.model.workspace.content.active_view),
    );
    assert!(
        drawn
            .errors()
            .iter()
            .any(|finding| finding.violation_type == DrcViolationType::SourceToSource),
        "{:?}",
        drawn.violations()
    );

    validate_repair_candidate(&state.model, &candidate, &policy)
        .expect("the repair adds no finding to the design the configuration runs");
}

/// All three panes are built from one projection, so the global-net pane
/// cannot name a document the connectivity pane never resolved.
#[test]
fn every_pane_reads_one_projection_of_the_design() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .net_labels
        .push(NetLabel::new(10, Point::origin(), "VDD!"));
    state.sync_active_schematic_to_workspace();
    let policy = ConnectivityPolicy::default();

    let projection = preview_projection(&state.model, &policy).expect("a design projection");
    let globals = build_global_rows(&state.model, &policy, &projection);

    assert!(!globals.is_empty(), "the authored global declares itself");
    for occurrence in globals.iter().flat_map(|row| &row.declarations) {
        assert!(
            projection
                .schematic_buffers()
                .contains_key(&occurrence.view_key),
            "{} is not a document of the projection",
            occurrence.view_key
        );
    }
}

/// Sheet 1 draws `DATA[7:0]` from (0, 0) to (200, 0). Sheet 2 draws
/// `ADDR[7:0]` down from (100, 0), a T at the same coordinates, and
/// `DATA<7:0>` well clear of both.
fn buses_on_two_sheets() -> DesignTestHost {
    use crate::state::{Bus, SheetDefinition};
    let declared = |text| Some(BusDeclaration::parse(text).unwrap());
    let mut state = DesignTestHost::default();
    state.model.schematic.document_mut_for_test().buses = vec![
        Bus::segment(
            1,
            Point::new(0, 0),
            Point::new(200, 0),
            declared("DATA[7:0]"),
        )
        .unwrap(),
        Bus::segment(
            2,
            Point::new(100, 0),
            Point::new(100, 100),
            declared("ADDR[7:0]"),
        )
        .unwrap(),
        Bus::segment(
            3,
            Point::new(400, 0),
            Point::new(500, 0),
            declared("DATA<7:0>"),
        )
        .unwrap(),
    ];
    state.sync_active_schematic_to_workspace();
    let key = state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let management = &mut state.model.workspace.content.design_management;
    let first = management
        .bootstrap_for_cell_view(&key, "Sheet 1", vec![1, 2, 3])
        .expect("first sheet");
    let catalog = management.sheet_catalog_mut(&key).expect("sheet catalog");
    let second = catalog
        .create_sheet(
            SheetDefinition {
                name: "Sheet 2".to_owned(),
            },
            Some(first),
        )
        .expect("second sheet");
    catalog
        .assign_objects(catalog.revision(), second, [2, 3])
        .expect("Sheet 2 assignments");
    catalog.set_active(first).expect("active sheet");
    state
}

/// A cell view's sheets share one coordinate space, so a bus drawn on one
/// sheet where another sheet's bus runs touches nothing: neither row reports
/// a conflict between them. A stem declared in two notations is one deck
/// name across sheets, and is still reported.
#[test]
fn the_bus_report_pairs_touching_buses_only_on_one_sheet() {
    let state = buses_on_two_sheets();

    let report =
        build_report(&state.model, &ConnectivityPolicy::default()).expect("a resolved design");

    let status = |index: usize| report.buses[index].status.as_str();
    assert_eq!(status(0), "valid");
    assert_eq!(
        status(1),
        "valid",
        "Sheet 2's bus touches nothing on Sheet 1"
    );
    assert!(status(2).contains("two notations"), "{}", status(2));
    assert!(
        !report
            .repairs
            .iter()
            .any(|repair| repair.before.contains("Touching buses")),
        "no repair is offered for a conflict between sheets"
    );

    // The finding is located where Sheet 2 draws the bus, not where the
    // projection lays Sheet 2.
    let projection = preview_projection(&state.model, &ConnectivityPolicy::default()).unwrap();
    let analysis = canvas_bus_analysis(
        &state.model,
        projected_open_view(&state.model, &projection).unwrap(),
    );
    let located: Vec<_> = analysis
        .diagnostics
        .iter()
        .map(|diagnostic| (diagnostic.bus_id, diagnostic.point))
        .collect();
    assert_eq!(located, vec![(Some(3), Point::new(400, 0))]);
}

/// Reveal on a net, a label or a finding drawn on another sheet brings that
/// sheet forward and selects the object there; it used to select it on the
/// sheet in view, where nothing showed.
#[test]
fn reveal_brings_the_sheet_that_draws_the_object_forward() {
    for target in ["net", "label", "wire finding"] {
        let mut state = DesignTestHost::default();
        let document = state.model.schematic.document_mut_for_test();
        document
            .wires
            .push(Wire::new(10, vec![Point::new(0, 0), Point::new(40, 0)]));
        document
            .wires
            .push(Wire::new(20, vec![Point::new(0, 80), Point::new(40, 80)]));
        document
            .net_labels
            .push(NetLabel::new(21, Point::new(40, 80), "far"));
        state.sync_active_schematic_to_workspace();
        crate::schematic::view::sheet_visibility::seed_two_sheets(
            &mut state.model,
            &[10],
            &[20, 21],
        );
        let first = state.model.active_sheet_id();
        let view_key = state
            .model
            .workspace
            .content
            .active_schematic_reference()
            .key();
        let reveal = match target {
            "net" => RevealTarget::Net {
                wire_ids: vec![20],
                component_ids: Vec::new(),
            },
            "label" => RevealTarget::Label { view_key, id: 21 },
            _ => RevealTarget::Violation(DrcLocation::Wire { id: 20 }),
        };

        reveal_connectivity_target(state.navigation(), reveal);

        assert_ne!(state.model.active_sheet_id(), first, "{target}");
        let selection = &state.model.schematic.session.editor.selection;
        assert!(
            selection.wires.contains(&20) || selection.net_labels.contains(&21),
            "{target}: {selection:?}"
        );
    }
}
