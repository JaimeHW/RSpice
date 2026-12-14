//! The block structure of a Verilog-A/AMS source, as the editor folds and
//! indents it: `begin`/`end`, `case`, functions, tasks, `fork`/`join`,
//! `generate`, modules, disciplines, natures, paramsets, connect rules,
//! `specify`, primitives and their tables, and `` `ifdef `` conditionals,
//! read through the syntax classes so a word in a comment or a string is not
//! a block word.
//!
//! The branches of a conditional are alternatives: what one branch opens,
//! the next branch opens again, and the code after `` `endif `` closes the
//! blocks the first branch left open.

use super::veriloga_syntax::{LineState, SyntaxClass, tokenize_line};
use crate::workbench::text_editor::text_document_model::{TextDocumentModel, TextSelection};

/// The blocks the source is built of, for folding and indentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    BeginEnd,
    Case,
    Function,
    Generate,
    Module,
    Discipline,
    Nature,
    Task,
    /// `fork` to `join`.
    Fork,
    Paramset,
    ConnectRules,
    Specify,
    Primitive,
    /// A primitive's `table` to `endtable`.
    Table,
    /// `` `ifdef `` or `` `ifndef `` to `` `endif ``.
    Conditional,
}

/// What a word does to the block structure around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockWord {
    Open(BlockKind),
    Close(BlockKind),
    /// `` `else `` or `` `elsif ``: the end of one branch of a conditional
    /// and the start of the next.
    Branch,
}

/// The words that close a block when they stand complete and alone on a
/// line, and so take the line back to the indentation of the block they
/// close.
const CLOSING_WORDS: &[&str] = &[
    "end",
    "endcase",
    "endfunction",
    "endgenerate",
    "endmodule",
    "enddiscipline",
    "endnature",
    "endtask",
    "join",
    "endparamset",
    "endconnectrules",
    "endspecify",
    "endprimitive",
    "endtable",
    "`endif",
    "`else",
    "`elsif",
];

/// The block words of `line`, in order, read from `entry`, and the state it
/// leaves the next line in. Words in comments, strings and attributes are
/// not words of the source.
pub fn block_words(line: &str, entry: LineState) -> (Vec<BlockWord>, LineState) {
    let (spans, exit) = tokenize_line(line, entry);
    let words = spans
        .iter()
        .filter_map(|span| {
            let word = &line[span.range.clone()];
            match (span.class, word) {
                (SyntaxClass::Keyword, "begin") => Some(BlockWord::Open(BlockKind::BeginEnd)),
                (SyntaxClass::Keyword, "end") => Some(BlockWord::Close(BlockKind::BeginEnd)),
                (SyntaxClass::Keyword, "case" | "casex" | "casez") => {
                    Some(BlockWord::Open(BlockKind::Case))
                }
                (SyntaxClass::Keyword, "endcase") => Some(BlockWord::Close(BlockKind::Case)),
                (SyntaxClass::Keyword, "function") => Some(BlockWord::Open(BlockKind::Function)),
                (SyntaxClass::Keyword, "endfunction") => {
                    Some(BlockWord::Close(BlockKind::Function))
                }
                (SyntaxClass::Keyword, "generate") => Some(BlockWord::Open(BlockKind::Generate)),
                (SyntaxClass::Keyword, "endgenerate") => {
                    Some(BlockWord::Close(BlockKind::Generate))
                }
                (SyntaxClass::Keyword, "module" | "macromodule" | "connectmodule") => {
                    Some(BlockWord::Open(BlockKind::Module))
                }
                (SyntaxClass::Keyword, "endmodule") => Some(BlockWord::Close(BlockKind::Module)),
                (SyntaxClass::Keyword, "discipline") => {
                    Some(BlockWord::Open(BlockKind::Discipline))
                }
                (SyntaxClass::Keyword, "enddiscipline") => {
                    Some(BlockWord::Close(BlockKind::Discipline))
                }
                (SyntaxClass::Keyword, "nature") => Some(BlockWord::Open(BlockKind::Nature)),
                (SyntaxClass::Keyword, "endnature") => Some(BlockWord::Close(BlockKind::Nature)),
                (SyntaxClass::Keyword, "task") => Some(BlockWord::Open(BlockKind::Task)),
                (SyntaxClass::Keyword, "endtask") => Some(BlockWord::Close(BlockKind::Task)),
                (SyntaxClass::Keyword, "fork") => Some(BlockWord::Open(BlockKind::Fork)),
                (SyntaxClass::Keyword, "join") => Some(BlockWord::Close(BlockKind::Fork)),
                (SyntaxClass::Keyword, "paramset") => Some(BlockWord::Open(BlockKind::Paramset)),
                (SyntaxClass::Keyword, "endparamset") => {
                    Some(BlockWord::Close(BlockKind::Paramset))
                }
                (SyntaxClass::Keyword, "connectrules") => {
                    Some(BlockWord::Open(BlockKind::ConnectRules))
                }
                (SyntaxClass::Keyword, "endconnectrules") => {
                    Some(BlockWord::Close(BlockKind::ConnectRules))
                }
                (SyntaxClass::Keyword, "specify") => Some(BlockWord::Open(BlockKind::Specify)),
                (SyntaxClass::Keyword, "endspecify") => Some(BlockWord::Close(BlockKind::Specify)),
                (SyntaxClass::Keyword, "primitive") => Some(BlockWord::Open(BlockKind::Primitive)),
                (SyntaxClass::Keyword, "endprimitive") => {
                    Some(BlockWord::Close(BlockKind::Primitive))
                }
                (SyntaxClass::Keyword, "table") => Some(BlockWord::Open(BlockKind::Table)),
                (SyntaxClass::Keyword, "endtable") => Some(BlockWord::Close(BlockKind::Table)),
                (SyntaxClass::Directive, "`ifdef" | "`ifndef") => {
                    Some(BlockWord::Open(BlockKind::Conditional))
                }
                (SyntaxClass::Directive, "`else" | "`elsif") => Some(BlockWord::Branch),
                (SyntaxClass::Directive, "`endif") => {
                    Some(BlockWord::Close(BlockKind::Conditional))
                }
                _ => None,
            }
        })
        .collect();
    (words, exit)
}

/// Whether a line, up to the caret, leaves a block open for the next line:
/// its last block word opens one, or starts the next branch of a conditional.
pub(crate) fn leaves_block_open(line: &str) -> bool {
    matches!(
        block_words(line, LineState::default()).0.last(),
        Some(BlockWord::Open(_) | BlockWord::Branch)
    )
}

/// A conditional being read: where its branch being read starts, the blocks
/// open when it started, and those its first branch left open.
struct OpenConditional {
    branch_start: usize,
    before: Vec<(BlockKind, usize)>,
    first: Option<Vec<(BlockKind, usize)>>,
}

/// The block structure read line by line from the top: the blocks open, the
/// conditionals open, and the folds closed so far.
#[derive(Default)]
struct BlockReader {
    open: Vec<(BlockKind, usize)>,
    conditionals: Vec<OpenConditional>,
    regions: Vec<(usize, usize)>,
    line_state: LineState,
}

impl BlockReader {
    /// Read zero-based `line`, whose text is `text`.
    fn read(&mut self, line: usize, text: &str) {
        let (words, exit) = block_words(text, self.line_state);
        self.line_state = exit;
        let mut closed = Vec::new();
        let mut opens_after_close = false;
        for word in words {
            match word {
                BlockWord::Open(BlockKind::Conditional) => {
                    self.conditionals.push(OpenConditional {
                        branch_start: line,
                        before: self.open.clone(),
                        first: None,
                    });
                    opens_after_close = true;
                }
                BlockWord::Open(kind) => {
                    self.open.push((kind, line));
                    opens_after_close = true;
                }
                BlockWord::Close(BlockKind::Conditional) => {
                    if let Some(conditional) = self.conditionals.pop() {
                        closed.push(conditional.branch_start);
                        if let Some(first) = conditional.first {
                            self.open = first;
                        }
                    }
                    opens_after_close = false;
                }
                BlockWord::Close(kind) => {
                    if let Some(position) =
                        self.open.iter().rposition(|(opened, _)| *opened == kind)
                    {
                        closed.push(self.open[position].1);
                        self.open.truncate(position);
                    }
                    opens_after_close = false;
                }
                BlockWord::Branch => {
                    if let Some(conditional) = self.conditionals.last_mut() {
                        self.regions.push((conditional.branch_start, line));
                        // The next branch reads from where the conditional
                        // started; what the first one left open is what the
                        // code after the conditional closes.
                        let left = std::mem::replace(&mut self.open, conditional.before.clone());
                        conditional.first.get_or_insert(left);
                        conditional.branch_start = line;
                    }
                    opens_after_close = true;
                }
            }
        }
        let end = if opens_after_close { line } else { line + 1 };
        self.regions
            .extend(closed.into_iter().map(|start| (start, end)));
    }

    /// The line that opened the innermost block or branch still open.
    fn innermost(&self) -> Option<usize> {
        let block = self.open.last().map(|(_, line)| *line);
        let branch = self
            .conditionals
            .last()
            .map(|conditional| conditional.branch_start);
        block.max(branch)
    }
}

/// The blocks of a Verilog-A source, read word by word so that a word in a
/// comment or a string opens nothing, and each branch of a `` `ifdef ``
/// conditional. A block keeps the line that opens it and folds through the
/// line that closes it, unless that line opens the next block too, as
/// `end else begin` does. A block a conditional's branches each open, as a
/// module header written twice for two builds, folds from the first.
pub(crate) fn veriloga_fold_regions(model: &TextDocumentModel) -> Vec<(usize, usize)> {
    let mut reader = BlockReader::default();
    for (line, text) in model.line_slices().enumerate() {
        let text = text.to_string();
        reader.read(line, text.trim_end_matches(['\n', '\r']));
    }
    let mut regions = reader.regions;
    regions.retain(|(start, end)| *end > start + 1);
    regions.sort_unstable();
    // Branches that each close the same block close it once.
    regions.dedup_by_key(|(start, _)| *start);
    regions
}

/// The indentation of the innermost block still open above `line`: the
/// indentation a word closing that block takes. The lines above are read
/// from the top, so a block comment or a conditional above is read as the
/// compile reads it.
fn open_block_indentation(model: &TextDocumentModel, line: usize) -> Option<String> {
    let mut reader = BlockReader::default();
    for (index, text) in model.line_slices().take(line).enumerate() {
        let text = text.to_string();
        reader.read(index, text.trim_end_matches(['\n', '\r']));
    }
    let opened = reader.innermost()?;
    let range = model.line_content_char_range(opened)?;
    Some(leading_indentation(&model.text_range(range)).to_owned())
}

fn leading_indentation(text: &str) -> &str {
    &text[..text.len() - text.trim_start_matches([' ', '\t']).len()]
}

/// Whether `character`, typed after a word, makes it a longer word.
fn continues_word(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '$')
}

/// After `typed` was put in at the caret: a closing word it completes, by
/// following it with a character no word goes on with, takes its line back
/// to the indentation of the block it closes. `end ` and `end;` come back;
/// `endpoint` stays where it is written.
pub(crate) fn dedent_after_typing(model: &mut TextDocumentModel, typed: &str) {
    if typed.chars().next().is_none_or(continues_word) {
        return;
    }
    let [selection] = model.selections() else {
        return;
    };
    if let Some(word_end) = selection.cursor.checked_sub(typed.chars().count()) {
        dedent_closing_word(model, word_end);
    }
}

/// Before the line is ended at the caret: a closing word right before the
/// caret is complete, so its line takes the indentation of the block it
/// closes.
pub(crate) fn dedent_closing_word_at_caret(model: &mut TextDocumentModel) {
    if let [selection] = model.selections() {
        let caret = selection.cursor;
        dedent_closing_word(model, caret);
    }
}

/// A closing word that is all its line holds up to `word_end`, before a
/// single caret on the same line, takes the line back to the indentation of
/// the block it closes. The caret keeps its place in the text.
fn dedent_closing_word(model: &mut TextDocumentModel, word_end: usize) {
    let [selection] = model.selections() else {
        return;
    };
    let caret = selection.cursor;
    if !selection.range().is_empty() || caret < word_end {
        return;
    }
    let line = model.line_column_for_char(word_end).0;
    let Some(content) = model.line_content_char_range(line) else {
        return;
    };
    if word_end < content.start || caret > content.end {
        return;
    }
    let word = model.text_range(content.start..word_end);
    if !CLOSING_WORDS.contains(&word.trim_start()) {
        return;
    }
    let width = leading_indentation(&word).chars().count();
    let Some(target) = open_block_indentation(model, line) else {
        return;
    };
    let target_width = target.chars().count();
    if target_width >= width {
        return;
    }
    model.set_selections(vec![TextSelection {
        anchor: content.start,
        cursor: content.start + width,
    }]);
    model.replace_at_selections(&[target]);
    model.set_selections(vec![TextSelection::caret(caret - width + target_width)]);
}

#[cfg(test)]
mod tests;
