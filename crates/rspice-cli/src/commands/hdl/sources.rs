//! Assemble a single ordered compilation unit. A file list is data. It
//! cannot inject command options or replace the caller's macro definitions.

use crate::cli::{CliError, hdl::Input};
use crate::commands::publish::destinations;
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
};

pub(super) type Sources = Vec<(PathBuf, String)>;

pub(super) fn load(
    files: &[Input],
    limits: rspice_core::ResourceLimits,
) -> Result<Sources, CliError> {
    let mut used = Budget::default();
    let mut read = |path: &Path| read(path, &mut used, &limits);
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

fn read(
    path: &Path,
    used: &mut Budget,
    limits: &rspice_core::ResourceLimits,
) -> Result<String, CliError> {
    let limit = limits.max_netlist_bytes;
    destinations::protect(path)?;
    let error = |source: io::Error| {
        if source.kind() == io::ErrorKind::NotFound {
            CliError::InputNotFound {
                path: path.into(),
                source,
            }
        } else {
            CliError::InputReadError {
                path: path.into(),
                source,
            }
        }
    };
    let file = std::fs::File::open(path).map_err(error)?;
    destinations::protect(&path.canonicalize().map_err(error)?)?;
    let mut raw = Vec::new();
    let length = file
        .take((limit - used.bytes).saturating_add(1) as u64)
        .read_to_end(&mut raw)
        .map_err(error)?;
    used.bytes = used.bytes.saturating_add(length);
    used.lines = used
        .lines
        .saturating_add(raw.split_inclusive(|c| *c == b'\n').count());
    for (resource, requested, limit) in [
        (rspice_core::ResourceKind::NetlistBytes, used.bytes, limit),
        (
            rspice_core::ResourceKind::NetlistLines,
            used.lines,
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
    let mut text = String::from_utf8(raw)
        .map_err(|cause| error(io::Error::new(io::ErrorKind::InvalidData, cause)))?;
    if text.starts_with('\u{FEFF}') {
        text.drain(..3);
    }
    Ok(text)
}
