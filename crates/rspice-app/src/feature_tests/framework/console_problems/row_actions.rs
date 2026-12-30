//! What a finding's row offers besides the click that follows it: the
//! tooltip that states the finding in full, and the right-click menu that
//! holds what can be done with it — the producer's own verbs and fix, the
//! other places the finding names, its waiver, and copying. Each is offered
//! only where it applies.

use super::*;

/// The labels a menu row of a finding can carry that a finding without them
/// must not offer: Follow is the row's click, and the rest belong to findings
/// that offer them.
const NEVER_OFFERED: [&str; 4] = ["Follow", "Explain", "Hide rule", "Copy row"];

/// The tooltip states the finding and what to do about it, and no more: the
/// rule's code and who reported it are in the row, and what the rule asks of
/// every design is in the rule setup window.
#[test]
fn the_tooltip_states_the_finding_and_what_to_do_about_it() {
    let mut state = state_with_design_findings();
    let harness = Harness::new();
    harness.settle(&mut state);
    let hovered = harness.hover(&mut state, "R1 has no resistance");
    let tooltip = hovered
        .tooltip()
        .unwrap_or_else(|| panic!("resting on the row shows its tooltip: {:?}", hovered.texts));
    assert_eq!(
        tooltip,
        "R1 has no resistance\n\nSet the required parameter value",
    );
}

/// The tooltip says what qualifies a finding where something does: the waiver
/// recorded against it, what moved under it since it was reported, and why
/// its route cannot be followed.
#[test]
fn the_tooltip_states_a_waiver_a_stale_batch_and_a_route_that_cannot_be_followed() {
    use rspice_app_state::diagnostics::LogAnchor;

    let mut state = open_state();
    let mut waived = record(&state, "T-1", DiagnosticLevel::Error, "a waived error");
    waived.canonical.suppression = Some(waiver("T-1"));
    let gone = record(
        &state,
        "T-2",
        DiagnosticLevel::Error,
        "names a run that is gone",
    )
    .with_route(Some(DiagnosticRoute::Anchor(LogAnchor::ResultRun {
        run_sequence: 99,
    })));
    publish(&mut state, vec![waived, gone]);
    let harness = Harness::new();
    harness.settle(&mut state);

    let hovered = harness.hover(&mut state, "a waived error");
    let stamp = rspice_app_state::time_compat::utc_stamp(1_760_000_000_000);
    let line = format!("Waived \u{00b7} accepted at review \u{00b7} ana \u{00b7} {stamp}");
    assert!(
        hovered
            .tooltip()
            .is_some_and(|tooltip| tooltip.contains(&line)),
        "{line:?} in {:?}",
        hovered.tooltip(),
    );

    let hovered = harness.hover(&mut state, "names a run that is gone");
    assert!(
        hovered.tooltip().is_some_and(|tooltip| tooltip
            .ends_with("\n\nRun 99 is no longer retained in this session, so it could not be opened in Results.")),
        "the refusal closes the tooltip: {:?}",
        hovered.tooltip(),
    );

    // Move the inputs under a design batch. The finding keeps its row and now
    // says what moved rather than only that it is stale.
    let mut state = state_with_design_findings();
    state
        .model
        .workspace
        .content
        .design_rules
        .set_severity(
            DrcViolationType::SymbolPinOffGrid,
            rspice_design::drc::DrcSeverity::Warning,
        )
        .expect("a severity the rule allows");
    let reason = match listing(&state)
        .row(0)
        .expect("the finding keeps its row")
        .standing
    {
        RowStanding::Stale(reason) => reason,
        standing => panic!("the moved inputs stale the batch: {standing:?}"),
    };
    let harness = Harness::new();
    harness.settle(&mut state);
    let hovered = harness.hover(&mut state, "R1 has no resistance");
    let line = format!("\n\nStale \u{00b7} {reason}");
    assert!(
        hovered
            .tooltip()
            .is_some_and(|tooltip| tooltip.ends_with(&line)),
        "a stale finding states its producer's reason as it stands, {line:?}: {:?}",
        hovered.tooltip(),
    );
    assert!(
        hovered.has("Stale Error"),
        "and its row says so in the severity column",
    );
}

/// A finding with nothing of its own to offer has a menu of copying alone: no
/// waiver for a rule that may not be waived, no fix, no other place to go,
/// and no Follow, which its click already does.
#[test]
fn a_findings_menu_offers_copying_and_only_what_applies_besides() {
    let mut state = state_with_design_findings();
    let harness = Harness::new();
    harness.settle(&mut state);
    let menu = harness.open_menu(&mut state, "R1 has no resistance");
    assert!(menu.exact("Copy").is_some(), "{:?}", menu.texts);
    assert!(menu.exact("Copy 2 listed").is_some(), "{:?}", menu.texts);
    for absent in [
        "Waive\u{2026}",
        "Go to",
        "Mark no-connect",
        "Replace with nch",
    ]
    .into_iter()
    .chain(NEVER_OFFERED)
    {
        assert!(
            menu.exact(absent).is_none(),
            "{absent:?} does not apply to a missing parameter: {:?}",
            menu.texts,
        );
    }

    // Copy puts the row on the clipboard, as the grid prints it.
    let copied = harness.frame(&mut state, click_exact(&menu, "Copy"));
    assert_eq!(
        copied.copied.as_deref(),
        Some(copy_of(&listing(&state).row(0).expect("listed")).as_str()),
    );
    assert_eq!(
        state.model.diagnostics.current_finding(),
        None,
        "copying from the menu follows nothing",
    );
}

/// What an import left out is the reader's to settle, so its menu takes it
/// off the list; a finding a check states offers no such thing.
#[test]
fn a_thing_an_import_left_out_can_be_taken_off_the_list() {
    use rspice_app_state::workbench::app_state::import_report::ImportRefusal;

    let mut state = state_with_design_findings();
    let drawing = state.model.workspace.content.active_schematic_reference();
    let refusals =
        ["The .foo card was not read", "The .bar card was not read"].map(|message| ImportRefusal {
            message: message.to_owned(),
            at: rspice_app_state::state::Point::new(0, 0),
            object: None,
            component: None,
        });
    let facts = state.slot_facts();
    (state.model).publish_import_refusals(&drawing, "a.asc", &refusals, facts);
    let harness = Harness::new();
    harness.settle(&mut state);
    let menu = harness.open_menu(&mut state, "R1 has no resistance");
    assert!(menu.exact("Dismiss").is_none(), "{:?}", menu.texts);
    harness.frame(&mut state, click_exact(&menu, "Copy"));
    harness.settle(&mut state);
    let before = listing(&state).len();
    let menu = harness.open_menu(&mut state, "The .foo card was not read");
    harness.frame(&mut state, click_exact(&menu, "Dismiss"));
    harness.settle(&mut state);
    let settled = harness.frame(&mut state, sized(egui::RawInput::default()));
    assert_eq!(listing(&state).len(), before - 1);
    assert!(!settled.has("The .foo card was not read"));
    assert!(settled.has("The .bar card was not read"));
}

/// A fix is offered only where the producer populated one, labelled with the
/// fix's own words, and choosing it applies its edit.
#[test]
fn a_fix_is_offered_in_the_menu_only_where_the_producer_offered_edits() {
    let mut state = open_state();
    netlist_finding_with_a_fix(&mut state);
    let harness = Harness::new();
    harness.settle(&mut state);
    let menu = harness.open_menu(&mut state, "unknown model nchh");
    assert!(
        menu.exact("Replace with nch").is_some(),
        "the fix is offered in its own words: {:?}",
        menu.texts,
    );
    assert!(menu.exact("Go to").is_none(), "{:?}", menu.texts);
}

/// A place a finding also names that nothing can resolve is stated in its
/// tooltip, and not offered under Go to as a jump that would land somewhere
/// else.
#[test]
fn a_related_place_that_cannot_be_followed_is_stated_and_not_offered() {
    let mut state = open_state();
    let mut canonical = rspice_vocabulary::diagnostics::CanonicalDiagnosticMetadata::current(
        "rspice.test",
        "TEST-RELATED",
        "doc",
        None,
        0,
        "validation",
        "two outputs drive this net",
    );
    canonical.related_locations = vec![rspice_vocabulary::diagnostics::DiagnosticRelatedLocation {
        document_id: "user/top/schematic".to_owned(),
        range: None,
        message: "M2 also drives it".to_owned(),
    }];
    let record = DiagnosticRecord::new(
        canonical,
        DiagnosticLevel::Error,
        DiagnosticSubject::new(state.model.workspace.content.project.id(), "Net 'out'"),
        "two outputs drive this net",
    );
    publish(&mut state, vec![record]);

    let harness = Harness::new();
    harness.settle(&mut state);
    let hovered = harness.hover(&mut state, "two outputs drive this net");
    assert!(
        hovered.tooltip().is_some_and(
            |tooltip| tooltip.ends_with("\n\nuser/top/schematic \u{00b7} M2 also drives it")
        ),
        "the related place is stated: {:?}",
        hovered.tooltip(),
    );
    let menu = harness.open_menu(&mut state, "two outputs drive this net");
    assert!(
        menu.exact("Copy").is_some(),
        "the menu is open: {:?}",
        menu.texts
    );
    assert!(
        menu.exact("Go to").is_none(),
        "nothing offers a jump nothing can resolve: {:?}",
        menu.texts,
    );
}

/// A finding a line of a run's log states offers that line under Go to, and
/// going there asks for that run's log at that line. A finding no line states
/// has no Go to at all, rather than a jump with nowhere to land.
#[test]
fn a_finding_a_runs_log_states_offers_that_line_under_go_to() {
    use rspice_app_state::workbench::app_state::diagnostic_store::RunLogPlace;

    let mut state = open_state();
    let place = RunLogPlace {
        run_sequence: 1,
        line: 3,
    };
    let stated = record(
        &state,
        "T-STATED",
        DiagnosticLevel::Warning,
        "stated by the run",
    )
    .with_log_place(Some(place));
    let silent = record(
        &state,
        "T-SILENT",
        DiagnosticLevel::Warning,
        "raised silently",
    );
    publish(&mut state, vec![stated, silent]);

    let harness = Harness::new();
    harness.settle(&mut state);
    let menu = harness.open_menu(&mut state, "raised silently");
    assert!(
        menu.exact("Copy").is_some(),
        "the menu is open: {:?}",
        menu.texts
    );
    assert!(menu.exact("Go to").is_none(), "{:?}", menu.texts);
    let _ = harness.frame(&mut state, keyed(egui::Key::Escape));
    harness.settle(&mut state);

    let menu = harness.open_menu(&mut state, "stated by the run");
    let _ = harness.frame(&mut state, click_exact(&menu, "Go to"));
    harness.settle(&mut state);
    let submenu = harness.frame(&mut state, sized(egui::RawInput::default()));
    let line = "Run 1 log \u{00b7} line 4";
    let _ = harness.frame(&mut state, click_exact(&submenu, line));
    assert_eq!(
        state.model.diagnostics.take_pending_route(),
        Some(DiagnosticRoute::RunLogLine {
            run_sequence: 1,
            line: 3,
        }),
        "the line, counted as a reader counts, goes to that run's log",
    );
}

/// A sheet with objects outside its drawing area or on its title block is one
/// finding, however many objects it counts: one row, counted once, whose
/// headline names the title block. A click on it shows the first object, its
/// menu offers Review all, and its tooltip states the breakdown. The finding
/// goes stale by the store's own rule when the drawing moves under it, and
/// leaves the page once the sheet is clear.
#[test]
fn a_sheet_with_objects_outside_its_drawing_area_is_one_finding_with_its_own_actions() {
    use rspice_app_state::workbench::app_state::diagnostic_store::OverflowStep;

    let mut state = open_state();
    // 12 mm from the left edge: on the paper, outside ISO 5457's 20 mm filing
    // border.
    let mut outside: Vec<u64> = [100, 120, 140]
        .into_iter()
        .map(|y| {
            state
                .model
                .schematic
                .add_wire(vec![Point::new(-92, y), Point::new(-88, y)])
                .expect("the wire is added")
        })
        .collect();
    // And one on the title block, inside the drawing area.
    let (block_min_x, block_min_y, block_max_x, block_max_y) = state
        .model
        .active_drawing_sheet()
        .geometry
        .title_block
        .expect("the sheet has a title block")
        .as_tuple();
    let (x, y) = (
        ((block_min_x + block_max_x) / 2.0) as i32,
        ((block_min_y + block_max_y) / 2.0) as i32,
    );
    outside.push(
        state
            .model
            .schematic
            .add_wire(vec![Point::new(x - 2, y), Point::new(x + 2, y)])
            .expect("the wire is added"),
    );
    state.sync_active_schematic_to_workspace();
    let facts = state.slot_facts();
    state.model.refresh_sheet_overflow(facts);

    let message = "4 objects lie outside the drawing area of ISO A4 or on its title block.";
    let breakdown = "3 lie outside the border, and 1 overlaps the title block.";
    let (show_first, review_all) = {
        let listed = listing(&state);
        assert_eq!(listed.len(), 1, "four objects are one row");
        let counts = listed.counts();
        assert_eq!(
            (counts.errors, counts.warnings, counts.notes()),
            (0, 1, 0),
            "and one warning in the counts",
        );
        let row = listed.row(0).expect("the sheet's finding");
        assert_eq!(row.message, message);
        assert_eq!(row.details, breakdown);
        let routes: Vec<_> = row.verbs.iter().map(|verb| verb.route.clone()).collect();
        assert!(
            matches!(
                routes.as_slice(),
                [
                    DiagnosticRoute::SheetOverflow {
                        step: OverflowStep::ShowFirst,
                        ..
                    },
                    DiagnosticRoute::SheetOverflow {
                        step: OverflowStep::ReviewAll,
                        ..
                    },
                ]
            ),
            "{routes:?}",
        );
        assert_eq!(
            row.route.as_ref(),
            routes.first(),
            "following the row shows the first object",
        );
        (routes[0].clone(), routes[1].clone())
    };

    let harness = Harness::new();
    harness.settle(&mut state);
    let hovered = harness.hover(&mut state, "4 objects lie outside");
    assert_eq!(
        hovered.tooltip(),
        Some(format!("{message}\n\n{breakdown}").as_str()),
        "the tooltip states the breakdown, and leaves what the row prints to the row",
    );
    let drawn = harness.frame(&mut state, sized(egui::RawInput::default()));
    let _ = harness.frame(&mut state, click_on(&drawn, "4 objects lie outside"));
    assert_eq!(
        state.model.diagnostics.take_pending_route(),
        Some(show_first),
        "a click shows the first object",
    );
    let menu = harness.open_menu(&mut state, "4 objects lie outside");
    assert!(
        menu.exact("Show first").is_none(),
        "the click's own verb is not repeated in the menu: {:?}",
        menu.texts,
    );
    let _ = harness.frame(&mut state, click_exact(&menu, "Review all\u{2026}"));
    assert_eq!(
        state.model.diagnostics.take_pending_route(),
        Some(review_all)
    );

    // A drawing edit the producer has not yet seen stales the finding by the
    // store's rule, and a stale finding offers nowhere to go.
    outside.extend(
        state
            .model
            .schematic
            .add_wire(vec![Point::new(-92, 160), Point::new(-88, 160)]),
    );
    state.sync_active_schematic_to_workspace();
    {
        let listed = listing(&state);
        let row = listed.row(0).expect("the finding keeps its row");
        assert!(
            matches!(row.standing, RowStanding::Stale(_)),
            "{:?}",
            row.standing,
        );
        assert!(row.verbs.is_empty() && row.route.is_none());
    }

    // Clearing the sheet takes the finding off the page.
    for wire in outside {
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_wire(wire);
    }
    assert!(state.model.schematic.delete_selection());
    state.sync_active_schematic_to_workspace();
    let facts = state.slot_facts();
    state.model.refresh_sheet_overflow(facts);
    let listed = listing(&state);
    assert_eq!(listed.len(), 0, "a clear sheet has no finding");
    assert_eq!(listed.counts().warnings, 0);
}

/// Twelve zener diodes with no model are one finding, counted once. Its
/// tooltip says why a zener needs a model of its own and how to reach them,
/// and its menu offers Select all; the click shows the first. No line is
/// stated for each zener, while the canvas still marks every one of them as
/// the finding's.
#[test]
fn twelve_zeners_with_no_model_are_one_finding_without_a_line_for_each() {
    let mut state = open_state();
    let ids = (1..=12)
        .map(|index| {
            let id = state
                .model
                .schematic
                .add_component(ComponentType::Diode, Point::new(200 * index, 0));
            let part = state
                .model
                .schematic
                .document_mut_for_test()
                .components
                .iter_mut()
                .find(|component| component.id == id)
                .expect("the diode is drawn");
            part.name = format!("D{index}");
            part.value.clear();
            part.symbol_variant = Some("zener".to_owned());
            id
        })
        .collect::<Vec<_>>();
    state.sync_active_schematic_to_workspace();
    state
        .check_active_cellview()
        .expect("the checks run on the drawing");
    let code = DrcViolationType::MissingModel.rule_code();
    let message = "12 zener diodes have no model, so the design cannot run.";
    let advice = "The standard SPICE diode has no breakdown voltage, so a zener diode needs a \
                  model of its own. Right-click this finding and press Choose model… to give \
                  one model to them all at once, or Add model file… if no model file of the \
                  project holds one.";
    let finding = {
        let listed = listing(&state);
        let zeners = (0..listed.len())
            .filter_map(|index| listed.row(index))
            .filter(|row| row.message.contains("zener"))
            .collect::<Vec<_>>();
        let [row] = zeners.as_slice() else {
            panic!("twelve zeners are one row: {:?}", zeners.len());
        };
        assert_eq!(row.message, message);
        assert_eq!(row.details, advice);
        assert!(
            row.related_places.is_empty(),
            "no line for each zener under the finding"
        );
        (0..listed.len())
            .filter_map(|index| listed.facet(index))
            .zip((0..listed.len()).filter_map(|index| listed.row(index)))
            .find(|(_, row)| row.message.contains("zener"))
            .map(|(facet, _)| facet.id)
            .expect("the zeners' finding is listed")
    };
    state.model.diagnostics.set_current_finding(Some(finding));
    let facts = state.slot_facts();
    let subject = state.model.workspace.content.active_schematic_reference();
    let (_, marked) = state
        .model
        .current_finding_related_marks(&subject, facts)
        .expect("the canvas marks the finding's other parts");
    let record = state
        .model
        .diagnostics
        .batches()
        .flat_map(|batch| batch.records.iter())
        .find(|record| record.canonical.code.as_ref() == code)
        .expect("the finding is published")
        .clone();
    let mut covered = marked
        .iter()
        .map(|location| match location {
            DrcLocation::Component { id, .. } => *id,
            other => panic!("each mark is a zener: {other:?}"),
        })
        .collect::<Vec<_>>();
    covered.push(match record.route {
        Some(DiagnosticRoute::Anchor(rspice_app_state::diagnostics::LogAnchor::Schematic {
            component: Some(id),
            ..
        })) => id,
        ref route => panic!("the finding's own badge is on its first part: {route:?}"),
    });
    covered.sort_unstable();
    assert_eq!(covered, ids, "the marks and the badge cover every zener");

    let harness = Harness::new();
    harness.settle(&mut state);
    let hovered = harness.hover(&mut state, "12 zener diodes");
    let tooltip = hovered.tooltip().expect("the tooltip is shown");
    assert_eq!(
        tooltip,
        format!("{message}\n\n{advice}"),
        "no zener has a line of its own",
    );
    let menu = harness.open_menu(&mut state, "12 zener diodes");
    assert!(menu.exact("Select all").is_some(), "{:?}", menu.texts);
    assert!(menu.exact("Show first").is_none(), "{:?}", menu.texts);
    assert!(menu.exact("Go to").is_none(), "{:?}", menu.texts);
    assert!(
        menu.exact("Add model file\u{2026}").is_some(),
        "{:?}",
        menu.texts
    );

    // Choose model… selects the zeners and opens Choose model… over them.
    let _ = harness.frame(&mut state, click_exact(&menu, "Choose model\u{2026}"));
    let route = state
        .model
        .diagnostics
        .take_pending_route()
        .expect("Choose model… is followed");
    assert!(
        matches!(
            route,
            DiagnosticRoute::PartsNeedingModel { choose: true, .. }
        ),
        "{route:?}"
    );
}

/// Choose model… on the missing-model finding selects the parts that need a
/// model and opens Choose model… over every one of them.
#[test]
fn choose_model_on_the_missing_model_finding_opens_over_the_parts() {
    let mut app = design_app();
    for index in 1..=3 {
        let id = app
            .state
            .model
            .schematic
            .add_component(ComponentType::Diode, Point::new(200 * index, 0));
        let part = app
            .state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|component| component.id == id)
            .expect("the diode is drawn");
        part.name = format!("D{index}");
        part.value.clear();
        part.symbol_variant = Some("zener".to_owned());
    }
    app.state.sync_active_schematic_to_workspace();
    app.state
        .check_active_cellview()
        .expect("the checks run on the drawing");
    let route = app
        .state
        .model
        .diagnostics
        .batches()
        .flat_map(|batch| batch.records.iter())
        .flat_map(|record| record.verbs.iter())
        .find(|verb| verb.label == "Choose model\u{2026}")
        .expect("the finding offers Choose model…")
        .route
        .clone();
    app.state.model.diagnostics.request_route(route);
    crate::workbench::diagnostic_routes::apply_pending(&egui::Context::default(), &mut app);

    assert!(app.state.design.selection_model.picker.open);
    assert_eq!(
        app.state.model.schematic.session.editor.selection.count(),
        3,
        "every zener is selected"
    );
}

/// A part nothing is wired to is one row, whose menu offers to mark all its
/// open pins no-connect or any one of them, beside its waiver and copying,
/// and nothing that does not apply. Choosing one marks that pin on the
/// drawing, the next check no longer finds it open, and Undo takes the mark
/// away again.
#[test]
fn an_open_pin_is_marked_no_connect_from_its_row_menu_and_undo_clears_it() {
    let mut app = design_app();
    let part = app
        .state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(40, 40));
    app.state.model.schematic.clear_undo_history();
    app.state.sync_active_schematic_to_workspace();
    app.state
        .run_active_design_checks()
        .expect("the checks run");

    // The open pins' findings, by the pin each one offers to mark.
    let open_pins = |app: &crate::workbench::RSpiceApp| {
        let subject = app
            .state
            .model
            .workspace
            .content
            .active_schematic_reference();
        app.state
            .model
            .diagnostics
            .batch(&DiagnosticInputs::DesignCheck { subject })
            .expect("the checks published")
            .records
            .iter()
            .filter(|record| record.canonical.code.as_ref() == "DRC-UNCONNECTED-PIN")
            .map(|record| {
                let marks = record.verbs.iter().find_map(|verb| match &verb.route {
                    DiagnosticRoute::MarkNoConnect {
                        component_id, pins, ..
                    } if *component_id == part => Some(pins.clone()),
                    _ => None,
                });
                (record.message.clone(), marks.unwrap_or_default())
            })
            .collect::<Vec<_>>()
    };
    let found = open_pins(&app);
    let [(message, pins)] = found.as_slice() else {
        panic!("the resistor is one row: {found:?}");
    };
    assert_eq!(pins.len(), 2, "both its ends are open: {found:?}");
    let (message, pin) = (message.clone(), pins[0].clone());
    let mark = format!("Mark {pin} no-connect");

    let harness = Harness::new();
    let _ = app_frame(&harness.ctx, &mut app, tall(egui::RawInput::default()));
    let drawn = app_frame(&harness.ctx, &mut app, tall(egui::RawInput::default()));
    let listed = listing(&app.state).len();
    let _ = app_frame(
        &harness.ctx,
        &mut app,
        tall(right_click_on(&drawn, &message)),
    );
    let _ = app_frame(&harness.ctx, &mut app, tall(egui::RawInput::default()));
    let menu = app_frame(&harness.ctx, &mut app, tall(egui::RawInput::default()));
    for offered in [
        "Mark all no-connect".to_owned(),
        mark.clone(),
        "Waive\u{2026}".to_owned(),
        "Copy".to_owned(),
        format!("Copy {listed} listed"),
    ] {
        assert!(
            menu.exact(&offered).is_some(),
            "{offered:?} in {:?}",
            menu.texts
        );
    }
    for absent in ["Go to", "Show first"].into_iter().chain(NEVER_OFFERED) {
        assert!(
            menu.exact(absent).is_none(),
            "{absent:?} in {:?}",
            menu.texts
        );
    }
    let _ = app_frame(&harness.ctx, &mut app, tall(click_exact(&menu, &mark)));
    let marked = |app: &crate::workbench::RSpiceApp| {
        app.state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == part)
            .expect("the resistor stays in the drawing")
            .is_no_connect(&pin)
    };
    assert!(marked(&app), "the menu marked pin {pin} no-connect");

    app.state.sync_active_schematic_to_workspace();
    app.state
        .run_active_design_checks()
        .expect("the checks run");
    let found = open_pins(&app);
    let [(_, left)] = found.as_slice() else {
        panic!("the other pin is still open: {found:?}");
    };
    assert_eq!(left.len(), 1, "the marked pin is no longer found open");
    assert_ne!(left[0], pin);

    app.execute_command_key(
        rspice_app_workbench::workbench::framework::command_registry::ids::UNDO,
    );
    assert!(!marked(&app), "Undo takes the mark away");
}

/// A label named like a supply of its drawing offers in its row's menu to be
/// connected to it. The label becomes the supply's symbol, the finding goes,
/// and Undo makes it a label again. Where a `.global` card joins the name's
/// labels on every drawing, one drawing's are not taken from the others.
#[test]
fn a_label_named_like_a_supply_is_connected_from_its_row_menu() {
    use rspice_app_workbench::workbench::framework::command_registry::ids;
    use rspice_design::schematic::design_note::{DesignNote, DesignNoteKind};
    use rspice_design::schematic::net_label::{NetLabelKind, SupplyGlyph};

    let mut app = design_app();
    let schematic = &mut app.state.model.schematic;
    let supply = NetLabelKind::supply(SupplyGlyph::Bar);
    let mut label = 0;
    for (x, kind) in [(40, supply), (200, NetLabelKind::Local)] {
        let part = schematic.add_component(ComponentType::Resistor, Point::new(x, 40));
        let mut parts = schematic.document().components.iter();
        let part = parts.find(|other| other.id == part).expect("placed");
        let at = part.terminal_positions()[0].1;
        label = schematic.add_net_label_with_kind(at, "VDD".to_owned(), kind);
    }
    schematic.clear_undo_history();

    let offers = |app: &mut crate::workbench::RSpiceApp| {
        app.state.sync_active_schematic_to_workspace();
        app.state
            .run_active_design_checks()
            .expect("the checks run");
        let content = &app.state.model.workspace.content;
        let subject = content.active_schematic_reference();
        let checked = DiagnosticInputs::DesignCheck { subject };
        let batch = app.state.model.diagnostics.batch(&checked);
        (batch.expect("the checks published").records.iter())
            .filter(|record| record.canonical.code.as_ref() == "DRC-SUPPLY-LABEL")
            .map(|record| record.verbs.iter().map(|verb| verb.label.clone()).collect())
            .collect::<Vec<Vec<String>>>()
    };
    assert_eq!(offers(&mut app), [["Follow", "Connect to the supply"]]);

    let harness = Harness::new();
    let frame =
        |app: &mut crate::workbench::RSpiceApp, input| app_frame(&harness.ctx, app, tall(input));
    let _ = frame(&mut app, egui::RawInput::default());
    let drawn = frame(&mut app, egui::RawInput::default());
    let row = right_click_on(&drawn, "Not connected to the VDD supply");
    let _ = frame(&mut app, row);
    let _ = frame(&mut app, egui::RawInput::default());
    let menu = frame(&mut app, egui::RawInput::default());
    let _ = frame(&mut app, click_exact(&menu, "Connect to the supply"));
    let kind = |app: &crate::workbench::RSpiceApp| {
        let mut labels = app.state.model.schematic.document().net_labels.iter();
        labels.find(|other| other.id == label).expect("drawn").kind
    };
    assert!(kind(&app).supply_glyph().is_some());
    assert_eq!(offers(&mut app), Vec::<Vec<String>>::new());

    app.execute_command_key(ids::UNDO);
    assert_eq!(kind(&app), NetLabelKind::Local);

    let shared = DesignNote::new(
        900,
        Point::new(400, 400),
        DesignNoteKind::SpiceDirective,
        ".global VDD",
    );
    let drawing = app.state.model.schematic.document_mut_for_test();
    drawing.design_notes.push(shared.expect("a directive"));
    assert_eq!(offers(&mut app), [Vec::<String>::new()]);
}

/// A finding that offers to mark a pin no-connect, on a part since deleted,
/// cannot be followed: its route is refused with the reason before it is
/// pressed, so the row and its verb are drawn greyed saying why.
#[test]
fn a_route_to_a_part_since_deleted_is_refused_with_its_reason() {
    use rspice_app_workbench::workbench::framework::workbench_host::ConsoleHost;

    let mut app = design_app();
    let part = app
        .state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(40, 40));
    app.state.model.schematic.clear_undo_history();
    app.state.sync_active_schematic_to_workspace();
    app.state
        .run_active_design_checks()
        .expect("the checks run");
    let subject = app
        .state
        .model
        .workspace
        .content
        .active_schematic_reference();
    let route = app
        .state
        .model
        .diagnostics
        .batch(&DiagnosticInputs::DesignCheck { subject })
        .expect("the checks published")
        .records
        .iter()
        .flat_map(|record| record.verbs.iter())
        .find_map(|verb| match &verb.route {
            route @ DiagnosticRoute::MarkNoConnect { component_id, .. }
                if *component_id == part =>
            {
                Some(route.clone())
            }
            _ => None,
        })
        .expect("an open pin of the part offers to mark it");
    assert_eq!(
        app.state.diagnostic_route_refusal(&route),
        None,
        "the part is drawn, so the route can be followed"
    );

    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(part);
    assert!(app.state.model.schematic.delete_selection());
    assert_eq!(
        app.state.diagnostic_route_refusal(&route).as_deref(),
        Some("That part is no longer in the drawing."),
    );
}

/// From the keyboard, Command-C copies the finding the table stands on, and
/// Shift+F10 opens its menu under it.
#[test]
fn command_c_copies_the_finding_stood_on_and_shift_f10_opens_its_menu() {
    let mut state = state_with_design_findings();
    let wire = reported(&state)[1];
    state.model.diagnostics.set_current_finding(Some(wire));
    let harness = Harness::new();
    harness.settle(&mut state);
    harness.focus_table();
    harness.settle(&mut state);

    let copied = harness.frame(
        &mut state,
        sized(egui::RawInput {
            events: vec![egui::Event::Copy],
            ..Default::default()
        }),
    );
    let row = listing(&state)
        .row(1)
        .map(|row| copy_of(&row))
        .expect("listed");
    assert!(row.contains("Wire ends open"), "precondition: {row:?}");
    assert_eq!(copied.copied.as_deref(), Some(row.as_str()));

    let _ = harness.frame(
        &mut state,
        keyed_with(egui::Key::F10, egui::Modifiers::SHIFT),
    );
    harness.settle(&mut state);
    let menu = harness.frame(&mut state, sized(egui::RawInput::default()));
    assert!(
        menu.exact("Waive\u{2026}").is_some() && menu.exact("Copy").is_some(),
        "Shift+F10 opens the menu of the finding stood on: {:?}",
        menu.texts,
    );
    let row = menu.cell("Wire ends open").expect("the row is printed");
    let copy = menu.exact_cell("Copy").expect("Copy is painted");
    assert!(
        copy.top() >= row.bottom() - 0.5,
        "the menu opens under the row it belongs to: {row:?} {copy:?}",
    );
}

/// The page drawn tall enough for the dock's rows under the canvas.
fn tall(input: egui::RawInput) -> egui::RawInput {
    sized_to(input, 720.0)
}
