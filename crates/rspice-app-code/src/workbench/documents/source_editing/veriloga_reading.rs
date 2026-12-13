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
use rspice_vocabulary::diagnostics::SourceDiagnostic;

use super::{FoundIn, IncludedFinding};
use crate::state::ProjectSourceBundle;
use crate::state::code_diagnostics::SourceDiagnosticCollection;
use crate::workbench::{MessageCatalog, MessageId};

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

    /// Where the parser read byte `read` of the text read, in the reading's
    /// expanded text: past the last name written before it on its line, or
    /// else at the start of its line.
    fn expanded_at(&self, read: usize) -> Option<u32> {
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
    /// first, one per name. A place written since the reading sees what was
    /// visible where the writing began, so what is typed is offered the
    /// names around it before the next reading.
    pub fn visible_at(&self, offset: usize) -> Vec<&Declaration> {
        let read = self.shift.to_read(offset).unwrap_or(self.shift.same_start);
        self.expanded_at(read)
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

impl FileReading {
    /// Each include of this file the text now still holds, marked with the
    /// worst finding of the files it reaches: the file it names and every
    /// file that one includes in turn.
    fn included_marks(
        &self,
        findings: &SourceDiagnosticCollection,
        messages: MessageCatalog,
    ) -> Vec<IncludedFinding> {
        let reading = self.reading();
        let Some(read) = reading.files.get(self.file as usize) else {
            return Vec::new();
        };
        let mut marks = Vec::new();
        for include in &read.includes {
            let (Some(first), Some(line)) = (
                include.file,
                self.now_line((include.line as usize).saturating_sub(1)),
            ) else {
                continue;
            };
            let mut worst: Option<(&SourceDiagnostic, &str)> = None;
            for reached in files_reached(reading, first) {
                let Some(file) = reading
                    .files
                    .get(reached as usize)
                    .filter(|file| !file.built_in)
                else {
                    continue;
                };
                for finding in findings.view(Some(&file.path)).located() {
                    // A finding that names no file is the shown file's own.
                    if finding.source_path.is_some()
                        && worst.is_none_or(|(held, _)| finding.severity > held.severity)
                    {
                        worst = Some((finding, &file.path));
                    }
                }
            }
            if let Some((finding, path)) = worst {
                let found = FoundIn {
                    file: path.into(),
                    line: finding.line.unwrap_or(1),
                    column: finding.column.unwrap_or(1),
                    message: Arc::clone(&finding.message),
                };
                marks.push(IncludedFinding {
                    line,
                    severity: finding.severity,
                    code: Arc::clone(&finding.canonical.code),
                    message: messages
                        .format(
                            MessageId::SourceIncludedFinding,
                            &[
                                ("file", &found.file),
                                ("line", &found.line.to_string()),
                                ("message", &found.message),
                            ],
                        )
                        .into(),
                    found,
                });
            }
        }
        marks
    }
}

/// File `first` of `reading` and every file it includes, through their own
/// includes, each once, in the order they are read.
fn files_reached(reading: &SourceReading, first: u32) -> Vec<u32> {
    let mut reached = vec![first];
    let mut next = 0;
    while let Some(&file) = reached.get(next) {
        next += 1;
        for include in reading
            .files
            .get(file as usize)
            .into_iter()
            .flat_map(|file| &file.includes)
        {
            if let Some(included) = include.file
                && !reached.contains(&included)
            {
                reached.push(included);
            }
        }
    }
    reached
}

/// What the editor of one file shows of the findings of the source's other
/// files, as built for one reading of it and one set of findings.
#[derive(Debug, Clone)]
pub(crate) struct ElsewhereFindings {
    /// The file reading they were built from, held so that no other reading
    /// can take its place unseen.
    file: Option<Arc<FileReading>>,
    /// The findings and their count, and the file shown.
    built_for: (usize, usize, String),
    /// The worst finding each include reaches, on the include's line.
    included: Arc<[IncludedFinding]>,
    /// Another file of the source has a finding that names a line.
    crosses_files: bool,
}

/// The marks the file `path` puts on its includes for `findings`, and
/// whether a step through its findings goes on to other files: kept in
/// `state` for the reading and the findings they were built from, so a
/// frame builds nothing.
pub(crate) fn elsewhere_findings_for(
    state: &mut super::VerilogAWorkbenchState,
    file: Option<&Arc<FileReading>>,
    path: &str,
    findings: &SourceDiagnosticCollection,
    messages: MessageCatalog,
) -> (Arc<[IncludedFinding]>, bool) {
    let built_for = (
        std::ptr::from_ref(findings).addr(),
        findings.len(),
        path.to_owned(),
    );
    if let Some(held) = state.elsewhere.as_ref().filter(|held| {
        held.built_for == built_for
            && match (&held.file, file) {
                (Some(held), Some(file)) => Arc::ptr_eq(held, file),
                (None, None) => true,
                _ => false,
            }
    }) {
        return (Arc::clone(&held.included), held.crosses_files);
    }
    let included: Arc<[IncludedFinding]> = file
        .map(|file| file.included_marks(findings, messages))
        .unwrap_or_default()
        .into();
    let crosses_files = findings.iter().any(|finding| {
        finding.line.is_some()
            && finding
                .source_path
                .as_deref()
                .is_some_and(|other| !crate::state::project_source_paths_equal(other, path))
    });
    state.elsewhere = Some(ElsewhereFindings {
        file: file.cloned(),
        built_for,
        included: Arc::clone(&included),
        crosses_files,
    });
    (included, crosses_files)
}

/// Step on from the findings of `from` to the next file of `bundle` with
/// findings, or the previous one, in the order the source is read, round to
/// `from` itself: show that file with its caret on its first finding, or
/// its last, and say which finding it is.
pub(crate) fn step_to_problem_in_next_file(
    context: &egui::Context,
    workspace: &crate::state::ProjectWorkspace,
    code: &mut super::SourceEditingState,
    bundle: &ProjectSourceBundle,
    from: &str,
    findings: &SourceDiagnosticCollection,
    step: super::ProblemStep,
    messages: MessageCatalog,
) -> Option<String> {
    let mut order = Vec::<String>::new();
    let mut add = |path: &str| {
        if !order
            .iter()
            .any(|known| crate::state::project_source_paths_equal(known, path))
        {
            order.push(path.to_owned());
        }
    };
    if let Some(reading) = code
        .veriloga
        .reading
        .as_ref()
        .filter(|reading| reading.bundle().id() == bundle.id())
    {
        for file in reading.reading().files.iter().filter(|file| !file.built_in) {
            add(&file.path);
        }
    }
    add(bundle.root().logical_path());
    for file in bundle.files() {
        add(file.logical_path());
    }
    let count = order.len();
    let at = order
        .iter()
        .position(|path| crate::state::project_source_paths_equal(path, from))
        .unwrap_or(count - 1);
    let (path, located) = (1..=count).find_map(|turn| {
        let index = match step {
            super::ProblemStep::Previous => (at + count - turn % count) % count,
            _ => (at + turn) % count,
        };
        let located = findings.view(Some(&order[index])).located();
        located
            .iter()
            .any(|finding| finding.source_path.is_some())
            .then(|| (order[index].clone(), located))
    })?;
    let index = match step {
        super::ProblemStep::Previous => located.len() - 1,
        _ => 0,
    };
    let finding = located[index];
    let line = finding.line.unwrap_or(1);
    super::select_source_document(workspace, code, &path);
    super::reveal_source_location(
        context,
        super::source_editor_id(bundle.id(), &path),
        line,
        finding.column.unwrap_or(1),
    );
    Some(super::editor::problem_step_in_file_announcement(
        messages,
        finding.severity,
        index,
        located.len(),
        &path,
        line,
        &finding.message,
    ))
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
    use super::{Arc, FileReading, MessageCatalog, TextShift, VerilogAReading};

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

    /// An include whose file, or a file that one includes, has findings is
    /// marked with the worst of them on its own line, and says where it is.
    #[test]
    fn an_include_is_marked_with_the_worst_finding_of_the_files_it_reaches() {
        use crate::state::code_diagnostics::SourceDiagnosticCollection;
        use crate::state::{
            ProjectSourceBundle, ProjectSourceDependency, ProjectSourceFile, ProjectSourceOwner,
        };
        use rspice_vocabulary::diagnostics::{DiagnosticSeverity, SourceDiagnostic};

        let root = "`include \"a.vams\"\nmodule m;\nendmodule\n";
        let files = vec![
            ProjectSourceFile::try_new("a.vams", "`include \"b.vams\"\n").expect("a file"),
            ProjectSourceFile::try_new("b.vams", "\n`define B 1\n").expect("a file"),
        ];
        let dependencies = vec![
            ProjectSourceDependency::try_new("m.va", "a.vams").expect("an edge"),
            ProjectSourceDependency::try_new("a.vams", "b.vams").expect("an edge"),
        ];
        let bundle = ProjectSourceBundle::try_new(
            ProjectSourceOwner::ProjectWide,
            "m.va",
            root,
            files,
            dependencies,
        )
        .expect("a bundle");
        let reading = Arc::new(VerilogAReading::read_now(&bundle).expect("the source reads"));
        let shown = Arc::new(FileReading::new(reading, "m.va", 1, root).expect("the root is read"));
        let finding = |severity, path: &str, message: &str| {
            SourceDiagnostic::current(
                "rspice.test",
                "VA-TEST",
                severity,
                message,
                "",
                Some(path.to_owned()),
                None,
                None,
                Some(2),
                Some(1),
            )
        };
        let findings = SourceDiagnosticCollection::try_new(vec![
            finding(DiagnosticSeverity::Warning, "a.vams", "A warning."),
            finding(DiagnosticSeverity::Error, "b.vams", "An error."),
        ])
        .expect("a collection");
        let messages = MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates);
        let marks = shown.included_marks(&findings, messages);
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].line, 0);
        assert_eq!(marks[0].severity, DiagnosticSeverity::Error);
        assert_eq!(&*marks[0].message, "In b.vams, line 2: An error.");

        let mut state =
            crate::workbench::documents::source_editing::VerilogAWorkbenchState::default();
        let (included, crosses) =
            super::elsewhere_findings_for(&mut state, Some(&shown), "m.va", &findings, messages);
        assert_eq!(&*included, &marks[..]);
        assert!(crosses, "the other files' findings are a step away");
    }

    /// What is typed since the reading is offered the names visible where
    /// the typing began.
    #[test]
    fn a_place_typed_since_the_reading_sees_the_names_around_it() {
        let read = "module m;\n  real kept;\n  analog begin\n    kept = 1;\n  end\nendmodule\n";
        let bundle = crate::state::ProjectSourceBundle::try_new(
            crate::state::ProjectSourceOwner::ProjectWide,
            "m.va",
            read,
            Vec::new(),
            Vec::new(),
        )
        .expect("a bundle");
        let reading = Arc::new(VerilogAReading::read_now(&bundle).expect("the source reads"));
        let now = read.replace("    kept = 1;\n", "    kept = 1;\n    ke\n");
        let file = FileReading::new(reading, "m.va", 2, &now).expect("the file is read");
        let typed = now.find("ke\n").expect("the typing") + 2;
        assert!(
            file.visible_at(typed)
                .iter()
                .any(|declaration| declaration.name == "kept")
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
