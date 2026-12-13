//! What one preprocessing pass leaves for an editor's reading of a source
//! ([`crate::source_reading`]): where each line of the expanded text came
//! from, down to the macro use that wrote it; the macros defined and used;
//! the lines a conditional left out; and the includes taken. A compile
//! records none of it: only a reading asks for a [`Recorder`].

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;

/// A stretch of a document's comment-free text copied from the document as
/// written: where it starts in each, and how many bytes it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CopiedRun {
    pub stripped: usize,
    pub original: usize,
    pub len: usize,
}

/// Note that `len` bytes at `original` were copied to `stripped`.
pub(crate) fn note_copy(runs: &mut Vec<CopiedRun>, stripped: usize, original: usize, len: usize) {
    if let Some(last) = runs.last_mut()
        && last.stripped + last.len == stripped
        && last.original + last.len == original
    {
        last.len += len;
        return;
    }
    runs.push(CopiedRun {
        stripped,
        original,
        len,
    });
}

/// One stretch of an expanded line, in bytes of that line's expansion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LinePiece {
    /// Text read as written: it copies the line's text from `logical` on.
    Verbatim {
        expanded: Range<usize>,
        logical: usize,
    },
    /// What the macro use written at `logical`, from its backtick through its
    /// closing parenthesis, expanded to.
    Invocation {
        expanded: Range<usize>,
        logical: Range<usize>,
    },
}

/// One line of code the pass expanded, with the lines a macro use running
/// over more than one pulled after it.
#[derive(Debug, Clone)]
pub(crate) struct RecordedLine {
    /// The first source line it was read from, zero-based.
    pub line: usize,
    /// Where its expansion starts in its document's own output.
    pub output: usize,
    /// The text expanded: the comment-free lines joined by line feeds, with
    /// what a conditional or an undefined macro left out made blank.
    pub logical: String,
    pub expanded_len: usize,
    /// `None` when the expansion could not be traced back to its pieces.
    pub pieces: Option<Vec<LinePiece>>,
    /// The uses of undefined macros in `logical`, each made a stand-in that
    /// keeps the code around it readable.
    pub stand_ins: Vec<std::ops::Range<usize>>,
}

/// A macro written with its backtick, or named by a directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordedUse {
    /// The name's first byte (its backtick, where it has one) in the
    /// document's comment-free text.
    pub at: usize,
    /// How many bytes it takes there.
    pub len: usize,
    pub name: String,
    /// The definition in force, by index into [`Recorder::macros`]; `None`
    /// for a name the source never defined.
    pub definition: Option<usize>,
    /// Defined at the time, by the source or before it (the build settings,
    /// the predefined names).
    pub defined: bool,
    /// Named by `` `ifdef ``, `` `ifndef ``, `` `elsif `` or `` `undef ``,
    /// which ask about a macro rather than expand it.
    pub by_directive: bool,
}

/// An `` `include `` the pass took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordedInclude {
    /// Zero-based line of the directive.
    pub line: usize,
    pub requested: String,
    /// The document it read, by index into [`Recorder::documents`].
    pub document: usize,
}

/// A `` `define `` the pass took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordedMacro {
    pub name: String,
    pub params: Vec<String>,
    pub body: String,
    /// The document it is written in, by index into
    /// [`Recorder::documents`], and the name's first byte in that document's
    /// comment-free text.
    pub document: usize,
    pub at: usize,
}

/// One document the pass read. A document included twice is two of these.
#[derive(Debug, Clone)]
pub(crate) struct RecordedDocument {
    pub path: PathBuf,
    /// Bytes of a byte-order mark the pass read past.
    pub bom: usize,
    /// The document without its comments, as the pass read it.
    pub stripped: String,
    pub stripped_line_starts: Vec<usize>,
    pub runs: Vec<CopiedRun>,
    /// Zero-based lines a conditional left out.
    pub inactive: Vec<usize>,
    pub lines: Vec<RecordedLine>,
    pub uses: Vec<RecordedUse>,
    pub includes: Vec<RecordedInclude>,
    /// The document whose output took this one's, and where in that output.
    pub placed: Option<(usize, usize)>,
    /// Bytes the pass wrote ahead of the document's own output.
    pub prepended: usize,
}

impl RecordedDocument {
    /// The byte of the document as written that `stripped` (a byte of its
    /// comment-free text) was copied from; a byte the pass wrote in place of
    /// a comment is placed where the comment ends.
    pub(crate) fn original_offset(&self, stripped: usize) -> usize {
        let index = self.runs.partition_point(|run| run.stripped <= stripped);
        let offset = match index.checked_sub(1).map(|index| self.runs[index]) {
            Some(run) if stripped < run.stripped + run.len => {
                run.original + (stripped - run.stripped)
            }
            Some(run) => run.original + run.len,
            None => 0,
        };
        self.bom + offset
    }

    /// The bytes of the document as written that the comment-free bytes
    /// `start..end` were copied from.
    pub(crate) fn original_range(&self, start: usize, end: usize) -> (usize, usize) {
        let from = self.original_offset(start);
        let index = self.runs.partition_point(|run| run.stripped <= start);
        let within_one_run = index
            .checked_sub(1)
            .map(|index| self.runs[index])
            .is_some_and(|run| end <= run.stripped + run.len);
        if within_one_run || end <= start {
            (from, from + end.saturating_sub(start))
        } else {
            (from, self.original_offset(end))
        }
    }

    /// The one-based line of `stripped`, a byte of the comment-free text;
    /// the document as written has the same lines.
    pub(crate) fn stripped_line(&self, stripped: usize) -> u32 {
        self.stripped_line_starts
            .partition_point(|start| *start <= stripped)
            .max(1) as u32
    }

    /// The comment-free byte of `offset` into `logical`, a line of code read
    /// from zero-based `line` on.
    pub(crate) fn logical_offset(&self, line: usize, logical: &str, offset: usize) -> usize {
        let offset = offset.min(logical.len());
        let before = &logical[..offset];
        let feeds = before.matches('\n').count();
        let column = before.rfind('\n').map_or(offset, |feed| offset - feed - 1);
        self.stripped_line_starts
            .get(line + feeds)
            .map_or(self.stripped.len(), |start| start + column)
    }
}

/// What a preprocessing pass records for a reading.
#[derive(Debug, Default)]
pub(crate) struct Recorder {
    pub documents: Vec<RecordedDocument>,
    pub macros: Vec<RecordedMacro>,
    /// The documents being read, innermost last.
    open: Vec<usize>,
    /// The document read last to its end.
    pub finished: Option<usize>,
    /// Each name's definition in force.
    in_effect: HashMap<String, usize>,
}

impl Recorder {
    pub(crate) fn begin(
        &mut self,
        path: PathBuf,
        bom: usize,
        stripped: String,
        runs: Vec<CopiedRun>,
    ) {
        let stripped_line_starts = std::iter::once(0)
            .chain(stripped.match_indices('\n').map(|(index, _)| index + 1))
            .collect();
        self.documents.push(RecordedDocument {
            path,
            bom,
            stripped,
            stripped_line_starts,
            runs,
            inactive: Vec::new(),
            lines: Vec::new(),
            uses: Vec::new(),
            includes: Vec::new(),
            placed: None,
            prepended: 0,
        });
        self.open.push(self.documents.len() - 1);
    }

    pub(crate) fn end(&mut self) {
        self.finished = self.open.pop();
    }

    fn current(&mut self) -> Option<&mut RecordedDocument> {
        let index = *self.open.last()?;
        self.documents.get_mut(index)
    }

    pub(crate) fn inactive(&mut self, line: usize) {
        if let Some(document) = self.current() {
            document.inactive.push(line);
        }
    }

    pub(crate) fn line(&mut self, line: RecordedLine) {
        if let Some(document) = self.current() {
            document.lines.push(line);
        }
    }

    /// Every backtick name of `logical`, a line of code read from zero-based
    /// `line` on, outside its strings. `defined` says whether a name is a
    /// macro at this point.
    pub(crate) fn uses_in(&mut self, line: usize, logical: &str, defined: impl Fn(&str) -> bool) {
        let Some(&index) = self.open.last() else {
            return;
        };
        let mut found = Vec::new();
        let mut in_string = false;
        let mut chars = logical.char_indices();
        while let Some((offset, ch)) = chars.next() {
            match ch {
                '"' => in_string = !in_string,
                '\\' if in_string => {
                    chars.next();
                }
                '`' if !in_string => {
                    let name = super::macro_name(&logical[offset + 1..]);
                    if !name.is_empty() {
                        found.push((offset, name));
                    }
                }
                _ => {}
            }
        }
        for (offset, name) in found {
            let at = self.documents[index].logical_offset(line, logical, offset);
            self.push_use(index, at, name.len() + 1, name, defined(name), false);
        }
    }

    /// `name`, written at byte `column` of zero-based `line`, asked about by
    /// a directive.
    pub(crate) fn directive_use(&mut self, line: usize, column: usize, name: &str, defined: bool) {
        let Some(&index) = self.open.last() else {
            return;
        };
        if name.is_empty() {
            return;
        }
        let at = self.documents[index]
            .stripped_line_starts
            .get(line)
            .map_or(0, |start| start + column);
        self.push_use(index, at, name.len(), name, defined, true);
    }

    fn push_use(
        &mut self,
        document: usize,
        at: usize,
        len: usize,
        name: &str,
        defined: bool,
        by_directive: bool,
    ) {
        let definition = self.in_effect.get(name).copied().filter(|_| defined);
        self.documents[document].uses.push(RecordedUse {
            at,
            len,
            name: name.to_owned(),
            definition,
            defined,
            by_directive,
        });
    }

    /// A `` `define `` of `name` written at byte `column` of zero-based
    /// `line`.
    pub(crate) fn define(
        &mut self,
        line: usize,
        column: usize,
        name: &str,
        params: Vec<String>,
        body: String,
    ) {
        let Some(&document) = self.open.last() else {
            return;
        };
        let at = self.documents[document]
            .stripped_line_starts
            .get(line)
            .map_or(0, |start| start + column);
        self.macros.push(RecordedMacro {
            name: name.to_owned(),
            params,
            body,
            document,
            at,
        });
        self.in_effect
            .insert(name.to_owned(), self.macros.len() - 1);
    }

    pub(crate) fn undefine(&mut self, name: &str) {
        self.in_effect.remove(name);
    }

    /// The document just read to its end was included by the document being
    /// read, on zero-based `line`, and its output placed at `offset` of the
    /// includer's.
    pub(crate) fn included(&mut self, line: usize, requested: &str, offset: usize) {
        let (Some(child), Some(&parent)) = (self.finished, self.open.last()) else {
            return;
        };
        self.documents[child].placed = Some((parent, offset));
        self.documents[parent].includes.push(RecordedInclude {
            line,
            requested: requested.to_owned(),
            document: child,
        });
    }

    /// The pass wrote `len` bytes ahead of the output of the document just
    /// read to its end.
    pub(crate) fn prepended(&mut self, len: usize) {
        if let Some(document) = self
            .finished
            .and_then(|index| self.documents.get_mut(index))
        {
            document.prepended += len;
        }
    }

    /// Where `document`'s own output starts in the whole expanded text.
    pub(crate) fn base(&self, document: usize) -> usize {
        let mut base = 0;
        let mut at = Some(document);
        while let Some(index) = at {
            let Some(document) = self.documents.get(index) else {
                break;
            };
            base += document.prepended;
            at = document.placed.map(|(parent, offset)| {
                base += offset;
                parent
            });
        }
        base
    }
}

/// Each top-level macro use of a line, traced through every pass of its
/// expansion: where it is written in the line, and where its expansion now
/// lies.
#[derive(Debug, Default)]
pub(crate) struct ExpansionTrace {
    uses: Vec<(Range<usize>, Range<usize>)>,
    started: bool,
}

impl ExpansionTrace {
    /// Take one pass's replacements: the first pass's are the line's uses;
    /// a later pass moves where each expansion lies.
    pub(crate) fn pass(&mut self, edits: &[(Range<usize>, Range<usize>)]) {
        if !self.started {
            self.started = true;
            self.uses = edits.to_vec();
            return;
        }
        for (_, now) in &mut self.uses {
            *now = map_point(now.start, edits, true)..map_point(now.end, edits, false);
        }
    }

    /// The pieces of `expanded`, the expansion of `logical`, or `None` when
    /// the text between the uses did not come through every pass unchanged.
    pub(crate) fn pieces(&self, logical: &str, expanded: &str) -> Option<Vec<LinePiece>> {
        let mut uses = self.uses.clone();
        uses.sort_by_key(|(written, _)| written.start);
        let mut pieces = Vec::with_capacity(uses.len() * 2 + 1);
        let (mut written_at, mut expanded_at) = (0, 0);
        let verbatim = |written: Range<usize>, now: Range<usize>, pieces: &mut Vec<LinePiece>| {
            if written.len() != now.len()
                || logical.get(written.clone()) != expanded.get(now.clone())
            {
                return false;
            }
            if !now.is_empty() {
                pieces.push(LinePiece::Verbatim {
                    expanded: now,
                    logical: written.start,
                });
            }
            true
        };
        for (written, now) in uses {
            if written.start < written_at || now.start < expanded_at || now.end < now.start {
                return None;
            }
            if !verbatim(
                written_at..written.start,
                expanded_at..now.start,
                &mut pieces,
            ) {
                return None;
            }
            (written_at, expanded_at) = (written.end, now.end);
            pieces.push(LinePiece::Invocation {
                expanded: now,
                logical: written,
            });
        }
        verbatim(
            written_at..logical.len(),
            expanded_at..expanded.len(),
            &mut pieces,
        )
        .then_some(pieces)
    }
}

/// Where `point` of a pass's input lies in its output, given the pass's
/// replacements in input order; inside a replacement, at its start for the
/// start of a range and at its end for the end of one.
fn map_point(point: usize, edits: &[(Range<usize>, Range<usize>)], start: bool) -> usize {
    let mut shift = 0isize;
    for (input, output) in edits {
        let inside = if start {
            input.start <= point && point < input.end
        } else {
            input.start < point && point <= input.end
        };
        if inside {
            return if start { output.start } else { output.end };
        }
        if input.end <= point {
            shift += output.len() as isize - input.len() as isize;
        } else {
            break;
        }
    }
    point.saturating_add_signed(shift)
}
