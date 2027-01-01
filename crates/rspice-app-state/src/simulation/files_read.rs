//! The files that a project reads besides its own: what has to go along when
//! the project goes to another computer.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use rspice_design::library::folder::{HostPlatform, RootTable};
use rspice_design::project_sources::ProjectSourceBundle;
use rspice_design::schematic::design_note::DesignNoteKind;
use rspice_design::schematic::owned::Schematic;
use rspice_model_library::ModelSourceAuthority;
use rspice_project::library_folder::{FolderRead, read_library_folder};
use rspice_project::{LibraryReference, ProjectFile};
use rspice_simulation::netlist_preparation::{IncludeSearchChain, files_in_calls, files_read};
use rspice_simulation_contract::analysis_draft::AnalysisDraft;

/// The folders that Preferences adds on this computer.
#[derive(Debug, Clone, Default)]
pub struct OwnFolders {
    /// Searched for includes after the project's own paths.
    pub libraries: Vec<PathBuf>,
    /// What a path that starts with `$NAME` means here.
    pub variables: BTreeMap<String, String>,
}

/// Every file that is there and that `project`, read from `project_file`,
/// reads: its linked model files, libraries in folders of their own, netlists
/// and sources kept as files with all they include, and the data that its
/// sheets, stimuli, netlists and tests name. Each comes once for each way the
/// project names it. A library outside the project's folder comes as its own
/// folder.
pub fn files_beside(
    project: &ProjectFile,
    project_file: &Path,
    folders: &OwnFolders,
) -> Vec<PathBuf> {
    let content = &project.workspace;
    let reads = Reads {
        project_file,
        folder: project_file.parent().unwrap_or(Path::new(".")),
        search: IncludeSearchChain::for_project(&content.project, &folders.libraries),
    };
    let mut files = Vec::new();
    if let Some(context) = &project.execution_context {
        for library in &context.model_libraries {
            if library.source_authority == ModelSourceAuthority::External {
                files.extend(library.root_path.clone());
                files.extend(library.source_closure.iter().map(|pin| pin.path.clone()));
            }
        }
        let setup = &context.simulation_plan;
        let plans = setup
            .analysis_plan
            .iter()
            .chain(setup.inactive_plans.iter().map(|plan| plan.analysis_plan()));
        for analysis in plans.flat_map(|plan| plan.instances()) {
            if let AnalysisDraft::OperatingPoint(form) = analysis.draft() {
                files.extend(reads.beside(&form.bias_load));
            }
        }
    }
    for sheet in content.schematic_buffers.values() {
        reads.sheet(sheet, &mut files);
    }
    for source in content.project_sources.iter_bundles() {
        reads.source(source, &mut files);
    }
    for stimulus in content.stimulus_library.definitions() {
        if stimulus.reads_a_file() {
            files.extend(reads.beside(&stimulus.file_reference()));
        }
    }
    for deck in &content.decks {
        if let Some(path) = deck.file_path(Some(reads.folder)) {
            let text = std::fs::read(&path)
                .ok()
                .and_then(|bytes| rspice_design::deck::TextEncoding::decode(&bytes).ok());
            if let Some((text, _)) = text {
                files.extend(files_read(&text, &path, &reads.search));
            }
            files.push(path);
        }
    }
    for (_, folder, read) in library_folders(project, reads.folder, folders) {
        if path_in_folder(reads.folder, &folder).is_some() {
            files.extend((read.files().iter()).map(|(file, _)| folder.join(file.relative_path())));
        } else {
            files.push(folder);
        }
        for view in read.cellviews.values().flatten() {
            if let Some(sheet) = &view.record.drawing {
                reads.sheet(sheet, &mut files);
            }
            if let Some(source) = &view.record.source {
                reads.source(source, &mut files);
            }
        }
    }
    files.retain(|file| file.exists());
    files.sort();
    files.dedup();
    files
}

/// The libraries that `project`, whose file is in `project_folder`, keeps in
/// folders of their own: each folder that can be read, and what is in it.
pub fn library_folders<'a>(
    project: &'a ProjectFile,
    project_folder: &Path,
    folders: &OwnFolders,
) -> Vec<(&'a LibraryReference, PathBuf, FolderRead)> {
    let roots = RootTable {
        preferences: &folders.variables,
        environment: &|name| std::env::var(name).ok(),
    };
    let read = |library: &'a LibraryReference| {
        let host = HostPlatform::current();
        let folder = library.path.resolve(Some(project_folder), &roots, host);
        let folder = folder.ok()?;
        let read = read_library_folder(&folder).ok()?;
        Some((library, folder, read))
    };
    project.libraries.references().filter_map(read).collect()
}

/// The way from the folder of a project to `file`, with `/` between its
/// parts. `None` for a file that is elsewhere: outside the folder, or named by
/// a way that leaves the folder, or behind a link that does. Such a way ends
/// somewhere else on another computer.
pub fn path_in_folder(folder: &Path, file: &Path) -> Option<String> {
    let there = file.canonicalize().ok()?;
    let there = there.strip_prefix(folder.canonicalize().ok()?).ok()?;
    let there = (there.components())
        .map(|part| part.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()?
        .join("/");
    let mut way = file.components();
    let begins_there = folder.components().all(|part| {
        way.next().is_some_and(|other| {
            other == part || cfg!(windows) && other.as_os_str().eq_ignore_ascii_case(part)
        })
    });
    if !begins_there {
        return Some(there).filter(|there| !there.is_empty());
    }
    let mut parts = Vec::new();
    for part in way {
        match part {
            Component::Normal(name) => parts.push(name.to_str()?),
            Component::CurDir => {}
            _ => {
                parts.pop()?;
            }
        }
    }
    let named = parts.join("/");
    // A name in other capitals is the same file, and goes by its own name.
    Some(if named.eq_ignore_ascii_case(&there) {
        there
    } else {
        named
    })
    .filter(|name| !name.is_empty())
}

/// Where a project finds what it names.
struct Reads<'a> {
    project_file: &'a Path,
    folder: &'a Path,
    search: IncludeSearchChain,
}

impl Reads<'_> {
    /// The file that a sheet or a form names as `name`.
    fn beside(&self, name: &str) -> Option<PathBuf> {
        let name = name.trim().trim_matches(['"', '\'']);
        (!name.is_empty()).then(|| self.folder.join(name))
    }

    /// The files that the parts of a sheet name, and what its SPICE lines
    /// read.
    fn sheet(&self, sheet: &Schematic, files: &mut Vec<PathBuf>) {
        let document = sheet.document();
        for part in &document.components {
            let named = rspice_design::parameters::parse_params_string(&part.params)
                .get("file")
                .cloned()
                .or_else(|| part.kind.is_pwl_file_source().then(|| part.value.clone()));
            files.extend(named.and_then(|name| self.beside(&name)));
        }
        let mut cards = String::new();
        for note in &document.design_notes {
            if note.kind == DesignNoteKind::SpiceDirective {
                cards.push_str(&note.text);
                cards.push('\n');
            }
        }
        if !cards.is_empty() {
            let deck = format!("* SPICE lines of a sheet\n{cards}.end\n");
            files.extend(files_read(&deck, self.project_file, &self.search));
        }
    }

    /// The files a Verilog source is kept in, and those that calls in it read
    /// from the project's folder.
    fn source(&self, source: &ProjectSourceBundle, files: &mut Vec<PathBuf>) {
        let kept = source.disk_files();
        files.extend(kept.filter_map(|(path, _)| source.disk_path(path)));
        let texts = std::iter::once(source.root().content())
            .chain(source.files().iter().map(|file| file.content()));
        for name in texts.flat_map(files_in_calls) {
            files.extend(self.beside(&name));
        }
    }
}
