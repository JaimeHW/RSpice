//! The Verilog-A block words, the folds they make and the indentation a
//! closing word takes.

use super::*;

/// Only a word of the source opens or closes a block: the same word in a
/// comment, a string, an attribute or a block comment carried from the line
/// before is text.
#[test]
fn block_words_are_read_from_the_source_and_never_from_its_comments() {
    use BlockKind::{BeginEnd, Case, Conditional, Function, Module};
    let words = |line: &str| block_words(line, LineState::default()).0;
    assert_eq!(
        words("module amp(a); analog function real f;"),
        [BlockWord::Open(Module), BlockWord::Open(Function)]
    );
    assert_eq!(
        words("end else begin : named"),
        [BlockWord::Close(BeginEnd), BlockWord::Open(BeginEnd)]
    );
    assert_eq!(
        words("  case (x) 1: y = 0; endcase"),
        [BlockWord::Open(Case), BlockWord::Close(Case)]
    );
    assert_eq!(words("`ifdef FAST"), [BlockWord::Open(Conditional)]);
    assert_eq!(words("`elsif SLOW"), [BlockWord::Branch]);
    assert_eq!(words("`else"), [BlockWord::Branch]);
    assert_eq!(words("`endif // begin"), [BlockWord::Close(Conditional)]);
    assert!(words("x = 1; // begin end").is_empty());
    assert!(words(r#"$strobe("begin end");"#).is_empty());
    assert!(words("(* desc = \"end\" *) real x;").is_empty());
    assert!(words("begin_x = end_y;").is_empty());

    let (opened, inside) = block_words("x = 1; /* begin", LineState::default());
    assert!(opened.is_empty());
    let (closed, after) = block_words("end */ begin", inside);
    assert_eq!(closed, [BlockWord::Open(BeginEnd)]);
    assert_eq!(block_words("end", after).0, [BlockWord::Close(BeginEnd)]);
}

/// A Verilog-A source whose blocks nest every way a model writes them: a
/// function in a module, a conditional with two branches, `end else begin`,
/// a case, and block words in a block comment, a line comment and a string.
const VERILOGA_BLOCKS: &str = "/* a block comment: begin
   end */
module amp(inp, out);
  analog function real clip;
    input x;
    begin
      clip = x;
    end
  endfunction
  `ifdef FAST
    parameter real g = 2;
  `else
    parameter real g = 1;
  `endif
  analog begin
    if (g > 1) begin
      V(out) <+ g * V(inp);
    end else begin
      V(out) <+ V(inp); // end
    end
    case (g)
      1: $strobe(\"end begin\");
    endcase
  end
endmodule
";

#[test]
fn verilog_a_folds_each_block_from_its_opening_line_through_its_closing_one() {
    let model = TextDocumentModel::from_source(VERILOGA_BLOCKS);
    assert_eq!(
        veriloga_fold_regions(&model),
        vec![
            (2, 25),
            (3, 9),
            (5, 8),
            (9, 11),
            (11, 14),
            (14, 24),
            (15, 17),
            (17, 20),
            (20, 23),
        ],
        "an `else and an `end else begin` keep their line as the next branch's header"
    );
}

/// The branches of a conditional are alternatives, as in BSIM-SOI's two
/// module headers: each branch opens its own copy of a block, and the code
/// after `` `endif `` closes the block the first branch opened.
#[test]
fn blocks_opened_in_each_branch_of_a_conditional_close_after_it() {
    let source = "`ifdef A\nmodule m(d, g);\n`else\nmodule m(d, g, b);\n`endif\n  inout d;\n  analog begin\n`ifdef X\n    if (a) begin\n`else\n    if (b) begin\n`endif\n      x = 1;\n    end\n  end\nendmodule\n";
    let model = TextDocumentModel::from_source(source);
    assert_eq!(
        veriloga_fold_regions(&model),
        vec![(0, 2), (1, 16), (2, 5), (6, 15), (7, 9), (8, 14), (9, 12)]
    );

    let typed = |source: &str| {
        let mut model = TextDocumentModel::from_source(source);
        model.set_selections(vec![TextSelection::caret(model.len_chars())]);
        dedent_closing_word_at_caret(&mut model);
        model.to_source()
    };
    let cut = source.find("    end\n").expect("the inner end");
    let written = format!("{}        end", &source[..cut]);
    assert_eq!(typed(&written), format!("{}    end", &source[..cut]));
    // However far above its block opened.
    let long = format!(
        "module m;\n  analog begin\n{}        end",
        "    x = x + 1;\n".repeat(5000)
    );
    assert!(typed(&long).ends_with("\n  end"));
}

#[test]
fn a_closing_word_typed_alone_takes_its_line_back_to_its_block() {
    let typed = |source: &str| {
        let mut model = TextDocumentModel::from_source(source);
        model.set_selections(vec![TextSelection::caret(model.len_chars())]);
        dedent_closing_word_at_caret(&mut model);
        let once = model.to_source();
        dedent_closing_word_at_caret(&mut model);
        assert_eq!(model.to_source(), once, "a second reading changes nothing");
        assert_eq!(
            model.selections(),
            &[TextSelection::caret(model.len_chars())],
            "the caret stays after the word"
        );
        once
    };
    assert_eq!(
        typed("  analog begin\n    x = 1;\n    end"),
        "  analog begin\n    x = 1;\n  end"
    );
    assert_eq!(
        typed("  case (x)\n    1: begin\n      y = 0;\n    end\n    endcase"),
        "  case (x)\n    1: begin\n      y = 0;\n    end\n  endcase",
        "an `end` closed the item's block, so `endcase` closes the case"
    );
    assert_eq!(
        typed("`ifdef FAST\n    real g;\n    `else"),
        "`ifdef FAST\n    real g;\n`else"
    );
    assert_eq!(
        typed("`ifdef FAST\n    real g;\n`else\n    real h;\n    `endif"),
        "`ifdef FAST\n    real g;\n`else\n    real h;\n`endif"
    );
    // A word that only starts like one, a word after code, and a word
    // already at its block's indentation stay where they are.
    for unchanged in [
        "  analog begin\n    endpoint",
        "  analog begin\n    x = 1; end",
        "  analog begin\n  end",
        "    end",
    ] {
        assert_eq!(typed(unchanged), unchanged);
    }
}

/// A closing word comes back once what is typed after it ends it, and only
/// then: a letter, a digit, `_` or `$` makes it a longer word.
#[test]
fn a_closing_word_comes_back_once_the_next_character_ends_it() {
    let after = |source: &str, typed: &str| {
        let mut model = TextDocumentModel::from_source(source);
        model.set_selections(vec![TextSelection::caret(model.len_chars())]);
        dedent_after_typing(&mut model, typed);
        assert_eq!(
            model.selections(),
            &[TextSelection::caret(model.len_chars())],
            "the caret stays after what was typed"
        );
        model.to_source()
    };
    let block = "  analog begin\n    x = 1;\n";
    assert_eq!(
        after(&format!("{block}    end "), " "),
        format!("{block}  end ")
    );
    assert_eq!(
        after(&format!("{block}    end;"), ";"),
        format!("{block}  end;")
    );
    assert_eq!(
        after(&format!("{block}    end // done"), " // done"),
        format!("{block}  end // done")
    );
    for longer in ["endp", "end_", "end$", "end2", "endpoint ", "endcase_sel "] {
        let source = format!("{block}    {longer}");
        let typed = &longer[longer.len() - 1..];
        assert_eq!(after(&source, typed), source, "{longer:?}");
    }
}
