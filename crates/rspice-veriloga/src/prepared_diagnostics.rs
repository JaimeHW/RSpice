//! Compact original-source coordinates retained after preparation.
//!
//! Original documents can be released once their line ranges and expansion
//! status are indexed. Exact lines use the retained expanded input to count
//! Unicode columns; changed lines keep the columns of their unchanged text
//! and select the original macro invocation for the rest.

use crate::preprocessor::PreprocessedSource;
use crate::source_diagnostics::LineAlignment;
use crate::{CompileDiagnosticSpan, CompileError, SourceCompileDiagnostic};
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

#[derive(Debug, Default)]
pub(crate) struct PreparedSourceMap {
    paths: Vec<PathBuf>,
    segments: Vec<SourceSegment>,
    locations: crate::preprocessor::Locations,
}

#[derive(Debug)]
struct SourceSegment {
    expanded: Range<usize>,
    original: Range<usize>,
    path: usize,
    line: usize,
    content_bytes: usize,
    exact: bool,
    /// How a changed line lines up with its original; `None` when exact.
    alignment: Option<LineAlignment>,
    /// What a finding inside the line's expansion adds: the macro and where
    /// it is defined.
    macro_note: Option<String>,
    origin: Option<crate::preprocessor::Origin>,
}

impl crate::runtime_report::SiteLines for PreparedSourceMap {
    fn site_line(&self, span: crate::source::Span) -> Option<(Option<&Path>, usize)> {
        if span.source.raw() != 0 {
            return None;
        }
        let (path, line) = self.locate(usize::try_from(span.start).ok()?)?;
        Some((Some(path), line))
    }
}

impl PreparedSourceMap {
    /// A replay artifact retains expanded text, not the original include map.
    pub(crate) fn from_preprocessed(path: &str, source: &str) -> Self {
        let mut offset = 0;
        let segments = source
            .split_inclusive('\n')
            .enumerate()
            .map(|(line, text)| {
                let range = offset..offset + text.len();
                offset = range.end;
                SourceSegment {
                    expanded: range.clone(),
                    original: range,
                    path: 0,
                    line: line + 1,
                    content_bytes: text.trim_end_matches(['\r', '\n']).len(),
                    exact: true,
                    alignment: None,
                    macro_note: None,
                    origin: None,
                }
            })
            .collect();
        Self {
            paths: vec![format!("{path} (preprocessed)").into()],
            segments,
            locations: Default::default(),
        }
    }

    /// The original document and line an offset in the expanded text came
    /// from. A macro-expanded line reports the line of the invocation.
    pub(crate) fn locate(&self, offset: usize) -> Option<(&Path, usize)> {
        let (path, line) = self.physical_location(offset)?;
        Some(self.locations.locate(offset, path, line))
    }

    /// Project navigation stays on the actual source even after a `line directive.
    pub(crate) fn physical_location(&self, offset: usize) -> Option<(&Path, usize)> {
        let index = self
            .segments
            .partition_point(|segment| segment.expanded.start <= offset)
            .checked_sub(1)?;
        let segment = &self.segments[index];
        (segment.expanded.contains(&offset) || segment.expanded.end == offset)
            .then(|| (self.paths[segment.path].as_path(), segment.line))
    }

    pub(crate) fn warnings(
        &self,
        source: &str,
        warnings: &[crate::semantic::SemanticWarning],
    ) -> Vec<SourceCompileDiagnostic> {
        self.map_diagnostics(
            source,
            crate::runtime_report::semantic_warning_diagnostics(source, warnings, self),
        )
    }

    pub(crate) fn new<'a>(
        preprocessed: &PreprocessedSource,
        source_for_path: impl Fn(&Path) -> Option<&'a str>,
    ) -> Self {
        let mut result = Self {
            locations: preprocessed.locations.clone(),
            ..Self::default()
        };
        let mut files = Vec::<(String, &'a str)>::new();
        for segment in &preprocessed.segments {
            let shown = crate::source::display_path(&segment.logical_path);
            if !files.iter().any(|(file, _)| *file == shown)
                && let Some(source) = source_for_path(&segment.logical_path)
            {
                files.push((shown, source));
            }
        }
        // Index each document once, avoiding a scan from its beginning for
        // every expanded line. These borrowed documents are not retained.
        let mut documents = HashMap::new();
        for segment in &preprocessed.segments {
            let Some((path, source, lines)) = documents
                .entry(segment.logical_path.as_path())
                .or_insert_with(|| {
                    let source = source_for_path(&segment.logical_path)?;
                    let lines: Vec<_> = source
                        .split_inclusive('\n')
                        .scan(0, |start, line| {
                            let range = *start..*start + line.len();
                            *start = range.end;
                            Some(range)
                        })
                        .collect();
                    let path = result.paths.len();
                    result.paths.push(segment.logical_path.clone());
                    Some((path, source, lines))
                })
                .as_ref()
            else {
                continue;
            };
            let Some(original) = segment
                .origin
                .as_ref()
                .map_or(segment.source_line, |origin| origin.first_line())
                .checked_sub(1)
                .and_then(|line| lines.get(line))
            else {
                continue;
            };
            let expanded = segment.expanded_start..segment.expanded_end;
            let original_content = source[original.clone()].trim_end_matches(['\r', '\n']);
            let expanded_content =
                preprocessed.source[expanded.clone()].trim_end_matches(['\r', '\n']);
            let exact = expanded_content == original_content;
            let alignment = (!exact && segment.origin.is_none())
                .then(|| LineAlignment::new(expanded_content, original_content));
            let macro_note = alignment.as_ref().and_then(|alignment| {
                crate::source_diagnostics::macro_note_at(
                    &source[original.start + alignment.prefix()..],
                    &crate::source::display_path(&segment.logical_path),
                    source,
                    segment.source_line,
                    files.iter().cloned(),
                )
            });
            result.segments.push(SourceSegment {
                expanded,
                original: original.clone(),
                path: *path,
                line: segment.source_line,
                content_bytes: original_content.len(),
                exact,
                alignment,
                macro_note,
                origin: segment.origin.clone(),
            });
        }
        result
    }

    pub(crate) fn diagnostics(
        &self,
        source: &str,
        error: &CompileError,
    ) -> Vec<SourceCompileDiagnostic> {
        let mut diagnostics =
            self.map_diagnostics(source, crate::compile_diagnostics(source, error));
        crate::source_diagnostics::name_first_declaration(error, &mut diagnostics, |offset| {
            self.locate_byte(source, offset as usize)
        });
        diagnostics
    }

    fn map_diagnostics(
        &self,
        source: &str,
        diagnostics: Vec<crate::CompileDiagnostic>,
    ) -> Vec<SourceCompileDiagnostic> {
        diagnostics
            .into_iter()
            .map(|diagnostic| {
                let mapped = diagnostic
                    .span
                    .as_ref()
                    .and_then(|span| self.map_span(source, span));
                SourceCompileDiagnostic {
                    severity: diagnostic.severity,
                    phase: diagnostic.phase,
                    code: diagnostic.code,
                    message: diagnostic.message
                        + mapped
                            .as_ref()
                            .and_then(|span| span.note.as_deref())
                            .unwrap_or_default(),
                    path: mapped
                        .as_ref()
                        .map(|span| crate::source::display_path(span.path)),
                    byte_start: mapped.as_ref().map(|span| span.range.start),
                    byte_end: mapped.as_ref().map(|span| span.range.end),
                    line: mapped.as_ref().map(|span| span.line),
                    column: mapped.as_ref().map(|span| span.column),
                }
            })
            .collect()
    }

    /// The original document, line and column of one byte of the expanded
    /// text, as a diagnostic starting at that byte would report them.
    pub(crate) fn locate_byte(
        &self,
        source: &str,
        offset: usize,
    ) -> Option<(String, usize, usize)> {
        let offset = u32::try_from(offset).ok()?;
        let span = CompileDiagnosticSpan {
            source_id: 0,
            byte_start: offset,
            byte_end: offset,
            start: None,
            end: None,
        };
        self.map_span(source, &span).map(|found| {
            (
                crate::source::display_path(found.path),
                found.line,
                found.column,
            )
        })
    }

    /// The original document, byte range, line and column of a span of the
    /// expanded text.
    pub(crate) fn map_span(
        &self,
        source: &str,
        span: &CompileDiagnosticSpan,
    ) -> Option<SourceCoordinates<'_>> {
        if span.source_id != 0 {
            return None;
        }
        let offset = usize::try_from(span.byte_start).ok()?;
        let index = self
            .segments
            .partition_point(|segment| segment.expanded.end <= offset);
        let segment = self
            .segments
            .get(index)
            .filter(|segment| segment.expanded.contains(&offset))
            .or_else(|| {
                self.segments.last().filter(|segment| {
                    offset == source.len() && segment.expanded.end == source.len()
                })
            })?;
        let local_start = offset.saturating_sub(segment.expanded.start);
        let local_end = usize::try_from(span.byte_end)
            .ok()?
            .saturating_sub(segment.expanded.start);
        if let Some(origin) = &segment.origin {
            let path = &self.paths[segment.path];
            let mapped = origin.locate(path, local_start..local_end.min(segment.expanded.len()));
            return Some(SourceCoordinates {
                path,
                range: segment.original.start + mapped.range.start
                    ..segment.original.start + mapped.range.end,
                line: mapped.line,
                column: mapped.column,
                note: Some(mapped.note),
            });
        }
        let start = local_start.min(segment.original.len());
        let end = local_end.min(segment.original.len()).max(start);
        let expanded_line = &source[segment.expanded.clone()];
        // Original and expanded line endings may differ. Beyond their shared
        // content, every original byte is an ASCII CR or LF boundary.
        let boundary =
            |offset| offset >= segment.content_bytes || expanded_line.is_char_boundary(offset);
        let mut note = None;
        let (range, column) = if segment.exact && boundary(start) && boundary(end) {
            (
                segment.original.start + start..segment.original.start + end,
                expanded_line[..start.min(segment.content_bytes)]
                    .chars()
                    .count()
                    + start.saturating_sub(segment.content_bytes)
                    + 1,
            )
        } else if let Some(alignment) = &segment.alignment {
            let content = expanded_line.trim_end_matches(['\r', '\n']);
            let (range, column) = alignment.map(content, local_start, local_end);
            let clamp = |offset: usize| segment.original.start + offset.min(segment.original.len());
            if range.start == alignment.prefix() {
                note = segment.macro_note.clone();
            }
            (clamp(range.start)..clamp(range.end), column)
        } else {
            (segment.original.clone(), 1)
        };
        Some(SourceCoordinates {
            path: &self.paths[segment.path],
            range,
            line: segment.line,
            column,
            note,
        })
    }
}

pub(crate) struct SourceCoordinates<'a> {
    pub(crate) path: &'a Path,
    pub(crate) range: Range<usize>,
    pub(crate) line: usize,
    pub(crate) column: usize,
    /// What a finding inside a macro's expansion adds to its message.
    pub(crate) note: Option<String>,
}
