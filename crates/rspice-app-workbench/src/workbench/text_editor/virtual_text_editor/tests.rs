//! The virtual editor's own tests: text fidelity, folding and the bounded
//! viewport.

use super::*;
use crate::workbench::text_editor::text_editor_commands::queue_caret_char_index;
use rspice_ui_kit::raster::HeadlessContext as _;

pub(super) fn test_style<'a>(
    edited: &'a std::collections::HashSet<usize>,
) -> VirtualEditorStyle<'a> {
    VirtualEditorStyle {
        accessible_label: "Test source editor",
        messages: crate::workbench::localization::MessageCatalog::new(
            crate::workbench::localization::UiTextLocale::EnglishUnitedStates,
        ),
        font: FontId::monospace(11.0),
        line_height: 17.0,
        gutter_width: 47.0,
        code_left_padding: 12.0,
        background: Color32::BLACK,
        hover_background: Color32::from_gray(24),
        active_background: Color32::from_gray(28),
        selection_background: Color32::from_rgb(32, 64, 96),
        text: Color32::WHITE,
        text_dim: Color32::LIGHT_GRAY,
        text_faint: Color32::GRAY,
        border: Color32::DARK_GRAY,
        accent: Color32::LIGHT_BLUE,
        error: Color32::RED,
        warning: Color32::YELLOW,
        edited_lines: edited,
        cross_probe_line: None,
        marks: &[],
        marks_outdated: false,
        occurrences: &[],
        owner_history: false,
        find_in_files: false,
    }
}

#[test]
fn newline_normalization_respects_document_policy() {
    assert_eq!(normalize_newlines("a\r\nb\rc\n", "\n"), "a\nb\nc\n");
    assert_eq!(normalize_newlines("a\r\nb\rc\n", "\r\n"), "a\r\nb\r\nc\r\n");
}

#[test]
fn accessible_text_is_whitespace_normalized_and_strictly_bounded() {
    assert_eq!(
        accessibility::bounded_accessible_text(" alpha\n\tbeta ", 32),
        "alpha beta"
    );
    let bounded = accessibility::bounded_accessible_text(&"x".repeat(10_000), 64);
    assert_eq!(bounded.chars().count(), 64);
    assert!(bounded.ends_with('…'));
}

#[test]
fn ime_surrounding_deletion_preserves_selections_and_undo() {
    let mut session = VirtualEditorSession::default();
    session.model.insert_at_selections("a界選λ語文b");
    let original = vec![
        TextSelection {
            anchor: 3,
            cursor: 2,
        },
        TextSelection {
            anchor: 4,
            cursor: 5,
        },
    ];
    session.model.set_selections(original.clone());
    handle_ime(
        &mut session,
        egui::ImeEvent::DeleteSurrounding {
            before_chars: 1,
            after_chars: 1,
        },
    );
    assert_eq!(session.model.to_source(), "a選語b");
    assert_eq!(
        session.model.selections(),
        &[
            TextSelection {
                anchor: 2,
                cursor: 1
            },
            TextSelection {
                anchor: 2,
                cursor: 3
            },
        ]
    );
    assert!(session.model.undo());
    assert_eq!(session.model.to_source(), "a界選λ語文b");
    assert_eq!(session.model.selections(), original);
}

#[test]
fn ime_surrounding_deletion_survives_a_preedit_commit() {
    let mut session = VirtualEditorSession::default();
    session.model.insert_at_selections("a界λb");
    session.model.set_selections(vec![TextSelection::caret(2)]);
    handle_ime(
        &mut session,
        egui::ImeEvent::Preedit {
            text: "k".to_owned(),
            active_range_chars: Some(0..1),
        },
    );
    handle_ime(
        &mut session,
        egui::ImeEvent::DeleteSurrounding {
            before_chars: 1,
            after_chars: 1,
        },
    );
    assert_eq!(session.model.to_source(), "akb");
    handle_ime(&mut session, egui::ImeEvent::Commit("か".to_owned()));
    assert_eq!(session.model.to_source(), "aかb");
}

/// Text an input method has not committed is no edit: the owner is told of
/// the committed text alone, and of nothing when the composition is dropped.
#[test]
fn a_composition_is_told_to_the_owner_once_it_is_committed() {
    let compose = |text: &str| {
        egui::Event::Ime(egui::ImeEvent::Preedit {
            text: text.to_owned(),
            active_range_chars: None,
        })
    };
    let commit = |text: &str| egui::Event::Ime(egui::ImeEvent::Commit(text.to_owned()));
    let mut editor = ScriptedEditor::new("* ");
    let _ = editor.key(Key::End, Modifiers::NONE);
    for text in ["k", "ka"] {
        let frame = editor.frame(vec![compose(text)]);
        assert!(!frame.changed);
        assert_eq!(frame.cursor, 2);
        assert_eq!(editor.source.to_string(), "* ");
        assert_eq!(
            shown_source(&editor.context, editor.id),
            Some(format!("* {text}"))
        );
    }
    assert!(editor.frame(vec![compose(""), commit("か")]).changed);
    assert_eq!(editor.source.to_string(), "* か");

    let _ = editor.frame(vec![compose("k")]);
    assert!(!editor.frame(vec![compose("")]).changed);
    assert_eq!(editor.source.to_string(), "* か");
}

/// A composition left open ends with the next key or text and when the
/// keyboard goes elsewhere. The one after it starts from the text as it is
/// then, so nothing typed between the two is lost.
#[test]
fn text_typed_after_an_unfinished_composition_outlives_the_next_one() {
    let compose = |text: &str| {
        egui::Event::Ime(egui::ImeEvent::Preedit {
            text: text.to_owned(),
            active_range_chars: None,
        })
    };
    let mut editor = ScriptedEditor::new("* ");
    let _ = editor.key(Key::End, Modifiers::NONE);
    let _ = editor.frame(vec![compose("ka")]);
    let frame = editor.frame(vec![egui::Event::Text("a".to_owned())]);
    assert!(frame.changed);
    assert_eq!(editor.source.to_string(), "* a");

    let _ = editor.frame(vec![compose("ka")]);
    editor
        .context
        .memory_mut(|memory| memory.surrender_focus(editor.id));
    assert!(!editor.frame(Vec::new()).changed);
    assert_eq!(
        shown_source(&editor.context, editor.id).as_deref(),
        Some("* a")
    );
    editor
        .context
        .memory_mut(|memory| memory.request_focus(editor.id));
    let _ = editor.frame(vec![egui::Event::Text("b".to_owned())]);
    let _ = editor.frame(vec![compose("ka")]);
    let _ = editor.frame(vec![egui::Event::Ime(egui::ImeEvent::Commit(
        "か".to_owned(),
    ))]);
    assert_eq!(editor.source.to_string(), "* abか");
}

#[test]
fn ime_preedit_is_replaced_instead_of_accumulated() {
    let mut session = VirtualEditorSession::default();
    handle_ime(
        &mut session,
        egui::ImeEvent::Preedit {
            text: "k".to_owned(),
            active_range_chars: Some(0..1),
        },
    );
    handle_ime(
        &mut session,
        egui::ImeEvent::Preedit {
            text: "ka".to_owned(),
            active_range_chars: Some(0..2),
        },
    );
    assert_eq!(session.model.to_source(), "ka");
    handle_ime(&mut session, egui::ImeEvent::Commit("か".to_owned()));
    assert_eq!(session.model.to_source(), "か");
    assert!(session.model.undo());
    assert_eq!(session.model.to_source(), "");
}

#[test]
fn release_text_fidelity_matrix_preserves_large_unicode_ime_clipboard_and_paste_content() {
    let mut large_bytes = Vec::with_capacity(1_000_010);
    large_bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    large_bytes.extend_from_slice(b"* ");
    large_bytes.extend(std::iter::repeat_n(b'R', 1_000_000));
    large_bytes.extend_from_slice(b"\r\n.end\r\n");
    let large = TextDocumentModel::from_bytes(&large_bytes).expect("large source is valid");
    assert_eq!(
        large.encoding(),
        super::super::text_document_model::TextEncoding::Utf8Bom
    );
    assert_eq!(large.preferred_newline(), "\r\n");
    assert_eq!(large.encoded_bytes(), large_bytes);
    let far_right = large.viewport(0, 1, 999_980, 32, 0, 0);
    assert_eq!(far_right.len(), 1);
    assert!(far_right[0].text.chars().count() <= 32);
    assert_eq!(far_right[0].first_column, 999_980);

    let alpha = '\u{03B1}';
    let beta = '\u{03B2}';
    let mut selected = TextDocumentModel::from_source(&format!("{alpha}\r\n{beta}\r\n"));
    selected.set_selections(vec![
        TextSelection {
            anchor: 0,
            cursor: 1,
        },
        TextSelection {
            anchor: 3,
            cursor: 4,
        },
    ]);
    let context = egui::Context::default();
    let output = context.run_headless(Default::default(), |ui| copy_selection(ui, &selected));
    let expected_copy = format!("{alpha}\r\n{beta}");
    assert!(output.platform_output.commands.iter().any(|command| {
        matches!(
            command,
            egui::OutputCommand::CopyText(text) if text.as_str() == expected_copy
        )
    }));

    let mut session = VirtualEditorSession {
        model: TextDocumentModel::from_source("prefix\r\n"),
        ..VirtualEditorSession::default()
    };
    session
        .model
        .set_selections(vec![TextSelection::caret(session.model.len_chars())]);
    let paste = "\u{4E00}\n\u{4E8C}\r\u{4E09}";
    let keys = KeyContext {
        os: egui::os::OperatingSystem::Windows,
        editable: true,
        syntax: EditorSyntax::Toml,
        page_rows: 20,
        tab_moves_focus: false,
        now: 0.0,
    };
    let _ = context.run_headless(Default::default(), |ui| {
        handle_event(
            ui,
            &mut session,
            egui::Event::Paste(paste.to_owned()),
            &keys,
            &mut InputOutcome::default(),
        );
    });
    assert_eq!(
        session.model.to_source(),
        "prefix\r\n\u{4E00}\r\n\u{4E8C}\r\n\u{4E09}"
    );

    let before_ime = session.model.to_source();
    handle_ime(
        &mut session,
        egui::ImeEvent::Preedit {
            text: "\u{65E5}".to_owned(),
            active_range_chars: Some(0..1),
        },
    );
    handle_ime(
        &mut session,
        egui::ImeEvent::Preedit {
            text: "\u{65E5}\u{672C}".to_owned(),
            active_range_chars: Some(0..2),
        },
    );
    handle_ime(
        &mut session,
        egui::ImeEvent::Commit("\u{65E5}\u{672C}\u{8A9E}\u{1F9EA}".to_owned()),
    );
    assert_eq!(
        session.model.to_source(),
        format!("{before_ime}\u{65E5}\u{672C}\u{8A9E}\u{1F9EA}")
    );
    assert!(session.model.undo());
    assert_eq!(session.model.to_source(), before_ime);

    let invalid = [b'o', b'k', 0xF0, 0x28, 0x8C, 0x28];
    assert_eq!(
        TextDocumentModel::from_bytes(&invalid).unwrap_err(),
        super::super::text_document_model::SourceTextError::InvalidUtf8 { valid_up_to: 2 }
    );
}

#[test]
fn word_navigation_is_unicode_safe() {
    let mut model = TextDocumentModel::from_source("αβ gamma");
    model.set_selections(vec![TextSelection::caret(model.len_chars())]);
    move_horizontal(&mut model, false, false, Some(Words::Plain));
    assert_eq!(model.selections(), &[TextSelection::caret(3)]);
    move_horizontal(&mut model, false, false, Some(Words::Plain));
    assert_eq!(model.selections(), &[TextSelection::caret(0)]);
}

#[test]
fn enter_and_tab_indent_by_the_files_step() {
    let mut model = TextDocumentModel::from_source("analog begin");
    model.set_selections(vec![TextSelection::caret(12)]);
    assert!(insert_smart_newline(
        &mut model,
        EditorSyntax::VerilogA,
        Indentation::Spaces(2)
    ));
    assert_eq!(model.to_source(), "analog begin\n  ");
    let mut model = TextDocumentModel::from_source("\tx");
    model.set_selections(vec![TextSelection::caret(1)]);
    indent_at_selections(&mut model, EditorSyntax::VerilogA, Indentation::Tab);
    assert_eq!(model.to_source(), "\t\tx");
    let mut model = TextDocumentModel::from_source("ab");
    model.set_selections(vec![TextSelection::caret(1)]);
    indent_at_selections(&mut model, EditorSyntax::VerilogA, Indentation::Spaces(2));
    assert_eq!(model.to_source(), "a b");
}

#[test]
fn disjoint_multicursor_structural_edit_is_one_transaction() {
    let mut model = TextDocumentModel::from_source("a\nb\nc\n");
    model.set_selections(vec![TextSelection::caret(0), TextSelection::caret(4)]);
    assert!(apply_model_structural(
        &mut model,
        EditorSyntax::Spice,
        Indentation::default(),
        StructuralCommand::ToggleComment,
    ));
    assert_eq!(model.to_source(), "* a\nb\n* c\n");
    assert_eq!(model.selections().len(), 2);
    assert!(model.undo());
    assert_eq!(model.to_source(), "a\nb\nc\n");
}

#[test]
fn smart_newline_preserves_line_endings_and_indents_language_blocks() {
    let mut model = TextDocumentModel::from_source("    .subckt amp a b\r\n");
    model.set_selections(vec![TextSelection::caret(19)]);
    assert!(insert_smart_newline(
        &mut model,
        EditorSyntax::Spice,
        Indentation::default()
    ));
    assert_eq!(model.to_source(), "    .subckt amp a b\r\n        \r\n");
}

#[test]
fn fold_all_discovers_language_regions_and_unfold_all_restores_every_line() {
    let mut session = VirtualEditorSession {
        model: TextDocumentModel::from_source(
            "module gain(in, out);\n  analog begin\n    V(out) <+ V(in);\n  end\nendmodule\nmodule other;\nendmodule\n",
        ),
        ..VirtualEditorSession::default()
    };
    handle_view_command(
        &mut session,
        EditorSyntax::VerilogA,
        EditorViewCommand::FoldAll,
    );
    assert_eq!(session.model.folds().len(), 2);
    assert!(session.model.visible_line_count() < session.model.line_count());
    handle_view_command(
        &mut session,
        EditorSyntax::VerilogA,
        EditorViewCommand::UnfoldAll,
    );
    assert!(session.model.folds().is_empty());
    assert_eq!(
        session.model.visible_line_count(),
        session.model.line_count()
    );
}

/// A match is set in its ink from its first character to its last, wherever
/// the colours of the code change, and the text beside it keeps its own.
#[test]
fn a_match_takes_its_ink_over_the_colours_of_the_code() {
    let font = FontId::monospace(12.0);
    let mut job = egui::text::LayoutJob::default();
    let format = |color| egui::TextFormat::simple(font.clone(), color);
    job.append("Rà in", 0.0, format(Color32::RED));
    job.append(" 4k入", 0.0, format(Color32::GREEN));
    ink_columns(&mut job, 1..7, Color32::WHITE);
    let sections = job.sections.iter().map(|section| {
        let bytes = section.byte_range.start.0..section.byte_range.end.0;
        (&job.text[bytes], section.format.color)
    });
    assert_eq!(
        sections.collect::<Vec<_>>(),
        [
            ("R", Color32::RED),
            ("à in", Color32::WHITE),
            (" 4", Color32::WHITE),
            ("k入", Color32::GREEN),
        ]
    );
}

#[test]
fn a_word_move_takes_a_word_or_a_run_of_punctuation_and_not_both() {
    for (text, caret, forward, left) in [
        ("V(out", 5, false, "V("),
        ("4.7k", 4, false, "4."),
        ("foo(bar)", 0, true, "(bar)"),
        ("a <+ b", 1, true, "a b"),
        ("* cafe\u{301}s", 8, false, "* "),
    ] {
        let mut model = TextDocumentModel::from_source(text);
        model.set_selections(vec![TextSelection::caret(caret)]);
        delete_to(&mut model, Words::Plain, forward, Reach::Word);
        assert_eq!(model.to_source(), left, "{text:?} from {caret}");
    }

    let mut model = TextDocumentModel::from_source("V(out) <+ 1;\r\nend");
    let length = model.len_chars();
    let mut stops = |forward: bool, end: usize| {
        let mut stops = Vec::new();
        while model.selections()[0].cursor != end {
            move_horizontal(&mut model, forward, false, Some(Words::Plain));
            stops.push(model.selections()[0].cursor);
        }
        stops
    };
    assert_eq!(stops(true, length), [1, 2, 5, 6, 9, 11, 12, 17]);
    assert_eq!(stops(false, 0), [14, 11, 10, 7, 5, 2, 1, 0]);
}

/// Unfold at caret opens the one fold the caret's line is in and leaves the
/// others folded; on a line in no fold it opens nothing.
#[test]
fn unfold_at_caret_opens_only_the_fold_the_caret_is_in() {
    let mut session = VirtualEditorSession {
        model: TextDocumentModel::from_source(
            "module gain(in, out);\n  analog begin\n    V(out) <+ V(in);\n  end\nendmodule\nmodule other;\nendmodule\n",
        ),
        ..VirtualEditorSession::default()
    };
    handle_view_command(
        &mut session,
        EditorSyntax::VerilogA,
        EditorViewCommand::FoldAll,
    );
    let folds = |session: &VirtualEditorSession| {
        session
            .model
            .folds()
            .iter()
            .map(|fold| (fold.start_line, fold.end_line))
            .collect::<Vec<_>>()
    };
    let [first, second] = folds(&session)[..] else {
        panic!("each module folds: {:?}", folds(&session));
    };

    let caret = session.model.char_at_line_column(second.0, 3);
    session
        .model
        .set_selections(vec![TextSelection::caret(caret)]);
    handle_view_command(
        &mut session,
        EditorSyntax::VerilogA,
        EditorViewCommand::UnfoldAtCaret,
    );
    assert_eq!(folds(&session), [first], "the second module opens alone");

    let end = session.model.len_chars();
    session
        .model
        .set_selections(vec![TextSelection::caret(end)]);
    handle_view_command(
        &mut session,
        EditorSyntax::VerilogA,
        EditorViewCommand::UnfoldAtCaret,
    );
    assert_eq!(folds(&session), [first], "past every fold nothing opens");
}

#[test]
fn requested_line_unfolds_and_reveals_a_collapsed_target() {
    let context = egui::Context::default();
    let editor_id = egui::Id::new("folded-reveal-editor-test");
    let mut session = VirtualEditorSession {
        model: TextDocumentModel::from_source(".subckt amp in out\nR1 in out 1k\n.ends\n.end\n"),
        ..Default::default()
    };
    assert!(session.model.fold_lines(0, 3));
    let mut source = session.model.snapshot();
    session.bound_revision = source.revision();
    session.maximum_cells = session.model.maximum_line_cells();
    context.data_mut(|data| {
        data.insert_temp(editor_id.with("virtual-session"), session);
    });
    let edited = std::collections::HashSet::new();
    let style = test_style(&edited);
    let _ = context.run_headless(Default::default(), |ui| {
        let _ = show_virtual_text_editor(
            ui,
            editor_id,
            &mut source,
            true,
            EditorSyntax::Spice,
            Some(2),
            &style,
            |_, row, font| {
                egui::text::LayoutJob::simple_singleline(row.text.to_owned(), font, Color32::WHITE)
            },
            |_| None,
            |_| None,
        );
    });
    let session = context
        .data_mut(|data| {
            data.remove_temp::<VirtualEditorSession>(editor_id.with("virtual-session"))
        })
        .expect("retained virtual-editor session");
    assert!(session.model.folds().is_empty());
    assert_eq!(
        session
            .model
            .line_column_for_char(session.model.selections()[0].cursor),
        (1, 0)
    );
}

#[test]
fn toml_fold_discovery_is_deterministic() {
    let toml =
        TextDocumentModel::from_source("title = 'x'\n[first]\na = 1\nb = 2\n[second]\nc = 3\n");
    assert_eq!(
        discover_fold_regions(&toml, EditorSyntax::Toml),
        vec![(1, 4), (4, 7)]
    );
}

/// Two branches of an `if` inside the analog block of a module.
const NESTED_BRANCHES: &str = "module amp(inp, out);
  analog begin
    if (g > 1) begin
      V(out) <+ g * V(inp);
    end else begin
      V(out) <+ V(inp);
    end
  end
endmodule
";

#[test]
fn fold_selection_at_a_caret_folds_the_innermost_block_around_it_then_the_next() {
    let mut session = VirtualEditorSession {
        model: TextDocumentModel::from_source(NESTED_BRANCHES),
        ..VirtualEditorSession::default()
    };
    let caret = session.model.char_at_line_column(2, 8);
    session
        .model
        .set_selections(vec![TextSelection::caret(caret)]);
    let folds = |session: &VirtualEditorSession| {
        session
            .model
            .folds()
            .iter()
            .map(|fold| (fold.start_line, fold.end_line))
            .collect::<Vec<_>>()
    };
    handle_view_command(
        &mut session,
        EditorSyntax::VerilogA,
        EditorViewCommand::FoldSelection,
    );
    assert_eq!(folds(&session), [(2, 4)], "the `if` branch alone");
    handle_view_command(
        &mut session,
        EditorSyntax::VerilogA,
        EditorViewCommand::FoldSelection,
    );
    assert_eq!(folds(&session), [(1, 8)], "then the analog block around it");

    // A caret outside every block folds nothing.
    let mut outside = VirtualEditorSession {
        model: TextDocumentModel::from_source(NESTED_BRANCHES),
        ..VirtualEditorSession::default()
    };
    let end = outside.model.len_chars();
    outside
        .model
        .set_selections(vec![TextSelection::caret(end)]);
    handle_view_command(
        &mut outside,
        EditorSyntax::VerilogA,
        EditorViewCommand::FoldSelection,
    );
    assert!(outside.model.folds().is_empty());
}

#[test]
fn verilog_a_indents_after_a_line_that_opens_a_block_and_only_then() {
    let newline_after = |line: &str| {
        let mut model = TextDocumentModel::from_source(line);
        model.set_selections(vec![TextSelection::caret(model.len_chars())]);
        assert!(insert_smart_newline(
            &mut model,
            EditorSyntax::VerilogA,
            Indentation::default()
        ));
        model.to_source()
    };
    assert_eq!(newline_after("  analog begin"), "  analog begin\n      ");
    assert_eq!(newline_after("  case (x)"), "  case (x)\n      ");
    assert_eq!(newline_after("`ifdef FAST"), "`ifdef FAST\n    ");
    assert_eq!(newline_after("  `else"), "  `else\n      ");
    assert_eq!(
        newline_after("  end else begin"),
        "  end else begin\n      "
    );
    assert_eq!(newline_after("module m(a);"), "module m(a);\n    ");
    assert_eq!(newline_after("  end"), "  end\n  ");
    assert_eq!(newline_after("  x = 1; // begin"), "  x = 1; // begin\n  ");
    assert_eq!(newline_after("  y = {a, b, {"), "  y = {a, b, {\n  ");
}

#[test]
fn five_million_line_fold_discovery_streams_without_a_line_vector() {
    let source = "x\n".repeat(5_000_000);
    let model = TextDocumentModel::from_source(&source);
    assert!(discover_fold_regions(&model, EditorSyntax::Toml).is_empty());
    assert!(discover_fold_regions(&model, EditorSyntax::Spice).is_empty());
}

#[test]
fn widget_lays_out_only_a_bounded_large_document_viewport() {
    let context = egui::Context::default();
    let mut source = TextSnapshot::new(
        &(0..100_000)
            .map(|line| format!("R{line} n{line} 0 1k\n"))
            .collect::<String>(),
    );
    let original = source.clone();
    let edited = std::collections::HashSet::new();
    let style = test_style(&edited);
    let mut laid_out = 0_usize;
    let mut changed = true;
    let raw_input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            Vec2::new(900.0, 600.0),
        )),
        ..Default::default()
    };
    let _ = context.run_headless(raw_input, |ui| {
        let output = show_virtual_text_editor(
            ui,
            egui::Id::new("large-editor-test"),
            &mut source,
            true,
            EditorSyntax::Spice,
            None,
            &style,
            |_, row, font| {
                laid_out += 1;
                egui::text::LayoutJob::simple_singleline(row.text.to_owned(), font, Color32::WHITE)
            },
            |_| None,
            |_| None,
        );
        changed = output.changed;
    });

    assert!(!changed);
    assert_eq!(source, original);
    assert!(laid_out > 0);
    assert!(laid_out < 80, "laid out {laid_out} rows");
}

#[test]
fn maximum_column_reconciliation_is_revision_bound_and_chunked() {
    let mut source = "x\n".repeat(MAXIMUM_COLUMN_SCAN_LINES_PER_FRAME + 2);
    source.push_str(&"z".repeat(1_000));
    let mut session = VirtualEditorSession {
        model: TextDocumentModel::from_source(&source),
        maximum_cells: 0,
        ..VirtualEditorSession::default()
    };
    restart_maximum_column_scan(&mut session);
    advance_maximum_column_scan(&mut session);
    let first = session
        .maximum_column_scan
        .expect("large document scan remains pending");
    assert_eq!(first.next_line, MAXIMUM_COLUMN_SCAN_LINES_PER_FRAME);
    assert_eq!(session.maximum_cells, 1);
    advance_maximum_column_scan(&mut session);
    assert!(session.maximum_column_scan.is_none());
    assert_eq!(session.maximum_cells, 1_000);

    assert!(session.model.synchronize_source("a\n"));
    restart_maximum_column_scan(&mut session);
    assert_eq!(
        session.maximum_cells, 1_000,
        "the old extent remains usable until the bounded scan completes"
    );
    advance_maximum_column_scan(&mut session);
    assert!(session.maximum_column_scan.is_none());
    assert_eq!(session.maximum_cells, 1);

    let inserted = format!("short\n{}\nend", "q".repeat(2_000));
    grow_maximum_cells_for_insertion(&mut session, &inserted);
    assert!(
        session.maximum_cells >= 2_000,
        "a long intermediate pasted line must grow the canvas immediately"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn widget_exposes_active_line_read_only_and_diagnostic_context_to_accesskit() {
    let context = egui::Context::default();
    context.enable_accesskit();
    crate::ui::Theme::default().apply(&context);
    let mut source = TextSnapshot::from("R1 input output 1k\nV1 input 0 1\n");
    let mut edited = std::collections::HashSet::new();
    edited.insert(1);
    let mut style = test_style(&edited);
    style.accessible_label = "Generated SPICE netlist viewer";
    let raw_input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            Vec2::new(900.0, 600.0),
        )),
        ..Default::default()
    };
    let nodes = context
        .run_headless(raw_input, |ui| {
            let _ = show_virtual_text_editor(
                ui,
                egui::Id::new("accessible-editor-test"),
                &mut source,
                false,
                EditorSyntax::Spice,
                Some(2),
                &style,
                |_, row, font| {
                    egui::text::LayoutJob::simple_singleline(
                        row.text.to_owned(),
                        font,
                        Color32::WHITE,
                    )
                },
                |_| None,
                |line| {
                    (line == 1).then(|| {
                        "One warning diagnostic on this line, TEST-001: Check the source."
                            .to_owned()
                    })
                },
            );
        })
        .platform_output
        .accesskit_update
        .expect("AccessKit editor tree")
        .nodes;

    let editor = nodes
        .iter()
        .find_map(|(_, node)| {
            (node.role() == egui::accesskit::Role::MultilineTextInput
                && node.label() == Some("Generated SPICE netlist viewer"))
            .then_some(node)
        })
        .expect("named multiline editor node");
    let description = editor.description().expect("editor description");
    assert!(description.contains("Line 2 of 3, column 1. Read-only."));
    assert!(description.contains("One warning diagnostic on this line"));
    assert!(description.contains("TEST-001"));
    assert!(description.contains("Modified line"));
    assert!(editor.is_read_only());
    assert!(editor.text_selection().is_some());
    let active_text = nodes
        .iter()
        .find_map(|(_, node)| {
            (node.role() == egui::accesskit::Role::TextRun
                && node.value().map(str::trim_end) == Some("V1 input 0 1"))
            .then_some(node)
        })
        .expect("active-line TextRun");
    let bounds = active_text.bounds().expect("active-line bounds");
    assert!(
        bounds.y0 >= f64::from(style.line_height),
        "line-two accessibility geometry must not overlap line one: {bounds:?}"
    );
}

/// A screen reader is given the caret's line and three lines either side,
/// each row of them where it is drawn; the lines beyond are left out.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn accessible_text_is_the_caret_line_and_three_lines_either_side() {
    let context = egui::Context::default();
    context.enable_accesskit();
    crate::ui::Theme::default().apply(&context);
    let mut source = TextSnapshot::from(
        (1..=20)
            .map(|line| format!("line {line}\n"))
            .collect::<String>(),
    );
    let edited = std::collections::HashSet::new();
    let style = test_style(&edited);
    let nodes = context
        .run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    Vec2::new(900.0, 600.0),
                )),
                ..Default::default()
            },
            |ui| {
                let _ = show_virtual_text_editor(
                    ui,
                    egui::Id::new("window-accessible-editor-test"),
                    &mut source,
                    true,
                    EditorSyntax::Spice,
                    Some(10),
                    &style,
                    |_, row, font| {
                        egui::text::LayoutJob::simple_singleline(
                            row.text.to_owned(),
                            font,
                            Color32::WHITE,
                        )
                    },
                    |_| None,
                    |_| None,
                );
            },
        )
        .platform_output
        .accesskit_update
        .expect("AccessKit editor tree")
        .nodes;
    let mut rows = nodes
        .iter()
        .filter(|(_, node)| node.role() == egui::accesskit::Role::TextRun)
        .map(|(_, node)| {
            (
                node.bounds().expect("a row's bounds").y0,
                node.value().unwrap_or_default().trim_end().to_owned(),
            )
        })
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| left.0.total_cmp(&right.0));
    assert_eq!(
        rows.iter()
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>(),
        [
            "line 7", "line 8", "line 9", "line 10", "line 11", "line 12", "line 13"
        ]
    );
    let pitch = rows[1].0 - rows[0].0;
    assert!(
        (pitch - f64::from(style.line_height)).abs() < 0.5,
        "each line's bounds are where it is drawn: {pitch}"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn accesskit_active_line_payload_is_bounded_for_extreme_source_lines() {
    let context = egui::Context::default();
    context.enable_accesskit();
    crate::ui::Theme::default().apply(&context);
    let mut source = TextSnapshot::from("x".repeat(50_000));
    let edited = std::collections::HashSet::new();
    let style = test_style(&edited);
    let nodes = context
        .run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    Vec2::new(900.0, 600.0),
                )),
                ..Default::default()
            },
            |ui| {
                let _ = show_virtual_text_editor(
                    ui,
                    egui::Id::new("bounded-accessible-editor-test"),
                    &mut source,
                    true,
                    EditorSyntax::Spice,
                    None,
                    &style,
                    |_, row, font| {
                        egui::text::LayoutJob::simple_singleline(
                            row.text.to_owned(),
                            font,
                            Color32::WHITE,
                        )
                    },
                    |_| None,
                    |_| None,
                );
            },
        )
        .platform_output
        .accesskit_update
        .expect("AccessKit editor tree")
        .nodes;
    let exposed_characters = nodes
        .iter()
        .filter(|(_, node)| node.role() == egui::accesskit::Role::TextRun)
        .map(|(_, node)| node.value().unwrap_or_default().chars().count())
        .sum::<usize>();
    assert_eq!(exposed_characters, MAX_ACCESSIBLE_LINE_CHARS);
    assert!(nodes.iter().any(|(_, node)| {
        node.description()
            .is_some_and(|description| description.contains("of 50000"))
    }));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn accesskit_excerpt_geometry_tracks_the_real_horizontal_source_column() {
    let context = egui::Context::default();
    context.enable_accesskit();
    crate::ui::Theme::default().apply(&context);
    let editor_id = egui::Id::new("horizontal-accessible-editor-test");
    let mut session = VirtualEditorSession {
        model: TextDocumentModel::from_source(&"x".repeat(2_000)),
        ..Default::default()
    };
    session
        .model
        .set_selections(vec![TextSelection::caret(1_500)]);
    let mut source = session.model.snapshot();
    session.bound_revision = source.revision();
    session.maximum_cells = session.model.maximum_line_cells();
    context.data_mut(|data| {
        data.insert_temp(editor_id.with("virtual-session"), session);
    });
    let edited = std::collections::HashSet::new();
    let style = test_style(&edited);
    let nodes = context
        .run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    Vec2::new(900.0, 600.0),
                )),
                ..Default::default()
            },
            |ui| {
                let _ = show_virtual_text_editor(
                    ui,
                    editor_id,
                    &mut source,
                    true,
                    EditorSyntax::Spice,
                    None,
                    &style,
                    |_, row, font| {
                        egui::text::LayoutJob::simple_singleline(
                            row.text.to_owned(),
                            font,
                            Color32::WHITE,
                        )
                    },
                    |_| None,
                    |_| None,
                );
            },
        )
        .platform_output
        .accesskit_update
        .expect("AccessKit editor tree")
        .nodes;
    let text_run = nodes
        .iter()
        .find_map(|(_, node)| (node.role() == egui::accesskit::Role::TextRun).then_some(node))
        .expect("active-line excerpt TextRun");
    let bounds = text_run.bounds().expect("active-line excerpt bounds");
    assert!(
        bounds.x0 > 1_000.0,
        "far-right source text must retain far-right geometry: {bounds:?}"
    );
    assert!(nodes.iter().any(|(_, node)| {
        node.description()
            .is_some_and(|description| description.contains("Source excerpt columns"))
    }));
}

/// The editor driven a frame at a time over a text its owner keeps, the
/// way a page drives it, with the keyboard focused on it.
struct ScriptedEditor {
    context: egui::Context,
    id: egui::Id,
    syntax: EditorSyntax,
    source: TextSnapshot,
    time: f64,
    /// Seconds from one frame to the next.
    frame_gap: f64,
}

/// What a frame left: whether the text changed and where the caret is.
struct ScriptedFrame {
    changed: bool,
    cursor: usize,
}

impl ScriptedEditor {
    fn new(source: &str) -> Self {
        Self::of(source, EditorSyntax::Spice)
    }

    fn of(source: &str, syntax: EditorSyntax) -> Self {
        let context = egui::Context::default();
        crate::ui::Theme::default().apply(&context);
        context.set_os(egui::os::OperatingSystem::Windows);
        let mut editor = Self {
            context,
            id: egui::Id::new("scripted-editor"),
            syntax,
            source: TextSnapshot::new(source),
            time: 0.0,
            frame_gap: 1.0 / 60.0,
        };
        editor
            .context
            .memory_mut(|memory| memory.request_focus(editor.id));
        let _ = editor.frame(Vec::new());
        let _ = editor.frame(Vec::new());
        editor
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> ScriptedFrame {
        self.time += self.frame_gap;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(900.0, 600.0),
            )),
            time: Some(self.time),
            events,
            focused: true,
            ..Default::default()
        };
        let edited = std::collections::HashSet::new();
        let style = test_style(&edited);
        let (id, syntax, source) = (self.id, self.syntax, &mut self.source);
        let mut frame = None;
        let _ = self.context.run_headless(input, |ui| {
            let output = show_virtual_text_editor(
                ui,
                id,
                source,
                true,
                syntax,
                None,
                &style,
                |_, row, font| {
                    egui::text::LayoutJob::simple_singleline(
                        row.text.to_owned(),
                        font,
                        Color32::WHITE,
                    )
                },
                |_| None,
                |_| None,
            );
            frame = Some(ScriptedFrame {
                changed: output.changed,
                cursor: output.cursor_char_index,
            });
        });
        frame.expect("the editor was drawn")
    }

    /// A key pressed in one frame and released in the next; what the press
    /// did.
    fn key(&mut self, key: Key, modifiers: Modifiers) -> ScriptedFrame {
        let event = |pressed| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        };
        let pressed = self.frame(vec![event(true)]);
        let _ = self.frame(vec![event(false)]);
        pressed
    }
}

/// A small, seeded source of choices, so a failing script can be run again.
struct Choices(u64);

impl Choices {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound.max(1) as u64) as usize
    }
}

/// The byte where character `index` of `text` starts.
fn byte_at(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map_or(text.len(), |(byte, _)| byte)
}

/// A text an edit script passed through: the caret the edit that made it
/// left, and the selection the next edit from it started with.
struct ScriptState {
    text: String,
    reached: usize,
    left_from: (usize, Option<usize>),
}

/// An opening bracket or quote typed before a blank or the line's end
/// brings its closing one, the caret between; the closing one typed there
/// steps over it, and Backspace between an empty pair takes both.
#[test]
fn typing_an_opening_bracket_brings_its_closing_one() {
    let mut editor = ScriptedEditor::new("");
    for typed in ["V", "(", "a"] {
        assert!(
            editor
                .frame(vec![egui::Event::Text(typed.to_owned())])
                .changed
        );
    }
    assert!(editor.source == "V(a)", "{}", String::from(&editor.source));
    let _ = editor.frame(vec![egui::Event::Text(")".to_owned())]);
    assert!(
        editor.source == "V(a)",
        "the closing bracket is stepped over"
    );
    assert_eq!(editor.frame(Vec::new()).cursor, 4);
    let _ = editor.frame(vec![egui::Event::Text(" {".to_owned())]);
    assert!(editor.source == "V(a) {", "pasted text comes as it is");
    for typed in [" ", "'"] {
        let _ = editor.frame(vec![egui::Event::Text(typed.to_owned())]);
    }
    assert!(
        editor.source == "V(a) { ''",
        "{}",
        String::from(&editor.source)
    );
    assert!(editor.key(Key::Backspace, Modifiers::NONE).changed);
    assert!(editor.source == "V(a) { ", "Backspace takes the empty pair");
    for typed in ["x", "'"] {
        let _ = editor.frame(vec![egui::Event::Text(typed.to_owned())]);
    }
    assert!(
        editor.source == "V(a) { x'",
        "a quote after a word is one quote"
    );
}

/// In Verilog-A a `'` starts a based number and comes alone: typed before a
/// blank it brings no second one, and typed over a selection it replaces it
/// rather than quoting it. Other languages keep their pair.
#[test]
fn a_verilog_a_based_number_takes_one_quote() {
    let mut editor = ScriptedEditor::of("", EditorSyntax::VerilogA);
    for typed in ["b", " ", "=", " ", "'", "h", "F", "F", ";"] {
        let _ = editor.frame(vec![egui::Event::Text(typed.to_owned())]);
    }
    assert!(
        editor.source == "b = 'hFF;",
        "{}",
        String::from(&editor.source)
    );
    let mut editor = ScriptedEditor::of("hFF", EditorSyntax::VerilogA);
    let _ = editor.key(Key::A, Modifiers::COMMAND);
    let _ = editor.frame(vec![egui::Event::Text("'".to_owned())]);
    assert!(editor.source == "'", "{}", String::from(&editor.source));
    let mut editor = ScriptedEditor::new("");
    for typed in ["b", " ", "'"] {
        let _ = editor.frame(vec![egui::Event::Text(typed.to_owned())]);
    }
    assert!(editor.source == "b ''", "{}", String::from(&editor.source));
}

/// An opening bracket typed over a selection wraps it and keeps it selected.
#[test]
fn an_opening_bracket_wraps_the_selection() {
    let mut editor = ScriptedEditor::new("R1 a b 1k");
    let _ = editor.key(Key::A, Modifiers::COMMAND);
    assert!(
        editor
            .frame(vec![egui::Event::Text("[".to_owned())])
            .changed
    );
    assert!(
        editor.source == "[R1 a b 1k]",
        "{}",
        String::from(&editor.source)
    );
    assert!(editor.key(Key::Z, Modifiers::COMMAND).changed);
    assert!(editor.source == "R1 a b 1k", "the wrap is one step");
}

/// Keys typed one after another are undone together, up to the space
/// before the word.
#[test]
fn typing_without_a_pause_is_undone_a_word_at_a_time() {
    let mut editor = ScriptedEditor::new("");
    for typed in ["R", "1", " ", "a", "b"] {
        assert!(
            editor
                .frame(vec![egui::Event::Text(typed.to_owned())])
                .changed
        );
    }
    assert!(editor.key(Key::Backspace, Modifiers::NONE).changed);
    assert!(editor.source == "R1 a", "{}", String::from(&editor.source));
    assert!(editor.key(Key::Z, Modifiers::COMMAND).changed);
    assert!(
        editor.source == "R1 ab",
        "the deletion is a step of its own"
    );
    assert!(editor.key(Key::Z, Modifiers::COMMAND).changed);
    assert!(editor.source == "R1", "the word goes with its space");
    assert!(editor.key(Key::Z, Modifiers::COMMAND).changed);
    assert!(editor.source == "", "{}", String::from(&editor.source));
}

/// Random edit scripts on a large text leave the editor's text, its caret
/// and its undo history exactly where the same edits leave a plain string:
/// typing, pasting lines, deleting either way, replacing a selection, undo
/// and redo, and the owner putting a new text in.
#[test]
fn random_edits_on_a_large_buffer_keep_text_caret_and_undo_as_a_string_does() {
    let base = (0..20_000)
        .map(|line| format!("R{line} n{line} n{} 1k\n", line + 1))
        .collect::<String>();
    for seed in [0x9E37_79B9_7F4A_7C15_u64, 0xD1B5_4A32_D192_ED03] {
        let mut choices = Choices(seed);
        let mut editor = ScriptedEditor::new(&base);
        // Each keystroke a pause after the last, so each is a step of its
        // own, as the string model below counts them.
        editor.frame_gap = 2.0;
        let mut text = base.clone();
        let mut cursor = 0_usize;
        let mut anchor = None::<usize>;
        let mut states = vec![ScriptState {
            text: text.clone(),
            reached: 0,
            left_from: (0, None),
        }];
        let mut at = 0_usize;
        for step in 0..240 {
            let length = text.chars().count();
            let what = choices.below(10);
            let context = format!("seed {seed:#x}, step {step}, action {what}");
            // The span an edit replaces, and the selection it starts from as
            // the editor records it for undo.
            let (start, end, left_from) = match (what, anchor) {
                (_, Some(anchor)) => (
                    anchor.min(cursor),
                    anchor.max(cursor),
                    (cursor, Some(anchor)),
                ),
                (5, None) if cursor > 0 => (cursor - 1, cursor, (cursor, Some(cursor - 1))),
                (6, None) if cursor < length => (cursor, cursor + 1, (cursor + 1, Some(cursor))),
                _ => (cursor, cursor, (cursor, None)),
            };
            let inserted = match what {
                1..=3 => ["x", "1k", " ", "\u{3A9}", "R9 a b"][choices.below(5)],
                4 => "\nC1 p q 1p\n",
                _ => "",
            };
            let edits = match what {
                1..=4 => {
                    let event = if what == 4 {
                        egui::Event::Paste(inserted.to_owned())
                    } else {
                        egui::Event::Text(inserted.to_owned())
                    };
                    editor.frame(vec![event]).changed
                }
                5 | 6 => {
                    let key = if what == 6 {
                        Key::Delete
                    } else {
                        Key::Backspace
                    };
                    let changed = editor.key(key, Modifiers::NONE).changed;
                    assert_eq!(changed, start < end, "{context}: what a delete deletes");
                    changed
                }
                _ => false,
            };
            match what {
                _ if edits => {
                    let range = byte_at(&text, start)..byte_at(&text, end);
                    text.replace_range(range, inserted);
                    cursor = start + inserted.chars().count();
                    anchor = None;
                    states[at].left_from = left_from;
                    states.truncate(at + 1);
                    states.push(ScriptState {
                        text: text.clone(),
                        reached: cursor,
                        left_from: (cursor, None),
                    });
                    at += 1;
                }
                0 => {
                    cursor = choices.below(length + 1);
                    anchor = None;
                    queue_caret_char_index(&editor.context, editor.id, cursor);
                    assert!(!editor.frame(Vec::new()).changed, "{context}");
                }
                1..=4 => panic!("{context}: typing changed nothing"),
                7 => {
                    let reach = 1 + choices.below(4);
                    let from = anchor.unwrap_or(cursor);
                    for _ in 0..reach {
                        let _ = editor.key(Key::ArrowRight, Modifiers::SHIFT);
                    }
                    cursor = (cursor + reach).min(length);
                    anchor = (from != cursor).then_some(from);
                }
                8 => {
                    if editor.key(Key::Z, Modifiers::COMMAND).changed {
                        at = states[..at]
                            .iter()
                            .rposition(|state| editor.source == state.text)
                            .unwrap_or_else(|| {
                                panic!("{context}: undo reached a text no edit left")
                            });
                        text.clone_from(&states[at].text);
                        (cursor, anchor) = states[at].left_from;
                    } else {
                        assert_eq!(at, 0, "{context}: undo had a step to take");
                    }
                }
                9 => {
                    if editor.key(Key::Y, Modifiers::COMMAND).changed {
                        at += 1 + states[at + 1..]
                            .iter()
                            .position(|state| editor.source == state.text)
                            .unwrap_or_else(|| {
                                panic!("{context}: redo reached a text no edit left")
                            });
                        text.clone_from(&states[at].text);
                        cursor = states[at].reached;
                        anchor = None;
                    } else {
                        assert_eq!(at + 1, states.len(), "{context}: redo had a step to take");
                    }
                }
                _ => {}
            }
            assert!(
                editor.source == text,
                "{context}: the text differs from the string's"
            );
            let shown = editor.frame(Vec::new());
            assert_eq!(shown.cursor, cursor, "{context}: the caret");
            assert!(
                !shown.changed,
                "{context}: a frame with no input edits nothing"
            );
        }

        // Everything undone is the text the script started from, and
        // everything redone is where it ended.
        let end = text.clone();
        while editor.key(Key::Z, Modifiers::COMMAND).changed {}
        assert!(editor.source == base, "seed {seed:#x}: undo all");
        while editor.key(Key::Y, Modifiers::COMMAND).changed {}
        assert!(editor.source == end, "seed {seed:#x}: redo all");

        // A text the owner puts in replaces the editor's, history and all.
        let half = end
            .chars()
            .take(end.chars().count() / 2)
            .collect::<String>();
        let replaced = format!("{half}* appended by the owner\n");
        editor.source = TextSnapshot::new(&replaced);
        assert!(!editor.frame(Vec::new()).changed);
        assert!(editor.source == replaced);
        assert!(!editor.key(Key::Z, Modifiers::COMMAND).changed);
        assert!(
            editor.source == replaced,
            "the owner's text is not undone by the editor"
        );
    }
}

/// An owner keeps the sessions of the documents it has open and no others:
/// closing one drops its text, history and caret, and the count of sessions
/// goes back to what it was before the document opened.
#[test]
fn a_closed_document_releases_its_editor_session() {
    let mut first = ScriptedEditor::new("R1 a b 1k\n");
    let owner = egui::Id::new("scripted-owner");
    let open = [first.id];
    assert!(retain_sessions(&first.context, owner, &open).is_empty());
    let before = session_count(&first.context);

    // A second document opens beside the first and takes an edit.
    let second = egui::Id::new("scripted-second");
    let kept = (first.id, first.source.clone());
    first.id = second;
    first.source = TextSnapshot::new("C1 p q 1p\n");
    first
        .context
        .memory_mut(|memory| memory.request_focus(second));
    let _ = first.frame(Vec::new());
    let _ = first.frame(Vec::new());
    assert!(first.frame(vec![egui::Event::Text("x".to_owned())]).changed);
    assert!(
        retain_sessions(&first.context, owner, &[kept.0, second]).is_empty(),
        "both documents are open"
    );
    assert_eq!(session_count(&first.context), before + 1);

    // Closing it releases its session and nothing else.
    assert_eq!(retain_sessions(&first.context, owner, &open), vec![second]);
    assert_eq!(session_count(&first.context), before);
    assert!(shown_source(&first.context, second).is_none());
    assert_eq!(
        shown_source(&first.context, kept.0).as_deref(),
        Some("R1 a b 1k\n"),
        "the document still open keeps its session"
    );
}

/// A document opened again under the id it had shows the text its owner holds
/// now, not the one the editor kept from before, and a closed one keeps none.
#[test]
fn a_document_opened_again_shows_its_owners_text() {
    let context = egui::Context::default();
    let (owner, editor) = (egui::Id::new("reopened-owner"), egui::Id::new("reopened"));
    retain_sessions(&context, owner, &[editor]);
    let first = string_owner_text(&context, editor, "// first\n");
    let revision = first.revision();
    keep_string_owner_text(&context, editor, first);
    let unchanged = string_owner_text(&context, editor, "// first\n");
    assert_eq!(
        unchanged.revision(),
        revision,
        "the same text is not copied"
    );
    keep_string_owner_text(&context, editor, unchanged);
    let changed = string_owner_text(&context, editor, "// other\n");
    assert!(changed == "// other\n");

    keep_string_owner_text(&context, editor, changed);
    retain_sessions(&context, owner, &[]);
    assert_eq!(
        context.data(|data| data.count::<TextSnapshot>()),
        0,
        "a closed document's text is dropped"
    );
}

/// `command` on the lines of `selection` in a SPICE deck: whether it changed
/// them, and the selection after it.
fn apply(
    source: &mut String,
    selection: TextSelection,
    command: StructuralCommand,
) -> (bool, TextSelection) {
    let mut model = TextDocumentModel::from_source(source);
    model.set_selections(vec![selection]);
    let changed = apply_model_structural(
        &mut model,
        EditorSyntax::Spice,
        Indentation::default(),
        command,
    );
    *source = model.to_source();
    (changed, model.selections()[0])
}

fn select(anchor: usize, cursor: usize) -> TextSelection {
    TextSelection { anchor, cursor }
}

#[test]
fn duplicate_delete_and_move_operate_on_complete_lines() {
    let mut source = "one\ntwo\nthree\n".to_owned();
    let duplicated = apply(
        &mut source,
        TextSelection::caret(5),
        StructuralCommand::DuplicateLine,
    );
    assert_eq!(source, "one\ntwo\ntwo\nthree\n");
    let moved = apply(&mut source, duplicated.1, StructuralCommand::MoveLineDown);
    assert_eq!(source, "one\ntwo\nthree\ntwo\n");
    apply(&mut source, moved.1, StructuralCommand::DeleteLine);
    assert_eq!(source, "one\ntwo\nthree\n");
}

#[test]
fn duplicate_final_line_without_trailing_newline_preserves_two_lines() {
    let mut source = "one\ntwo".to_owned();
    let duplicated = apply(
        &mut source,
        TextSelection::caret(5),
        StructuralCommand::DuplicateLine,
    );
    assert_eq!(source, "one\ntwo\ntwo");
    assert_eq!(duplicated.1, TextSelection::caret(9));
}

#[test]
fn moving_the_unterminated_last_line_up_keeps_both_lines_whole() {
    let mut source = "one\ntwo\nthree".to_owned();
    let up = apply(
        &mut source,
        TextSelection::caret(10),
        StructuralCommand::MoveLineUp,
    );
    assert_eq!(source, "one\nthree\ntwo");
    assert_eq!(
        up.1,
        TextSelection::caret(6),
        "the caret stays on the same character"
    );

    let down = apply(&mut source, up.1, StructuralCommand::MoveLineDown);
    assert_eq!(source, "one\ntwo\nthree");
    assert_eq!(down.1, TextSelection::caret(10));
}

#[test]
fn moving_a_line_down_past_the_unterminated_last_line_keeps_both_lines_whole() {
    let mut source = "R1 in out 1k\n.end".to_owned();
    let down = apply(
        &mut source,
        TextSelection::caret(3),
        StructuralCommand::MoveLineDown,
    );
    assert_eq!(source, ".end\nR1 in out 1k");
    assert_eq!(down.1, TextSelection::caret(8));

    let up = apply(&mut source, down.1, StructuralCommand::MoveLineUp);
    assert_eq!(source, "R1 in out 1k\n.end");
    assert_eq!(up.1, TextSelection::caret(3));
}

#[test]
fn moving_lines_in_a_file_with_a_final_newline_keeps_it() {
    let mut source = "one\ntwo\nthree\n".to_owned();
    let up = apply(
        &mut source,
        TextSelection::caret(9),
        StructuralCommand::MoveLineUp,
    );
    assert_eq!(source, "one\nthree\ntwo\n");
    assert_eq!(up.1, TextSelection::caret(5));
    let down = apply(&mut source, up.1, StructuralCommand::MoveLineDown);
    assert_eq!(source, "one\ntwo\nthree\n");
    assert_eq!(down.1, TextSelection::caret(9));
    let last = apply(
        &mut source,
        TextSelection::caret(9),
        StructuralCommand::MoveLineDown,
    );
    assert!(!last.0);
    assert_eq!(source, "one\ntwo\nthree\n");
}

#[test]
fn the_empty_line_after_a_final_newline_does_not_move() {
    let mut source = "one\ntwo\n".to_owned();
    let up = apply(
        &mut source,
        TextSelection::caret(8),
        StructuralCommand::MoveLineUp,
    );
    assert!(!up.0);
    assert_eq!(source, "one\ntwo\n");
    assert_eq!(up.1, TextSelection::caret(8));
}

#[test]
fn moving_lines_keeps_crlf_endings_whole() {
    let mut source = "one\r\ntwo\r\nthree".to_owned();
    let up = apply(
        &mut source,
        TextSelection::caret(10),
        StructuralCommand::MoveLineUp,
    );
    assert_eq!(source, "one\r\nthree\r\ntwo");
    assert_eq!(up.1, TextSelection::caret(5));

    let down = apply(
        &mut source,
        TextSelection::caret(0),
        StructuralCommand::MoveLineDown,
    );
    assert_eq!(source, "three\r\none\r\ntwo");
    assert_eq!(down.1, TextSelection::caret(7));

    let down = apply(&mut source, down.1, StructuralCommand::MoveLineDown);
    assert_eq!(source, "three\r\ntwo\r\none");
    assert_eq!(down.1, TextSelection::caret(12));
}

#[test]
fn a_multi_line_selection_moves_whole_and_stays_selected() {
    let mut source = "a\nb\nc\nd".to_owned();
    let down = apply(&mut source, select(2, 5), StructuralCommand::MoveLineDown);
    assert_eq!(source, "a\nd\nb\nc");
    assert_eq!(&source[4..7], "b\nc");
    assert_eq!(down.1, select(4, 7));

    let up = apply(&mut source, down.1, StructuralCommand::MoveLineUp);
    assert_eq!(source, "a\nb\nc\nd");
    assert_eq!(up.1, select(2, 5));

    // Whole lines selected through their ending: the block becomes the
    // last line and the selection ends where its text ends.
    let mut source = "one\ntwo\nthree".to_owned();
    let down = apply(&mut source, select(0, 8), StructuralCommand::MoveLineDown);
    assert_eq!(source, "three\none\ntwo");
    assert_eq!(down.1, select(6, 13));
}

/// What `command` makes of a deck, with each caret written `|` before it and
/// after it.
fn with_carets(deck: &str, command: StructuralCommand) -> String {
    let mut model = TextDocumentModel::from_source(&deck.replace('|', ""));
    let carets = deck
        .chars()
        .enumerate()
        .filter(|(_, character)| *character == '|')
        .enumerate()
        .map(|(before, (at, _))| TextSelection::caret(at - before))
        .collect();
    model.set_selections(carets);
    apply_model_structural(
        &mut model,
        EditorSyntax::Spice,
        Indentation::default(),
        command,
    );
    let mut shown = model.to_source();
    for selection in model.selections().iter().rev() {
        assert_eq!(selection.anchor, selection.cursor, "{command:?} selects");
        shown.insert(selection.cursor, '|');
    }
    shown
}

/// A line command leaves each caret in its line before the text it stood
/// before, with nothing selected, so typing goes on there.
#[test]
fn a_caret_keeps_its_place_in_its_line_through_a_line_command() {
    let deck = "R1 a 0 1k\n  C1 b| 0 1p\nL1 c 0 1u\n";
    for (command, after) in [
        (
            StructuralCommand::ToggleComment,
            "R1 a 0 1k\n  * C1 b| 0 1p\nL1 c 0 1u\n",
        ),
        (
            StructuralCommand::DuplicateLine,
            "R1 a 0 1k\n  C1 b 0 1p\n  C1 b| 0 1p\nL1 c 0 1u\n",
        ),
        (
            StructuralCommand::MoveLineUp,
            "  C1 b| 0 1p\nR1 a 0 1k\nL1 c 0 1u\n",
        ),
        (
            StructuralCommand::MoveLineDown,
            "R1 a 0 1k\nL1 c 0 1u\n  C1 b| 0 1p\n",
        ),
        (StructuralCommand::DeleteLine, "R1 a 0 1k\nL1 c 0| 1u\n"),
    ] {
        assert_eq!(with_carets(deck, command), after, "{command:?}");
    }
}

/// Carets in lines apart move those lines and not the ones between them.
#[test]
fn carets_in_lines_apart_move_only_their_own_lines() {
    let deck = "one\nt|wo\nthree\nfour\nfi|ve\nsix\n";
    assert_eq!(
        with_carets(deck, StructuralCommand::MoveLineDown),
        "one\nthree\nt|wo\nfour\nsix\nfi|ve\n"
    );
    assert_eq!(
        with_carets(deck, StructuralCommand::MoveLineUp),
        "t|wo\none\nthree\nfi|ve\nfour\nsix\n"
    );
}

/// Several lines are indented without the blank ones among them; a blank
/// line indented by itself takes the indentation.
#[test]
fn indenting_several_lines_leaves_the_blank_ones_empty() {
    let mut source = "one\n\ntwo\n".to_owned();
    apply(&mut source, select(0, 8), StructuralCommand::Indent);
    assert_eq!(source, "    one\n\n    two\n");
    assert_eq!(
        with_carets("one\n|\ntwo\n", StructuralCommand::Indent),
        "one\n    |\ntwo\n"
    );
}

/// Every structural command, rewriting only the lines it touches, leaves the
/// text and the selections exactly as the same command over the whole text
/// does: at the start and the end of a document, with and without a final
/// line break, with several selections, and in SPICE and Verilog-A.
#[test]
fn structural_commands_on_the_lines_they_touch_match_the_whole_text() {
    const LINES: [&str; 8] = [
        "R1 a b 1k",
        "    C1 a 0 {cap(1)}",
        "* a comment",
        "",
        "  analog begin [x] (y)",
        "\tend",
        "// done",
        "X1 (a b) sub",
    ];
    const COMMANDS: [StructuralCommand; 7] = [
        StructuralCommand::Indent,
        StructuralCommand::Outdent,
        StructuralCommand::ToggleComment,
        StructuralCommand::DuplicateLine,
        StructuralCommand::DeleteLine,
        StructuralCommand::MoveLineUp,
        StructuralCommand::MoveLineDown,
    ];
    let mut choices = Choices(0x2545_F491_4F6C_DD1D);
    for case in 0..600 {
        let count = 1 + choices.below(9);
        let newline = if choices.below(3) == 0 { "\r\n" } else { "\n" };
        let mut text = (0..count)
            .map(|_| LINES[choices.below(LINES.len())])
            .collect::<Vec<_>>()
            .join(newline);
        if choices.below(2) == 0 {
            text.push_str(newline);
        }
        let syntax = if choices.below(2) == 0 {
            EditorSyntax::Spice
        } else {
            EditorSyntax::VerilogA
        };
        let command = COMMANDS[choices.below(COMMANDS.len())];
        let mut model = TextDocumentModel::from_source(&text);
        let length = model.len_chars();
        let selections = (0..1 + choices.below(3))
            .map(|_| TextSelection {
                anchor: choices.below(length + 1),
                cursor: choices.below(length + 1),
            })
            .collect();
        model.set_selections(selections);
        // The command read over the whole text: what reading only the lines
        // it touches must match.
        let RewrittenLines {
            source: expected_text,
            selections: expected_selections,
            ..
        } = rewrite_lines(
            &model,
            syntax,
            Indentation::default(),
            command,
            &structural_line_groups(&model),
            0..model.line_count(),
        );
        let changed = apply_model_structural(&mut model, syntax, Indentation::default(), command);
        let context = format!("case {case}: {command:?} in {syntax:?} over {text:?}");
        assert_eq!(model.to_source(), expected_text, "{context}");
        assert_eq!(changed, expected_text != text, "{context}");
        let mut expected = model.clone();
        expected.set_selections(expected_selections);
        assert_eq!(model.selections(), expected.selections(), "{context}");
    }
}

/// Draw the editor `id` over `source` once in `context`, and say what it
/// shows of its document.
fn drawn_view(
    context: &egui::Context,
    id: egui::Id,
    source: &mut TextSnapshot,
    style: &VirtualEditorStyle<'_>,
) -> EditorView {
    let mut view = None;
    let raw_input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            Vec2::new(900.0, 600.0),
        )),
        ..Default::default()
    };
    let _ = context.run_headless(raw_input, |ui| {
        let output = show_virtual_text_editor(
            ui,
            id,
            source,
            true,
            EditorSyntax::Spice,
            None,
            style,
            |_, row, font| {
                egui::text::LayoutJob::simple_singleline(row.text.to_owned(), font, Color32::WHITE)
            },
            |_| None,
            |_| None,
        );
        view = Some(output.view);
    });
    view.expect("the editor draws")
}

/// A view taken from one editor and handed to a new one, as the next launch
/// hands it, shows the document as it was left: the selection, what is
/// folded, how far it is scrolled and what the find bar searched for last.
#[test]
fn a_view_handed_back_shows_the_document_as_it_was_left() {
    let text = format!(
        ".subckt amp a b\nR1 a b 1k\n.ends\n{}",
        (0..400)
            .map(|line| format!("R{line} n{line} 0 1k\n"))
            .collect::<String>()
    );
    let edited = std::collections::HashSet::new();
    let style = test_style(&edited);
    let id = egui::Id::new("handed-back-view-test");
    let left = egui::Context::default();
    let mut source = TextSnapshot::new(&text);
    drawn_view(&left, id, &mut source, &style);
    // Far down the document, with "R300" selected on its line.
    let selected = text.find("R300 ").expect("the line is there");
    queue_caret_char_index(&left, id, selected);
    drawn_view(&left, id, &mut source, &style);
    let session_id = id.with("virtual-session");
    left.data_mut(|data| {
        let mut session = data
            .remove_temp::<VirtualEditorSession>(session_id)
            .expect("the editor keeps its session");
        session.model.fold_lines(0, 3);
        session.model.set_selections(vec![TextSelection {
            anchor: selected,
            cursor: selected + 4,
        }]);
        data.insert_temp(session_id, session);
    });
    queue_find_bar(&left, id, false);
    drawn_view(&left, id, &mut source, &style);
    let view = drawn_view(&left, id, &mut source, &style);
    assert_eq!(view.folded(), 1, "{view:?}");
    assert_eq!(view.caret(), Some(selected + 4));
    assert!(view.scrolled_down() > 0.0, "{view:?}");
    assert_eq!(view.last_search(), "R300");

    let next = egui::Context::default();
    let mut source = TextSnapshot::new(&text);
    queue_view(&next, id, view.clone());
    drawn_view(&next, id, &mut source, &style);
    let shown = drawn_view(&next, id, &mut source, &style);

    assert_eq!(shown, view);
    let session = next.data(|data| data.get_temp::<VirtualEditorSession>(session_id));
    assert!(
        session.is_some_and(|session| !session.find.open),
        "the find bar is closed until it is asked for"
    );
}
