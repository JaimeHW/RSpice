//! What the netlist editor shows for a deck: the value hover, completion
//! through `show`, live lint across includes, and the diagnostics a parse
//! maps back onto the authored lines.

use super::*;
use crate::workbench::code::tests::{SourceHarness, harness};
use rspice_core::abort_signal::NoAbort;
use rspice_ui_kit::raster::HeadlessContext as _;

mod instance_branches;

/// The editor drawn over the parts of `state` it reads.
fn show_state(ui: &mut Ui, harness: &mut SourceHarness) -> egui::Response {
    show(
        ui,
        &mut harness.model,
        &mut harness.state.netlist,
        &harness.state.source_editing.include_resolutions,
        &harness.runs,
        &mut harness.wb,
    )
}

/// Open `text` as the deck at `path`, in front of the editor.
fn open_deck(harness: &mut SourceHarness, path: impl Into<PathBuf>, text: impl Into<String>) {
    harness
        .state
        .netlist
        .decks
        .put(crate::workbench::documents::deck_files::OpenDeck::in_memory(path, text));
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
}

/// The editor's layout at the size it opens at.
const FONT_SIZE: f32 = 11.0;
const GUTTER_W: f32 = 47.0;
const LINE_HEIGHT: f32 = 17.05;

/// Two parameters, a derived one, and an element card that reads both, so
/// a hover has something to answer on every kind of span.
const HOVER_DECK: &str = "value hover\n\
.param w=2u\n\
.param l={w*3}\n\
M1 d g s b nch W={w} L={l*2}\n\
.model nch nmos\n\
.end\n";

/// Stage widths the deck surface is reviewed at.
const HOVER_STAGE_WIDTHS: [f32; 2] = [1600.0, 1000.0];

/// Render the editor twice at `width`: once plain, once with the pointer
/// parked on `column` of `row`.
///
/// The pointer is aimed with the arithmetic the virtual editor hit-tests
/// with — its own origin, gutter, code padding, and monospace advance —
/// which the first pass reads back rather than restating.
#[cfg(not(target_arch = "wasm32"))]
fn hover_rasters(
    width: f32,
    row: usize,
    column: usize,
) -> (
    crate::ui::raster::Canvas,
    crate::ui::raster::Canvas,
    egui::Pos2,
    Option<super::super::language::NetlistValueHover>,
) {
    let mut harness = harness();
    open_deck(&mut harness, "C:/p/deck.cir", HOVER_DECK.to_owned());

    let geometry = std::cell::Cell::new((egui::Pos2::ZERO, 0.0_f32));
    let size = egui::vec2(width, 220.0);
    let plain = crate::ui::raster::render(size, |ui, background| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(background))
            .show(ui, |ui| {
                let advance = ui.fonts_mut(|fonts| {
                    fonts
                        .layout_no_wrap(
                            "M".to_owned(),
                            theme::mono(FONT_SIZE, FontWeight::Regular),
                            egui::Color32::WHITE,
                        )
                        .size()
                        .x
                });
                geometry.set((ui.cursor().min, advance));
                show_state(ui, &mut harness);
            });
    });

    let (origin, advance) = geometry.get();
    let pointer = origin
        + egui::vec2(
            GUTTER_W + CODE_LEFT_PADDING + column as f32 * advance,
            (row as f32 + 0.5) * LINE_HEIGHT,
        );
    let hovered = crate::ui::raster::render_with_pointer(size, pointer, |ui, background| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(background))
            .show(ui, |ui| show_state(ui, &mut harness));
    });
    let resolved = harness
        .state
        .netlist
        .value_index
        .as_ref()
        .and_then(super::super::language::CachedValueIndex::last_hover)
        .cloned();
    (hovered, plain, pointer, resolved)
}

/// The region a tooltip opens into, below and right of the pointer.
#[cfg(not(target_arch = "wasm32"))]
fn hover_popover_region(pointer: egui::Pos2) -> egui::Rect {
    egui::Rect::from_min_size(pointer + egui::vec2(0.0, 12.0), egui::vec2(260.0, 60.0))
}

/// The defect this exists for: a hover that resolves in state but never
/// reaches a surface. Read it off the render, not off the resolver.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn hovering_a_parameter_opens_a_popover_the_plain_editor_does_not() {
    for width in HOVER_STAGE_WIDTHS {
        // Row 2 is `.param l={w*3}`; column 7 is the `l` it binds.
        let (hovered, plain, pointer, resolved) = hover_rasters(width, 2, 7);
        assert_eq!(
            resolved
                .as_ref()
                .map(|hover| (hover.token.as_str(), hover.value.as_deref())),
            Some(("l", Some("6u"))),
            "the pointer must land on the parameter the popover is claimed for"
        );
        let region = hover_popover_region(pointer);
        let read = |canvas: &crate::ui::raster::Canvas| {
            canvas
                .pixels_in(region)
                .flat_map(|pixel| pixel.to_array())
                .collect::<Vec<_>>()
        };
        let hovered_pixels = read(&hovered);
        assert!(
            !hovered_pixels.is_empty(),
            "the popover region is off canvas"
        );
        assert_ne!(
            hovered_pixels,
            read(&plain),
            "at {width} px the hovered editor renders the same as the plain one"
        );
    }
}

#[test]
fn editor_diagnostic_pipeline_has_no_panic_shortcuts() {
    let production = crate::source_guard::production_source(include_str!("../editor.rs"));
    for forbidden in [".expect(", ".unwrap(", "panic!(", "unreachable!("] {
        assert!(
            !production.contains(forbidden),
            "netlist editor production code contains panic shortcut {forbidden}"
        );
    }
}

/// The defect this exists for: completion used to be wired to a
/// `TextEdit` branch that only ran for an *empty* buffer, so the popover
/// was unreachable for every real deck while its own unit tests passed.
/// Assert it against a document with content in it, through `show`, or
/// the same class of regression comes back invisible.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn completion_reaches_a_document_that_has_content_in_it() {
    let mut harness = harness();
    let source = "test deck\n.t";
    open_deck(&mut harness, "C:/p/deck.cir", source.to_owned());
    assert!(
        super::super::active_netlist_source_is_editable_in(&harness.model, &harness.state.netlist),
        "the open deck is editable"
    );

    let context = egui::Context::default();
    crate::ui::Theme::default().apply(&context);
    let mut input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(900.0, 600.0),
        )),
        ..Default::default()
    };
    // Frame one builds the model and takes focus; the caret request is
    // applied on the frame after, which is when an anchor exists.
    for frame in 0..4 {
        if frame == 3 {
            assert!(
                !harness.state.netlist.completion_open,
                "a caret put after `.t` opens nothing"
            );
            input.events.push(egui::Event::Text("r".to_owned()));
        }
        let _ = context.clone().run_headless(input.clone(), |ui| {
            if frame == 0 {
                let editor_id = editor_id_in(&harness.model, &harness.state.netlist);
                ui.ctx()
                    .memory_mut(|memory| memory.request_focus(editor_id));
                crate::workbench::text_editor::text_editor_commands::queue_caret_char_index(
                    ui.ctx(),
                    editor_id,
                    source.chars().count(),
                );
            }
            show_state(ui, &mut harness);
        });
    }

    assert!(
        harness.state.netlist.completion_open,
        "the dot-command popover must open for `.tr` typed in a non-empty deck"
    );
}

#[cfg(not(target_arch = "wasm32"))]
struct IncludeFixtureDir(PathBuf);

#[cfg(not(target_arch = "wasm32"))]
impl IncludeFixtureDir {
    fn new(label: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        // A deck linted against an authenticated bundle is matched to the
        // sealed sources by path identity, and those were recorded through
        // `std::fs::canonicalize`. Rooting the fixture at an aliased
        // temporary directory would put the deck in a second identity
        // space that no sealed source can be found in.
        let path = crate::fixture_root::canonical_temp_dir().join(format!(
            "rspice-editor-include-{label}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create include fixture directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for IncludeFixtureDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_native_fixture(
    source: &str,
    root: &Path,
) -> (Vec<Diagnostic>, Option<Vec<completion::SymbolEntry>>) {
    let (diagnostics, symbols, _, _, _) = parse_buffer_with_context(
        source,
        Some(root),
        None,
        false,
        &rspice_simulation::netlist_preparation::IncludeSearchChain::default(),
        IncludeAccess::NativeFilesystem,
        None,
        None,
        &NoAbort,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
        None,
    );
    (diagnostics, symbols)
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn live_lint_resolves_nested_includes_from_each_owning_source() {
    let fixture = IncludeFixtureDir::new("nested");
    let root = fixture.path().join("root.cir");
    std::fs::write(
        fixture.path().join("child.inc"),
        ".include \"nested/grand.inc\"\n",
    )
    .expect("write child include");
    std::fs::create_dir_all(fixture.path().join("nested")).expect("create nested directory");
    std::fs::write(
        fixture.path().join("nested/grand.inc"),
        ".subckt CELL a b\nRIN a b 1k\n.ends CELL\n",
    )
    .expect("write grandchild include");
    let source = "nested include lint\n.include \"child.inc\"\nX1 out 0 CELL\n.end\n";

    let (diagnostics, symbols) = parse_native_fixture(source, &root);

    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    let symbols = symbols.expect("clean dependency closure harvests symbols");
    assert!(symbols.iter().any(|symbol| symbol.name == "CELL"));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn live_lint_honors_external_lib_section_selection() {
    let fixture = IncludeFixtureDir::new("lib-section");
    let root = fixture.path().join("root.cir");
    std::fs::write(
        fixture.path().join("models.lib"),
        ".lib TT\n.model DTT D(Is=1e-14)\n.endl TT\n\
         .lib FF\n.enddata\n.endl FF\n",
    )
    .expect("write sectioned library");
    let source = "selected library lint\n.lib \"models.lib\" TT\nD1 out 0 DTT\n.end\n";

    let (diagnostics, symbols) = parse_native_fixture(source, &root);

    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert!(
        symbols
            .expect("selected section parses")
            .iter()
            .any(|symbol| symbol.name.eq_ignore_ascii_case("DTT"))
    );
}

/// A deck that names other files is checked against what they define, as
/// the parse read them: a name the include or the library's selected
/// section defines is known, binned models answer to their family's name,
/// and a name nothing read defines is unknown.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_reference_lint_reads_what_the_files_a_deck_names_define() {
    let fixture = IncludeFixtureDir::new("included-names");
    let root = fixture.path().join("root.cir");
    std::fs::write(
        fixture.path().join("cells.inc"),
        ".subckt CELL a b\nRIN a b 1k\n.ends CELL\n.model nch.1 nmos\n.model nch.2 nmos\n",
    )
    .expect("write the include");
    std::fs::write(
        fixture.path().join("models.lib"),
        ".lib TT\n.model DTT D(Is=1e-14)\n.endl TT\n\
         .lib FF\n.model DFF D(Is=1e-13)\n.endl FF\n",
    )
    .expect("write the library");
    let source = "included names\n.include \"cells.inc\"\n.lib \"models.lib\" TT\n\
                  X1 out 0 CELL\nX2 out 0 CEL\nD1 out 0 DTT\nD2 out 0 DFF\n\
                  M1 out out 0 0 nch W=1u L=1u\n.op\n.end\n";

    let (diagnostics, _) = parse_native_fixture(source, &root);

    let unknown = diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic
                .canonical
                .code
                .as_ref()
                .starts_with("SPICE-UNKNOWN-")
        })
        .map(|diagnostic| (diagnostic.line, diagnostic.message.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        unknown,
        [
            (Some(4), "Unknown subcircuit 'CEL' in this deck."),
            (Some(6), "Unknown model 'DFF' in this deck."),
        ]
    );
}

/// A name a file the deck names would define is never called unknown while
/// that file cannot be read: the missing file is the finding.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_name_an_unread_include_would_define_is_not_unknown() {
    let fixture = IncludeFixtureDir::new("unread-names");
    let root = fixture.path().join("root.cir");
    let source = "unread names\n.include \"cells.inc\"\nX1 out 0 CELL\n.op\n.end\n";

    let (diagnostics, _) = parse_native_fixture(source, &root);

    assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
    assert!(
        diagnostics[0].message.starts_with("cells.inc not found"),
        "{}",
        diagnostics[0].message
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn live_lint_reports_missing_include_at_root_directive() {
    let fixture = IncludeFixtureDir::new("missing");
    let root = fixture.path().join("root.cir");
    let source = "missing include lint\n.include \"missing.inc\"\n.end\n";

    let (diagnostics, symbols) = parse_native_fixture(source, &root);

    assert!(symbols.is_none());
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].line, Some(1));
    assert_eq!(diagnostics[0].source_line, Some(1));
    assert_eq!(diagnostics[0].source_path.as_deref(), Some(root.as_path()));
    assert!(
        diagnostics[0]
            .message
            .starts_with("missing.inc not found (looked in the deck's folder"),
        "{}",
        diagnostics[0].message
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn live_lint_reports_include_cycle_at_root_dependency_edge() {
    let fixture = IncludeFixtureDir::new("cycle");
    let root = fixture.path().join("root.cir");
    std::fs::write(fixture.path().join("a.inc"), ".include \"b.inc\"\n")
        .expect("write first cycle member");
    std::fs::write(fixture.path().join("b.inc"), ".include \"a.inc\"\n")
        .expect("write second cycle member");
    let source = "cyclic include lint\n.include \"a.inc\"\n.end\n";

    let (diagnostics, symbols) = parse_native_fixture(source, &root);

    assert!(symbols.is_none());
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].line, Some(1));
    assert_eq!(diagnostics[0].source_path.as_deref(), Some(root.as_path()));
    assert!(
        diagnostics[0]
            .message
            .to_ascii_lowercase()
            .contains("circular include")
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn live_lint_keeps_included_syntax_error_on_included_source() {
    let fixture = IncludeFixtureDir::new("included-syntax");
    let root = fixture.path().join("root.cir");
    let child = fixture.path().join("child.inc");
    std::fs::write(&child, "R1 out 0 1k FIRST SECOND\n").expect("write invalid included source");
    let source = "included syntax lint\n.include \"child.inc\"\n.end\n";

    let (diagnostics, symbols) = parse_native_fixture(source, &root);
    let canonical_child = child.canonicalize().expect("canonicalize included source");

    assert!(symbols.is_none());
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(
        diagnostics[0].source_path.as_deref(),
        Some(canonical_child.as_path())
    );
    assert_eq!(diagnostics[0].source_line, Some(0));
    assert_eq!(
        diagnostics[0].line, None,
        "an included-source line must not paint the root editor gutter"
    );
    assert!(diagnostics[0].message.contains("Unexpected trailing token"));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn live_lint_keeps_included_warning_off_the_root_gutter() {
    let fixture = IncludeFixtureDir::new("included-warning");
    let root = fixture.path().join("root.cir");
    let child = fixture.path().join("child.inc");
    std::fs::write(&child, "Rchild out 0\n").expect("write warning-producing include");
    let source = "included warning lint\n.include \"child.inc\"\n.end\n";

    let (diagnostics, symbols) = parse_native_fixture(source, &root);
    let canonical_child = child.canonicalize().expect("canonicalize included source");

    assert!(symbols.is_some());
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].severity, DiagnosticSeverity::Warning);
    assert_eq!(
        diagnostics[0].source_path.as_deref(),
        Some(canonical_child.as_path())
    );
    assert_eq!(diagnostics[0].source_line, Some(0));
    assert_eq!(
        diagnostics[0].line, None,
        "an included warning must not paint the root editor gutter"
    );
}

#[test]
fn live_lint_fails_closed_when_browser_cannot_resolve_include() {
    let source = "browser include lint\n.include \"models/device.lib\"\n.end\n";
    let (diagnostics, symbols, _, _, _) = parse_buffer_with_context(
        source,
        Some(Path::new("project/root.cir")),
        None,
        false,
        &rspice_simulation::netlist_preparation::IncludeSearchChain::default(),
        IncludeAccess::AuthenticatedBundleOnly,
        None,
        None,
        &NoAbort,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
        None,
    );

    assert!(symbols.is_none());
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].line, Some(1));
    assert!(diagnostics[0].message.contains("must be imported first"));
}

#[test]
fn live_lint_parses_dependency_free_browser_deck_without_a_bundle() {
    let source = "browser in-memory lint\nV1 input 0 5\nR1 input 0 1k\n.op\n.end\n";
    let (diagnostics, symbols, _, _, _) = parse_buffer_with_context(
        source,
        Some(Path::new("project/root.cir")),
        None,
        false,
        &rspice_simulation::netlist_preparation::IncludeSearchChain::default(),
        IncludeAccess::AuthenticatedBundleOnly,
        None,
        None,
        &NoAbort,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
        None,
    );

    assert!(symbols.is_some());
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| { !diagnostic.message.contains("must be imported first") })
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn live_lint_parses_authenticated_browser_model_bundle_without_filesystem_fallback() {
    let fixture = IncludeFixtureDir::new("authenticated-browser");
    let root = fixture.path().join("root.cir");
    let model = fixture.path().join("device.lib");
    std::fs::write(&model, ".lib TT\n.model DSEALED D(Is=1e-14)\n.endl TT\n")
        .expect("write authenticated model library");
    let mut manager = crate::state::ModelLibraryManager::new();
    manager
        .load_library_file(&model, Some("TT"))
        .expect("import authenticated model library");
    let sealed = manager
        .seal_execution_sources()
        .expect("seal authenticated model library");
    let source = "authenticated browser lint\n.lib \"device.lib\" TT\nD1 out 0 DSEALED\n.end\n";

    let (diagnostics, symbols, _, _, _) = parse_buffer_with_context(
        source,
        Some(&root),
        None,
        false,
        &rspice_simulation::netlist_preparation::IncludeSearchChain::default(),
        IncludeAccess::AuthenticatedBundleOnly,
        Some(&sealed),
        None,
        &NoAbort,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
        None,
    );

    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert!(
        symbols
            .expect("authenticated source parses")
            .iter()
            .any(|symbol| symbol.name.eq_ignore_ascii_case("DSEALED"))
    );
}

#[test]
fn live_lint_uses_abort_aware_parser_contract() {
    let source = "cancelled lint\nR1 out 0 1k\n.end\n";
    let (diagnostics, symbols, _, _, _) = parse_buffer_with_context(
        source,
        None,
        None,
        false,
        &rspice_simulation::netlist_preparation::IncludeSearchChain::default(),
        IncludeAccess::NativeFilesystem,
        None,
        None,
        &rspice_core::abort_signal::ImmediateAbort,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
        None,
    );

    assert!(symbols.is_none());
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].severity, DiagnosticSeverity::Info);
    assert!(
        diagnostics[0]
            .message
            .contains("stopped before it finished")
    );
}

/// A deck in the editor, validated the way the editor validates it.
fn validated(deck: &str) -> SourceHarness {
    let mut harness = harness();
    harness
        .model
        .simulation
        .source
        .netlist_content
        .set(deck.to_owned());
    let revision = harness.state.netlist.revision;
    validate_visible_source_in(
        &harness.model,
        &mut harness.state.netlist,
        &harness.state.source_editing.include_resolutions,
        revision,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
    );
    harness
}

/// The value hover at the `offset`th byte of the first `needle` in `deck`.
fn hover_on(
    harness: &mut SourceHarness,
    deck: &str,
    needle: &str,
    offset: usize,
) -> Option<super::super::language::NetlistValueHover> {
    let byte = deck.find(needle).expect("deck contains the token") + offset;
    let index = deck[..byte].chars().count();
    super::super::language::value_hover_at_in(
        &egui::Context::default(),
        &harness.model,
        &mut harness.state.netlist,
        harness.wb.messages(),
        &crate::state::RevisedText::from(deck),
        index,
        false,
    )
}

/// The parser reads only the branch it takes, so the hover binds that
/// branch's value everywhere and says the other definition is not read,
/// and why, without a value.
#[test]
fn value_hover_reads_only_the_if_branch_the_parser_takes() {
    for (mode, taken, skipped, value, holds) in [
        (1, "vth=0.5", "vth=0.4", "500m", "true"),
        (0, "vth=0.4", "vth=0.5", "400m", "false"),
    ] {
        let deck = format!(
            "hover\n.param mode={mode}\n.if (mode==1)\n.param vth=0.5\n.else\n\
             .param vth=0.4\n.endif\nV1 a 0 {{vth}}\n.end\n"
        );
        let mut harness = validated(&deck);

        let reader = hover_on(&mut harness, &deck, "{vth}", 1).expect("reader hover");
        assert_eq!(reader.value.as_deref(), Some(value), "mode={mode}");

        let binding = hover_on(&mut harness, &deck, taken, 0).expect("binding hover");
        assert_eq!(binding.value.as_deref(), Some(value), "mode={mode}");
        assert!(!binding.not_read);

        let unread = hover_on(&mut harness, &deck, skipped, 0).expect("unread hover");
        assert_eq!(unread.token, "vth");
        assert_eq!(
            unread.value, None,
            "mode={mode}: an unread line binds nothing"
        );
        assert_eq!(
            unread.detail.as_deref(),
            Some(format!("not read: in an .if branch not taken (mode==1 is {holds})").as_str()),
            "mode={mode}"
        );
        assert!(
            unread.not_read,
            "the parser's answer outranks the project symbol"
        );
    }
}

#[test]
fn value_hover_reads_only_the_branch_a_nested_if_takes() {
    let deck = "hover\n.param mode=1 corner=2\n.if (mode==1)\n.if (corner==1)\n\
                .param vth=0.1\n.elseif (corner==2)\n.param vth=0.2\n.else\n\
                .param vth=0.3\n.endif\n.else\n.param vth=0.9\n.endif\n\
                V1 a 0 {vth}\n.end\n";
    let mut harness = validated(deck);

    assert_eq!(
        hover_on(&mut harness, deck, "{vth}", 1).and_then(|hover| hover.value),
        Some("200m".to_owned())
    );
    for (needle, reason) in [
        ("vth=0.1", "corner==1 is false"),
        ("vth=0.3", "corner==2 is true"),
        ("vth=0.9", "mode==1 is true"),
    ] {
        let hover = hover_on(&mut harness, deck, needle, 0).expect("hover");
        assert_eq!(hover.value, None, "{needle}");
        assert_eq!(
            hover.detail,
            Some(format!("not read: in an .if branch not taken ({reason})")),
            "{needle}"
        );
    }
}

/// A definition after the block is read wherever it is, so the last read
/// one still binds the reader above the block.
#[test]
fn value_hover_binds_a_redefinition_after_the_endif_everywhere() {
    let deck = "hover\n.param mode=1\nV2 b 0 {vth}\n.if (mode==1)\n.param vth=0.5\n\
                .else\n.param vth=0.4\n.endif\n.param vth=0.7\n.end\n";
    let mut harness = validated(deck);

    let reader = hover_on(&mut harness, deck, "{vth}", 1).expect("hover");
    assert_eq!(reader.value.as_deref(), Some("700m"));
    assert_eq!(reader.detail.as_deref(), Some("defined line 9"));
    assert_eq!(
        hover_on(&mut harness, deck, "vth=0.4", 0).and_then(|hover| hover.detail),
        Some("not read: in an .if branch not taken (mode==1 is true)".to_owned())
    );
}

/// A subcircuit body binds its parameters when it is instantiated, so a
/// deck that never instantiates it parses with the name unbound.
#[test]
fn value_hover_names_where_a_parameter_only_unread_lines_define_is_written() {
    let deck = "hover\n.param mode=0\n.if (mode==1)\n.param vth=0.5\n.endif\n\
                .subckt cell a b\nR1 a b {vth}\n.ends\n.end\n";
    let mut harness = validated(deck);

    let reader = hover_on(&mut harness, deck, "{vth}", 1).expect("hover");
    assert_eq!(reader.value, None);
    assert_eq!(
        reader.detail.as_deref(),
        Some("vth is defined only on line 4, in an .if branch not taken (mode==1 is false)")
    );
    assert!(reader.not_read);
}

/// A deck's own inline sections are definitions no card selects.
#[test]
fn value_hover_reads_none_of_a_decks_own_inline_library_sections() {
    let deck = "hover\n.param vth=0.9\n.lib tt\n.param vth=0.5\n.endl tt\n\
                .lib ss\n.param vth=0.4\n.endl ss\nV1 a 0 {vth}\n.end\n";
    let mut harness = validated(deck);

    assert_eq!(
        hover_on(&mut harness, deck, "{vth}", 1).and_then(|hover| hover.value),
        Some("900m".to_owned())
    );
    for (needle, section) in [("vth=0.5", "tt"), ("vth=0.4", "ss")] {
        assert_eq!(
            hover_on(&mut harness, deck, needle, 0).and_then(|hover| hover.detail),
            Some(format!("not read: in .lib section {section}, not selected")),
        );
    }
}

/// Until a parse of this revision decides the branches, the hover vouches
/// for no value in a deck that has them; once it has, it answers.
#[test]
fn value_hover_waits_for_the_parse_that_decides_the_branches() {
    let deck = "hover\n.param mode=1\n.if (mode==1)\n.param vth=0.5\n.else\n\
                .param vth=0.4\n.endif\nV1 a 0 {vth}\n.end\n";
    let mut harness = harness();
    harness
        .model
        .simulation
        .source
        .netlist_content
        .set(deck.to_owned());

    assert_eq!(hover_on(&mut harness, deck, "{vth}", 1), None);

    let revision = harness.state.netlist.revision;
    validate_visible_source_in(
        &harness.model,
        &mut harness.state.netlist,
        &harness.state.source_editing.include_resolutions,
        revision,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
    );
    assert_eq!(
        hover_on(&mut harness, deck, "{vth}", 1).and_then(|hover| hover.value),
        Some("500m".to_owned()),
        "the arriving parse rebuilds the index the earlier hover built"
    );
}

/// The reference lint counts what the parser reads: a model written only
/// in a skipped branch defines nothing, and a card there references
/// nothing.
#[test]
fn the_reference_lint_counts_only_the_branch_the_parser_takes() {
    let deck = "lint\n.param mode=0\n.if (mode==1)\n.model dsel d\nDOFF a 0 dmissing\n\
                .endif\nD1 a 0 dsel\n.end\n";
    let harness = validated(deck);

    let unknown = harness
        .state
        .netlist
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.canonical.code.as_ref() == "SPICE-UNKNOWN-MODEL")
        .map(|diagnostic| diagnostic.message.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        unknown,
        vec!["Unknown model 'dsel' in this deck.".to_owned()]
    );
}

/// The lines of `deck` the check marks as errors, counted from one, each
/// with what it says.
fn marked_errors(deck: &str) -> Vec<(usize, String)> {
    let mut marked = validated(deck)
        .state
        .netlist
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
        .map(|diagnostic| {
            let line = diagnostic.line.expect("the finding is at a line");
            (line + 1, diagnostic.message.clone())
        })
        .collect::<Vec<_>>();
    marked.sort();
    marked
}

/// An instance whose nodes are not as many as its subcircuit has ports is
/// marked while the deck is edited, as a run would refuse it, inside a
/// subcircuit too; one of a subcircuit the deck lacks is only unknown.
#[test]
fn an_instance_with_the_wrong_number_of_nodes_is_marked_at_its_line() {
    let marked = marked_errors(
        "counts\nV1 a 0 1\n.subckt amp in out vdd\nR1 in out 1k\nR2 vdd 0 1k\n.ends\n\
         .subckt pair a b\nXin a amp\n.ends\nX1 a b amp\nX2 a b 0 amp\nX3 a b pair\n\
         R3 b 0 1k\n.end\n",
    );
    let [(8, inside), (10, top)] = marked.as_slice() else {
        panic!("{marked:?}");
    };
    assert!(
        inside.contains("'Xin' connects 1 node but") && inside.contains("3 ports: IN OUT VDD"),
        "{inside}"
    );
    assert!(top.contains("'X1' connects 2 nodes"), "{top}");
}

/// Every card that does not read is marked at once, with the names the other
/// cards ask for that the deck does not define.
#[test]
fn every_line_that_does_not_read_is_marked_with_the_unknown_names() {
    let marked = marked_errors(
        "faults\nV1 a 0 1\nR1 a\nR2 a 0 1k\nD1 a 0 dmissing\nC1 a 0 1u\nL1 b\n\
         .subckt cell p q\nR3 p\nR4 p q 1k\n.ends\nX1 a 0 cell\n.end\n",
    );
    let lines = marked.iter().map(|(line, _)| *line).collect::<Vec<_>>();
    assert_eq!(lines, [3, 5, 7, 9], "{marked:?}");
    assert!(marked[1].1.contains("dmissing"), "{marked:?}");
}

/// A deck with an error keeps its dialect in the status bar, to be chosen
/// there, and a line another dialect reads names it.
#[test]
fn a_deck_with_an_error_keeps_its_dialect_and_says_which_reads_the_line() {
    use crate::workbench::chrome::status_bar::code::dialect_cell;
    let messages =
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates);
    let bad = ".meas tran vavg AVG V(out) TD=1m";
    for (options, name) in [
        ("* none", "RSpice"),
        (".options rspice_dialect=ngspice", "ngspice"),
        (".options rspice_source=qspice", "QSPICE (partial)"),
    ] {
        // A block left open refuses the deck whole.
        for fault in ["R1 a", ".enddata"] {
            let harness = validated(&format!("amp\n{options}\nV1 a 0 1\n{fault}\n.op\n.end\n"));
            let cell = dialect_cell(&harness.model, &harness.state.netlist, messages);
            assert_eq!(
                cell.map(|cell| cell.name).as_deref(),
                Some(name),
                "{options}, {fault}"
            );
        }
    }
    let marked = marked_errors(&format!("amp\nV1 out 0 1\n{bad}\nR1 a\n.end\n"));
    assert_eq!(
        marked.iter().map(|(line, _)| *line).collect::<Vec<_>>(),
        [3, 4]
    );
    assert!(
        marked[0].1.ends_with(
            ". RSpice can read this line in the ngspice dialect. If the deck is written for ngspice, \
             choose that dialect in the status bar."
        ),
        "{marked:?}"
    );
    assert!(!marked[1].1.contains("dialect"), "{marked:?}");
}

/// What the reference lint calls an unknown model or subcircuit in `deck`.
fn unknown_references(deck: &str) -> Vec<String> {
    validated(deck)
        .state
        .netlist
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic
                .canonical
                .code
                .as_ref()
                .starts_with("SPICE-UNKNOWN-")
        })
        .map(|diagnostic| diagnostic.message.clone())
        .collect()
}

/// A `.control` block holds interpreter commands, which the engine runs
/// as commands: no line in it names a model, however it starts.
#[test]
fn no_line_of_a_control_block_names_a_model() {
    let deck = "multiple .elseif, nested .if\nV1 1 0 1\nR1 1 0 1000\n.control\n\
                define mismatch(a,b,err) abs(a-b)>err\nop\nlet out = -1/v1#branch\n\
                print out > test.log\nset foo = ( 1 2 3 )\nset baz = ( mi au $aux )\n\
                let vec1 = @v1[pulse]\nalter @v1[pulse] = [ 2 5 11n 12n 13n 54n 105n ]\n\
                .endc\nD1 1 0 dmissing\n.end\n";

    assert_eq!(
        unknown_references(deck),
        vec!["Unknown model 'dmissing' in this deck.".to_owned()],
        "the card after .endc is a card again"
    );
}

/// An instance parameter written with blanks around its `=` is one
/// parameter, as the engine reads it, and the model is the field before it.
#[test]
fn a_parameter_written_apart_from_its_equals_is_not_the_model() {
    let deck = "MOSdriver -- lossy line LTRA model -- C load\n\
                m5     0     168    2     0  mn0p9  w = 18.0u l=0.9u\n\
                m6     1     168    2     1  mp1p0  w = 36.0u l=1.0u\n\
                Q1 3 168 0 qnp 2\nX1 168 3 buffer gain = 2\n\
                .MODEL mn0p9 NMOS VTO=0.8 KP=48U GAMMA=0.30 PHI=0.55\n\
                .model qnp npn\n.subckt buffer a b params: gain=1\nR1 a b {1k*gain}\n.ends\n.end\n";

    assert_eq!(
        unknown_references(deck),
        vec!["Unknown model 'mp1p0' in this deck.".to_owned()],
        "only the model the deck does not define is unknown"
    );
}

#[test]
fn parse_buffer_maps_syntax_error_to_structured_diagnostic() {
    let (diagnostics, symbols) = parse_buffer("title\n.enddata\n");

    assert!(symbols.is_none());
    assert_eq!(diagnostics.len(), 1);
    let diagnostic = &diagnostics[0];
    assert_eq!(diagnostic.severity, DiagnosticSeverity::Error);
    assert_eq!(diagnostic.line, Some(1));
    assert_eq!(diagnostic.column, None);
    assert!(diagnostic.span.is_none());
    assert!(diagnostic.fix.is_none());
    assert!(!diagnostic.message.trim().is_empty());
}

/// The imported ngspice deck this wave exists for: the block reaches
/// Problems as one note at its `.control` line, saying what became of its
/// commands, and none of them is a warning.
#[test]
fn a_control_block_reaches_the_document_as_one_note_at_its_line() {
    let source = "control deck\n\
                  V1 in 0 1\n\
                  R1 in out 1k\n\
                  .control\n\
                  tran 1n 100n\n\
                  print v(out)\n\
                  .endc\n\
                  .end\n";

    let (diagnostics, _) = parse_buffer(source);

    let control = diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.canonical.code.as_ref() == super::super::diagnostics::CONTROL_REGION_CODE
        })
        .collect::<Vec<_>>();
    assert_eq!(control.len(), 1, "{diagnostics:?}");
    assert_eq!(control[0].severity, DiagnosticSeverity::Info);
    assert_eq!(
        control[0].line,
        Some(3),
        "the note stands on the .control line"
    );
    assert_eq!(
        control[0].message,
        ".control not executed. RSpice runs SPICE cards and has no .control interpreter. \
         Of this deck's .control commands, 1 became directives and 1 were read and ignored."
    );
    assert!(
        !diagnostics.iter().any(
            |diagnostic| diagnostic.severity == DiagnosticSeverity::Warning
                && diagnostic.message.contains("'print'")
        ),
        "an ignored command is not a warning of its own: {diagnostics:?}"
    );
}

#[test]
fn a_deck_without_a_control_region_has_no_control_note() {
    let (diagnostics, _) = parse_buffer("plain deck\nR1 in 0 1k\n.op\n.end\n");
    assert!(!diagnostics.iter().any(|diagnostic| {
        diagnostic.canonical.code.as_ref() == super::super::diagnostics::CONTROL_REGION_CODE
    }));
}

#[test]
fn mapped_syntax_origin_accepts_windows_verbatim_drive_paths() {
    let source = r"\\?\C:\projects\rspice\models\child.inc";
    let (detail, origin) = mapped_syntax_origin(
        format!("{source}:17: Unexpected trailing token"),
        17,
        Some(Path::new(r"C:\projects\rspice\root.cir")),
    );

    assert_eq!(detail, "Unexpected trailing token");
    assert_eq!(origin.path.as_deref(), Some(Path::new(source)));
    assert_eq!(origin.line, 17);
}

#[test]
fn parse_buffer_maps_missing_ends_to_opening_line() {
    let source = "* missing ends\n.subckt Cell a b\nR1 a b 1\n.end\n";

    let (diagnostics, symbols) = parse_buffer(source);

    assert!(symbols.is_none());
    assert_eq!(diagnostics.len(), 1);
    let diagnostic = &diagnostics[0];
    assert_eq!(diagnostic.severity, DiagnosticSeverity::Error);
    assert_eq!(diagnostic.line, Some(1));
    assert!(diagnostic.message.contains("Subcircuit CELL missing .ENDS"));
    assert!(diagnostic.message.contains("reached .END"));
}

#[test]
fn parse_buffer_maps_initcond_duplicate_to_duplicate_card_line() {
    let source = "duplicate initcond\n\
                  .INITCOND C1 IC=1\n\
                  .INITCOND malformed second card\n\
                  C1 1 0 1u\n\
                  .END\n";

    let (diagnostics, symbols) = parse_buffer(source);

    assert!(symbols.is_none());
    assert_eq!(diagnostics.len(), 1);
    let diagnostic = &diagnostics[0];
    assert_eq!(diagnostic.severity, DiagnosticSeverity::Error);
    assert_eq!(diagnostic.line, Some(2));
    assert!(diagnostic.message.contains("may appear only once"));
}

#[test]
fn duplicate_subcircuit_binding_diagnostic_preserves_hierarchy_context() {
    let diagnostic = parse_error_diagnostic(
        rspice_core::netlist::ParseError::DuplicateSubcircuitPortBinding(Box::new(
            rspice_core::netlist::DuplicateSubcircuitPortBindingError {
                subcircuit_name: "inv1".into(),
                canonical_subcircuit_name: "INV1".into(),
                instance_name: "Xinv1".into(),
                canonical_instance_name: "XINV1".into(),
                qualified_instance_name: "TOP.Xinv1".into(),
                formal_port: "GND".into(),
                first_position: 4,
                conflicting_position: 8,
                first_actual_node: "0".into(),
                conflicting_actual_node: "VDD".into(),
            },
        )),
    );

    assert_eq!(diagnostic.severity, DiagnosticSeverity::Error);
    assert_eq!(diagnostic.line, None);
    assert!(
        diagnostic
            .message
            .contains("Subcircuit: inv1 (read as INV1)")
    );
    assert!(diagnostic.message.contains("TOP.Xinv1"));
    assert!(diagnostic.message.contains("positions 4 and 8"));
    assert!(diagnostic.message.contains("effective nodes 0 and VDD"));
}

#[test]
fn global_subcircuit_binding_diagnostic_preserves_effective_node() {
    let diagnostic = parse_error_diagnostic(
        rspice_core::netlist::ParseError::GlobalSubcircuitPortBinding(Box::new(
            rspice_core::netlist::GlobalSubcircuitPortBindingError {
                subcircuit_name: "cell".into(),
                canonical_subcircuit_name: "CELL".into(),
                instance_name: "X1".into(),
                canonical_instance_name: "X1".into(),
                qualified_instance_name: "TOP.X1".into(),
                formal_port: "$G_SHARED".into(),
                position: 1,
                actual_node: "LOCAL".into(),
            },
        )),
    );

    assert_eq!(diagnostic.severity, DiagnosticSeverity::Error);
    assert!(
        diagnostic
            .message
            .contains("Subcircuit: cell (read as CELL)")
    );
    assert!(diagnostic.message.contains("TOP.X1"));
    assert!(diagnostic.message.contains("effective node LOCAL"));
}

#[test]
fn undefined_subcircuit_diagnostic_preserves_hierarchy_identity() {
    let diagnostic = parse_error_diagnostic(rspice_core::netlist::ParseError::UndefinedSubcircuit(
        Box::new(rspice_core::netlist::UndefinedSubcircuitError {
            subcircuit_name: "missing".into(),
            canonical_subcircuit_name: "MISSING".into(),
            instance_name: "x1".into(),
            canonical_instance_name: "X1".into(),
            qualified_instance_name: "TOP.X1".into(),
        }),
    ));

    assert_eq!(diagnostic.severity, DiagnosticSeverity::Error);
    assert!(
        diagnostic
            .message
            .contains("Subcircuit: missing (read as MISSING)")
    );
    assert!(diagnostic.message.contains("TOP.X1 (read as X1)"));
}

#[test]
fn missing_device_model_diagnostic_preserves_device_identity() {
    let diagnostic = parse_error_diagnostic(rspice_core::netlist::ParseError::MissingDeviceModel(
        Box::new(rspice_core::netlist::MissingDeviceModelError {
            line: 4,
            device_name: "d1".into(),
            canonical_device_name: "D1".into(),
            device_type: "DIODE".into(),
        }),
    ));

    assert_eq!(diagnostic.severity, DiagnosticSeverity::Error);
    assert!(diagnostic.message.contains("Device: d1 (read as D1)"));
    assert!(diagnostic.message.contains("type: DIODE"));
}

#[test]
fn undefined_mutual_inductor_diagnostic_preserves_origin_and_identity() {
    let diagnostic = parse_error_diagnostic(
        rspice_core::netlist::ParseError::UndefinedMutualInductorReference(Box::new(
            rspice_core::netlist::UndefinedMutualInductorReferenceError {
                origin: rspice_core::netlist::NetlistSourceLocation::in_file("bug75.cir", 12),
                authored_coupling_name: "K3".into(),
                canonical_coupling_name: "K3".into(),
                qualified_coupling_name: "K3".into(),
                authored_inductor_name: "L2".into(),
                canonical_inductor_name: "L2".into(),
                qualified_inductor_name: "L2".into(),
                scope_name: None,
                reference_position: 2,
            },
        )),
    );

    assert_eq!(diagnostic.severity, DiagnosticSeverity::Error);
    assert_eq!(diagnostic.line, None);
    assert_eq!(diagnostic.source_line, Some(11));
    assert_eq!(
        diagnostic.source_path.as_deref(),
        Some(Path::new("bug75.cir"))
    );
    assert!(diagnostic.message.contains("Undefined inductor L2"));
    assert!(diagnostic.message.contains("Coupling: K3 (read as K3)"));
    assert!(diagnostic.message.contains("scope: top level"));
    assert!(diagnostic.message.contains("reference position 2"));
}

#[test]
fn output_symbol_diagnostics_preserve_origins_order_and_repetitions() {
    let error = rspice_core::netlist::ParseError::OutputSymbolValidation(Box::new(
        rspice_core::netlist::OutputSymbolValidationError {
            unresolved: vec![
                rspice_core::netlist::UnresolvedOutputSymbol {
                    directive: rspice_core::netlist::OutputDirectiveKind::Print,
                    origin: rspice_core::netlist::NetlistSourceLocation::in_memory(7),
                    operator: "V".into(),
                    symbol: "missing".into(),
                    kind: rspice_core::netlist::OutputSymbolKind::Node,
                },
                rspice_core::netlist::UnresolvedOutputSymbol {
                    directive: rspice_core::netlist::OutputDirectiveKind::Measure,
                    origin: rspice_core::netlist::NetlistSourceLocation::in_memory(11),
                    operator: "I".into(),
                    symbol: "Rbogus".into(),
                    kind: rspice_core::netlist::OutputSymbolKind::Device,
                },
                rspice_core::netlist::UnresolvedOutputSymbol {
                    directive: rspice_core::netlist::OutputDirectiveKind::Measure,
                    origin: rspice_core::netlist::NetlistSourceLocation::in_memory(11),
                    operator: "I".into(),
                    symbol: "Rbogus".into(),
                    kind: rspice_core::netlist::OutputSymbolKind::Device,
                },
            ],
        },
    ));

    let diagnostics = parse_error_diagnostics(error);

    assert_eq!(diagnostics.len(), 2);
    assert_eq!(diagnostics[0].line, Some(6));
    assert_eq!(diagnostics[1].line, Some(10));
    assert!(diagnostics[0].message.contains("node 'missing'"));
    assert!(diagnostics[1].message.contains("device 'Rbogus'"));
    assert_eq!(diagnostics[1].message.matches("device 'Rbogus'").count(), 2);
}

#[test]
fn startup_conflict_diagnostic_points_at_conflicting_card_and_preserves_first_origin() {
    let diagnostic =
        parse_error_diagnostic(rspice_core::netlist::ParseError::StartupDirectiveConflict(
            Box::new(rspice_core::netlist::StartupDirectiveConflictError {
                first_kind: rspice_core::netlist::StartupDirectiveKind::Ic,
                first: rspice_core::netlist::NetlistSourceLocation::in_file("deck.cir", 7),
                conflicting_kind: rspice_core::netlist::StartupDirectiveKind::NodeSet,
                conflicting: rspice_core::netlist::NetlistSourceLocation::in_file(
                    "included.cir",
                    11,
                ),
            }),
        ));

    assert_eq!(diagnostic.severity, DiagnosticSeverity::Error);
    assert_eq!(diagnostic.line, None);
    assert_eq!(diagnostic.source_line, Some(10));
    assert_eq!(
        diagnostic.source_path.as_deref(),
        Some(Path::new("included.cir"))
    );
    assert!(diagnostic.message.contains(".IC at deck.cir:7"));
    assert!(diagnostic.message.contains(".NODESET at included.cir:11"));
}

#[test]
fn editor_keeps_completion_symbols_when_only_output_validation_fails() {
    let source = "output validation\n\
                  V1 1 0 1\n\
                  .PRINT OP V(missing)\n\
                  .END\n";

    let (diagnostics, symbols) = parse_buffer(source);

    assert!(
        symbols.is_some(),
        "semantic lint must retain completion state"
    );
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].line, Some(2));
    assert!(diagnostics[0].message.contains("node 'missing' via V"));
    assert!(diagnostics[0].message.contains(".PRINT"));
}

#[test]
fn parse_buffer_appends_unknown_reference_lints_after_clean_parse() {
    let source = "deck\nM1 d g s b nchh W=1u L=1u\n.model nch nmos\n.op\n.end\n";

    let (diagnostics, symbols) = parse_buffer(source);

    assert!(symbols.is_some());
    assert_eq!(diagnostics.len(), 1);
    let diagnostic = &diagnostics[0];
    assert_eq!(diagnostic.severity, DiagnosticSeverity::Error);
    assert_eq!(&source[diagnostic.span.clone().unwrap()], "nchh");
    assert_eq!(diagnostic.fix.as_ref().unwrap().replacement, "nch");
}

#[test]
fn output_expression_diagnostic_is_localized_to_the_authored_request() {
    let error = rspice_core::netlist::ParseError::OutputExpressionValidation(Box::new(
        rspice_core::netlist::OutputExpressionValidationError {
            directive: rspice_core::netlist::OutputDirectiveKind::Print,
            origin: rspice_core::netlist::NetlistSourceLocation::in_file("deck.cir", 9),
            expression: "FABS(V(1))".into(),
            issue: rspice_core::netlist::OutputExpressionIssue::UnknownFunction {
                function: "FABS".into(),
            },
        },
    ));
    let diagnostic = parse_error_diagnostic_at(
        &error,
        Some(Path::new("deck.cir")),
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
    );
    assert_eq!(diagnostic.line, Some(8));
    assert_eq!(diagnostic.source_line, Some(8));
    assert!(diagnostic.message.contains(".PRINT"));
    assert!(diagnostic.message.contains("FABS"));
}

#[test]
fn editor_commit_rejects_generated_artifact_mutation() {
    let mut harness = harness();
    harness.model.netlist_artifacts.generated_source = "generated\n.op\n.end\n".to_owned();
    harness.state.netlist.revision = 4;

    // The editor leaves what it shows as the model's source.
    harness
        .model
        .simulation
        .source
        .netlist_content
        .set("silently edited\n.end\n".to_owned());
    let front = harness.state.netlist.front.clone();
    commit_edit(
        &mut harness.model,
        &mut harness.state.netlist,
        &mut harness.runs,
        &front,
        1,
        2.5,
        true,
    );
    assert!(harness.state.netlist.decks.is_empty());
    assert_eq!(
        harness.model.netlist_artifacts.generated_source,
        "generated\n.op\n.end\n"
    );
    assert_eq!(harness.state.netlist.revision, 4);
    assert!(harness.runs.manual_run.newest().is_none());
}

#[test]
fn editor_commit_edits_the_open_deck_and_keeps_its_file() {
    let mut harness = harness();
    open_deck(&mut harness, "C:/p/amp.cir", "deck\n.op\n.end\n");
    crate::workbench::surfaces::netlist::fixtures::keep_deck_run(
        &harness.state.netlist,
        &mut harness.runs,
        3,
        "deck\n.op\n.end\n",
    );
    harness.state.netlist.revision = 9;

    harness
        .model
        .simulation
        .source
        .netlist_content
        .set("deck\n.tran 1n 1u\n.end\n".to_owned());
    let front = harness.state.netlist.front.clone();
    commit_edit(
        &mut harness.model,
        &mut harness.state.netlist,
        &mut harness.runs,
        &front,
        1,
        7.25,
        true,
    );
    let deck = harness
        .state
        .netlist
        .decks
        .first()
        .expect("the deck stays open");
    assert_eq!(deck.root.text, "deck\n.tran 1n 1u\n.end\n");
    assert_eq!(deck.root.path, std::path::Path::new("C:/p/amp.cir"));
    assert!(deck.root.dirty);
    assert_eq!(
        harness.model.simulation.source.netlist_content,
        "deck\n.tran 1n 1u\n.end\n"
    );
    assert_eq!(harness.state.netlist.revision, 10);
    assert_eq!(harness.state.netlist.last_edit_time, 7.25);
    let last = harness.runs.manual_run.of_run(3).expect("the run is kept");
    assert!(last.edited_lines.contains(&1));
}

/// An edit made over one document is not the next one's: when the deck's
/// include took the front in the frame the editor edited the deck, the
/// include keeps its own text.
#[test]
fn editor_commit_over_a_document_no_longer_in_front_is_dropped() {
    let mut harness = harness();
    open_deck(&mut harness, "C:/p/amp.cir", "deck\n.op\n.end\n");
    harness.state.netlist.revision = 9;

    harness
        .model
        .simulation
        .source
        .netlist_content
        .set("deck\n.tran 1n 1u\n.end\n".to_owned());
    commit_edit(
        &mut harness.model,
        &mut harness.state.netlist,
        &mut harness.runs,
        &crate::workbench::documents::netlist_document::NetlistTab::Generated,
        1,
        7.25,
        true,
    );
    let deck = harness
        .state
        .netlist
        .decks
        .first()
        .expect("the deck stays open");
    assert_eq!(deck.root.text, "deck\n.op\n.end\n");
    assert!(!deck.root.dirty);
    assert_eq!(harness.state.netlist.revision, 9);
    assert!(harness.runs.manual_run.newest().is_none());
}

/// A deck is drawn at the size the source editors are set to.
#[test]
fn the_netlist_editor_draws_at_the_preferred_text_size() {
    let deck = "sized deck\nR1 a 0 1k\n.end\n".to_owned();
    let mut harness = harness();
    open_deck(&mut harness, "C:/p/deck.cir", deck);
    let context = egui::Context::default();
    crate::ui::Theme::default().apply(&context);
    crate::workbench::text_editor::editor_font::publish(&context, 18.0);
    let mut output = None;
    for _ in 0..3 {
        output = Some(context.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 500.0),
                )),
                ..Default::default()
            },
            |ui| {
                show_state(ui, &mut harness);
            },
        ));
    }
    let painted = output.expect("three frames").shapes;
    let size = painted.iter().find_map(|clipped| match &clipped.shape {
        egui::Shape::Text(text) if text.galley.job.text.contains("R1 a 0 1k") => {
            Some(text.galley.job.sections[0].format.font_id.size)
        }
        _ => None,
    });
    assert_eq!(size, Some(18.0));
}

/// The netlist editor is the shared source editor: arrows move its caret
/// instead of focus, the caret stays in view however far it goes, text input
/// is asked for on every focused frame, and Escape with nothing to collapse
/// leaves the keyboard where it is.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_netlist_editor_keeps_its_keys_and_its_caret_in_view() {
    let deck: String = std::iter::once("keyboard deck\n".to_owned())
        .chain((1..=300).map(|line| format!("R{line} n{line} 0 1k\n")))
        .chain(std::iter::once(".end\n".to_owned()))
        .collect();
    let mut harness = harness();
    open_deck(&mut harness, "C:/p/deck.cir", deck);
    let editor_id = editor_id_in(&harness.model, &harness.state.netlist);

    let context = egui::Context::default();
    crate::ui::Theme::default().apply(&context);
    context.set_os(egui::os::OperatingSystem::Windows);
    let mut time = 0.0;
    let mut frame = |harness: &mut SourceHarness, events: Vec<egui::Event>| {
        time += 1.0 / 60.0;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 500.0),
            )),
            time: Some(time),
            events,
            ..Default::default()
        };
        context.run_headless(input, |ui| {
            let _ = ui.button("Before");
            show_state(ui, harness);
        })
    };
    let _ = frame(&mut harness, Vec::new());
    context.memory_mut(|memory| memory.request_focus(editor_id));
    let _ = frame(&mut harness, Vec::new());
    let key = |key| {
        [true, false].map(|pressed| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        })
    };

    for press in 1..=60 {
        let [down, up] = key(egui::Key::ArrowDown);
        let output = frame(&mut harness, vec![down]);
        let _ = frame(&mut harness, vec![up]);
        assert!(output.platform_output.ime.is_some(), "press {press}");
        assert_eq!(context.memory(|memory| memory.focused()), Some(editor_id));
        assert_eq!(harness.state.netlist.cursor_line, press);
        let editor = context
            .read_response(editor_id)
            .expect("the editor is on screen");
        let caret_top = editor.rect.top() + press as f32 * LINE_HEIGHT;
        assert!(
            editor.interact_rect.y_range().contains(caret_top)
                && editor
                    .interact_rect
                    .y_range()
                    .contains(caret_top + LINE_HEIGHT),
            "press {press}: the caret's row {caret_top} left the view {:?}",
            editor.interact_rect
        );
    }
    let [left, up] = key(egui::Key::ArrowLeft);
    let _ = frame(&mut harness, vec![left]);
    let _ = frame(&mut harness, vec![up]);
    assert_eq!(context.memory(|memory| memory.focused()), Some(editor_id));

    let [escape, up] = key(egui::Key::Escape);
    let _ = frame(&mut harness, vec![escape]);
    let _ = frame(&mut harness, vec![up]);
    assert_eq!(context.memory(|memory| memory.focused()), Some(editor_id));
}

/// A deck drawn in the editor as its own file `path`, editable, after `frames`
/// frames in which `each` runs first.
fn drawn_deck(
    path: &str,
    source: &str,
    frames: usize,
    mut each: impl FnMut(usize, &egui::Context, egui::Id),
) -> SourceHarness {
    let mut harness = harness();
    open_deck(&mut harness, path, source.to_owned());
    let context = egui::Context::default();
    crate::ui::Theme::default().apply(&context);
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(900.0, 600.0),
        )),
        ..Default::default()
    };
    for frame in 0..frames {
        let _ = context.clone().run_headless(input.clone(), |ui| {
            let editor_id = editor_id_in(&harness.model, &harness.state.netlist);
            each(frame, ui.ctx(), editor_id);
            show_state(ui, &mut harness);
        });
    }
    harness
}

/// Toggle comment writes the marker of the language the deck is written in:
/// `//` in a `.scs` file, `*` in a SPICE deck.
#[test]
fn toggle_comment_writes_the_decks_own_comment_marker() {
    let source = "simulator lang=spectre\nr1 (a b) resistor r=1k\n";
    for (path, marker) in [("amp.scs", "// "), ("amp.cir", "* ")] {
        let harness = drawn_deck(path, source, 3, |frame, context, editor_id| {
            if frame == 1 {
                crate::workbench::text_editor::text_editor_commands::queue_caret_char_index(
                    context, editor_id, 0,
                );
            }
            if frame == 2 {
                crate::workbench::text_editor::text_editor_commands::queue_structural_command(
                    context,
                    editor_id,
                    crate::workbench::framework::requests::StructuralCommand::ToggleComment,
                );
            }
        });
        assert_eq!(
            harness.model.simulation.source.netlist_content,
            format!("{marker}{source}"),
            "{path}"
        );
    }
}

/// Choosing a dialect writes its declaration into the deck as one edit, and
/// one Undo takes the deck back to what it was.
#[test]
fn a_dialect_choice_is_one_edit_that_one_undo_takes_back() {
    use super::super::dialect::{Dialect, declare};
    use crate::workbench::framework::requests::{SourceEditorRequest, StandardCommand};

    let source = "amp\nR1 a 0 1k\n.op\n.end\n";
    let declared = "amp\n.options rspice_dialect=ltspice\nR1 a 0 1k\n.op\n.end\n";
    for (frames, after) in [(3, declared), (4, source)] {
        let harness = drawn_deck("amp.cir", source, frames, |frame, context, editor_id| {
            if frame == 1 {
                declare(source, Dialect::Ltspice)
                    .expect("the deck declares nothing yet")
                    .queue(context, editor_id, source);
            }
            if frame == 2 && frames == 4 {
                crate::workbench::text_editor::text_editor_commands::queue_source_editor_request(
                    context,
                    editor_id,
                    SourceEditorRequest::Standard(StandardCommand::Undo),
                );
            }
        });
        assert_eq!(
            harness.model.simulation.source.netlist_content, after,
            "after {frames} frames"
        );
    }
}

/// A finding is marked under the word it is about and nothing else: the
/// unknown model the check found under the model's name, and a finding that
/// names only its line under the name of the card on that line.
#[test]
fn a_problem_is_marked_under_exactly_the_word_it_names() {
    let source = "amp\nM1 d g s b nchh W=1u L=1u\n.model nch nmos\n.end\n";
    let drawn = std::cell::RefCell::new(None);
    drawn_deck("amp.cir", source, 2, |frame, context, editor_id| {
        if frame == 1 {
            *drawn.borrow_mut() = context
                .data(|data| data.get_temp::<HeldProblemMarks>(problem_marks_id(editor_id)))
                .map(|(_, _, marks)| marks);
        }
    });
    let marks = drawn
        .into_inner()
        .expect("the editor marked the deck's findings");
    let unknown = marks
        .iter()
        .find(|mark| mark.message.contains("nchh"))
        .expect("the unknown model is a finding");
    assert_eq!(&source[unknown.bytes.clone()], "nchh");
    assert_eq!(
        (unknown.mark.line, unknown.mark.columns.clone()),
        (1, 11..15)
    );

    let mut whole_card = Diagnostic::current(
        "lint",
        "CARD",
        DiagnosticSeverity::Warning,
        "about the card",
    )
    .with_line(Some(1));
    whole_card.bind_validation(7, "check");
    let findings = NetlistDiagnosticCollection::try_new(vec![whole_card], source)
        .expect("the fixture collection is well formed");
    let marks = super::super::diagnostics::problem_marks(
        &findings,
        &crate::state::RevisedText::from(source),
        7,
    );
    assert_eq!(
        marks
            .iter()
            .map(|mark| (&source[mark.bytes.clone()], mark.mark.columns.clone()))
            .collect::<Vec<_>>(),
        [("M1", 0..2)]
    );
}

/// The findings of the text before are marked stale once while the next
/// check runs: asked again on the next frame, the collection is the one
/// already marked, so what was read from it, such as the editor's marks,
/// is not read again every frame.
#[test]
fn findings_already_marked_stale_are_kept_while_the_next_check_runs() {
    let source = "amp\nR1 a 0 1k\n.end\n";
    let mut finding = Diagnostic::current(
        "lint",
        "CARD",
        DiagnosticSeverity::Warning,
        "about the card",
    )
    .with_line(Some(1));
    finding.bind_validation(7, "check");
    let mut diagnostics = Arc::new(
        NetlistDiagnosticCollection::try_new(vec![finding], source)
            .expect("the fixture collection is well formed"),
    );

    mark_findings_stale(&mut diagnostics);
    assert!(diagnostics.iter().all(|finding| !finding.is_current()));
    let read = Arc::clone(&diagnostics);
    mark_findings_stale(&mut diagnostics);
    assert!(
        Arc::ptr_eq(&read, &diagnostics),
        "findings already marked stale are not written again"
    );
}

/// A Spectre deck is checked by the Spectre front end under the name it goes
/// by: as a file, as text with no file, and in the browser. Its check finds
/// nothing in a good deck, where SPICE's reading of Spectre syntax found
/// "Expected node name", and reads it as Spectre.
#[test]
fn a_spectre_deck_is_checked_as_spectre_under_its_own_name() {
    let scs = "v1 (a 0) vsource dc=1\nr1 (a 0) resistor r=1k\n";
    let declared = "simulator lang=spectre\nv1 (a 0) vsource dc=1\nr1 (a 0) resistor r=1k\n";
    let scs_name = Some(Path::new("amp.scs"));
    for (file, name, access, text) in [
        (scs_name, None, IncludeAccess::NativeFilesystem, scs),
        (None, scs_name, IncludeAccess::NativeFilesystem, scs),
        (scs_name, None, IncludeAccess::AuthenticatedBundleOnly, scs),
        (None, scs_name, IncludeAccess::AuthenticatedBundleOnly, scs),
        (
            None,
            Some(Path::new("amp.cir")),
            IncludeAccess::NativeFilesystem,
            declared,
        ),
        (None, None, IncludeAccess::NativeFilesystem, declared),
    ] {
        let (diagnostics, symbols, _, reading, _) = parse_buffer_with_context(
            text,
            file,
            name,
            false,
            &rspice_simulation::netlist_preparation::IncludeSearchChain::default(),
            access,
            None,
            None,
            &NoAbort,
            crate::workbench::MessageCatalog::new(
                crate::workbench::UiTextLocale::EnglishUnitedStates,
            ),
            None,
        );
        let case = format!("{file:?} {name:?} {access:?}");
        assert!(
            diagnostics.is_empty() && symbols.is_some(),
            "{case}: {diagnostics:#?}"
        );
        assert_eq!(reading, Some(DeckReading::Spectre), "{case}");
    }
}

/// A Spectre deck's subcircuits, masters and models are the Spectre front
/// end's to judge, so a good deck has no finding. In a part of it that is
/// SPICE, a name nothing defines is one, and a subcircuit written in Spectre
/// is known there.
#[test]
fn a_spectre_decks_names_are_judged_as_spectre_reads_them() {
    let checked = |text: &str| {
        let (diagnostics, ..) = parse_buffer_with_context(
            text,
            Some(Path::new("divider.scs")),
            None,
            false,
            &rspice_simulation::netlist_preparation::IncludeSearchChain::default(),
            IncludeAccess::NativeFilesystem,
            None,
            None,
            &NoAbort,
            crate::workbench::MessageCatalog::new(
                crate::workbench::UiTextLocale::EnglishUnitedStates,
            ),
            None,
        );
        diagnostics
            .iter()
            .map(|diagnostic| (diagnostic.line, diagnostic.message.clone()))
            .collect::<Vec<_>>()
    };
    let spectre = "// divider\nsimulator lang=spectre\nparameters rload=2k\n\
                   subckt divider (in out)\nr1 (in out) resistor r=1k\n\
                   r2 (out 0) resistor r=rload\nends divider\n\
                   v1 (supply 0) vsource dc=1\nx1 (supply half) divider\n\
                   tran1 tran stop=1m\n";
    assert_eq!(checked(spectre), []);

    let mixed = format!(
        "{spectre}simulator lang=spice\nX2 supply third divider\nX3 supply fourth dividr\n"
    );
    let found = checked(&mixed);
    assert!(
        matches!(found.as_slice(), [(Some(12), message)] if message.contains("dividr")),
        "{found:?}"
    );
}

/// A finding about text with no file never names a file the reader did not
/// open: the check reads it under no name rather than a made-up one.
#[test]
fn a_finding_about_unnamed_text_names_no_file() {
    let (diagnostics, _, _, _, _) = parse_buffer_with_context(
        "deck\n.spef_include parasitics.spef\nR1 a 0 1k\n.end\n",
        None,
        None,
        false,
        &rspice_simulation::netlist_preparation::IncludeSearchChain::default(),
        platform_include_access(),
        None,
        None,
        &NoAbort,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
        None,
    );
    assert!(
        !diagnostics.is_empty(),
        "the check finds the card it cannot read"
    );
    for diagnostic in &diagnostics {
        assert_eq!(diagnostic.source_path, None, "{diagnostic:#?}");
        assert!(
            !format!("{diagnostic:?}").contains("__rspice"),
            "{diagnostic:#?}"
        );
    }
}

/// Closing an include tab lets go of its editor, with its text and undo
/// history, and of what the page read of it; the deck's own editor, still
/// listed, keeps its own.
#[test]
fn closing_an_include_tab_lets_go_of_its_editor() {
    use crate::workbench::state::WorkspaceDocumentId;
    use crate::workbench::text_editor::virtual_text_editor::session_count;

    let mut harness = harness();
    open_deck(
        &mut harness,
        "C:/p/deck.cir",
        "deck\n.include \"a.inc\"\n.end\n",
    );
    let root = harness
        .state
        .netlist
        .decks
        .first()
        .map(|deck| deck.tab_id())
        .unwrap();
    let deck_editor = editor_id_in(&harness.model, &harness.state.netlist);

    let context = egui::Context::default();
    crate::ui::Theme::default().apply(&context);
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(900.0, 600.0),
        )),
        ..Default::default()
    };
    let frame = |harness: &mut SourceHarness| {
        let _ = context.clone().run_headless(input.clone(), |ui| {
            release_closed_editors(
                ui.ctx(),
                &open_editor_ids_in(
                    &harness.model,
                    &harness.state.netlist,
                    &harness.state.netlist_open_documents,
                ),
            );
            show_state(ui, harness);
        });
    };
    frame(&mut harness);
    let with_the_deck = session_count(&context);

    // The include opens in a tab of its own, beside the deck.
    let include_tab = WorkspaceDocumentId::NetlistDependency {
        root,
        logical_identity: "a.inc".to_owned(),
    };
    harness
        .state
        .netlist_open_documents
        .insert(include_tab.clone());
    let deck = harness.state.netlist.decks.first().map(|deck| deck.id);
    harness
        .state
        .netlist
        .set_front(super::super::NetlistTab::Include {
            deck,
            path: "a.inc".to_owned(),
        });
    harness.model.simulation.source.netlist_content = "* a.inc\nR9 x 0 1k\n".into();
    let include_editor = editor_id_in(&harness.model, &harness.state.netlist);
    assert_ne!(include_editor, deck_editor);
    frame(&mut harness);
    assert_eq!(session_count(&context), with_the_deck + 1);
    assert!(
        context.data_mut(|data| data
            .get_temp::<super::highlight::SourceComments>(include_editor.with("source-comments"))
            .is_some()),
        "the page reads the include's comments"
    );

    // Closing the tab returns to the deck and lets the include's editor go.
    crate::workbench::chrome::document_bar::code::close_netlist_dependency(
        &mut harness.state.netlist_open_documents,
        &include_tab,
    );
    assert!(super::super::close_active_dependency_in(
        &mut harness.model,
        &mut harness.state.netlist,
        &mut harness.runs,
    ));
    frame(&mut harness);
    assert_eq!(session_count(&context), with_the_deck);
    assert!(
        crate::workbench::text_editor::virtual_text_editor::shown_source(&context, include_editor)
            .is_none()
    );
    assert!(
        context.data_mut(|data| data
            .get_temp::<super::highlight::SourceComments>(include_editor.with("source-comments"))
            .is_none()),
        "what the page read of the include goes with it"
    );
    assert!(
        crate::workbench::text_editor::virtual_text_editor::shown_source(&context, deck_editor)
            .is_some(),
        "the deck keeps its editor"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn run_findings_land_offscreen_and_reject_a_revision_edited_while_blocked() {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    let mut harness = harness();
    open_deck(&mut harness, "test.cir", "amp\nR1 a\n.op\n.end\n");
    crate::workbench::documents::deck_files::read_decks_away_here();
    let messages =
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates);
    let netlist = &mut harness.state.netlist;
    let turn = Arc::clone(&netlist.live_check.turn);
    let held = turn.lock().unwrap();
    let resolutions = BTreeMap::new();
    bring_findings_current(&harness.model, netlist, &resolutions, messages);
    assert!(netlist.live_check.running.is_some());
    assert_eq!(netlist.live_check.turns.taken.load(Ordering::SeqCst), 0);
    assert_eq!(netlist.diag_revision, None);
    let first = netlist.revision;
    harness
        .model
        .simulation
        .source
        .netlist_content
        .set("amp\nR1 a 0 1k\n.op\n.end\n".to_owned());
    netlist.revision += 1;
    drop(held);

    // No editor paint. Only poll as the frame loop does on other pages.
    let land = |netlist: &mut super::super::NetlistDocumentState| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while netlist.live_check.running.is_some() {
            assert!(Instant::now() < deadline);
            poll_findings(&harness.model, netlist);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    land(netlist);
    assert_eq!(netlist.diag_revision, None);
    assert!(netlist.diagnostics.is_empty());
    bring_findings_current(&harness.model, netlist, &resolutions, messages);
    land(netlist);
    assert_eq!(netlist.diag_revision, Some(first + 1));
    assert_eq!(netlist.live_check.turns.taken.load(Ordering::SeqCst), 2);
    assert!(
        !netlist
            .diagnostics
            .iter()
            .any(|d| d.severity == DiagnosticSeverity::Error)
    );
}

/// A check that reports after the text moved on is dropped: what it found
/// in the text before is never shown against the newer text, and the check
/// of the text as it stands is.
#[test]
fn a_check_of_a_text_the_editor_moved_past_is_dropped() {
    let mut harness = harness();
    harness
        .model
        .simulation
        .source
        .netlist_content
        .set("amp\nR1 a\n.op\n.end\n".to_owned());
    harness.state.netlist.revision = 1;
    let basis = CheckBasis::of(&harness.model, &harness.state.netlist).into_owned();
    let resolutions = BTreeMap::new();
    let before = SourceCheck::of(
        &harness.model,
        &harness.state.netlist,
        &resolutions,
        1,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
    )
    .run(&NoAbort);
    assert!(
        before
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error),
        "the resistor that names one node is an error"
    );

    // The writer finishes the card before that check reports.
    harness
        .model
        .simulation
        .source
        .netlist_content
        .set("amp\nR1 a 0 1k\n.op\n.end\n".to_owned());
    harness.state.netlist.revision = 2;
    receive_check(&mut harness.state.netlist, &basis, before);
    assert_eq!(harness.state.netlist.diag_revision, None);
    assert!(harness.state.netlist.diagnostics.is_empty());

    let after = SourceCheck::of(
        &harness.model,
        &harness.state.netlist,
        &resolutions,
        2,
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
    )
    .run(&NoAbort);
    receive_check(&mut harness.state.netlist, &basis, after);
    assert_eq!(harness.state.netlist.diag_revision, Some(2));
    assert!(
        !harness
            .state
            .netlist
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error),
        "{:?}",
        harness.state.netlist.diagnostics
    );
}

/// Checks started one after another while a stopped check still reads, as
/// a slow frame after each key starts them, wait for it rather than read
/// beside it: each stops the one before, a check stopped before its turn
/// came never reads the text, and the check of the latest text is the one
/// that reads it and is received.
#[test]
fn checks_started_in_a_row_leave_one_check_reading_and_the_latest_wins() {
    use std::sync::atomic::Ordering;
    let mut harness = harness();
    harness
        .model
        .simulation
        .source
        .netlist_content
        .set("amp\nR1 a\n.op\n.end\n".to_owned());
    let messages =
        crate::workbench::MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates);
    let resolutions = BTreeMap::new();
    let mut live = LiveCheck::default();
    // The turn a stopped check still reading holds.
    let turn = Arc::clone(&live.turn);
    let reading = turn.lock().expect("the turn is free");
    for revision in 1..=6 {
        harness.state.netlist.revision = revision;
        let check = SourceCheck::of(
            &harness.model,
            &harness.state.netlist,
            &resolutions,
            revision,
            messages,
        );
        live.start(check, || {});
    }
    assert_eq!(
        live.turns.taken.load(Ordering::SeqCst),
        0,
        "none reads beside it"
    );
    drop(reading);
    live.wait();
    let received = live.take_finished().expect("the latest check reports");
    assert_eq!(
        received.revision, 6,
        "the check of the latest text is received"
    );
    assert!(
        received
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error),
        "it read the text: the resistor that names one node is found"
    );
    assert_eq!(
        live.turns.taken.load(Ordering::SeqCst),
        1,
        "only the latest read"
    );
    assert_eq!(
        live.turns.most.load(Ordering::SeqCst),
        1,
        "one check read at a time"
    );
}

/// In the application the check runs while the frame goes on: the deck is
/// shown in the frame that opens it, and what the check found is shown in
/// the first frame after it reports.
#[test]
fn the_deck_shows_at_once_and_its_findings_once_the_check_reports() {
    let mut harness = harness();
    harness
        .model
        .simulation
        .source
        .netlist_content
        .set("amp\nR1 a\n.op\n.end\n".to_owned());
    harness.state.netlist.live_check.detached = true;
    let context = egui::Context::default();
    crate::ui::Theme::default().apply(&context);
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(900.0, 600.0),
        )),
        ..Default::default()
    };
    let _ = context.clone().run_headless(input.clone(), |ui| {
        show_state(ui, &mut harness);
    });
    let editor = editor_id_in(&harness.model, &harness.state.netlist);
    assert_eq!(
        crate::workbench::text_editor::virtual_text_editor::shown_source(&context, editor)
            .as_deref(),
        Some(harness.model.simulation.source.netlist_content.as_str()),
        "the deck is shown in the frame that opens it"
    );

    harness.state.netlist.live_check.wait();
    let _ = context.clone().run_headless(input, |ui| {
        show_state(ui, &mut harness);
    });
    assert_eq!(
        harness.state.netlist.diag_revision,
        Some(harness.state.netlist.revision)
    );
    assert!(
        harness
            .state
            .netlist
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error),
        "the resistor that names one node is found"
    );
}
