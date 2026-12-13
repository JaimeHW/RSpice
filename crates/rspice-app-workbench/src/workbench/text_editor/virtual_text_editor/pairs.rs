//! The pair the caret stands at: a bracket and the one that closes or opens
//! it, or a Verilog-A block word and the word at the block's other end
//! (`begin` and `end`, `case` and `endcase`, `module` and `endmodule`, and
//! the rest). Verilog-A is read as its compiler reads it, so a bracket or a
//! word in a comment, a string or an attribute pairs with nothing and is
//! stepped over. The other languages pair brackets alone.

use std::ops::Range;

use super::super::text_document_model::{TextDocumentModel, TextSelection};
use super::super::text_editor_commands::EditorSyntax;
use super::super::text_editor_commands::veriloga_blocks::BlockKind;
use super::super::text_editor_commands::veriloga_syntax::{
    SyntaxClass, SyntaxSpan, VerilogAHighlighter,
};

/// What a pair is made of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PairKind {
    Round,
    Square,
    Curly,
    Block(BlockKind),
}

/// One end of a pair, as written in the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PairEnd {
    kind: PairKind,
    opens: bool,
}

impl PairEnd {
    const fn is_bracket(self) -> bool {
        !matches!(self.kind, PairKind::Block(_))
    }
}

/// The stretch at the caret and the stretch at the other end of its pair,
/// as character ranges of the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Pair {
    pub(super) at: Range<usize>,
    pub(super) partner: Range<usize>,
}

/// The pair at the caret, found once for each text, caret and syntax: the
/// view asks for it every frame, and a block's other end can be thousands of
/// lines away.
#[derive(Clone, Default)]
pub(super) struct PairFinder {
    key: Option<(u64, usize, EditorSyntax)>,
    found: Option<Pair>,
    /// Each Verilog-A line's reading, kept from edit to edit as the
    /// highlighter keeps its own.
    lines: VerilogAHighlighter,
}

impl PairFinder {
    /// The pair the primary caret of `model` stands at, if it stands at one
    /// whose other end is written.
    pub(super) fn at_caret(
        &mut self,
        model: &TextDocumentModel,
        syntax: EditorSyntax,
    ) -> Option<&Pair> {
        let caret = model
            .selections()
            .last()
            .map_or(0, |selection| selection.cursor);
        let key = (model.revision(), caret, syntax);
        if self.key != Some(key) {
            self.key = Some(key);
            self.found = match syntax {
                EditorSyntax::VerilogA => self.veriloga_pair(model, caret),
                EditorSyntax::Spice | EditorSyntax::Spectre | EditorSyntax::Toml => {
                    bracket_pair(model, caret)
                }
            };
        }
        self.found.as_ref()
    }

    /// Go to matching: the primary caret moves to the start of the other end
    /// of the pair it stands at; with no pair there it stays, alone.
    pub(super) fn go_to_partner(&mut self, model: &mut TextDocumentModel, syntax: EditorSyntax) {
        let selection = model
            .selections()
            .last()
            .copied()
            .unwrap_or(TextSelection::caret(model.len_chars()));
        let target = self
            .at_caret(model, syntax)
            .map_or(selection, |pair| TextSelection::caret(pair.partner.start));
        model.set_selections(vec![target]);
    }

    fn veriloga_pair(&mut self, model: &TextDocumentModel, caret: usize) -> Option<Pair> {
        let (line, column) = model.line_column_for_char(caret);
        let ends = self.line_ends(model, line);
        // A bracket just after the caret, then one just before it, then a
        // block word the caret is in or touches.
        let picked = ends
            .iter()
            .position(|(range, end)| end.is_bracket() && range.start == column)
            .or_else(|| {
                ends.iter()
                    .position(|(range, end)| end.is_bracket() && range.end == column)
            })
            .or_else(|| {
                ends.iter().position(|(range, end)| {
                    !end.is_bracket() && range.start <= column && column <= range.end
                })
            })?;
        let (range, end) = ends[picked].clone();
        let line_start = model.char_at_line_column(line, 0);
        let mut depth = 0usize;
        // Ends of the same kind facing the same way nest; the first facing
        // back with none open between is the other end.
        let mut answers = |(_, candidate): &(Range<usize>, PairEnd)| {
            if candidate.kind != end.kind {
                false
            } else if candidate.opens == end.opens {
                depth += 1;
                false
            } else if depth == 0 {
                true
            } else {
                depth -= 1;
                false
            }
        };
        let partner = if end.opens {
            let mut found = ends[picked + 1..]
                .iter()
                .find(|candidate| answers(candidate))
                .map(|(other, _)| line_start + other.start..line_start + other.end);
            let mut next = line + 1;
            while found.is_none() && next < model.line_count() {
                let start = model.char_at_line_column(next, 0);
                found = self
                    .line_ends(model, next)
                    .iter()
                    .find(|candidate| answers(candidate))
                    .map(|(other, _)| start + other.start..start + other.end);
                next += 1;
            }
            found
        } else {
            let mut found = ends[..picked]
                .iter()
                .rev()
                .find(|candidate| answers(candidate))
                .map(|(other, _)| line_start + other.start..line_start + other.end);
            let mut previous = line;
            while found.is_none() && previous > 0 {
                previous -= 1;
                let start = model.char_at_line_column(previous, 0);
                found = self
                    .line_ends(model, previous)
                    .iter()
                    .rev()
                    .find(|candidate| answers(candidate))
                    .map(|(other, _)| start + other.start..start + other.end);
            }
            found
        }?;
        Some(Pair {
            at: line_start + range.start..line_start + range.end,
            partner,
        })
    }

    /// The pair ends written on `line`, in order, by their character
    /// columns.
    fn line_ends(
        &mut self,
        model: &TextDocumentModel,
        line: usize,
    ) -> Vec<(Range<usize>, PairEnd)> {
        let (spans, text) = self.lines.line(model, line);
        let mut ends = Vec::new();
        let (mut byte, mut column) = (0, 0);
        for span in spans.iter() {
            let Some(end) = pair_end(span, &text) else {
                continue;
            };
            column += text[byte..span.range.start].chars().count();
            let start = column;
            column += text[span.range.clone()].chars().count();
            byte = span.range.end;
            ends.push((start..column, end));
        }
        ends
    }
}

/// What a span of a Verilog-A line is as one end of a pair, if it is one.
fn pair_end(span: &SyntaxSpan, line: &str) -> Option<PairEnd> {
    let word = &line[span.range.clone()];
    let (kind, opens) = match (span.class, word) {
        (SyntaxClass::Text, "(") => (PairKind::Round, true),
        (SyntaxClass::Text, ")") => (PairKind::Round, false),
        (SyntaxClass::Text, "[") => (PairKind::Square, true),
        (SyntaxClass::Text, "]") => (PairKind::Square, false),
        (SyntaxClass::Text, "{" | "'{") => (PairKind::Curly, true),
        (SyntaxClass::Text, "}") => (PairKind::Curly, false),
        (SyntaxClass::Keyword, "begin") => (PairKind::Block(BlockKind::BeginEnd), true),
        (SyntaxClass::Keyword, "end") => (PairKind::Block(BlockKind::BeginEnd), false),
        (SyntaxClass::Keyword, "case" | "casex" | "casez") => {
            (PairKind::Block(BlockKind::Case), true)
        }
        (SyntaxClass::Keyword, "endcase") => (PairKind::Block(BlockKind::Case), false),
        (SyntaxClass::Keyword, "function") => (PairKind::Block(BlockKind::Function), true),
        (SyntaxClass::Keyword, "endfunction") => (PairKind::Block(BlockKind::Function), false),
        (SyntaxClass::Keyword, "generate") => (PairKind::Block(BlockKind::Generate), true),
        (SyntaxClass::Keyword, "endgenerate") => (PairKind::Block(BlockKind::Generate), false),
        (SyntaxClass::Keyword, "module" | "macromodule" | "connectmodule") => {
            (PairKind::Block(BlockKind::Module), true)
        }
        (SyntaxClass::Keyword, "endmodule") => (PairKind::Block(BlockKind::Module), false),
        (SyntaxClass::Keyword, "discipline") => (PairKind::Block(BlockKind::Discipline), true),
        (SyntaxClass::Keyword, "enddiscipline") => (PairKind::Block(BlockKind::Discipline), false),
        (SyntaxClass::Keyword, "nature") => (PairKind::Block(BlockKind::Nature), true),
        (SyntaxClass::Keyword, "endnature") => (PairKind::Block(BlockKind::Nature), false),
        (SyntaxClass::Directive, "`ifdef" | "`ifndef") => {
            (PairKind::Block(BlockKind::Conditional), true)
        }
        (SyntaxClass::Directive, "`endif") => (PairKind::Block(BlockKind::Conditional), false),
        _ => return None,
    };
    Some(PairEnd { kind, opens })
}

/// The bracket pair at `caret` in a language read as plain text: the
/// bracket just after the caret, or else just before it, and the bracket
/// that pairs with it, counting nested pairs of the same kind.
fn bracket_pair(model: &TextDocumentModel, caret: usize) -> Option<Pair> {
    let is_bracket = |character: &char| matches!(character, '(' | ')' | '[' | ']' | '{' | '}');
    let (at, bracket) = model
        .char_at(caret)
        .filter(is_bracket)
        .map(|character| (caret, character))
        .or_else(|| {
            let before = caret.checked_sub(1)?;
            model
                .char_at(before)
                .filter(is_bracket)
                .map(|character| (before, character))
        })?;
    let (open, close, forward) = match bracket {
        '(' => ('(', ')', true),
        '[' => ('[', ']', true),
        '{' => ('{', '}', true),
        ')' => ('(', ')', false),
        ']' => ('[', ']', false),
        _ => ('{', '}', false),
    };
    let text = model.rope();
    let mut depth = 0_i64;
    let mut step = |character: char, toward: char, away: char| {
        if character == toward {
            depth += 1;
        } else if character == away {
            depth -= 1;
            return depth == 0;
        }
        false
    };
    let partner = if forward {
        text.chars_at(at)
            .enumerate()
            .find(|(_, character)| step(*character, open, close))
            .map(|(offset, _)| at + offset)
    } else {
        let mut chars = text.chars_at(at + 1);
        std::iter::from_fn(|| chars.prev())
            .enumerate()
            .find(|(_, character)| step(*character, close, open))
            .map(|(offset, _)| at - offset)
    }?;
    Some(Pair {
        at: at..at + 1,
        partner: partner..partner + 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pair at the caret written as `|` in `marked`, as the texts at
    /// each end.
    fn pair_at(marked: &str, syntax: EditorSyntax) -> Option<(String, usize, String, usize)> {
        let caret = marked.chars().position(|character| character == '|')?;
        let text = marked.replacen('|', "", 1);
        let mut model = TextDocumentModel::from_source(&text);
        model.set_selections(vec![TextSelection::caret(caret)]);
        let pair = PairFinder::default().at_caret(&model, syntax)?.clone();
        Some((
            model.text_range(pair.at.clone()),
            pair.at.start,
            model.text_range(pair.partner.clone()),
            pair.partner.start,
        ))
    }

    fn partner_text(marked: &str, syntax: EditorSyntax) -> Option<String> {
        pair_at(marked, syntax).map(|(_, _, partner, _)| partner)
    }

    #[test]
    fn a_begin_pairs_with_its_own_end_past_nested_blocks() {
        let source = "module m;\nanalog |begin\n  if (a) begin\n    x = 1;\n  end\n  case (k)\n    1: y = 2;\n  endcase\nend\nendmodule\n";
        let (at, _, partner, start) = pair_at(source, EditorSyntax::VerilogA).expect("a pair");
        assert_eq!((at.as_str(), partner.as_str()), ("begin", "end"));
        let text = source.replacen('|', "", 1);
        assert_eq!(start, text.rfind("end\nendmodule").expect("the last end"));
        // And back, from anywhere in the word or just after it.
        let back =
            source
                .replacen("|begin", "begin", 1)
                .replacen("endcase\nend\n", "endcase\nen|d\n", 1);
        assert_eq!(
            partner_text(&back, EditorSyntax::VerilogA).as_deref(),
            Some("begin")
        );
        let after =
            source
                .replacen("|begin", "begin", 1)
                .replacen("endcase\nend\n", "endcase\nend|\n", 1);
        let (_, _, _, begin) = pair_at(&after, EditorSyntax::VerilogA).expect("a pair");
        assert_eq!(begin, text.find("begin").expect("the first begin"));
    }

    #[test]
    fn every_block_kind_pairs_with_its_closing_word() {
        for (opening, closing) in [
            ("case (k)", "endcase"),
            ("function real f;", "endfunction"),
            ("generate", "endgenerate"),
            ("discipline d;", "enddiscipline"),
            ("nature n;", "endnature"),
            ("`ifdef X", "`endif"),
        ] {
            let source = format!("module m;\n|{opening}\n  x;\n{closing}\nendmodule\n");
            assert_eq!(
                partner_text(&source, EditorSyntax::VerilogA).as_deref(),
                Some(closing),
                "{opening}"
            );
        }
        assert_eq!(
            partner_text(
                "|module m;\nanalog begin end\nendmodule\n",
                EditorSyntax::VerilogA
            )
            .as_deref(),
            Some("endmodule")
        );
    }

    #[test]
    fn brackets_and_words_in_strings_comments_and_attributes_pair_with_nothing() {
        let source = "module m;\nanalog begin\n  $strobe(\"(%g\", x); // )\n  /* end ( */\n  (* desc=\"end )\" *) y = |(a + b);\nend\nendmodule\n";
        assert_eq!(
            partner_text(source, EditorSyntax::VerilogA).as_deref(),
            Some(")")
        );
        let call = source
            .replacen("|(a + b)", "(a + b)", 1)
            .replacen("$strobe(", "$strobe|(", 1);
        let text = call.replacen('|', "", 1);
        let (_, _, partner, start) = pair_at(&call, EditorSyntax::VerilogA).expect("a pair");
        assert_eq!(partner, ")");
        assert_eq!(start, text.find(", x)").expect("the call's close") + 3);
        let begin =
            call.replacen("$strobe|(", "$strobe(", 1)
                .replacen("analog begin", "analog |begin", 1);
        let (_, _, _, end) = pair_at(&begin, EditorSyntax::VerilogA).expect("a pair");
        assert_eq!(end, text.find("end\nendmodule").expect("the block's end"));
    }

    #[test]
    fn a_word_or_bracket_without_its_other_end_pairs_with_nothing() {
        assert_eq!(
            pair_at("module m;\nanalog |begin\n", EditorSyntax::VerilogA),
            None
        );
        assert_eq!(pair_at("x = |(a;\n", EditorSyntax::VerilogA), None);
        assert_eq!(pair_at("  |x = 1;\n", EditorSyntax::VerilogA), None);
        assert_eq!(pair_at("endmodule|\n", EditorSyntax::VerilogA), None);
    }

    #[test]
    fn plain_text_pairs_nested_brackets_in_both_directions() {
        let source = "f(a[0], {b: 2})";
        let open = format!("f|{}", &source[1..]);
        assert_eq!(
            pair_at(&open, EditorSyntax::Toml).map(|(_, _, _, start)| start),
            Some(source.len() - 1)
        );
        let close = format!("{source}|");
        assert_eq!(
            pair_at(&close, EditorSyntax::Toml).map(|(_, _, _, start)| start),
            Some(1)
        );
        let inside = format!("f(|{}", &source[2..]);
        assert_eq!(
            pair_at(&inside, EditorSyntax::Spice).map(|(_, _, _, start)| start),
            Some(source.len() - 1)
        );
    }

    #[test]
    fn go_to_matching_moves_the_caret_to_the_other_end_and_back() {
        let text = "module m;\nanalog begin\n  x = (a);\nend\nendmodule\n";
        let mut model = TextDocumentModel::from_source(text);
        let begin = text.find("begin").expect("begin");
        model.set_selections(vec![TextSelection::caret(begin + 2)]);
        let mut finder = PairFinder::default();
        finder.go_to_partner(&mut model, EditorSyntax::VerilogA);
        let end = text.find("end\nendmodule").expect("end");
        assert_eq!(model.selections(), [TextSelection::caret(end)]);
        finder.go_to_partner(&mut model, EditorSyntax::VerilogA);
        assert_eq!(model.selections(), [TextSelection::caret(begin)]);
        // Nowhere to go: the caret stays.
        model.set_selections(vec![TextSelection::caret(8)]);
        finder.go_to_partner(&mut model, EditorSyntax::VerilogA);
        assert_eq!(model.selections(), [TextSelection::caret(8)]);
    }
}
