//! Assemble a single ordered compilation unit. A file list is data. It
//! cannot inject command options or replace the caller's macro definitions.

use crate::cli::{CliError, hdl::Input};
use rspice_veriloga::{ProviderCompileError, preprocessor::SourceProvider};
use std::path::{Path, PathBuf};

pub(super) type Sources = Vec<(PathBuf, String)>;

/// Top-level directives live in one ordered compilation unit. Its implicit
/// roots are the declared source directories, in order. In isolated mode a
/// bare file still declares the working directory as its own parent.
pub(super) fn include_roots(sources: &Sources, isolated: bool) -> Vec<PathBuf> {
    let cwd = Path::new(".");
    let mut seen = std::collections::HashSet::new();
    sources
        .iter()
        .filter_map(|(path, _)| path.parent())
        .map(|p| if p.as_os_str().is_empty() { cwd } else { p })
        .chain((!isolated).then_some(cwd))
        .filter(|path| seen.insert(*path))
        .map(Path::to_owned)
        .collect()
}

pub(super) fn load(
    files: &[Input],
    provider: &dyn SourceProvider,
    limits: rspice_core::ResourceLimits,
) -> Result<Sources, CliError> {
    let mut used = Budget::default();
    let mut files = files.iter().cloned();
    let mut sources = Vec::new();
    // Only active lists are cycles. Visiting one again later must replay every
    // root, including a header that also occurred as an include.
    let mut lists = Vec::<List>::new();
    loop {
        let entry = match lists.last_mut() {
            Some(list) => match list.next()? {
                Some(entry) => entry,
                None if sources.len() == list.before => {
                    return Err(list.error("file list contains no sources"));
                }
                None => {
                    lists.pop();
                    continue;
                }
            },
            None => match files.next() {
                Some(entry) => entry,
                None => break,
            },
        };
        let path = match &entry {
            Input::Source(path) | Input::List(path) => path,
        };
        if matches!(entry, Input::List(_)) && lists.len() > limits.max_include_depth {
            return Err(CliError::ResourceLimit {
                path: path.clone(),
                source: rspice_core::ResourceLimitError {
                    resource: rspice_core::ResourceKind::IncludeDepth,
                    requested: lists.len(),
                    limit: limits.max_include_depth,
                },
            });
        }
        let root = provider.load_root(path).map_err(|error| {
            crate::commands::compile_va::compile_error(
                ProviderCompileError::Source(error),
                path,
                None,
            )
        })?;
        let text = used.admit(path, root.source, &limits)?;
        match entry {
            Input::Source(path) => sources.push((path, text)),
            Input::List(path) => {
                if let Some(active) = lists.iter().find(|l| l.id == root.logical_path) {
                    return Err(lists.last().unwrap().error(format!(
                        "file list cycle through '{}' (already reading '{}')",
                        path.display(),
                        active.path.display()
                    )));
                }
                lists.push(List {
                    path,
                    id: root.logical_path,
                    text,
                    offset: 0,
                    line: 0,
                    before: sources.len(),
                });
            }
        }
    }
    Ok(sources)
}

// An explicit stack avoids recursive calls even with unlimited include depth.
// Parse a single line at a time so long directory prefixes are not copied
// into an entire list's worth of paths before checking the next input.
struct List {
    path: PathBuf,
    id: PathBuf,
    text: String,
    offset: usize,
    line: usize,
    before: usize,
}

impl List {
    fn error(&self, detail: impl std::fmt::Display) -> CliError {
        CliError::HdlInput {
            message: format!("{}:{}: {detail}", self.path.display(), self.line.max(1)),
        }
    }

    fn next(&mut self) -> Result<Option<Input>, CliError> {
        while self.offset < self.text.len() {
            let rest = &self.text[self.offset..];
            let raw = rest.split_once('\n').map_or(rest, |(line, _)| line);
            self.offset += raw.len() + 1;
            self.line += 1;
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
                continue;
            }
            let first = line.split_whitespace().next().unwrap();
            let (nested, name) = if matches!(first, "-f" | "--file-list") {
                (true, line[first.len()..].trim_start())
            } else if let Some(name) = line.strip_prefix("--file-list=") {
                (true, name.trim_start())
            } else {
                (false, line)
            };
            if name.starts_with(['-', '+']) {
                return Err(self.error(format!(
                    "unsupported file list option '{}'. Only -f LIST or --file-list LIST can be nested. Put options and plusargs on the command line",
                    name.split_whitespace().next().unwrap()
                )));
            }
            let name = if let Some(quoted) = name.strip_prefix('"') {
                let Some((path, tail)) = quoted.split_once('"') else {
                    return Err(self.error("unterminated quoted path"));
                };
                let tail = tail.trim_start();
                if !(tail.is_empty() || tail.starts_with('#') || tail.starts_with("//")) {
                    return Err(self.error("expected one path per line after the closing quote"));
                }
                path
            } else if name.contains('"') {
                return Err(self.error("quote the entire path"));
            } else {
                name
            };
            if name.is_empty() {
                return Err(self.error(if nested {
                    "expected a path after -f or --file-list"
                } else {
                    "empty source path"
                }));
            }
            let file = self.path.parent().unwrap_or(Path::new("")).join(name);
            return Ok(Some(if nested {
                Input::List(file)
            } else {
                Input::Source(file)
            }));
        }
        Ok(None)
    }
}

#[derive(Default)]
struct Budget {
    bytes: usize,
    lines: usize,
}

impl Budget {
    // The provider checks every individual root during reads and charges
    // all roots and included headers to one source budget. Also cap the
    // assembled input, counting every list and repeated source occurrence.
    fn admit(
        &mut self,
        path: &Path,
        mut text: String,
        limits: &rspice_core::ResourceLimits,
    ) -> Result<String, CliError> {
        self.bytes = self.bytes.saturating_add(text.len());
        self.lines = self.lines.saturating_add(text.lines().count());
        for (resource, requested, limit) in [
            (
                rspice_core::ResourceKind::NetlistBytes,
                self.bytes,
                limits.max_netlist_bytes,
            ),
            (
                rspice_core::ResourceKind::NetlistLines,
                self.lines,
                limits.max_netlist_lines,
            ),
        ] {
            if requested > limit {
                return Err(CliError::ResourceLimit {
                    path: path.into(),
                    source: rspice_core::ResourceLimitError {
                        resource,
                        requested,
                        limit,
                    },
                });
            }
        }
        if text.starts_with('\u{FEFF}') {
            text.drain(..3);
        }
        Ok(text)
    }
}
