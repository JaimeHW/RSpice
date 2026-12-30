//! The project symbol index, value hovers and quick fixes, over the
//! authenticated source closure.

use super::*;
use crate::workbench::code::tests::{SourceHarness, harness};
use crate::workbench::documents::netlist_document::NetlistTab;

#[test]
fn project_index_resolves_cross_file_definitions_and_references_case_insensitively() {
    let root = "root\n.include \"cell.inc\"\n.param gain=2\n.func shape(x)={x*gain}\nRgain in 0 gain\nX1 in out cell gain={shape(gain)}\n.end\n";
    let include = ".subckt CELL in out params: gain=1\n.param local=2\nXBUF in out leaf\n.ends CELL\n.subckt LEAF in out\nR1 in out 1k\n.ends LEAF\n";
    let locator = crate::state::SourceLocator::try_new("cell.inc", "cell.inc").unwrap();
    let dependency = crate::state::DependencyMetadata::unresolved_direct_to(0, "cell.inc", locator)
        .unwrap()
        .resolve_utf8(include.as_bytes().to_vec())
        .unwrap();
    let provenance = crate::state::GeneratedProvenance::try_new(
        "language-index-test",
        crate::state::GenerationInput::new(
            crate::product::ObjectRevision::INITIAL,
            crate::state::content_digest("language-index-input"),
        ),
    )
    .unwrap();
    let artifact = crate::state::GeneratedArtifact::try_from_utf8(
        provenance,
        root.as_bytes().to_vec(),
        vec![dependency],
        Vec::new(),
    )
    .unwrap();
    let document = crate::state::NetlistDocument::from_generated(
        crate::state::NetlistDocumentId::new(),
        artifact,
    )
    .unwrap();

    let index = NetlistProjectIndex::build(NetlistRoot::Generated, &document_texts(&document));

    let definitions = index.definitions_named("cell");
    assert_eq!(definitions.len(), 1);
    assert_eq!(
        definitions[0].definition.dependency_identity.as_deref(),
        Some("cell.inc")
    );
    assert_eq!(
        index.references_named("CELL").len(),
        2,
        "the X instance and matching .ends card are both semantic references"
    );
    assert_eq!(index.deck().files().len(), 2);
}

/// The build of a text that has moved on can end after the build of the
/// newer text. Its node names do not take the place of the newer ones, which
/// the completion list and the navigator would then show until the next edit.
#[test]
fn an_older_build_that_ends_last_leaves_the_newer_node_names() {
    let deck = |node: &str| {
        vec![IndexText {
            dependency_identity: None,
            checked_alias: None,
            display_name: "deck.cir".to_owned(),
            path: "deck.cir".into(),
            text: crate::state::RevisedText::new(format!("* nodes\nR1 {node} 0 1k\n.end\n")),
            owner: "deck.cir".into(),
            read_at: Arc::from([]),
        }]
    };
    let first = NetlistProjectIndex::build(NetlistRoot::Deck, &deck("first"));
    let (older, newer) = (first.tables.turn(), first.tables.turn());
    let newest = first.edited(NetlistRoot::Deck, &deck("newest"), newer, None);
    let late = first.edited(NetlistRoot::Deck, &deck("older"), older, None);
    assert!(
        Arc::ptr_eq(&newest.tables, &late.tables),
        "both were built from the first, whose tables they share"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while newest.tables.state.lock().expect("the tables").building {
        assert!(std::time::Instant::now() < deadline, "the tables are built");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let tables = newest.tables();
    let node = |name: &str| tables.position_of(NameList::Nodes, 0, name);
    assert!(node("newest").is_some());
    assert!(node("older").is_none());
}

#[test]
fn verilog_a_sources_stay_out_of_the_spice_project_index() {
    let root =
        "root\n.veriloga \"device.va\"\n.include \"cell.inc\"\nX1 a 0 device\nX2 a 0 cell\n.end\n";
    let device = "`include \"macros.va\"\nmodule device(a, b);\nendmodule\n";
    let macros = "XCLIP = 1;\nXLIMIT = 2;\n.param hidden=1\n";
    let cell = ".include \"leaf.inc\"\n.subckt cell a b\nR1 a b 1k\n.ends cell\n";
    let leaf = ".subckt leaf a b\nR1 a b 1k\n.ends leaf\n";
    let locator = |name: &str| crate::state::SourceLocator::try_new(name, name).expect("a locator");
    let dependencies = vec![
        crate::state::DependencyMetadata::unresolved_direct_to(
            0,
            "device.va",
            locator("device.va"),
        )
        .unwrap()
        .resolve_utf8(device.as_bytes().to_vec())
        .unwrap(),
        crate::state::DependencyMetadata::unresolved_transitive_to(
            locator("device.va"),
            0,
            "macros.va",
            locator("macros.va"),
        )
        .unwrap()
        .resolve_utf8(macros.as_bytes().to_vec())
        .unwrap(),
        crate::state::DependencyMetadata::unresolved_direct_to(1, "cell.inc", locator("cell.inc"))
            .unwrap()
            .resolve_utf8(cell.as_bytes().to_vec())
            .unwrap(),
        crate::state::DependencyMetadata::unresolved_transitive_to(
            locator("cell.inc"),
            0,
            "leaf.inc",
            locator("leaf.inc"),
        )
        .unwrap()
        .resolve_utf8(leaf.as_bytes().to_vec())
        .unwrap(),
    ];
    let provenance = crate::state::GeneratedProvenance::try_new(
        "language-veriloga-index-test",
        crate::state::GenerationInput::new(
            crate::product::ObjectRevision::INITIAL,
            crate::state::content_digest("language-veriloga-index-input"),
        ),
    )
    .unwrap();
    let artifact = crate::state::GeneratedArtifact::try_from_utf8(
        provenance,
        root.as_bytes().to_vec(),
        dependencies,
        Vec::new(),
    )
    .unwrap();
    let document = crate::state::NetlistDocument::from_generated(
        crate::state::NetlistDocumentId::new(),
        artifact,
    )
    .unwrap();

    let index = NetlistProjectIndex::build(NetlistRoot::Generated, &document_texts(&document));

    let instances = index
        .deck()
        .symbols()
        .filter(|symbol| {
            symbol.kind() == DeckSymbolKind::Instance && symbol.name().starts_with(['X', 'x'])
        })
        .map(|symbol| symbol.name().into_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        instances,
        ["X1", "X2"],
        "only the deck's own subcircuit instances"
    );
    assert!(index.definitions_named("hidden").is_empty());
    assert!(
        index.deck().definitions().all(|symbol| {
            !index
                .file_name(
                    symbol.file(),
                    crate::workbench::MessageCatalog::new(
                        crate::workbench::UiTextLocale::EnglishUnitedStates,
                    ),
                )
                .ends_with(".va")
        }),
        "find-symbol must not reach Verilog-A text"
    );
    assert_eq!(index.definitions_named("cell").len(), 1);
    assert_eq!(
        index.definitions_named("leaf").len(),
        1,
        "a SPICE include of a SPICE include is still SPICE"
    );
    assert_eq!(index.deck().files().len(), 3);
    assert_eq!(
        document.dependencies().len(),
        4,
        "the Includes rows read the dependencies, which stay"
    );
}

#[test]
fn project_index_resolves_model_references_across_spice_device_families() {
    let source = "models\n\
.model DMOD D\n\
.model QMOD NPN\n\
.model MMOD NMOS\n\
.model RMOD R\n\
.model SMOD SW\n\
D1 a 0 dmod\n\
Q1 c b e substrate qmod area=2\n\
M1 d g s b mmod l=1u\n\
R1 a b rmod l=1u\n\
R2 b 0 resistance_value\n\
S1 a b c d smod\n\
.end\n";
    let provenance = crate::state::GeneratedProvenance::try_new(
        "language-model-reference-test",
        crate::state::GenerationInput::new(
            crate::product::ObjectRevision::INITIAL,
            crate::state::content_digest("language-model-reference-input"),
        ),
    )
    .unwrap();
    let artifact = crate::state::GeneratedArtifact::try_from_utf8(
        provenance,
        source.as_bytes().to_vec(),
        Vec::new(),
        Vec::new(),
    )
    .unwrap();
    let document = crate::state::NetlistDocument::from_generated(
        crate::state::NetlistDocumentId::new(),
        artifact,
    )
    .unwrap();

    let index = NetlistProjectIndex::build(NetlistRoot::Generated, &document_texts(&document));

    for name in ["dmod", "qmod", "mmod", "rmod", "smod"] {
        assert_eq!(
            index.references_named(name).len(),
            1,
            "expected exactly one semantic reference to {name}"
        );
    }
    assert!(index.references_named("resistance_value").is_empty());
}

#[test]
fn project_index_tracks_parameter_and_function_expression_references() {
    let source = "expressions\n\
.param base=1k gain = {base*2}\n\
.func shape(x)={x*gain}\n\
R1 out 0 gain\n\
B1 y 0 V={shape(V(out))*gain}\n\
.end\n";
    let provenance = crate::state::GeneratedProvenance::try_new(
        "language-expression-reference-test",
        crate::state::GenerationInput::new(
            crate::product::ObjectRevision::INITIAL,
            crate::state::content_digest("language-expression-reference-input"),
        ),
    )
    .unwrap();
    let artifact = crate::state::GeneratedArtifact::try_from_utf8(
        provenance,
        source.as_bytes().to_vec(),
        Vec::new(),
        Vec::new(),
    )
    .unwrap();
    let document = crate::state::NetlistDocument::from_generated(
        crate::state::NetlistDocumentId::new(),
        artifact,
    )
    .unwrap();

    let index = NetlistProjectIndex::build(NetlistRoot::Generated, &document_texts(&document));

    assert_eq!(index.definitions_named("base").len(), 1);
    assert_eq!(index.definitions_named("gain").len(), 1);
    assert_eq!(index.definitions_named("shape").len(), 1);
    assert_eq!(
        index.references_named("base").len(),
        1,
        "indexed references were {:?}",
        index.references_named("base")
    );
    assert_eq!(index.references_named("gain").len(), 3);
    assert_eq!(index.references_named("shape").len(), 1);
    assert!(index.references_named("x").is_empty());
    assert!(index.references_named("out").is_empty());
}

#[test]
fn go_to_definition_lands_on_the_definition_in_the_file_that_holds_it() {
    let mut harness = harness();
    crate::workbench::documents::netlist_document::fixtures::seed_deck_with_include(
        &mut harness.model,
        &mut harness.state.netlist,
    );
    let root = crate::workbench::documents::netlist_document::fixtures::ROOT;
    harness.state.netlist.cursor_char_index = root.find("rmodel").expect("a read") + 2;

    let said = go_to_definition_at_cursor_in(
        &mut harness.model,
        &mut harness.state.netlist,
        &mut harness.state.netlist_open_documents,
        &mut harness.wb,
    )
    .expect("the definition opens");

    assert_eq!(said, "Opened definition of rmodel");
    assert_eq!(
        harness.state.netlist.front.include(),
        Some(crate::workbench::documents::netlist_document::fixtures::DECK_INCLUDE)
    );
    assert_eq!(harness.state.netlist.requested_line, Some(1));
}

#[test]
fn go_to_definition_inside_a_subcircuit_lands_on_its_own_parameter() {
    let deck = "cell deck
.param gain=5
.subckt cell a b params: gain=1
R1 a b
+ {gain}
.ends cell
R2 a 0 {gain}
.end
";
    let provenance = crate::state::GeneratedProvenance::try_new(
        "language-scope-test",
        crate::state::GenerationInput::new(
            crate::product::ObjectRevision::INITIAL,
            crate::state::content_digest("language-scope-input"),
        ),
    )
    .unwrap();
    let artifact = crate::state::GeneratedArtifact::try_from_utf8(
        provenance,
        deck.as_bytes().to_vec(),
        Vec::new(),
        Vec::new(),
    )
    .unwrap();
    let mut harness = harness();
    harness.model.netlist_artifacts.generated_document = Some(
        crate::state::NetlistDocument::from_generated(
            crate::state::NetlistDocumentId::new(),
            artifact,
        )
        .unwrap(),
    );
    harness.state.netlist.set_front(NetlistTab::Generated);
    harness
        .model
        .simulation
        .source
        .netlist_content
        .set(deck.to_owned());
    let mut go_to = |needle: &str| {
        harness.state.netlist.cursor_char_index =
            deck.find(needle).expect("a read") + needle.find("gain").expect("a name") + 1;
        go_to_definition_at_cursor_in(
            &mut harness.model,
            &mut harness.state.netlist,
            &mut harness.state.netlist_open_documents,
            &mut harness.wb,
        )
        .expect("the definition opens");
        harness.state.netlist.requested_line
    };

    // The read on the continuation line binds the formal on the .subckt line.
    assert_eq!(go_to("+ {gain}"), Some(3));
    // The same name outside the subcircuit binds the deck's own.
    assert_eq!(go_to("R2 a 0 {gain}"), Some(2));
}

/// An ASCII deck, so a byte offset found with `find` is also the character
/// index the editor reports for a pointer over that byte.
const HOVER_DECK: &str = "hover\n\
.param w=2u\n\
.param l={w*3}\n\
M1 d g s b nch W={w} L={l*2}\n\
.param third={1/3}\n\
.param bad={nope*2}\n\
.end\n";

/// A hover on a name says what the engine binds it to: the definition's file
/// and line, and the references the deck's index binds to that definition,
/// so a subcircuit's own parameter of the same name is neither shown nor
/// counted.
#[test]
fn a_hover_names_the_definition_a_name_is_bound_to_and_its_references() {
    let deck = "hover deck\n\
                .include \"models/resistor.inc\"\n\
                .param w=1\n\
                .subckt amp in out w=2\n\
                R1 in out {w}\n\
                .ends amp\n\
                X1 a b amp\n\
                R2 a 0 {w*2}\n\
                C1 b 0 {w}\n\
                .end\n";
    let mut harness = harness();
    crate::workbench::documents::netlist_document::fixtures::seed_deck(
        &mut harness.model,
        &mut harness.state.netlist,
        deck,
        "* models\n",
    );
    let index = project_index_now(&harness.model, &mut harness.state.netlist).expect("an index");
    let file = index.file_name(0, harness.wb.messages()).into_owned();
    let at = |needle: &str| deck.find(needle).expect("the deck writes it") + 1;

    let messages = harness.wb.messages();
    let text = RevisedText::from(deck);
    let hover = |char_index| index.hover_at(None, &text, char_index, messages);
    assert_eq!(
        hover(at("{w*2}")),
        Some(ProjectSymbolHover {
            title: "Parameter w".to_owned(),
            detail: format!("= 1 · {file} line 3 · 2 references"),
        })
    );
    assert_eq!(
        hover(at("{w}\n.ends")),
        Some(ProjectSymbolHover {
            title: "Parameter w".to_owned(),
            detail: format!("= 2 · {file} line 4 · 1 reference"),
        })
    );
    assert_eq!(
        hover(at("amp\nR2")),
        Some(ProjectSymbolHover {
            title: "Subcircuit amp".to_owned(),
            detail: format!("Ports in out · {file} line 4 · 2 references"),
        })
    );
    // Text the index was not built from has no hover.
    assert_eq!(
        index.hover_at(None, &RevisedText::from("other text"), 1, messages),
        None
    );
}

/// The signature help shown with the caret at the first `needle` of `deck`,
/// plus `offset` characters: its title and detail, or the refusal.
fn signature_at(
    harness: &mut SourceHarness,
    deck: &str,
    needle: &str,
    offset: usize,
) -> Result<(String, String), String> {
    harness.state.netlist.cursor_char_index =
        deck.find(needle).expect("the deck writes it") + offset;
    let messages = harness.wb.messages();
    show_signature_help_at_cursor(&harness.model, &mut harness.state.netlist, messages)?;
    let shown = &harness.state.netlist.signature_help;
    Ok((shown.title.clone(), shown.detail.clone()))
}

/// Anywhere on an instance's line, signature help shows the subcircuit the
/// instance calls, with its ports and parameters, from the include that
/// defines it.
#[test]
fn signature_help_shows_the_ports_and_parameters_of_a_subcircuit_an_include_defines() {
    let deck = "signature deck\n\
                .include \"models/resistor.inc\"\n\
                X1 a b cell gain=3\n\
                X2 a b missing\n\
                .op\n\
                .end\n";
    let include = ".subckt cell in out params: gain=1\nR1 in out {gain}\n.ends cell\n";
    let mut harness = harness();
    crate::workbench::documents::netlist_document::fixtures::seed_deck(
        &mut harness.model,
        &mut harness.state.netlist,
        deck,
        include,
    );
    let shown = Ok((
        "Subcircuit cell".to_owned(),
        "Ports in out · Parameters gain=1 · resistor.inc line 1".to_owned(),
    ));

    // On a node, on the subcircuit's name and on the instance's own name.
    assert_eq!(signature_at(&mut harness, deck, "X1 a", 3), shown);
    assert_eq!(signature_at(&mut harness, deck, "cell gain", 1), shown);
    assert_eq!(signature_at(&mut harness, deck, "X1 a", 0), shown);
    assert_eq!(
        signature_at(&mut harness, deck, "X2 a", 3),
        Err("Nothing in scope defines missing.".to_owned())
    );
}

/// A subcircuit defined inside another shadows one of the same name for the
/// instances in that other's body, so each call shows the ports and
/// parameters of the definition it binds.
#[test]
fn signature_help_shows_the_subcircuit_the_callers_scope_binds() {
    let deck = "shadow deck\n\
                .include \"models/resistor.inc\"\n\
                .subckt leaf a b\n\
                R1 a b 1k\n\
                .ends leaf\n\
                .subckt outer x y\n\
                .subckt leaf p q r w=2\n\
                R1 p q {w}\n\
                .ends leaf\n\
                X2 x y 0 leaf\n\
                .ends outer\n\
                X1 n1 n2 leaf\n\
                .op\n\
                .end\n";
    let mut harness = harness();
    crate::workbench::documents::netlist_document::fixtures::seed_deck(
        &mut harness.model,
        &mut harness.state.netlist,
        deck,
        "* models\n",
    );
    let file = project_index_now(&harness.model, &mut harness.state.netlist)
        .expect("an index")
        .file_name(0, harness.wb.messages())
        .into_owned();

    assert_eq!(
        signature_at(&mut harness, deck, "X2 x", 3),
        Ok((
            "Subcircuit leaf".to_owned(),
            format!("Ports p q r · Parameters w=2 · {file} line 7"),
        ))
    );
    assert_eq!(
        signature_at(&mut harness, deck, "X1 n1", 3),
        Ok((
            "Subcircuit leaf".to_owned(),
            format!("Ports a b · {file} line 3"),
        ))
    );
}

fn hover_state() -> SourceHarness {
    let mut harness = harness();
    harness
        .model
        .simulation
        .source
        .netlist_content
        .set(HOVER_DECK.to_owned());
    harness
}

/// [`value_hover_at_in`] over the parts of `state` it reads.
fn value_hover_at(harness: &mut SourceHarness, deck: &str, at: usize) -> Option<NetlistValueHover> {
    let netlist = &mut harness.state.netlist;
    value_hover_at_in(
        &egui::Context::default(),
        &harness.model,
        netlist,
        harness.wb.messages(),
        &RevisedText::from(deck),
        at,
        false,
    )
}

fn hover_at(harness: &mut SourceHarness, needle: &str, offset: usize) -> Option<NetlistValueHover> {
    let index = HOVER_DECK.find(needle).expect("deck contains the token") + offset;
    value_hover_at(harness, HOVER_DECK, index)
}

#[test]
fn value_hover_evaluates_a_parameter_definition_and_an_element_expression() {
    let mut harness = hover_state();

    let definition = hover_at(&mut harness, ".param l=", 7).expect("definition hover");
    assert_eq!(definition.token, "l");
    assert_eq!(definition.value.as_deref(), Some("6u"));
    assert_eq!(definition.detail, None, "a definition is one line");

    let expression = hover_at(&mut harness, "L={l*2}", 2).expect("expression hover");
    assert_eq!(expression.token, "{l*2}");
    assert_eq!(expression.value.as_deref(), Some("12u"));
}

#[test]
fn value_hover_names_the_line_a_reference_is_defined_on() {
    let mut harness = hover_state();

    let reference = hover_at(&mut harness, "{w*3}", 1).expect("reference hover");

    assert_eq!(reference.token, "w");
    assert_eq!(reference.value.as_deref(), Some("2u"));
    assert_eq!(reference.detail.as_deref(), Some("defined line 2"));
}

/// A reader above a redefinition hovers the value the engine binds there,
/// the last definition's, as every ngspice-46 reader does.
#[test]
fn value_hover_over_a_reader_above_a_redefinition_shows_the_final_value() {
    let deck = "hover\n.param w=1u\nM1 d g s b nch W={w}\n.param w=2u\n.end\n";
    let mut harness = harness();
    harness
        .model
        .simulation
        .source
        .netlist_content
        .set(deck.to_owned());
    let mut hover = |needle: &str| {
        let index = deck.find(needle).expect("deck contains the token");
        value_hover_at(&mut harness, deck, index).expect("hover")
    };

    let reader = hover("w}");
    assert_eq!(reader.token, "w");
    assert_eq!(reader.value.as_deref(), Some("2u"));
    assert_eq!(reader.detail.as_deref(), Some("defined line 4"));

    let superseded = hover("w=1u");
    assert_eq!(superseded.token, "w");
    assert_eq!(
        superseded.value.as_deref(),
        Some("2u"),
        "a superseded definition binds nothing"
    );
    assert_eq!(superseded.detail.as_deref(), Some("defined line 4"));

    let binding = hover("w=2u");
    assert_eq!(binding.value.as_deref(), Some("2u"));
    assert_eq!(
        binding.detail, None,
        "the binding definition is the one shown"
    );
}

#[test]
fn value_hover_shows_the_raw_number_when_engineering_notation_would_round() {
    let mut harness = hover_state();

    let rounded = hover_at(&mut harness, ".param third=", 7).expect("hover");

    assert_eq!(rounded.token, "third");
    assert_eq!(
        rounded.value.as_deref(),
        Some("0.3333333333333333"),
        "333.333m does not re-parse to the evaluated value"
    );
}

/// A sub-femto value used to lose its engineering notation here. The
/// formatter spelled the decade below femto `a`, the parser read that `a`
/// as a unit rather than as atto, the round trip failed, and the hover
/// fell back to `0.000000000000000001` — eighteen zeros a reader has to
/// count. The formatter now writes the exponent, the parser reads it back
/// exactly, and the hover shows what was written.
#[test]
fn value_hover_shows_a_sub_femto_value_as_the_exponent_that_round_trips() {
    assert_eq!(format_hover_value(1e-18), "1e-18");
    assert_eq!(format_hover_value(-2.5e-20), "-2.5e-20");
    assert_eq!(format_hover_value(1e-15), "1f", "femto still has a suffix");
}

#[test]
fn value_hover_states_why_an_undefined_reference_has_no_value() {
    let mut harness = hover_state();

    let undefined = hover_at(&mut harness, "{nope*2}", 1).expect("hover");

    assert_eq!(undefined.token, "nope");
    assert_eq!(undefined.value, None);
    let detail = undefined.detail.expect("a reason");
    assert!(
        detail.to_ascii_lowercase().contains("nope")
            && detail.contains("no definition visible here"),
        "unhelpful reason: {detail}"
    );
}

#[test]
fn value_hover_answers_a_repeated_pointer_position_from_retained_state() {
    let mut harness = hover_state();
    let definition = HOVER_DECK.find(".param l=").unwrap() + 7;
    let expression = HOVER_DECK.find("L={l*2}").unwrap() + 2;

    let first = value_hover_at(&mut harness, HOVER_DECK, definition).expect("hover");

    // Blank the retained span index. A pointer that has not moved must
    // still answer, which it can only do without consulting it.
    harness
        .state
        .netlist
        .value_index
        .as_mut()
        .unwrap()
        .blank_map();
    assert_eq!(
        value_hover_at(&mut harness, HOVER_DECK, definition).as_ref(),
        Some(&first)
    );
    assert_eq!(
        value_hover_at(&mut harness, HOVER_DECK, expression),
        None,
        "a pointer that moved does read the index, so a blank one answers nothing"
    );

    // An edit bumps the revision, which is the only thing that rebuilds it.
    harness.state.netlist.revision += 1;
    assert_eq!(
        value_hover_at(&mut harness, HOVER_DECK, expression)
            .and_then(|hover| hover.value)
            .as_deref(),
        Some("12u")
    );
}

#[test]
fn value_hover_declines_a_unified_comparison_document() {
    let mut harness = hover_state();
    harness.state.netlist.front =
        crate::workbench::documents::netlist_document::NetlistTab::Compare {
            left: crate::workbench::documents::netlist_document::CompareSide::PreviousGenerated(0),
            right: crate::workbench::documents::netlist_document::CompareSide::Generated,
        };

    assert_eq!(hover_at(&mut harness, ".param l=", 7), None);
}

#[test]
fn cursor_symbol_is_unicode_indexed_and_accepts_spice_identifier_punctuation() {
    let source = "R1 n1 0 model_name$1\n";
    let cursor = source.find("name").unwrap() + 2;
    assert_eq!(
        symbol_at_cursor(&RevisedText::from(source), cursor),
        Some("model_name$1".to_owned())
    );
}

const FIX_DECK: &str = "quick fix\nV1 out 0 1\nR1 out 0 1kk\n.op\n.end\n";

/// The open deck, validated as the editor validates it: one finding on
/// `1kk` whose fix is bound to this exact revision and buffer. Returns the
/// finding's identity.
fn validated_fix_state() -> (SourceHarness, uuid::Uuid) {
    let mut harness = harness();
    harness
        .state
        .netlist
        .decks
        .put(crate::workbench::documents::deck_files::OpenDeck::in_memory("C:/p/fix.sp", FIX_DECK));
    let deck_id = harness
        .state
        .netlist
        .decks
        .first()
        .expect("a deck is open")
        .id;
    assert!(crate::workbench::documents::deck_files::show_deck(
        &mut harness.model,
        &mut harness.state.netlist,
        deck_id
    ));
    harness.state.netlist.revision = 7;

    let start = FIX_DECK.find("1kk").unwrap();
    let mut diagnostic = crate::state::netlist_diagnostics::Diagnostic::error("unknown suffix kk");
    diagnostic.fix = Some(crate::state::netlist_diagnostics::DiagnosticFix {
        label: "Replace with 1k".to_owned(),
        span: start..start + 3,
        replacement: "1k".to_owned(),
        add_file: None,
    });
    let mut diagnostic = diagnostic.with_line(Some(2));
    diagnostic.bind_validation(7, &crate::state::content_digest(FIX_DECK).to_string());
    let finding = diagnostic.canonical.diagnostic_id;
    harness.state.netlist.diagnostics = Arc::new(
        crate::state::netlist_diagnostics::NetlistDiagnosticCollection::try_new(
            vec![diagnostic],
            FIX_DECK,
        )
        .unwrap(),
    );
    (harness, finding)
}

/// Pressing a fix twice from the Problems page, with the editor off
/// screen and so nothing marking the finding stale, applies it once. The
/// second press is refused rather than rewriting the bytes that moved
/// into the first press's range.
#[test]
fn a_quick_fix_pressed_twice_applies_once() {
    let (mut harness, finding) = validated_fix_state();

    apply_quick_fix_for_finding(
        &mut harness.model,
        &mut harness.state.netlist,
        finding,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
    )
    .expect("the fix applies to its own bytes");
    let fixed = FIX_DECK.replace("1kk", "1k");
    assert_eq!(harness.model.simulation.source.netlist_content, fixed);
    assert!(
        harness
            .state
            .netlist
            .diagnostics
            .iter()
            .all(crate::state::netlist_diagnostics::Diagnostic::is_current),
        "precondition: nothing marked the finding stale between the presses",
    );

    let refused = apply_quick_fix_for_finding(
        &mut harness.model,
        &mut harness.state.netlist,
        finding,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
    )
    .expect_err("a second press has no bytes of its own left to fix");
    assert!(refused.contains("has changed"), "{refused}");
    assert_eq!(
        harness.model.simulation.source.netlist_content, fixed,
        "the refused press leaves the source exactly as the first one left it",
    );
}

/// A refused fix says why in the page's own words. The text is checked as
/// it is typed, so no refusal sends the reader to a Validate the page no
/// longer has.
#[test]
fn a_refused_quick_fix_does_not_ask_for_a_validate_the_page_no_longer_has() {
    let (mut harness, finding) = validated_fix_state();
    let gone = apply_quick_fix_for_finding(
        &mut harness.model,
        &mut harness.state.netlist,
        uuid::Uuid::new_v4(),
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
    )
    .expect_err("no finding has that identity");
    harness.state.netlist.revision += 1;
    let moved = apply_quick_fix_for_finding(
        &mut harness.model,
        &mut harness.state.netlist,
        finding,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
    )
    .expect_err("the text moved on since the finding");
    for refusal in [gone, moved] {
        assert!(!refusal.to_lowercase().contains("validat"), "{refusal}");
    }
}

/// Any edit between validation and the press refuses the fix: one that
/// moves the revision, and one that replaces the bytes without moving it.
#[test]
fn a_quick_fix_is_refused_after_an_intervening_edit() {
    let (mut harness, finding) = validated_fix_state();
    let edited = format!("* note\n{FIX_DECK}");
    harness
        .model
        .simulation
        .source
        .netlist_content
        .set(edited.clone());
    harness.state.netlist.revision += 1;
    assert!(
        apply_quick_fix_for_finding(
            &mut harness.model,
            &mut harness.state.netlist,
            finding,
            crate::workbench::MessageCatalog::new(
                crate::workbench::UiTextLocale::EnglishUnitedStates
            )
        )
        .is_err()
    );
    assert_eq!(harness.model.simulation.source.netlist_content, edited);

    let (mut harness, finding) = validated_fix_state();
    harness
        .model
        .simulation
        .source
        .netlist_content
        .set(edited.clone());
    assert!(
        apply_quick_fix_for_finding(
            &mut harness.model,
            &mut harness.state.netlist,
            finding,
            crate::workbench::MessageCatalog::new(
                crate::workbench::UiTextLocale::EnglishUnitedStates
            )
        )
        .is_err(),
        "the digest refuses bytes a writer replaced without moving the revision",
    );
    assert_eq!(harness.model.simulation.source.netlist_content, edited);
}

/// An edit that moves the revision and leaves the bytes as they were —
/// typed and undone — still refuses the fix: the digest alone would let
/// it through, so the revision is what refuses it.
#[test]
fn a_quick_fix_is_refused_when_only_the_revision_moved() {
    let (mut harness, finding) = validated_fix_state();
    harness.state.netlist.revision += 1;
    let refused = apply_quick_fix_for_finding(
        &mut harness.model,
        &mut harness.state.netlist,
        finding,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
    )
    .expect_err("the finding was validated at an earlier revision");
    assert!(refused.contains("has changed"), "{refused}");
    assert_eq!(harness.model.simulation.source.netlist_content, FIX_DECK);
}

/// The caret's preferred fix is offered only for the revision it was
/// validated at, so the command that applies it is not offered for a fix
/// it would refuse.
#[test]
fn the_preferred_fix_is_withdrawn_when_only_the_revision_moved() {
    let (mut harness, _) = validated_fix_state();
    harness.state.netlist.cursor_line = 2;
    assert!(
        preferred_quick_fix_available(&harness.state.netlist),
        "precondition: the caret is on the finding's line",
    );
    harness.state.netlist.revision += 1;
    assert!(!preferred_quick_fix_available(&harness.state.netlist));
}

/// A deck whose `amp` writes a resistor, an instance of `leaf`, an instance
/// of itself and a subcircuit of its own.
pub(crate) const NESTED: &str = "nested\nX1 a b amp\nR0 a 0 1k\n.subckt amp a b\nR1 a b 1k\nX2 a b leaf\nXA a b amp\n.subckt inner a b\nR9 a b 1\n.ends inner\n.ends amp\n.subckt leaf a b\nR2 a b 2k\n.ends leaf\n.end\n";

#[test]
fn an_instance_opens_into_its_subcircuits_own_instances_one_level() {
    let index = NetlistProjectIndex::of_generated_text(NESTED);
    let amp = index.subcircuit_of(None, 2, "x1").expect("X1 is an amp");
    assert!(
        index.subcircuit_of(None, 3, "R0").is_none(),
        "a resistor opens nothing"
    );

    let rows = index.instances_of(amp);
    assert_eq!(
        rows.iter()
            .map(|row| (row.name.as_str(), row.detail.as_str(), row.location.line))
            .collect::<Vec<_>>(),
        [("R1", "1k", 5), ("X2", "leaf", 6), ("XA", "amp", 7)],
        "the body's own instances, not those of the subcircuit it defines"
    );
    assert_eq!(rows[2].opens, Some(amp), "amp within itself");
    let leaf = rows[1].opens.expect("X2 is a leaf");
    assert_eq!(
        index
            .instances_of(leaf)
            .iter()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>(),
        ["R2"]
    );
}

/// A name an included file defines hovers with the value the engine reads:
/// the definition read last, wherever it is, and what reads it here. One
/// that only a run can decide says where it is and gives no number.
#[test]
fn value_hover_reads_a_parameter_an_include_defines() {
    const DECK: &str = "corners\n.param w=1u\n.param area={w*2}\n.include corner.inc\n\
                        R1 a 0 {area}\nR2 a 0 {gain*w}\nR3 a 0 {fast}\n.end\n";
    const CORNER: &str = ".param w=2u\n.param gain=3\n.if (1)\n.param fast=4\n.endif\n";
    let index = NetlistProjectIndex::of_generated_texts(DECK, &[("corner.inc", CORNER)]);
    let buffer = RevisedText::from(DECK);
    let mut values = CachedValueIndex::of(0, true, Arc::new(ValueMap::build(&buffer, None)));
    let messages = harness().wb.messages();
    for (at, token, value, detail) in [
        (
            "w=1u",
            "w",
            Some("2u"),
            "w is defined in corner.inc, line 1",
        ),
        (
            "area}",
            "area",
            Some("4u"),
            "w is defined in corner.inc, line 1",
        ),
        (
            "*w}",
            "{gain*w}",
            Some("6u"),
            "gain is defined in corner.inc, line 2",
        ),
        (
            "fast}",
            "fast",
            None,
            "fast is defined in corner.inc, line 4",
        ),
    ] {
        let hover = values
            .resolve_across(
                &index,
                None,
                &buffer,
                DECK.find(at).expect("in the deck"),
                messages,
            )
            .unwrap_or_else(|| panic!("{at}: no answer"));
        assert_eq!(hover.token, token);
        assert_eq!(hover.value.as_deref(), value, "{at}");
        assert_eq!(hover.detail.as_deref(), Some(detail), "{at}");
    }
}

/// A parameter the deck sets again after the line that includes a file is
/// the deck's: the value the file gives it is not the one a run reads.
#[test]
fn value_hover_reads_a_parameter_the_deck_sets_after_an_include() {
    const DECK: &str =
        "gain\n.include corner.inc\n.param w=1u\nR1 a 0 {w}\nR2 a 0 {gain*w}\n.end\n";
    const CORNER: &str = ".param w=2u\n.param gain=3\n";
    let index = NetlistProjectIndex::of_generated_texts(DECK, &[("corner.inc", CORNER)]);
    let buffer = RevisedText::from(DECK);
    let mut values = CachedValueIndex::of(0, true, Arc::new(ValueMap::build(&buffer, None)));
    let messages = harness().wb.messages();
    let at = DECK.find("w}").expect("in the deck");
    assert_eq!(
        values.resolve_across(&index, None, &buffer, at, messages),
        None,
        "the deck alone has the answer"
    );
    let hover = values
        .resolve(&buffer, at, messages)
        .expect("the deck defines w");
    assert_eq!(hover.value.as_deref(), Some("1u"));
    let gain = values
        .resolve_across(
            &index,
            None,
            &buffer,
            DECK.find("*w}").expect("in the deck"),
            messages,
        )
        .expect("the file defines gain");
    assert_eq!(gain.value.as_deref(), Some("3u"), "3 times the deck's 1u");
}
