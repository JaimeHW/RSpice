//! Verilog-A/AMS files arriving from disk: File > Import's pick or drop of
//! roots and the files their includes reach, and a Locate for an include the
//! import form misses.

#[cfg(not(target_arch = "wasm32"))]
mod unit;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::state::workspace::{
    DeclaredModule, ImportClosure, ImportedInclude, resolve_veriloga_import_with_profile,
};
use crate::state::{LibraryManager, MAX_PROJECT_CODE_SOURCE_BYTES};
use crate::workbench::MessageId;
#[cfg(any(test, feature = "test-support"))]
use crate::workbench::documents::source_editing::SourceEditingParts;
use rspice_app_state::workbench::app_state::model::Model;
use rspice_design::project_sources::{disk_logical_path, logical_include_folder};
use rspice_simulation::project_veriloga::build_profile::{
    VerilogABuildProfile, module_name_from_path,
};

use super::super::SourceEditingState;
use super::super::VerilogAImportFormState;
use super::super::page::VerilogAWorkbenchState;
use rspice_app_workbench::workbench::state::WorkbenchSession;

#[cfg(target_arch = "wasm32")]
#[derive(Debug)]
struct BrowserImportCompletion {
    token: crate::workbench::browser::file_import::TextImportToken,
    result: Result<Option<crate::workbench::browser::file_import::PickedTextFile>, String>,
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static BROWSER_IMPORT_COMPLETION: std::cell::RefCell<Option<BrowserImportCompletion>> =
        const { std::cell::RefCell::new(None) };
}

/// Both pickers accept Verilog, Verilog-A, Verilog-AMS and supported
/// SystemVerilog sources and their headers. Native pickers also offer all files.
const VERILOGA_FILE_TYPES: (&str, &[&str]) = (
    "Verilog/Verilog-A/AMS",
    &["v", "va", "vams", "sv", "vh", "svh", "h", "inc", "include"],
);

/// Locate can supply a table or noise spectrum with any extension. An
/// empty list leaves HTML accept unrestricted. rfd would turn "*" into ".*".
#[cfg(any(test, target_arch = "wasm32"))]
fn browser_file_types(locating: bool) -> (&'static str, &'static [&'static str]) {
    if locating {
        (VERILOGA_FILE_TYPES.0, &[])
    } else {
        VERILOGA_FILE_TYPES
    }
}

#[cfg(not(target_arch = "wasm32"))]
const NATIVE_ALL_FILES: (&str, &[&str]) = ("All files", &["*"]);

/// A file picked or dropped for import: its name, its text, and the folder it
/// was read from when it came from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickedSource {
    pub name: String,
    pub contents: String,
    pub folder: Option<PathBuf>,
}

/// Consume an import request raised by the File menu, the Files rail or the
/// import form. Native and browser pickers converge on the same exact UTF-8
/// project-source transaction.
pub fn poll_veriloga_import(
    model: &mut Model,
    code: &mut SourceEditingState,
    wb: &mut WorkbenchSession,
) {
    #[cfg(target_arch = "wasm32")]
    poll_browser_import_completion(model, code, wb);

    if !code.veriloga.import_requested {
        return;
    }
    code.veriloga.import_requested = false;

    let locating = code
        .veriloga
        .import_form
        .as_ref()
        .and_then(|form| form.locating.as_deref());
    #[cfg(not(target_arch = "wasm32"))]
    {
        let title = if let Some(path) = locating {
            format!("Locate {path}")
        } else {
            "Import Verilog/Verilog-A/AMS source".to_owned()
        };
        let (types, extensions) = VERILOGA_FILE_TYPES;
        let (all_files, wildcard) = NATIVE_ALL_FILES;
        let dialog = crate::io::native_window::FileDialog::new()
            .add_filter(types, extensions)
            .add_filter(all_files, wildcard)
            .set_title(title);
        let paths = if locating.is_some() {
            dialog.pick_file().map(|path| vec![path])
        } else {
            dialog.pick_files()
        };
        let Some(paths) = paths.filter(|paths| !paths.is_empty()) else {
            abandon_pick(&mut code.veriloga);
            return;
        };
        let picked = paths
            .iter()
            .map(|path| read_picked_source(path))
            .collect::<Result<Vec<_>, _>>();
        match picked {
            Ok(picked) => apply_import(model, code, wb, picked),
            Err(error) => {
                abandon_pick(&mut code.veriloga);
                let title = wb.messages().text(MessageId::VerilogANotImportedTitle);
                model.report_failure(title, error);
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    {
        let token = match crate::workbench::browser::file_import::try_begin_text_import(
            crate::workbench::browser::file_import::BrowserTextImportKind::VerilogA,
        ) {
            Ok(token) => token,
            Err(error) => {
                abandon_pick(&mut code.veriloga);
                let title = wb.messages().text(MessageId::VerilogANotImportedTitle);
                model.report_failure(title, error);
                return;
            }
        };
        let (types, extensions) = browser_file_types(locating.is_some());
        crate::workbench::browser::file_import::pick_text_file(types, extensions, move |result| {
            if crate::workbench::browser::file_import::text_import_is_current(token) {
                BROWSER_IMPORT_COMPLETION.with(|slot| {
                    *slot.borrow_mut() = Some(BrowserImportCompletion { token, result });
                });
            }
        });
    }
}

/// A pick that delivered nothing: whatever it was bound to is released.
fn abandon_pick(veriloga: &mut VerilogAWorkbenchState) {
    if let Some(form) = veriloga.import_form.as_mut() {
        form.locating = None;
    }
}

/// The text of the file at `path`.
#[cfg(not(target_arch = "wasm32"))]
fn read_picked_source(path: &Path) -> Result<PickedSource, String> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| format!("{} has no valid UTF-8 file name", path.display()))?;
    let bytes = std::fs::read(path).map_err(|error| format!("{name}: {error}"))?;
    let contents = source_text(name, &bytes)?;
    Ok(PickedSource {
        name: name.to_owned(),
        contents,
        folder: path.parent().map(Path::to_path_buf),
    })
}

/// The text of the file `name` that holds `bytes`, in whichever encoding a
/// deck may be in too.
pub(crate) fn source_text(name: &str, bytes: &[u8]) -> Result<String, String> {
    crate::state::TextEncoding::decode(bytes)
        .map(|(text, _)| text)
        .map_err(|error| format!("{name} could not be read as text: {error}"))
}

#[cfg(target_arch = "wasm32")]
fn poll_browser_import_completion(
    model: &mut Model,
    code: &mut SourceEditingState,
    wb: &mut WorkbenchSession,
) {
    let Some(completion) = BROWSER_IMPORT_COMPLETION.with(|slot| slot.borrow_mut().take()) else {
        return;
    };
    if !crate::workbench::browser::file_import::finish_text_import(completion.token) {
        return;
    }
    match completion.result {
        Ok(Some(file)) => apply_import(
            model,
            code,
            wb,
            vec![PickedSource {
                name: file.name,
                contents: file.contents,
                folder: None,
            }],
        ),
        Ok(None) => abandon_pick(&mut code.veriloga),
        Err(error) => {
            abandon_pick(&mut code.veriloga);
            let title = wb.messages().text(MessageId::VerilogANotImportedTitle);
            model.report_failure(title, error);
        }
    }
}

/// Deliver picked files to whatever asked for them: a Locate on the import
/// form, or else File > Import.
fn apply_import(
    model: &mut Model,
    code: &mut SourceEditingState,
    wb: &mut WorkbenchSession,
    picked: Vec<PickedSource>,
) {
    // This is also the single completion point deterministic tests use.
    // Consume the request here as well as in the polling adapter so no
    // successful, failed, or stale completion can leave the workspace
    // permanently locked in "pending".
    let veriloga = &mut code.veriloga;
    veriloga.import_requested = false;
    if let Some(form) = veriloga.import_form.as_mut()
        && let Some(path) = form.locating.take()
    {
        if let Some(file) = picked.into_iter().next() {
            match &file.folder {
                Some(folder) => form.locate_folder(&path, &folder.join(&file.name)),
                None => form.locate(path, file.contents),
            }
        }
        return;
    }
    // File > Import never touches an open view: the file becomes cell views
    // of its own, and the form says which, and where, before any is made.
    if let Err(error) = open_veriloga_import_forms(model, &mut code.veriloga, picked) {
        let title = wb.messages().text(MessageId::VerilogANotImportedTitle);
        model.report_failure(title, error);
    }
}

/// Ask for the file that holds `path`, a missing include of the open import
/// form.
pub fn request_veriloga_import_locate(veriloga: &mut VerilogAWorkbenchState, path: &str) {
    if veriloga.import_requested {
        return;
    }
    let Some(form) = veriloga.import_form.as_mut() else {
        return;
    };
    form.locating = Some(path.to_owned());
    veriloga.import_requested = true;
}

/// What the picker delivers when a file is chosen, for tests that cannot
/// open a native picker.
#[cfg(any(test, feature = "test-support"))]
pub fn complete_veriloga_file_pick(
    parts: &mut SourceEditingParts<'_>,
    file_name: &str,
    contents: &str,
) {
    complete_veriloga_files_pick(parts, &[(file_name, contents)], None);
}

/// What the picker delivers when files are chosen from `folder`.
#[cfg(any(test, feature = "test-support"))]
pub fn complete_veriloga_files_pick(
    parts: &mut SourceEditingParts<'_>,
    files: &[(&str, &str)],
    folder: Option<&Path>,
) {
    apply_import(
        parts.model,
        parts.code,
        parts.wb,
        files
            .iter()
            .map(|(name, contents)| PickedSource {
                name: (*name).to_owned(),
                contents: (*contents).to_owned(),
                folder: folder.map(Path::to_path_buf),
            })
            .collect(),
    );
}

/// Whether `name` can be the root of an import: a `.v`, `.va`, `.vams` or `.sv`
/// file, each the root of a view of its own language.
fn is_hdl_root(name: &str) -> bool {
    crate::state::ViewType::of_hdl_root(name).is_some()
}

/// A disk pick from a different folder is a separate namespace. For each
/// group the default survey only suggests which roots to queue. Keep every
/// selected HDL file available even if that survey reached it as a header.
fn open_veriloga_import_forms(
    model: &Model,
    veriloga: &mut VerilogAWorkbenchState,
    picked: Vec<PickedSource>,
) -> Result<(), String> {
    // A picked profile explicitly groups a compilation. Ordinary picks
    // retain the original one-form-per-root behavior.
    if let Some(index) = picked.iter().position(|file| {
        matches!(
            file.name.as_str(),
            "veriloga-build.toml" | ".rspice/veriloga-build.toml"
        )
    }) {
        let profile = VerilogABuildProfile::parse(&picked[index].contents)?;
        if !profile.unit_roots.is_empty() {
            let form = ordered_import(model, picked, index, profile)?;
            veriloga.import_form = Some(form);
            veriloga.import_queue.clear();
            return Ok(());
        }
    }
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (index, file) in picked.iter().enumerate() {
        groups
            .entry(file.folder.as_ref())
            .or_default()
            .push((index, file));
    }
    let mut ordered = Vec::new();
    for (folder, group) in groups {
        let mut names = BTreeSet::new();
        let mut files = BTreeMap::new();
        for (_, file) in &group {
            if !names.insert(file.name.to_lowercase()) {
                return Err(format!(
                    "More than one selected file is named {}. Import the files separately or give them distinct paths.",
                    file.name
                ));
            }
            // Reject absolute or escaping paths before the survey can read
            // adjacent files or offer a copy into the project.
            crate::state::ProjectSourceFile::try_new(&file.name, "").map_err(|e| e.to_string())?;
            files.insert(file.name.clone(), file.contents.clone());
        }
        let (mut forms, mut included) = (Vec::new(), BTreeSet::new());
        for (index, source) in group
            .into_iter()
            .filter(|(_, file)| is_hdl_root(&file.name))
        {
            let form = VerilogAImportFormState::read(
                model,
                source.name.clone(),
                files.clone(),
                folder.cloned(),
                None,
            );
            included.extend(
                form.closure
                    .files
                    .iter()
                    .filter(|f| f.include == ImportedInclude::Found)
                    .map(|f| f.path.to_lowercase()),
            );
            forms.push((index, form));
        }
        let (mut roots, mut nested): (Vec<_>, Vec<_>) = forms
            .into_iter()
            .partition(|(_, form)| !included.contains(&form.file_name.to_lowercase()));
        // A cycle need not be active under the selected profile.
        if roots.is_empty() && !nested.is_empty() {
            roots.push(nested.remove(0));
        }
        for (_, nested) in nested {
            let owner = roots
                .iter()
                .position(|(_, root)| {
                    root.closure
                        .files
                        .iter()
                        .any(|f| f.path == nested.file_name)
                })
                .unwrap_or(0);
            roots[owner].1.root_choices.push(nested.file_name);
        }
        ordered.extend(roots);
    }
    ordered.sort_unstable_by_key(|(index, _)| *index);
    let mut forms = ordered
        .into_iter()
        .map(|(_, form)| form)
        .collect::<Vec<_>>();
    if forms.is_empty() {
        return Err(match picked.as_slice() {
            [one] => format!(
                "{} cannot be a root file. Choose a .v, .va, .vams or .sv file.",
                one.name
            ),
            _ => "Choose a .v, .va, .vams or .sv root with its included files.".to_owned(),
        });
    }
    let first = forms.remove(0);
    veriloga.import_form = Some(first);
    veriloga.import_queue = forms;
    Ok(())
}

/// Copy one explicit unit from the picked bytes. Paths in the build
/// profile are relative to the project tree containing the profile.
/// No subsequent survey consults the host or reopens a picked file.
fn ordered_import(
    model: &Model,
    mut picked: Vec<PickedSource>,
    index: usize,
    profile: VerilogABuildProfile,
) -> Result<VerilogAImportFormState, String> {
    let manifest = picked.remove(index);
    let base = manifest.folder.as_deref().map(|dir| {
        if dir.file_name().is_some_and(|name| name == ".rspice") {
            dir.parent().unwrap_or(dir)
        } else {
            dir
        }
    });
    let mut files = BTreeMap::new();
    let mut names = BTreeSet::new();
    for file in picked {
        let path = match (base, file.folder.as_deref()) {
            (Some(base), Some(folder)) => folder
                .join(&file.name)
                .strip_prefix(base)
                .map_err(|_| format!("{} is outside the profile's source tree.", file.name))?
                .to_str()
                .ok_or("The selected source path is not UTF-8.")?
                .replace('\\', "/"),
            (None, None) => file.name,
            _ => return Err("Select all sources from the same project tree.".to_owned()),
        };
        rspice_design::project_sources::validate_logical_path(&path)
            .map_err(|error| error.to_string())?;
        if !names.insert(path.to_lowercase()) {
            return Err(format!("Selected files collide at project path '{path}'."));
        }
        if matches!(
            path.as_str(),
            "veriloga-build.toml" | ".rspice/veriloga-build.toml"
        ) {
            return Err("Only one compilation profile can be imported at once.".into());
        }
        files.insert(path, file.contents);
    }
    // A native picker cannot select every file across multiple folders.
    // Only a profile selected on its own authorizes reading its source tree.
    #[cfg(not(target_arch = "wasm32"))]
    if files.is_empty()
        && let Some(folder) = base
    {
        files = unit::capture(folder, &profile)?;
    }
    let first = profile.unit_roots[0].path.clone();
    Ok(VerilogAImportFormState::read(
        model,
        first,
        files,
        None,
        Some(profile),
    ))
}

/// Close File > Import's form, opening the next root of the same pick or
/// drop when one is waiting.
pub fn close_veriloga_import_form(veriloga: &mut VerilogAWorkbenchState) {
    veriloga.import_form =
        (!veriloga.import_queue.is_empty()).then(|| veriloga.import_queue.remove(0));
}

impl VerilogAImportFormState {
    /// The form for the root `file_name` among `files`, read once: what its
    /// includes reach, the top modules it declares, and the library the
    /// active design lives in, when it may be written.
    fn read(
        model: &Model,
        file_name: String,
        files: BTreeMap<String, String>,
        folder: Option<PathBuf>,
        unit_profile: Option<VerilogABuildProfile>,
    ) -> Self {
        let writable = writable_libraries(&model.library_manager);
        let library = [
            &model.workspace.content.active_view.library,
            &model.workspace.content.project.root_library,
        ]
        .into_iter()
        .find(|library| writable.contains(*library))
        .or_else(|| writable.first())
        .cloned()
        .unwrap_or_default();
        let mut form = Self {
            project_id: model.workspace.content.project.id(),
            root_choices: vec![file_name.clone()],
            file_name,
            files,
            folder,
            unit_profile,
            preprocessing: Default::default(),
            module_filter: String::new(),
            missing_folder: None,
            preview_preprocessing: None,
            survey_pending: false,
            survey_due: None,
            destination_preview: None,
            closure: ImportClosure {
                files: Vec::new(),
                edges: Vec::new(),
                modules: Ok(Vec::new()),
            },
            library,
            chosen: Vec::new(),
            error: None,
            locating: None,
            include_folders: Vec::new(),
            from_folders: BTreeSet::new(),
            unreadable: BTreeMap::new(),
            copy: true,
        };
        if let Some(profile) = &form.unit_profile {
            form.preprocessing
                .include_paths
                .clone_from(&profile.include_paths);
            form.preprocessing.defines = profile.preprocessor.defines.clone().into_iter().collect();
            form.preprocessing
                .undefines
                .clone_from(&profile.preprocessor.undefines);
        }
        form.resolve();
        form.chosen = form
            .closure
            .modules
            .iter()
            .flatten()
            .map(|module| module.name.clone())
            .collect();
        form
    }

    pub(crate) fn profile(&self) -> VerilogABuildProfile {
        let mut profile = self.unit_profile.clone().unwrap_or_else(|| {
            let mut profile =
                VerilogABuildProfile::starter(&module_name_from_path(&self.file_name));
            profile.entry_modules.clear();
            profile
        });
        self.preview_preprocessing
            .as_ref()
            .unwrap_or(&self.preprocessing)
            .clone()
            .apply_to(&mut profile);
        profile
    }

    pub(crate) fn select_root(&mut self, index: usize) {
        let Some(name) = self.root_choices.get(index) else {
            return;
        };
        if name == &self.file_name {
            return;
        }
        name.clone_into(&mut self.file_name);
        self.closure.files.clear();
        self.closure.edges.clear();
        self.closure.modules = Ok(Vec::new());
        self.chosen.clear();
        self.module_filter.clear();
        self.error = None;
        self.survey_pending = true;
    }

    /// Any ancestor can be the tree to copy. The selected file on disk
    /// stays fixed while its relative name gains or loses a parent folder.
    pub(crate) fn source_folders(&self) -> Vec<PathBuf> {
        let Some(folder) = &self.folder else {
            return Vec::new();
        };
        let root = folder.join(&self.file_name);
        root.ancestors().skip(1).map(Path::to_path_buf).collect()
    }

    pub(crate) fn select_source_folder(&mut self, folder: PathBuf) {
        let Some(base) = &self.folder else { return };
        let path = base.join(&self.file_name);
        let Ok(relative) = path.strip_prefix(&folder) else {
            return;
        };
        for name in &mut self.root_choices {
            if let Ok(relative) = base.join(&*name).strip_prefix(&folder) {
                *name = relative.to_string_lossy().replace('\\', "/");
            }
        }
        self.file_name = relative.to_string_lossy().replace('\\', "/");
        self.files.clear();
        self.folder = Some(folder);
        self.survey_pending = true;
    }

    /// Read with pending text, retaining the editor (including an in-place
    /// edit) exactly as typed. Publishing will use this same checked profile.
    pub(crate) fn preview_modules(
        &mut self,
        messages: &crate::workbench::MessageCatalog,
    ) -> Result<(), String> {
        let editor = self.preprocessing.clone();
        let result = self.resurvey(messages);
        if self.preprocessing != editor {
            let checked = std::mem::replace(&mut self.preprocessing, editor);
            self.preview_preprocessing = result.is_ok().then_some(checked);
        }
        result
    }

    pub(crate) fn resurvey(
        &mut self,
        messages: &crate::workbench::MessageCatalog,
    ) -> Result<(), String> {
        self.survey_due = None;
        self.survey_pending = true;
        self.preview_preprocessing = None;
        let mut draft = self.preprocessing.clone();
        draft.take_pending(messages)?;
        self.preprocessing = draft;
        self.profile().to_toml()?;
        if let Some(folder) = &self.folder {
            let source = read_beside_root(Some(folder), &self.file_name)
                .ok_or_else(|| format!("{} could not be read.", self.file_name))?
                .map_err(|why| format!("{} could not be read: {why}", self.file_name))?;
            self.files.clear();
            self.files.insert(self.file_name.clone(), source);
            self.from_folders.clear();
        }
        self.resolve();
        self.survey_pending = false;
        Ok(())
    }

    /// File-backed search paths are relative to the main file, virtual
    /// ones to the bundle. Absolute folders stay external on a copy.
    fn resolve(&mut self) {
        self.destination_preview = None;
        self.missing_folder = self.preprocessing.missing_folder(
            self.folder
                .as_ref()
                .map(|folder| folder.join(&self.file_name)),
        );
        let profile = self.profile();
        let mut search = Vec::new();
        let mut external = Vec::new();
        for path in &profile.include_paths {
            if let Some(folder) = &self.folder {
                if let Some(logical) = disk_logical_path(path) {
                    external.push((logical.clone(), PathBuf::from(path)));
                    search.push(logical);
                } else {
                    let file = folder.join(&self.file_name);
                    let Some(root) = disk_logical_path(&folder.to_string_lossy()) else {
                        continue;
                    };
                    let joined = file.parent().unwrap_or(folder).join(path);
                    let relative = disk_logical_path(&joined.to_string_lossy()).and_then(|p| {
                        Path::new(&p)
                            .strip_prefix(&root)
                            .ok()
                            .map(|p| p.to_string_lossy().into_owned())
                    });
                    let Some(relative) = relative else {
                        self.closure.files.clear();
                        self.closure.edges.clear();
                        self.closure.modules = Err(format!(
                            "Choose a source folder containing the include folder {path}."
                        ));
                        self.error = None;
                        return;
                    };
                    search.push(relative);
                }
            } else if let Some(logical) = logical_include_folder(None, path) {
                search.push(logical);
            } else {
                self.closure.files.clear();
                self.closure.edges.clear();
                self.closure.modules = Err(format!(
                    "Use a folder inside the selected files for {path}."
                ));
                self.error = None;
                return;
            }
        }
        let from_folders = std::cell::RefCell::new(BTreeSet::new());
        let unreadable = std::cell::RefCell::new(BTreeMap::new());
        // A file that is there and cannot be read is the one the include
        // means, so what is wrong with it is kept to be said.
        let known = |logical: &str, read: Option<Result<String, String>>| match read? {
            Ok(source) => Some(source),
            Err(why) => {
                unreadable.borrow_mut().insert(logical.to_owned(), why);
                None
            }
        };
        let read = |logical: &str| {
            for (prefix, folder) in &external {
                if let Ok(path) = Path::new(logical).strip_prefix(prefix) {
                    let source = known(logical, read_beside_root(Some(folder), path.to_str()?))?;
                    from_folders.borrow_mut().insert(logical.to_owned());
                    return Some(source);
                }
            }
            known(logical, read_beside_root(self.folder.as_deref(), logical))
        };
        let before = self
            .closure
            .modules
            .iter()
            .flatten()
            .map(|module| module.name.clone())
            .collect::<BTreeSet<_>>();
        if self.unit_profile.is_some() {
            if let Err(error) = self.resolve_unit(&profile) {
                self.closure.files.clear();
                self.closure.edges.clear();
                self.closure.modules = Err(error);
            }
        } else {
            self.closure = resolve_veriloga_import_with_profile(
                &self.file_name,
                &mut self.files,
                &read,
                &profile.preprocessor,
                &search,
                self.folder.is_some(),
            );
        }
        if self.unit_profile.is_none()
            && crate::state::ViewType::of_hdl_root(&self.file_name)
                == Some(crate::state::ViewType::SystemVerilog)
            && self.closure.modules.is_err()
            && self.closure.missing().next().is_none()
            && let Some(reason) =
                crate::workbench::app::dialogs::library::veriloga_import::systemverilog_parse_error(
                    self,
                )
        {
            self.closure.modules = Err(reason);
        }
        self.from_folders.extend(from_folders.into_inner());
        self.unreadable = unreadable.into_inner();
        // A module the walk reads for the first time, once a located file
        // completes the source, is chosen like every module was at first.
        let selected = self.chosen.iter().collect::<BTreeSet<_>>();
        self.chosen = self
            .closure
            .modules
            .iter()
            .flatten()
            .filter(|module| !before.contains(&module.name) || selected.contains(&module.name))
            .map(|module| module.name.clone())
            .collect();
        self.error = None;
    }

    fn resolve_unit(&mut self, profile: &VerilogABuildProfile) -> Result<(), String> {
        use crate::state::workspace::ImportClosureFile;
        use rspice_simulation::project_veriloga::source_profile::survey_import_closure;
        use rspice_veriloga::{SourceDocumentOrigin, VirtualSourceFile};
        let files = self
            .files
            .iter()
            .map(|(path, source)| VirtualSourceFile::new(path, source));
        let (survey, closure) = survey_import_closure(&self.file_name, files, profile)?;
        let first = survey
            .tops
            .first()
            .and_then(|module| module.declaration.as_ref())
            .ok_or("No entry module with a source location in this unit.")?;
        if is_hdl_root(&first.path) {
            self.file_name.clone_from(&first.path);
            self.root_choices = vec![first.path.clone()];
        }
        let mut found = Vec::new();
        let mut edges = Vec::new();
        let roots: BTreeSet<_> = profile.unit_roots.iter().map(|r| r.path.as_str()).collect();
        let mut parents = BTreeMap::new();
        for edge in &closure.include_graph {
            parents
                .entry(&edge.included_path)
                .or_insert(&edge.including_path);
        }
        for file in closure.dependency_closure {
            let path = file.logical_path;
            if path == self.file_name {
                continue;
            }
            let include = match file.origin {
                SourceDocumentOrigin::BuiltIn => ImportedInclude::BuiltIn,
                SourceDocumentOrigin::Provider => {
                    // Roots are direct project dependencies, regardless of
                    // any includes naming them. Include-only files retain
                    // the edge by which the compiler first reached them.
                    let parent = if roots.contains(path.as_str()) {
                        &self.file_name
                    } else {
                        parents
                            .get(&path)
                            .copied()
                            .filter(|p| self.files.contains_key(*p))
                            .unwrap_or(&self.file_name)
                    };
                    edges.push((parent.clone(), path.clone()));
                    ImportedInclude::Found
                }
            };
            found.push(ImportClosureFile { path, include });
        }
        self.closure = ImportClosure {
            files: found,
            edges,
            modules: Ok(survey.tops),
        };
        Ok(())
    }

    /// `contents` is the missing file `path`: keep it and walk the includes
    /// again, which may reach files it includes in turn. A file read from
    /// this computer is found through its folder instead.
    pub(crate) fn locate(&mut self, path: String, contents: String) {
        if let Some(checked) = self.preview_preprocessing.take() {
            self.preprocessing = checked;
        }
        self.files.insert(path, contents);
        self.resolve();
    }

    /// The missing file `path` is the file at `located`: the folder that
    /// holds it under the name the include asks for becomes an include
    /// folder, and the includes are walked again.
    pub(crate) fn locate_folder(&mut self, path: &str, located: &Path) {
        if let Some(checked) = self.preview_preprocessing.take() {
            self.preprocessing = checked;
        }
        let folder = include_folder_of(path, located);
        let path = folder.display().to_string();
        if !self.preprocessing.include_paths.contains(&path) {
            self.preprocessing.include_paths.push(path);
        }
        if !self.include_folders.contains(&folder) {
            self.include_folders.push(folder);
        }
        self.resolve();
    }

    /// The top modules that get a cell, in the order the file declares them.
    pub(crate) fn chosen_modules(&self) -> Vec<DeclaredModule> {
        let selected = self.chosen.iter().collect::<BTreeSet<_>>();
        self.closure
            .modules
            .iter()
            .flatten()
            .filter(|module| selected.contains(&module.name))
            .cloned()
            .collect()
    }
}

/// The file `logical` under the root's `folder`, when there is one: its
/// text, or why it could not be read. `logical` never climbs out of the
/// folder: the walk resolves `..` inside the bundle's own tree.
fn read_beside_root(folder: Option<&Path>, logical: &str) -> Option<Result<String, String>> {
    let path = folder?.join(logical);
    if !std::fs::metadata(&path).ok()?.is_file() {
        return None;
    }
    let read = std::fs::read(path).and_then(|bytes| crate::state::TextEncoding::decode(&bytes));
    Some(
        read.map(|(text, _)| text)
            .map_err(|error| error.to_string()),
    )
}

/// The folder an include of `path` finds the file at `located` from: the
/// folder above as many of `path`'s parts as `located` ends in.
fn include_folder_of(path: &str, located: &Path) -> PathBuf {
    let mut folder = located.to_path_buf();
    for part in path.rsplit('/') {
        let named = folder
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case(part));
        if !named {
            break;
        }
        folder.pop();
    }
    if folder == located {
        located
            .parent()
            .map_or_else(PathBuf::new, Path::to_path_buf)
    } else {
        folder
    }
}

/// The libraries a cell can be created in, by name.
pub fn writable_libraries(libraries: &LibraryManager) -> Vec<String> {
    libraries
        .libraries_sorted()
        .into_iter()
        .filter(|library| !library.read_only)
        .map(|library| library.name.clone())
        .collect()
}

/// Files dropped on the workbench: each root among them opens the import
/// form, with the other files and the root's folder to resolve its includes.
pub fn import_dropped_veriloga_sources(
    model: &Model,
    veriloga: &mut VerilogAWorkbenchState,
    dropped: Vec<PickedSource>,
) -> Result<(), String> {
    if model.safe_mode.project_read_only() {
        return Err("The active project is read-only.".to_owned());
    }
    if veriloga.import_requested {
        return Err("An import is already open.".to_owned());
    }
    // The browser keeps a source in memory, so it holds each to a size;
    // the desktop reads it from its file.
    if cfg!(target_arch = "wasm32")
        && let Some(file) = dropped
            .iter()
            .find(|file| file.contents.len() > MAX_PROJECT_CODE_SOURCE_BYTES)
    {
        return Err(format!(
            "{} exceeds the supported {}-byte limit.",
            file.name, MAX_PROJECT_CODE_SOURCE_BYTES
        ));
    }
    // A file dropped on an editor is a file to import, not a replacement for
    // the source under the pointer: it goes to the import form like any other.
    open_veriloga_import_forms(model, veriloga, dropped)
}

#[test]
fn hdl_picker_includes_systemverilog_sources_and_headers() {
    let (label, extensions) = VERILOGA_FILE_TYPES;
    assert_eq!(label, "Verilog/Verilog-A/AMS");
    for extension in ["v", "va", "vams", "vh", "h", "inc", "include", "sv", "svh"] {
        assert!(extensions.contains(&extension), "picker omits .{extension}");
    }
    assert!(!extensions.contains(&"*"));
    assert_eq!(browser_file_types(false), VERILOGA_FILE_TYPES);
    assert!(
        browser_file_types(true).1.is_empty(),
        "Locate must also accept .tbl, .dat, .csv, .txt and extensionless data"
    );
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (label, extensions) = NATIVE_ALL_FILES;
        assert_eq!(label, "All files");
        assert_eq!(extensions, ["*"]);
    }
}
