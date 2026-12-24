//! What a source navigator shows for the file in front of the reader: its
//! outline and its includes, both from the editor's reading of the source
//! ([`VerilogAReading`]), which the compile's own preprocessor and parser
//! make. A file a macro use declares into, a fragment an include reads into
//! its module, and a module whose header a conditional chooses are outlined
//! as the compile reads them, and the includes are the ones the compile
//! takes, in its order.
//!
//! The navigation is derived once for each reading and revision: a
//! navigator paints every frame, and reads nothing then.

use std::sync::Arc;

use rspice_veriloga::source_reading::{OutlineRow, SourceReading};

use crate::state::ProjectSourceBundle;

use super::veriloga_reading::{FileReading, VerilogAReading};

/// The kinds a Verilog-A outline groups its rows into, in the order the
/// groups are shown.
pub(crate) use rspice_veriloga::source_reading::OutlineGroup as SourceOutlineGroup;

/// One row of a source file's outline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceOutlineRow {
    /// The group the row belongs to.
    pub group: SourceOutlineGroup,
    pub name: String,
    /// What the declaration says about `name`, in the source's own words:
    /// `inout electrical`, `real = 1m from (0:inf)`.
    pub detail: String,
    /// The file the declaration is written in: the module's own, or a
    /// fragment it includes.
    pub path: String,
    /// One-based line of the declaration, ready for the editor's go-to-line
    /// request.
    pub line: usize,
    /// Whether the row belongs under the module row above it, in the outline
    /// of a file that declares several modules.
    pub within_module: bool,
}

/// Where one `` `include `` of a file resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SourceIncludeTarget {
    /// A file of the cell's own bundle, by its logical path.
    Project(String),
    /// A standard header built into RSpice, by its canonical identity
    /// (`@rspice/stdlib/disciplines.vams`).
    BuiltIn(&'static str),
    /// Nothing: neither the bundle nor the built-in headers hold it. The
    /// directive is in `including`, on `line`.
    Missing { including: String, line: usize },
}

/// One include of a file's closure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceInclude {
    /// The name the directive wrote.
    pub requested: String,
    pub target: SourceIncludeTarget,
}

/// The navigator's view of one source file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SourceNavigation {
    pub outline: Vec<SourceOutlineRow>,
    /// Every include the file pulls in, its own and those of the project
    /// files it includes, in the order the preprocessor reaches them.
    pub includes: Vec<SourceInclude>,
}

/// The navigation of the file last shown, kept for the reading and the
/// revision it was derived from.
#[derive(Debug, Clone)]
pub(crate) struct SourceIndexCache {
    reading: Arc<VerilogAReading>,
    revision: u64,
    path: String,
    navigation: SourceNavigation,
}

/// The navigation of `logical_path` in `bundle`, from `reading`, deriving it
/// only when the reading, the revision or the file changed. Nothing is shown
/// from the reading of another bundle: two cell views can share a logical
/// path, and the outline of one is not the outline of the other.
pub(crate) fn document_navigation(
    reading: Option<&Arc<VerilogAReading>>,
    bundle: &ProjectSourceBundle,
    cache: &mut Option<SourceIndexCache>,
    logical_path: &str,
) -> SourceNavigation {
    let Some(reading) = reading.filter(|reading| reading.bundle().id() == bundle.id()) else {
        return SourceNavigation::default();
    };
    let revision = bundle.revision().get();
    let current = cache.as_ref().is_some_and(|cache| {
        Arc::ptr_eq(&cache.reading, reading)
            && cache.revision == revision
            && crate::state::project_source_paths_equal(&cache.path, logical_path)
    });
    if !current {
        *cache = Some(SourceIndexCache {
            reading: Arc::clone(reading),
            revision,
            path: logical_path.to_owned(),
            navigation: derive_navigation(reading, bundle, logical_path),
        });
    }
    cache
        .as_ref()
        .map(|cache| cache.navigation.clone())
        .unwrap_or_default()
}

fn derive_navigation(
    reading: &Arc<VerilogAReading>,
    bundle: &ProjectSourceBundle,
    logical_path: &str,
) -> SourceNavigation {
    // The build profile is policy, not Verilog-A: it has no outline
    // and includes nothing.
    if bundle.is_build_profile(logical_path) {
        return SourceNavigation::default();
    }
    let read = reading.reading();
    let Some(file) = read.file_index(logical_path) else {
        return SourceNavigation::default();
    };
    // The rows of the file shown move with the edits made since the
    // reading; those of the other files are where the reading left them.
    let shown = bundle.file_content(logical_path).and_then(|now| {
        FileReading::new(
            Arc::clone(reading),
            logical_path,
            bundle.revision().get(),
            now,
        )
    });
    let mut rows = read.outline_of(file);
    let declared = rows
        .iter()
        .filter(|row| row.group == SourceOutlineGroup::Module)
        .map(|row| row.module)
        .collect::<Vec<_>>();
    // Several modules are told apart by what is under each: a port or a
    // parameter says nothing beside those of another module.
    let several = declared.len() > 1;
    if several {
        rows.sort_by_key(|row| (declared.contains(&row.module), row.module, row.group));
    }
    let outline = rows
        .into_iter()
        .map(|row| {
            let within_module = several
                && row.group != SourceOutlineGroup::Module
                && declared.contains(&row.module);
            outline_row(read, row, file, shown.as_ref(), within_module)
        })
        .collect();
    SourceNavigation {
        outline,
        includes: includes_of(read, file),
    }
}

fn outline_row(
    read: &SourceReading,
    row: &OutlineRow,
    shown_file: u32,
    shown: Option<&FileReading>,
    within_module: bool,
) -> SourceOutlineRow {
    let read_line = row.line as usize;
    let line = if row.place.file == shown_file {
        shown
            .and_then(|shown| shown.now_line(read_line.saturating_sub(1)))
            .map_or(read_line, |line| line + 1)
    } else {
        read_line
    };
    SourceOutlineRow {
        group: row.group,
        name: row.name.clone(),
        detail: row.detail.clone(),
        path: read
            .file(row.place.file)
            .map(|file| file.path.clone())
            .unwrap_or_default(),
        line,
        within_module,
    }
}

/// Every include `file` pulls in and where each resolved: its own, then,
/// where one names a project file, that file's, as the preprocessor reaches
/// them. A file reached twice is one include of the closure; a missing name
/// is listed at every directive that writes it, because each is a line to
/// fix.
fn includes_of(read: &SourceReading, file: u32) -> Vec<SourceInclude> {
    let mut includes: Vec<SourceInclude> = Vec::new();
    let mut walked = vec![file];
    walk_includes(read, file, &mut includes, &mut walked);
    includes
}

fn walk_includes(
    read: &SourceReading,
    file: u32,
    includes: &mut Vec<SourceInclude>,
    walked: &mut Vec<u32>,
) {
    let Some(including) = read.file(file) else {
        return;
    };
    for include in &including.includes {
        let target = match include
            .file
            .and_then(|index| Some((index, read.file(index)?)))
        {
            None => SourceIncludeTarget::Missing {
                including: including.path.clone(),
                line: include.line as usize,
            },
            Some((_, header)) if header.built_in => match builtin_header(&header.path) {
                Some((identity, _)) => SourceIncludeTarget::BuiltIn(identity),
                None => continue,
            },
            Some((_, project)) => SourceIncludeTarget::Project(project.path.clone()),
        };
        let repeated = !matches!(target, SourceIncludeTarget::Missing { .. })
            && includes.iter().any(|listed| listed.target == target);
        if !repeated {
            includes.push(SourceInclude {
                requested: include.requested.clone(),
                target,
            });
        }
        if let Some(index) = include.file
            && read.file(index).is_some_and(|reached| !reached.built_in)
            && !walked.contains(&index)
        {
            walked.push(index);
            walk_includes(read, index, includes, walked);
        }
    }
}

/// The source text of a canonical built-in header identity, or of any name
/// an include may spell it by.
pub(crate) fn builtin_header(identity: &str) -> Option<(&'static str, &'static str)> {
    rspice_veriloga::stdlib::builtin_include_document(identity)
}

#[cfg(test)]
mod tests;
