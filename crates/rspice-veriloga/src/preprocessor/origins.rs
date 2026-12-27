//! Remember macro substitutions as edits, never as snapshots of a pass.
//! A diagnostic walks only the passes of the logical line containing it.
use std::{
    fmt::Write,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Definition {
    pub name: String,
    pub path: PathBuf,
    pub line: usize,
}

#[derive(Debug, PartialEq, Eq)]
struct Edit {
    input: Range<usize>,
    output: Range<usize>,
    definition: Option<Arc<Definition>>,
    arguments: Box<[(Range<usize>, usize)]>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Trace {
    passes: Vec<Vec<Edit>>,
    // Logical line start and original byte offset. They differ after CRLF.
    starts: Vec<(usize, usize)>,
    continuation: Vec<usize>,
    offsets: Vec<(usize, usize)>,
    retained: usize,
    truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Origin {
    trace: Arc<Trace>,
    expanded: usize,
    first_line: usize,
}

pub(crate) struct Location {
    pub range: Range<usize>,
    pub column: usize,
    pub line: usize,
    pub note: String,
}

impl Trace {
    pub(super) fn next_line(&mut self, logical: usize, original: usize) {
        self.starts.push((logical, original));
    }

    pub(super) fn begin(&mut self) {
        if !self.truncated {
            self.passes.push(Vec::new());
        }
    }

    /// Where a byte of the current pass's *input* was written. Only text
    /// copied from the call has a position in the original logical line.
    pub(super) fn copied_offset(&self, mut offset: usize) -> Option<usize> {
        if self.truncated {
            return None;
        }
        for pass in self.passes.iter().rev().skip(1) {
            let n = pass.partition_point(|edit| edit.output.start <= offset);
            let Some(edit) = n.checked_sub(1).map(|index| &pass[index]) else {
                continue;
            };
            if edit.output.contains(&offset) {
                let (range, original) = edit.arguments.iter().find(|(r, _)| r.contains(&offset))?;
                offset = original + (offset - range.start);
            } else {
                offset = edit.input.end + (offset - edit.output.end);
            }
        }
        Some(offset)
    }

    pub(super) fn edit(
        &mut self,
        input: Range<usize>,
        output: Range<usize>,
        invocation: Option<(&super::DefinedMacro, &str, &[&str])>,
    ) {
        // Bound retained history independently of the output size, including
        // adversarial expansions that rewrite the same text hundreds of times.
        if self.truncated {
            return;
        }
        self.retained += 1 + invocation.map_or(0, |(def, _, _)| def.substitutions.len());
        if self.retained > 65_536 {
            self.truncated = true;
            self.passes.clear();
            return;
        }
        let mut arguments = Vec::new();
        let mut definition = None;
        if let Some((def, line, args)) = invocation {
            definition = def.site.clone();
            let (mut copied, mut written) = (0, output.start);
            for sub in &def.substitutions {
                written += sub.span.start - copied;
                if let Some(index) = sub.argument {
                    // Defaults belong to the definition. Map them to the
                    // invocation and its definition note, as for body text.
                    let actual = args[index];
                    let start = super::column_in(line, actual);
                    if start < line.len() {
                        arguments.push((written..written + actual.len(), start));
                    }
                    written += actual.len();
                }
                copied = sub.span.end;
            }
        }
        self.passes.last_mut().unwrap().push(Edit {
            input,
            output,
            definition,
            arguments: arguments.into_boxed_slice(),
        });
    }

    /// Compose the sparse copied runs with CRLF normalization, keeping only
    /// the offsets that differ in this logical line. Drop the document once
    /// its non-ASCII column adjustments have been counted.
    pub(super) fn restore_comments(
        &mut self,
        written: &str,
        bom: usize,
        runs: &[super::reading::CopiedRun],
        base: usize,
        len: usize,
    ) {
        if self.retained == 0 || self.truncated {
            return;
        }
        let original_line = |pos: usize| {
            if pos == 0 {
                return 0;
            }
            let idx = runs.partition_point(|run| run.stripped < pos);
            let run = runs[idx - 1]; // each line begins just after a copied newline
            bom + run.original + (pos - run.stripped)
        };
        let first = original_line(base);
        let mut last = first;
        for i in 0..=self.starts.len() {
            let (logical, raw) = if i == 0 { (0, 0) } else { self.starts[i - 1] };
            let limit = self.starts.get(i).map_or(len, |&(next, _)| next - 1);
            let stripped = base + raw;
            let start = original_line(stripped) - first;
            if i > 0 {
                self.starts[i - 1].1 = start;
            }
            self.offsets.push((logical, start));
            let idx = runs.partition_point(|run| run.stripped + run.len <= stripped);
            for run in &runs[idx..] {
                let from = stripped.max(run.stripped);
                let to = (stripped + limit - logical).min(run.stripped + run.len);
                if from >= to {
                    break;
                }
                let original = bom + run.original + (from - run.stripped);
                self.offsets
                    .push((logical + (from - stripped), original - first));
                last = original + (to - from);
            }
        }
        self.index_columns(&written[first..last]);
    }

    fn index_columns(&mut self, text: &str) {
        if !text.is_ascii() {
            self.continuation = (0..text.len())
                .filter(|&i| !text.is_char_boundary(i))
                .collect();
        }
    }

    pub(super) fn attach(
        mut self,
        logical: &str,
        segments: &mut [super::PreprocessedSourceSegment],
    ) {
        if self.truncated || self.retained == 0 {
            return;
        }
        let Some(first) = segments.first() else {
            return;
        };
        let (first_line, base) = (first.source_line, first.expanded_start);
        if self.offsets.is_empty() {
            self.index_columns(logical);
            self.offsets.extend_from_slice(&self.starts);
        }
        let trace = Arc::new(self);
        for segment in segments {
            segment.origin = Some(Origin {
                trace: trace.clone(),
                expanded: segment.expanded_start - base,
                first_line,
            });
        }
    }
}

impl Origin {
    pub(crate) fn first_line(&self) -> usize {
        self.first_line
    }

    pub(crate) fn locate(&self, path: &Path, local: Range<usize>) -> Location {
        let mut range = self.expanded + local.start..self.expanded + local.end.max(local.start);
        let mut note = String::new();
        for pass in self.trace.passes.iter().rev() {
            let Some(index) = pass
                .partition_point(|edit| edit.output.start <= range.start)
                .checked_sub(1)
            else {
                if let Some(next) = pass.first() {
                    range.end = range.end.min(next.output.start);
                }
                continue;
            };
            let edit = &pass[index];
            if !edit.output.contains(&range.start) {
                if let Some(next) = pass.get(index + 1) {
                    range.end = range.end.min(next.output.start);
                }
                let shift = |p| edit.input.end + (p - edit.output.end);
                range = shift(range.start)..shift(range.end);
                continue;
            }
            if let Some(site) = &edit.definition {
                if site.path == path {
                    let _ = write!(
                        note,
                        " (inside `{}, defined on line {})",
                        site.name, site.line
                    );
                } else {
                    let _ = write!(
                        note,
                        " (inside `{}, defined at {}:{})",
                        site.name,
                        crate::source::display_path(&site.path),
                        site.line
                    );
                }
            }
            if let Some((out, start)) = edit
                .arguments
                .iter()
                .find(|(out, _)| out.contains(&range.start))
            {
                range =
                    start + (range.start - out.start)..start + (range.end.min(out.end) - out.start);
            } else {
                range = edit.input.clone();
            }
        }
        let line_at = |p| self.trace.starts.partition_point(|&(start, _)| start <= p);
        let line = line_at(range.start);
        let offsets = |line: usize| {
            if line == 0 {
                (0, 0)
            } else {
                self.trace.starts[line - 1]
            }
        };
        let (_, start) = offsets(line);
        let shifted = |p: usize, end: bool| {
            let idx = self
                .trace
                .offsets
                .partition_point(|&(at, _)| at < p || (!end && at == p));
            if idx == 0 {
                return p;
            }
            let (at, pos) = self.trace.offsets[idx - 1];
            pos + (p - at)
        };
        let from = shifted(range.start, false);
        let to = shifted(range.end, range.end > range.start).max(from);
        let extra = |p| self.trace.continuation.partition_point(|&i| i < p);
        Location {
            column: from - start + 1 - (extra(from) - extra(start)),
            range: from..to,
            line: self.first_line + line,
            note,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CompileDiagnosticSpan;
    use crate::prepared_diagnostics::PreparedSourceMap;
    use crate::preprocessor::{PreprocessedSource, Preprocessor};
    use crate::virtual_source::{VirtualBundleProvider, VirtualSourceBundle};

    fn verify(unit: &PreprocessedSource, root: &str, token: &str, written: &str, notes: &[&str]) {
        let at = unit.source.find(token).unwrap();
        let span = CompileDiagnosticSpan {
            source_id: 0,
            byte_start: at as u32,
            byte_end: (at + token.len()) as u32,
            start: None,
            end: None,
        };
        let get =
            |path: &Path| matches!(path.to_str(), Some("input.va" | "<input>")).then_some(root);
        let direct = unit.map_span(&span, get).unwrap();
        let prepared = PreparedSourceMap::new(unit, get);
        let mapped = prepared.map_span(&unit.source, &span).unwrap();
        let start = root.rfind(written).unwrap();
        assert_eq!(mapped.range, start..start + written.len());
        assert_eq!(direct.byte_start..direct.byte_end, mapped.range);
        assert_eq!(direct.line, root[..start].matches('\n').count() + 1);
        assert_eq!(
            direct.column,
            root[..start].rsplit('\n').next().unwrap().chars().count() + 1
        );
        assert_eq!((direct.line, direct.column), (mapped.line, mapped.column));
        let direct_note =
            crate::source_diagnostics::macro_note(&direct, std::iter::empty()).unwrap();
        assert_eq!(mapped.note.as_deref(), Some(direct_note.as_str()));
        for note in notes {
            assert!(direct_note.contains(note), "{direct_note}");
        }
    }

    #[test]
    fn two_calls_select_the_actual_argument_and_active_definition() {
        let root = "`define ID(x) x\n`define PASS(x) `ID(x)\n/*π*/ `PASS(a) + between + `PASS( bad )\n`undef ID\n`define ID(x) 0\n";
        let unit = Preprocessor::new().preprocess_source_mapped(root).unwrap();
        verify(
            &unit,
            root,
            "bad",
            "bad",
            &["`ID, defined on line 1", "`PASS, defined on line 2"],
        );
        verify(&unit, root, "between", "between", &[]);
    }

    #[test]
    fn included_definitions_survive_rescans_and_multiline_arguments() {
        let root = "`include \"outer.vh\"\r\n`PASS(1) + `PASS(\r\n    unknown) + `BODY\r\n";
        let bundle = VirtualSourceBundle::from_sources(
            "input.va",
            [
                ("input.va", root),
                (
                    "outer.vh",
                    "`include \"inner.vh\"\n`define PASS(x) `ID(x)\n`define BODY `BAD\n",
                ),
                (
                    "inner.vh",
                    "`define ID(x) ((x))\n`define BAD non_existent\n",
                ),
            ],
        )
        .unwrap();
        let provider = VirtualBundleProvider::new(&bundle, Default::default());
        let unit = Preprocessor::new()
            .preprocess_provider_root_mapped(&provider, Path::new("input.va"))
            .unwrap();
        verify(
            &unit,
            root,
            "unknown",
            "unknown",
            &["`ID, defined at inner.vh:1", "`PASS, defined at outer.vh:2"],
        );
        verify(
            &unit,
            root,
            "non_existent",
            "`BODY",
            &[
                "`BAD, defined at inner.vh:2",
                "`BODY, defined at outer.vh:3",
            ],
        );
    }
}
