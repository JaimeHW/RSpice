//! What the detail region offers for the current finding: the rule's own
//! words, the producer's fix, where the finding's batch stands, and the
//! other places the finding names.

use super::*;

/// Explain states the rule's own words, and is drawn only where the rule has
/// words of its own.
#[test]
fn explain_is_offered_only_where_the_rule_has_words() {
    let mut state = state_with_design_findings();
    state
        .model
        .diagnostics
        .set_current_finding(reported(&state).first().copied());

    let unopened = render(&mut state, sized(egui::RawInput::default()));
    assert!(
        unopened.has("Explain"),
        "a rule finding offers its rule: {:?}",
        unopened.texts,
    );
    state.workbench.problems_view.explain = true;
    let explained = render(&mut state, sized(egui::RawInput::default()));
    assert!(
        explained.has(
            rspice_design::drc::DrcViolationType::MissingParameter
                .rule()
                .explanation
        ),
        "Explain states the rule in the rule table's own words: {:?}",
        explained.texts,
    );

    // A failed run is not an instance of a rule, so there is nothing to state
    // and no control that says there is.
    let mut run = open_state();
    run.publish_run_failure("Transient", "Analysis failed: no convergence", None, 1);
    run.model
        .diagnostics
        .set_current_finding(reported(&run).first().copied());
    let rendered = render(&mut run, sized(egui::RawInput::default()));
    assert!(
        rendered.has("Analysis failed: no convergence"),
        "the failure is listed",
    );
    assert!(
        !rendered.has("Explain"),
        "nothing offers to state a rule that has no words",
    );
}

/// A fix is offered only where the producer populated one, and it is labelled
/// with the fix's own words.
#[test]
fn a_fix_is_offered_only_where_the_producer_offered_edits() {
    let mut state = open_state();
    netlist_finding_with_a_fix(&mut state);
    state
        .model
        .diagnostics
        .set_current_finding(reported(&state).first().copied());
    let offered = render(&mut state, sized(egui::RawInput::default()));
    assert!(
        offered.has("Replace with nch"),
        "the fix is offered in its own words: {:?}",
        offered.texts,
    );

    let mut rules = state_with_design_findings();
    rules
        .model
        .diagnostics
        .set_current_finding(reported(&rules).first().copied());
    let unoffered = render(&mut rules, sized(egui::RawInput::default()));
    assert!(
        !unoffered.has("Replace with"),
        "a producer that offered no edits gets no fix control",
    );
}

/// The detail region says where the finding's batch stands only where that
/// is news: a current finding states nothing, and a stale one says what moved.
#[test]
fn the_detail_region_states_where_the_batch_stands_only_when_it_is_not_current() {
    let mut state = state_with_design_findings();
    state
        .model
        .diagnostics
        .set_current_finding(reported(&state).first().copied());

    let current = render(&mut state, sized(egui::RawInput::default()));
    assert!(
        current.has("R1 has no resistance")
            && current.has("Missing parameter \u{00b7} DRC-MISSING-PARAMETER"),
        "precondition: the detail region is drawn: {:?}",
        current.texts,
    );
    assert!(
        current.exact("Current").is_none() && !current.has("Stale"),
        "a current finding has no standing line: {:?}",
        current.texts,
    );

    // Move the inputs under the batch. The finding keeps its row and now says
    // what moved rather than only that it is stale.
    state
        .model
        .workspace
        .content
        .design_rules
        .set_severity(
            rspice_design::drc::DrcViolationType::SymbolPinOffGrid,
            rspice_design::drc::DrcSeverity::Warning,
        )
        .expect("a severity the rule allows");
    let reason = {
        use rspice_app_state::workbench::app_state::diagnostic_store::listing::RowStanding;
        let listed = listing(&state);
        match listed.row(0).expect("the finding keeps its row").standing {
            RowStanding::Stale(reason) => reason,
            standing => panic!("the moved inputs stale the batch: {standing:?}"),
        }
    };
    let stale = render(&mut state, sized(egui::RawInput::default()));
    let line = format!("Stale · {reason}");
    assert!(
        stale.exact(&line).is_some(),
        "a stale finding states its producer's reason as it stands, {line:?}: {:?}",
        stale.texts,
    );
    assert!(
        stale.has("Stale Error"),
        "and its row says so in the severity column",
    );
    assert!(
        stale.has("Select one to see what moved") && !stale.has("Run the checks"),
        "the note under the rows names no remedy that only some producers take: {:?}",
        stale.texts,
    );
}

/// A document place a finding also names is listed, and is offered as a jump
/// only where something can resolve it: a finding whose own route names no
/// source bundle has no editor to open that document in, so it is stated.
#[test]
fn a_related_place_is_stated_even_where_it_cannot_be_followed() {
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
    state
        .model
        .diagnostics
        .set_current_finding(reported(&state).first().copied());

    let render = render(&mut state, sized(egui::RawInput::default()));
    assert!(
        render.has("M2 also drives it"),
        "the related place is stated: {:?}",
        render.texts,
    );
    assert!(
        render.exact("Go").is_none(),
        "and not offered as a jump nothing can resolve",
    );
}

/// A finding a line of a run's log states offers that line, and following it
/// asks for that run's log at that line. A finding no line states offers no
/// line at all, rather than a jump with nowhere to land.
#[test]
fn a_finding_a_runs_log_states_offers_that_line_and_one_no_line_states_offers_none() {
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
    let order = reported(&state);

    state.model.diagnostics.set_current_finding(Some(order[1]));
    let unstated = render(&mut state, sized(egui::RawInput::default()));
    assert!(
        unstated.has("raised silently") && !unstated.has(" log \u{00b7} line "),
        "a finding no line states names no line: {:?}",
        unstated.texts,
    );
    assert!(unstated.exact("Go").is_none(), "and offers no jump");

    state.model.diagnostics.set_current_finding(Some(order[0]));
    let harness = Harness::new();
    harness.settle(&mut state);
    let offered = harness.frame(&mut state, sized(egui::RawInput::default()));
    assert!(
        offered.has("Run 1 log \u{00b7} line 4"),
        "the line, counted as a reader counts: {:?}",
        offered.texts,
    );
    let go = offered.exact("Go").expect("the line is offered as a jump");
    let _ = harness.frame(&mut state, clicked(go + egui::vec2(3.0, 3.0)));
    assert_eq!(
        state.model.diagnostics.take_pending_route(),
        Some(DiagnosticRoute::RunLogLine {
            run_sequence: 1,
            line: 3,
        }),
    );
}

/// A sheet with objects outside its drawing area or on its title block is one
/// finding, however many objects it counts: one row, counted once, whose
/// headline names the title block. Its detail region states the breakdown in
/// full and offers Show first and Review all where other
/// findings offer Follow. The finding goes stale by the store's own rule when
/// the drawing moves under it, and leaves the page once the sheet is clear.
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
        assert_eq!(
            row.message,
            "4 objects lie outside the drawing area of ISO A4 or on its title block."
        );
        assert_eq!(
            row.details,
            "3 lie outside the border, and 1 overlaps the title block."
        );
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

    state
        .model
        .diagnostics
        .set_current_finding(reported(&state).first().copied());
    let harness = Harness::new();
    harness.settle(&mut state);
    let drawn = harness.frame(&mut state, sized(egui::RawInput::default()));
    assert!(
        drawn.has("3 lie outside the border, and 1 overlaps the title block."),
        "the detail region states the breakdown: {:?}",
        drawn.texts,
    );
    assert!(
        drawn.exact("Follow").is_none(),
        "the sheet's own actions stand where Follow would: {:?}",
        drawn.texts,
    );
    let first = drawn.exact("Show first").expect("Show first is offered");
    let _ = harness.frame(&mut state, clicked(first + egui::vec2(3.0, 3.0)));
    assert_eq!(
        state.model.diagnostics.take_pending_route(),
        Some(show_first)
    );
    let drawn = harness.frame(&mut state, sized(egui::RawInput::default()));
    let all = drawn
        .exact("Review all\u{2026}")
        .expect("Review all is offered");
    let _ = harness.frame(&mut state, clicked(all + egui::vec2(3.0, 3.0)));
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
/// detail says why a zener needs a model of its own and that Select all
/// reaches them, and offers Show first and Select all where Follow would
/// stand. No line is drawn for each zener under it, while the canvas still
/// marks every one of them as the finding's.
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
    let finding = {
        let listed = listing(&state);
        let zeners = (0..listed.len())
            .filter_map(|index| listed.row(index))
            .filter(|row| row.message.contains("zener"))
            .collect::<Vec<_>>();
        let [row] = zeners.as_slice() else {
            panic!("twelve zeners are one row: {:?}", zeners.len());
        };
        assert_eq!(
            row.message,
            "12 zener diodes have no model, so the design cannot run."
        );
        assert_eq!(
            row.details,
            "The standard SPICE diode has no breakdown voltage, so a zener diode needs a model \
             of its own. Press Select all, then choose a model in the inspector. It goes to every \
             selected part at once."
        );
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

    let drawn = render(&mut state, sized(egui::RawInput::default()));
    assert!(drawn.exact("Show first").is_some(), "{:?}", drawn.texts);
    assert!(drawn.exact("Select all").is_some(), "{:?}", drawn.texts);
    assert!(drawn.exact("Follow").is_none(), "{:?}", drawn.texts);
    assert!(
        !drawn.has("also has no model"),
        "no zener has a line of its own: {:?}",
        drawn.texts
    );
}

/// A pin nothing reaches is offered Mark no-connect beside Follow. Pressing it
/// marks that pin on the drawing, the next check no longer finds it open, and
/// Undo takes the mark away again.
#[test]
fn an_open_pin_is_marked_no_connect_from_its_row_and_undo_clears_it() {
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
                        component_id, pin, ..
                    } if *component_id == part => Some(pin.clone()),
                    _ => None,
                });
                (record.canonical.diagnostic_id, marks)
            })
            .collect::<Vec<_>>()
    };
    let found = open_pins(&app);
    assert_eq!(
        found.len(),
        2,
        "both ends of the resistor are open: {found:?}"
    );
    let (finding, Some(pin)) = found[0].clone() else {
        panic!("an open pin's finding offers to mark it: {found:?}");
    };
    {
        let listed = listing(&app.state);
        let row = (0..listed.len())
            .filter_map(|index| listed.row(index))
            .find(|row| row.verbs.len() == 2)
            .expect("an open pin's row is listed with its verbs");
        let labels: Vec<_> = row.verbs.iter().map(|verb| verb.label.as_str()).collect();
        assert_eq!(labels, ["Follow", "Mark no-connect"]);
    }

    app.state
        .model
        .diagnostics
        .set_current_finding(Some(finding));
    let harness = Harness::new();
    let _ = app_frame(&harness.ctx, &mut app, tall(egui::RawInput::default()));
    let drawn = app_frame(&harness.ctx, &mut app, tall(egui::RawInput::default()));
    assert!(drawn.exact("Follow").is_some(), "{:?}", drawn.texts);
    let mark = drawn
        .exact("Mark no-connect")
        .expect("the open pin's row offers Mark no-connect");
    let _ = app_frame(
        &harness.ctx,
        &mut app,
        tall(clicked(mark + egui::vec2(3.0, 3.0))),
    );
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
    assert!(marked(&app), "the press marked pin {pin} no-connect");

    app.state.sync_active_schematic_to_workspace();
    app.state
        .run_active_design_checks()
        .expect("the checks run");
    let found = open_pins(&app);
    assert_eq!(
        found.len(),
        1,
        "the marked pin is no longer found open, the other still is: {found:?}"
    );
    assert_ne!(found[0].1.as_deref(), Some(pin.as_str()));

    app.execute_command_key(
        rspice_app_workbench::workbench::framework::command_registry::ids::UNDO,
    );
    assert!(!marked(&app), "Undo takes the mark away");
}

/// The page drawn tall enough for the detail region under the dock's rows.
fn tall(input: egui::RawInput) -> egui::RawInput {
    sized_to(input, 720.0)
}
