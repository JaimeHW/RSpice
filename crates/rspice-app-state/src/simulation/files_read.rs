//! The files that a project reads besides its own: what has to go along when
//! the project goes to another computer.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use rspice_design::library::folder::{HostPlatform, RootTable};
use rspice_design::project_sources::ProjectSourceBundle;
use rspice_design::schematic::design_note::DesignNoteKind;
use rspice_design::schematic::owned::{FileText, Schematic};
use rspice_design_model::cell_view::CellViewRef;
use rspice_model_library::ModelSourceAuthority;
use rspice_project::library_folder::{FolderRead, read_library_folder};
use rspice_project::{LeftOut, LibraryReference, ProjectFile};
use rspice_simulation::netlist_preparation::{
    FileKind, IncludeSearchChain, LookedFor, files_in_calls, files_read, rename_files,
};
use rspice_simulation_contract::analysis_draft::AnalysisDraft;

use super::files_named::Names;

/// The folders that Preferences adds on this computer.
#[derive(Debug, Clone, Default)]
pub struct OwnFolders {
    /// Searched for includes after the project's own paths.
    pub libraries: Vec<PathBuf>,
    /// What a path that starts with `$NAME` means here.
    pub variables: BTreeMap<String, String>,
}

/// What a project reads besides its own file.
#[derive(Debug, Clone, Default)]
pub struct Beside {
    /// Every file that is there: linked model files, libraries in folders of
    /// their own, netlists and sources kept as files with all they include,
    /// and the data that sheets, stimuli, netlists and tests name. Each comes
    /// once for each way the project names it. A library outside the
    /// project's folder comes as its own folder.
    pub files: Vec<PathBuf>,
    /// What the project file holds of files in other folders.
    pub held: LeftOut,
}

/// What `project`, read from `project_file`, reads besides that file.
pub fn files_beside(project: &ProjectFile, project_file: &Path, folders: &OwnFolders) -> Beside {
    let reads = Reads::of_project(project, project_file, folders);
    // A file that is gone counts by where it was.
    let is_elsewhere = |file: &Path| match file.exists() {
        true => path_in_folder(reads.folder, file).is_none(),
        false => {
            !file.starts_with(reads.folder)
                || (file.components()).any(|part| part == Component::ParentDir)
        }
    };
    let Beside {
        mut files,
        mut held,
    } = Beside::default();
    for names in reads.names(project, folders) {
        let named = reads.files(&names);
        held.netlists |= named.iter().any(|(file, _)| is_elsewhere(file));
        files.extend(named.into_iter().map(|(file, _)| file));
        match names {
            Names::ModelFile { library, files, .. } => {
                if files.iter().any(|file| is_elsewhere(file)) {
                    held.model_files.push(library);
                }
            }
            Names::Source(source) => {
                let of_it = (source.disk_files().map(|(path, _)| path)).filter(|path| {
                    source
                        .disk_path(path)
                        .is_some_and(|file| is_elsewhere(&file))
                });
                held.sources
                    .extend(of_it.map(|path| (source.id(), path.to_owned())));
            }
            Names::Stimulus { id, file } => {
                if (reads.beside(&file)).is_some_and(|file| is_elsewhere(&file)) {
                    held.stimuli.push(id);
                }
            }
            _ => {}
        }
    }
    files.retain(|file| file.exists());
    files.sort();
    files.dedup();
    Beside { files, held }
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

/// The name of a file in the parameters `params` of a part.
pub(super) fn file_in_params(params: &str) -> Option<String> {
    rspice_design::parameters::parse_params_string(params)
        .get("file")
        .cloned()
}

/// Where a project finds what it names.
pub(super) struct Reads<'a> {
    pub project_file: &'a Path,
    pub folder: &'a Path,
    pub search: IncludeSearchChain,
}

impl<'a> Reads<'a> {
    pub fn of_project(project: &ProjectFile, project_file: &'a Path, folders: &OwnFolders) -> Self {
        Self {
            project_file,
            folder: project_file.parent().unwrap_or(Path::new(".")),
            search: IncludeSearchChain::for_project(&project.workspace.project, &folders.libraries),
        }
    }

    /// Everything in `project` that can name a file.
    pub fn names(&self, project: &ProjectFile, folders: &OwnFolders) -> Vec<Names> {
        let content = &project.workspace;
        let mut all = Vec::new();
        if let Some(context) = &project.execution_context {
            for library in &context.model_libraries {
                let pins = library.source_closure.iter().map(|pin| &pin.path);
                let files = library.root_path.iter().chain(pins).cloned();
                let texts = library.source_contents.iter();
                all.push(Names::ModelFile {
                    library: library.name.clone(),
                    files: match library.source_authority {
                        ModelSourceAuthority::External => files.collect(),
                        _ => Vec::new(),
                    },
                    texts: texts
                        .filter(|content| content.bytes.read().is_ok())
                        .map(|content| (content.path.clone(), content.bytes.text().clone()))
                        .collect(),
                });
            }
            let setup = &context.simulation_plan;
            let plans = (setup.analysis_plan.iter())
                .chain(setup.inactive_plans.iter().map(|plan| plan.analysis_plan()));
            for plan in plans {
                for analysis in plan.instances() {
                    if let AnalysisDraft::OperatingPoint(form) = analysis.draft() {
                        all.push(Names::Bias {
                            test: plan.id(),
                            analysis: analysis.id(),
                            file: form.bias_load.clone(),
                        });
                    }
                }
            }
        }
        let sheets: BTreeMap<_, _> = content.schematic_buffers.iter().collect();
        for (key, sheet) in sheets {
            all.extend(CellViewRef::from_key(key).map(|key| names_on_sheet(key, sheet)));
        }
        // A project that moved has its sources where it is now.
        let source_here = |source: &ProjectSourceBundle| {
            let mut source = source.clone();
            if let Some(file) = source.file_path(Some(self.folder)) {
                source.follow_moved_project(&file);
            }
            Names::Source(Box::new(source))
        };
        all.extend(content.project_sources.iter_bundles().map(source_here));
        for stimulus in content.stimulus_library.definitions() {
            if stimulus.reads_a_file() {
                all.push(Names::Stimulus {
                    id: stimulus.id(),
                    file: stimulus.file_reference(),
                });
            }
        }
        for deck in &content.decks {
            all.extend(
                deck.file_path(Some(self.folder))
                    .map(|file| Names::Deck { id: deck.id, file }),
            );
        }
        for (library, folder, read) in library_folders(project, self.folder, folders) {
            let files = read.files().into_iter();
            all.push(Names::Library {
                name: library.name.clone(),
                files: files
                    .map(|(file, _)| folder.join(file.relative_path()))
                    .collect(),
                folder,
            });
            for (file, view) in &read.cellviews {
                let (Ok(view), Some(cell), Some(name)) = (view, file.cell_name(), file.view_name())
                else {
                    continue;
                };
                if let Some(sheet) = &view.record.drawing {
                    let key = CellViewRef::new(&library.name, cell, name);
                    all.push(names_on_sheet(key, sheet));
                }
                all.extend(view.record.source.as_ref().map(source_here));
            }
        }
        all
    }

    /// The files that `names` names, and all that those name. Some may not be
    /// there.
    pub fn files(&self, names: &Names) -> Vec<(PathBuf, FileKind)> {
        let data = |file: PathBuf| (file, FileKind::Data);
        match names {
            Names::ModelFile { files, texts, .. } => {
                let mut read = files.clone();
                for (file, text) in texts {
                    let file = (!files.is_empty()).then_some(file.as_path());
                    rename_files(text, FileKind::Netlist, |name, looked_for| {
                        read.extend(self.data_of_model_file(file, name, looked_for));
                        None
                    });
                }
                read.into_iter().map(data).collect()
            }
            Names::Bias { file, .. } | Names::Stimulus { file, .. } => {
                self.beside(file).into_iter().map(data).collect()
            }
            Names::Sheet { texts, .. } => {
                let mut files = Vec::new();
                for (_, of, text) in texts {
                    let named = match of {
                        FileText::Value => Some(text.clone()),
                        FileText::Params => file_in_params(text),
                        FileText::Note => None,
                    };
                    files.extend(named.and_then(|name| self.beside(&name)).map(data));
                }
                let cards: String = (texts.iter())
                    .filter(|(_, of, _)| *of == FileText::Note)
                    .flat_map(|(_, _, text)| [text.as_str(), "\n"])
                    .collect();
                if !cards.is_empty() {
                    let deck = format!("* SPICE lines of a sheet\n{cards}.end\n");
                    files.extend(files_read(&deck, self.project_file, &self.search));
                }
                files
            }
            Names::Source(source) => {
                let kept = source.disk_files();
                let kept = kept.filter_map(|(path, _)| source.disk_path(path));
                let mut files: Vec<_> = kept.map(|file| (file, FileKind::Verilog)).collect();
                // Calls read from the project's folder.
                let texts = std::iter::once(source.root().content())
                    .chain(source.files().iter().map(|file| file.content()));
                for name in texts.flat_map(files_in_calls) {
                    files.extend(self.beside(&name).map(data));
                }
                files
            }
            Names::Deck { file, .. } => {
                let text = std::fs::read(file)
                    .ok()
                    .and_then(|bytes| rspice_design::deck::TextEncoding::decode(&bytes).ok());
                let mut files = vec![(file.clone(), FileKind::Netlist)];
                if let Some((text, _)) = text {
                    files.extend(files_read(&text, file, &self.search));
                }
                files
            }
            Names::Library { folder, files, .. } => match path_in_folder(self.folder, folder) {
                Some(_) => files.iter().cloned().map(data).collect(),
                None => vec![data(folder.clone())],
            },
        }
    }

    /// The data that a text of a model file names as `name`, if it is there. A
    /// run looks for it in the folder of the project only. What is not there
    /// but beside the linked file `file` is meant all the same.
    pub fn data_of_model_file(
        &self,
        file: Option<&Path>,
        name: &str,
        looked_for: LookedFor,
    ) -> Option<PathBuf> {
        if looked_for == LookedFor::AsInclude {
            return None;
        }
        let beside_it = (file.and_then(Path::parent)).map(|folder| folder.join(name.trim()));
        (self.beside(name).into_iter().chain(beside_it)).find(|file| file.is_file())
    }

    /// The file that a sheet or a form names as `name`.
    pub fn beside(&self, name: &str) -> Option<PathBuf> {
        let name = name.trim().trim_matches(['"', '\'']);
        (!name.is_empty()).then(|| self.folder.join(name))
    }
}

/// The texts of `sheet` that can name a file.
fn names_on_sheet(key: CellViewRef, sheet: &Schematic) -> Names {
    let document = sheet.document();
    let mut texts = Vec::new();
    for part in &document.components {
        if file_in_params(&part.params).is_some() {
            texts.push((part.id, FileText::Params, part.params.clone()));
        } else if part.kind.is_pwl_file_source() {
            texts.push((part.id, FileText::Value, part.value.clone()));
        }
    }
    for note in &document.design_notes {
        if note.kind == DesignNoteKind::SpiceDirective {
            texts.push((note.id, FileText::Note, note.text.clone()));
        }
    }
    Names::Sheet { sheet: key, texts }
}
