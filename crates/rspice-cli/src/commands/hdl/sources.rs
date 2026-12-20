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
    let mut read = |path: &Path| {
        let root = provider.load_root(path).map_err(|error| {
            crate::commands::compile_va::compile_error(
                ProviderCompileError::Source(error),
                path,
                None,
            )
        })?;
        used.admit(path, root.source, &limits)
    };
    let mut sources = Vec::new();
    for input in files {
        match input {
            Input::Source(path) => sources.push((path.clone(), read(path)?)),
            Input::List(list) => {
                let contents = read(list)?;
                let root = list.parent().unwrap_or(Path::new(""));
                let before = sources.len();
                for (index, line) in contents.lines().enumerate() {
                    let path = line.trim();
                    if path.is_empty() || path.starts_with('#') || path.starts_with("//") {
                        continue;
                    }
                    if path.starts_with(['-', '+']) {
                        return Err(CliError::HdlInput {
                            message: format!(
                                "{}:{}: expected a source path. Put options and plusargs on the command line",
                                list.display(),
                                index + 1
                            ),
                        });
                    }
                    let path = path
                        .strip_prefix('"')
                        .and_then(|p| p.strip_suffix('"'))
                        .unwrap_or(path);
                    let file = root.join(path);
                    let text = read(&file)?;
                    sources.push((file, text));
                }
                if sources.len() == before {
                    return Err(CliError::HdlInput {
                        message: format!("{} contains no sources", list.display()),
                    });
                }
            }
        }
    }
    Ok(sources)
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
