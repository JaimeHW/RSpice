//! The editor's reading of a Verilog-A source: what the compile's own front
//! end reads in it ([`SourceReading`]), with the text it read.
//!
//! The reading comes with the check that follows the writer's pauses, off
//! the editor's thread, and the outline, hover, completion, highlighting and
//! the language tools all answer from it. Nothing reads the source on the
//! editor's thread as it is typed. Between an edit and the next reading the
//! places of the last one move with the text around them ([`FileReading`]);
//! the lines an edit rewrote have no answer until the next reading.

use std::ops::Range;
use std::sync::Arc;

use rspice_veriloga::source_reading::{Declaration, NameUse, SourceReading, SymbolKind};

use crate::state::ProjectSourceBundle;

/// A reading of a bundle, with the bundle as it was read.
#[derive(Debug)]
pub struct VerilogAReading {
    bundle: Arc<ProjectSourceBundle>,
    reading: SourceReading,
}

impl VerilogAReading {
    pub fn new(bundle: Arc<ProjectSourceBundle>, reading: SourceReading) -> Self {
        Self { bundle, reading }
    }

    /// `bundle` read on this thread: what a command that must answer of the
    /// text as it stands asks when the last reading is of older text.
    pub fn read_now(bundle: &ProjectSourceBundle) -> Option<Self> {
        let reading = rspice_simulation::project_veriloga::live_check::read_source_for_editor(
            bundle,
            &rspice_veriloga::NoPipelineControl,
        )?;
        Some(Self::new(Arc::new(bundle.clone()), reading))
    }

    pub fn reading(&self) -> &SourceReading {
        &self.reading
    }

    pub fn bundle(&self) -> &ProjectSourceBundle {
        &self.bundle
    }

    /// Whether this is a reading of `bundle` as it stands.
    pub fn reads(&self, bundle: &ProjectSourceBundle) -> bool {
        self.bundle.id() == bundle.id() && self.bundle.revision() == bundle.revision()
    }

    /// The text of file `file` as it was read; `None` for a standard header.
    pub fn text(&self, file: u32) -> Option<&str> {
        let read = self.reading.file(file)?;
        if read.built_in {
            return None;
        }
        self.bundle.file_content(&read.path)
    }
}

/// How the text of a file moved from the text a reading read to the text
/// shown now: one run rewritten between an unchanged start and an
/// unchanged end, which holds any number of edits made since the reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TextShift {
    /// Bytes at the start that did not change.
    same_start: usize,
    /// Where the unchanged end starts, in the text read and in the text now.
    read_end: usize,
    now_end: usize,
    /// The first line of the text read that the run touches, and the first
    /// line past it, in the text read and in the text now. Lines before
    /// the first and from the end on did not change.
    first_line: usize,
    read_end_line: usize,
    now_end_line: usize,
}

impl TextShift {
    fn between(read: &str, now: &str) -> Self {
        let mut same_start = read
            .bytes()
            .zip(now.bytes())
            .take_while(|(left, right)| left == right)
            .count();
        while !read.is_char_boundary(same_start) {
            same_start -= 1;
        }
        let longest_end = read.len().min(now.len()) - same_start;
        let mut same_end = read
            .bytes()
            .rev()
            .zip(now.bytes().rev())
            .take(longest_end)
            .take_while(|(left, right)| left == right)
            .count();
        while !read.is_char_boundary(read.len() - same_end) {
            same_end -= 1;
        }
        let (read_end, now_end) = (read.len() - same_end, now.len() - same_end);
        let unchanged = read.len() == now.len() && same_start == read.len();
        let lines_before = |text: &str, end: usize| {
            text.as_bytes()[..end]
                .iter()
                .filter(|byte| **byte == b'\n')
                .count()
        };
        let first_line = lines_before(read, same_start);
        // The line holding the end of the run changed too, unless the run
        // ends at a line's start.
        let end_line = |text: &str, end: usize| {
            let line = lines_before(text, end);
            if unchanged || end == 0 || text.as_bytes()[end - 1] == b'\n' {
                line
            } else {
                line + 1
            }
        };
        Self {
            same_start,
            read_end,
            now_end,
            first_line: if unchanged { usize::MAX } else { first_line },
            read_end_line: end_line(read, read_end),
            now_end_line: end_line(now, now_end),
        }
    }

    /// Where byte `offset` of the text now was in the text read.
    fn to_read(self, offset: usize) -> Option<usize> {
        if offset <= self.same_start {
            Some(offset)
        } else if offset >= self.now_end {
            Some(offset - self.now_end + self.read_end)
        } else {
            None
        }
    }

    /// Where byte `offset` of the text read is in the text now.
    fn to_now(self, offset: usize) -> Option<usize> {
        if offset <= self.same_start {
            Some(offset)
        } else if offset >= self.read_end {
            Some(offset - self.read_end + self.now_end)
        } else {
            None
        }
    }

    /// The line of the text read that zero-based line `line` of the text
    /// now was, when the edits left it as it was.
    fn line_to_read(self, line: usize) -> Option<usize> {
        if line < self.first_line {
            Some(line)
        } else if line >= self.now_end_line && self.first_line != usize::MAX {
            Some(line - self.now_end_line + self.read_end_line)
        } else {
            None
        }
    }

    /// The line of the text now that zero-based line `line` of the text
    /// read is, when the edits left it as it was.
    fn line_to_now(self, line: usize) -> Option<usize> {
        if line < self.first_line {
            Some(line)
        } else if line >= self.read_end_line {
            Some(line - self.read_end_line + self.now_end_line)
        } else {
            None
        }
    }
}

/// One file of a reading, seen in the text the editor shows now: every
/// place the reading holds moved through the edits made since it was read.
#[derive(Debug)]
pub struct FileReading {
    reading: Arc<VerilogAReading>,
    file: u32,
    shift: TextShift,
    /// Where each line of the text read starts.
    read_lines: Vec<usize>,
    /// What it was built for: the bundle revision and the file shown.
    revision: u64,
    path: String,
    /// The uses of undefined macros the file writes, in order.
    undefined: Vec<Range<usize>>,
}

/// What the reading knows of a word on a line that the line alone does not
/// tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadWord {
    /// A name the source declares, as what.
    Declared(SymbolKind),
    /// The use of a macro nothing defines.
    UndefinedMacro,
}

impl FileReading {
    /// `path` of `reading`, as it stands at `revision` with text `now`;
    /// `None` when the reading did not read the file.
    pub fn new(
        reading: Arc<VerilogAReading>,
        path: &str,
        revision: u64,
        now: &str,
    ) -> Option<Self> {
        let file = reading.reading().file_index(path)?;
        let read = reading.text(file)?;
        let shift = TextShift::between(read, now);
        let read_lines = std::iter::once(0)
            .chain(read.match_indices('\n').map(|(at, _)| at + 1))
            .collect();
        let mut undefined = reading
            .reading()
            .macro_uses
            .iter()
            .filter(|used| used.place.file == file && !used.defined && !used.by_directive)
            .map(|used| used.place.range())
            .collect::<Vec<_>>();
        undefined.sort_by_key(|range| range.start);
        Some(Self {
            file,
            shift,
            read_lines,
            revision,
            path: path.to_owned(),
            undefined,
            reading,
        })
    }

    /// Whether this is `reading`'s view of `path` at `revision`.
    pub fn is_of(&self, reading: &Arc<VerilogAReading>, path: &str, revision: u64) -> bool {
        Arc::ptr_eq(&self.reading, reading)
            && self.revision == revision
            && crate::state::project_source_paths_equal(&self.path, path)
    }

    pub fn reading(&self) -> &SourceReading {
        self.reading.reading()
    }

    pub fn source(&self) -> &Arc<VerilogAReading> {
        &self.reading
    }

    /// The file's index in the reading.
    pub fn file(&self) -> u32 {
        self.file
    }

    /// Where byte range `range` of the text read is now.
    pub fn now_range(&self, range: Range<usize>) -> Option<Range<usize>> {
        Some(self.shift.to_now(range.start)?..self.shift.to_now(range.end)?)
    }

    /// The zero-based line of the text now that zero-based line `line` of
    /// the text read is.
    pub fn now_line(&self, line: usize) -> Option<usize> {
        self.shift.line_to_now(line)
    }

    /// The name written at byte `offset` of the text now, or ending at it,
    /// with its index into the reading's names.
    pub fn name_at(&self, offset: usize) -> Option<(usize, &NameUse)> {
        let read = self.shift.to_read(offset)?;
        self.reading().name_at(self.file, read)
    }

    /// The macro use written at byte `offset` of the text now.
    pub fn macro_use_at(
        &self,
        offset: usize,
    ) -> Option<(usize, &rspice_veriloga::source_reading::MacroUse)> {
        let read = self.shift.to_read(offset)?;
        self.reading().macro_use_at(self.file, read)
    }

    /// The `` `define `` whose name is written at byte `offset` of the text
    /// now.
    pub fn macro_defined_at(
        &self,
        offset: usize,
    ) -> Option<(usize, &rspice_veriloga::source_reading::MacroDefinition)> {
        let read = self.shift.to_read(offset)?;
        self.reading().macro_defined_at(self.file, read)
    }

    /// Where the parser read byte `offset` of the text now, in the
    /// reading's expanded text: past the last name written before it on its
    /// line, or else at the start of its line.
    fn expanded_at(&self, offset: usize) -> Option<u32> {
        let read = self.shift.to_read(offset)?;
        let line = self.read_lines.partition_point(|start| *start <= read) - 1;
        let line_start = self.read_lines[line];
        let reading = self.reading();
        let names = &reading.names;
        let index = names.partition_point(|name| {
            (name.place.file, name.place.start as usize) < (self.file, read)
        });
        let written_before = names[..index]
            .iter()
            .rev()
            .take_while(|name| {
                name.place.file == self.file && name.place.start as usize >= line_start
            })
            .find(|name| name.written());
        match written_before {
            Some(name) => Some(name.at + (read - name.place.start as usize) as u32),
            None => reading.expanded_at(self.file, line as u32),
        }
    }

    /// The declarations visible at byte `offset` of the text now, innermost
    /// first, one per name.
    pub fn visible_at(&self, offset: usize) -> Vec<&Declaration> {
        self.expanded_at(offset)
            .map(|at| self.reading().visible_at(at))
            .unwrap_or_default()
    }

    /// Whether a conditional leaves zero-based line `line` of the text now
    /// out of the compile.
    pub fn inactive_line(&self, line: usize) -> bool {
        let Some(read) = self.shift.line_to_read(line) else {
            return false;
        };
        let read = read as u32;
        self.reading().file(self.file).is_some_and(|file| {
            let runs = &file.inactive;
            let index = runs.partition_point(|run| run[1] <= read);
            runs.get(index).is_some_and(|run| run[0] <= read)
        })
    }

    /// What the reading knows of the words on zero-based line `line` of the
    /// text now, each by its byte range in the line: the names the source
    /// declares and the uses of macros nothing defines. Nothing for a line
    /// an edit rewrote since the reading.
    pub fn line_words(&self, line: usize) -> Vec<(Range<usize>, ReadWord)> {
        let reading = self.reading();
        let mut words = self
            .names_on_line(line, 0)
            .into_iter()
            .filter_map(|(range, name)| {
                let declaration = reading.declarations.get(name.declaration? as usize)?;
                Some((range, ReadWord::Declared(declaration.kind)))
            })
            .collect::<Vec<_>>();
        if let Some(read_line) = self.shift.line_to_read(line)
            && let Some(&start) = self.read_lines.get(read_line)
        {
            let end = self
                .read_lines
                .get(read_line + 1)
                .copied()
                .unwrap_or(usize::MAX);
            let first = self.undefined.partition_point(|used| used.start < start);
            words.extend(
                self.undefined[first..]
                    .iter()
                    .take_while(|used| used.start < end)
                    .map(|used| {
                        (
                            used.start - start..used.end - start,
                            ReadWord::UndefinedMacro,
                        )
                    }),
            );
        }
        words
    }

    /// The names written on zero-based line `line` of the text now, each
    /// with its byte range in the line.
    pub fn names_on_line(
        &self,
        line: usize,
        now_line_start: usize,
    ) -> Vec<(Range<usize>, &NameUse)> {
        let Some(read_line) = self.shift.line_to_read(line) else {
            return Vec::new();
        };
        let Some(&start) = self.read_lines.get(read_line) else {
            return Vec::new();
        };
        let end = self
            .read_lines
            .get(read_line + 1)
            .copied()
            .unwrap_or(usize::MAX);
        let names = &self.reading().names;
        let first = names.partition_point(|name| {
            (name.place.file, name.place.start as usize) < (self.file, start)
        });
        names[first..]
            .iter()
            .take_while(|name| name.place.file == self.file && (name.place.start as usize) < end)
            .filter(|name| name.written())
            .map(|name| {
                let range = name.place.range();
                (
                    (range.start - start + now_line_start)..(range.end - start + now_line_start),
                    name,
                )
            })
            .collect()
    }
}

/// The file `path` of `bundle` as the editor shows it now (`now`), seen
/// through the last reading of the bundle: kept in `state` for the revision
/// it was built for, so a frame builds nothing.
pub(crate) fn file_reading_for(
    state: &mut super::VerilogAWorkbenchState,
    bundle: &ProjectSourceBundle,
    path: &str,
    now: &str,
) -> Option<Arc<FileReading>> {
    let reading = state
        .reading
        .as_ref()
        .filter(|reading| reading.bundle().id() == bundle.id())?;
    let revision = bundle.revision().get();
    if let Some(held) = state
        .file_reading
        .as_ref()
        .filter(|held| held.is_of(reading, path, revision))
    {
        return Some(Arc::clone(held));
    }
    let built = Arc::new(FileReading::new(Arc::clone(reading), path, revision, now)?);
    state.file_reading = Some(Arc::clone(&built));
    Some(built)
}

#[cfg(test)]
mod tests {
    use super::TextShift;

    #[test]
    fn places_outside_an_edit_move_with_it_and_places_in_it_have_none() {
        let read = "module m;\nreal x;\nendmodule\n";
        let now = "module m;\nreal xyz, w;\nendmodule\n";
        let shift = TextShift::between(read, now);
        assert_eq!(shift.to_read(3), Some(3));
        let endmodule = now.find("endmodule").unwrap_or_default();
        assert_eq!(shift.to_read(endmodule), read.find("endmodule"));
        assert_eq!(shift.to_read(now.find(", w").unwrap_or_default()), None);
        assert_eq!(shift.line_to_read(0), Some(0));
        assert_eq!(shift.line_to_read(1), None);
        assert_eq!(shift.line_to_read(2), Some(2));
        assert_eq!(shift.line_to_now(2), Some(2));
    }

    #[test]
    fn added_lines_move_the_lines_after_them() {
        let read = "a\nb\nc\n";
        let now = "a\nnew\nnewer\nb\nc\n";
        let shift = TextShift::between(read, now);
        assert_eq!(shift.line_to_read(0), Some(0));
        assert_eq!(shift.line_to_read(3), Some(1));
        assert_eq!(shift.line_to_read(4), Some(2));
        assert_eq!(shift.line_to_now(1), Some(3));
    }

    /// A line a conditional leaves out is known as such; a name is known as
    /// what the source declares it, whatever word it is spelled as; a macro
    /// nothing defines is known as undefined. A line an edit rewrote is
    /// known as nothing until the next reading.
    #[test]
    fn a_line_is_known_by_what_the_compile_reads_in_it() {
        use super::{FileReading, ReadWord, VerilogAReading};
        use rspice_veriloga::source_reading::SymbolKind;
        let read = "`include \"disciplines.vams\"\nmodule m(p);\n  inout p;\n  electrical p;\n  real current;\n`ifdef NEVER\n  real lost;\n`endif\n  analog begin\n    current = `UNKNOWN;\n    I(p) <+ current;\n  end\nendmodule\n";
        let bundle = crate::state::ProjectSourceBundle::try_new(
            crate::state::ProjectSourceOwner::ProjectWide,
            "m.va",
            read,
            Vec::new(),
            Vec::new(),
        )
        .expect("a bundle");
        let reading =
            std::sync::Arc::new(VerilogAReading::read_now(&bundle).expect("the source reads"));
        let file = FileReading::new(std::sync::Arc::clone(&reading), "m.va", 1, read)
            .expect("the file is read");
        assert!(file.inactive_line(6));
        assert!(!file.inactive_line(4));
        let line = read.lines().nth(9).expect("the assignment");
        assert_eq!(
            file.line_words(9),
            [
                (
                    line.find("current").expect("the name")..line.find(" =").expect("the sign"),
                    ReadWord::Declared(SymbolKind::Variable)
                ),
                (
                    line.find('`').expect("the macro")..line.find(';').expect("the end"),
                    ReadWord::UndefinedMacro
                ),
            ]
        );
        let edited = read.replace("    current = `UNKNOWN;", "    current = 2 * `UNKNOWN;");
        let file = FileReading::new(reading, "m.va", 2, &edited).expect("the file is read");
        assert_eq!(file.line_words(9), []);
        assert!(
            file.line_words(10)
                .contains(&(12..19, ReadWord::Declared(SymbolKind::Variable))),
            "the next line is still known"
        );
    }

    #[test]
    fn an_unchanged_text_maps_every_place_to_itself() {
        let text = "a\nb\n";
        let shift = TextShift::between(text, text);
        assert_eq!(shift.to_read(text.len()), Some(text.len()));
        assert_eq!(shift.line_to_read(2), Some(2));
        assert_eq!(shift.line_to_now(1), Some(1));
    }
}
