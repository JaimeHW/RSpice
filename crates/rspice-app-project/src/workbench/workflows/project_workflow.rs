//! Project file workflows.
//!
//! The project's own phases of new, open, save, save-as, and close, over
//! its parts, including the checkpoint and binding-receipt bookkeeping that
//! makes a reopened project resume where it left off. The whole-app
//! sequences that run them are the shell's, in `session::project_transactions`.

#[cfg(target_arch = "wasm32")]
use rspice_project::lifecycle::SaveContinuationEvent;
use std::path::Path;

use crate::diagnostics::{LogSeverity, LogSource};
use crate::io::ProjectSnapshot;
use crate::workbench::app_state::SlotFacts;
use crate::workbench::app_state::{Model, PlatformState};
#[cfg(not(target_arch = "wasm32"))]
use crate::workbench::lifecycle::project_lifecycle::DestinationAuthority;
#[cfg(target_arch = "wasm32")]
use crate::workbench::lifecycle::project_lifecycle::PersistenceBinding;
use crate::workbench::lifecycle::project_lifecycle::{
    LifecycleHost, LifecycleParts, LifecycleSource, LifecycleSourceMut, LifecycleView,
    ProjectLifecycleError, SaveScope,
};
use crate::workbench::state::WorkbenchSession;
use crate::workbench::workflows::file_workflow::file_name_string;
use rspice_app_services::workbench::slots::platform::remember_recent_file;
#[cfg(not(target_arch = "wasm32"))]
use rspice_project::ProjectIoError;

#[derive(Debug, Clone, Copy)]
pub enum ProjectLoadOrigin<'a> {
    #[cfg(not(target_arch = "wasm32"))]
    PersistentPath(&'a Path),
    /// A live-session host's project snapshot; carries the host's display
    /// name. Never touches recent files or persistence bindings.
    LiveSession(&'a str),
    #[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
    BrowserImport(&'a str),
    #[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
    BrowserCanonical(&'a str),
}

impl<'a> ProjectLoadOrigin<'a> {
    fn display_label(self) -> String {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::PersistentPath(path) => path.display().to_string(),
            Self::LiveSession(host) => host.to_string(),
            #[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
            Self::BrowserImport(name) | Self::BrowserCanonical(name) => name.to_string(),
        }
    }

    fn recent_path(self) -> Option<&'a Path> {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::PersistentPath(path) => Some(path),
            Self::LiveSession(_) => None,
            #[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
            Self::BrowserImport(_) | Self::BrowserCanonical(_) => None,
        }
    }

    fn success_prefix(self) -> &'static str {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::PersistentPath(_) => "Opened project",
            Self::LiveSession(_) => "Synchronized live session project",
            #[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
            Self::BrowserImport(_) => "Imported project",
            #[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
            Self::BrowserCanonical(_) => "Opened project",
        }
    }
}

/// Identity a new project is created under.
///
/// [`Default`] is the seed a route with no dialog gets: the untitled project
/// with the crate's default editable design library and top cell. The New
/// project dialog builds the same value from reviewed fields, so both routes
/// reach one creation path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewProjectParams {
    pub name: String,
    pub root_library: String,
    pub top_cell: String,
}

impl Default for NewProjectParams {
    fn default() -> Self {
        Self {
            name: crate::state::ProjectDescriptor::default().name().to_owned(),
            root_library: crate::state::workspace::DEFAULT_PROJECT_LIBRARY.to_owned(),
            top_cell: crate::state::workspace::DEFAULT_TOP_CELL.to_owned(),
        }
    }
}

impl NewProjectParams {
    /// The first name still empty, as what creation waits for. An empty field
    /// has refused nothing: it is not filled in yet.
    pub(crate) fn missing(&self) -> Option<&'static str> {
        [
            (&self.name, "Type a project name."),
            (&self.root_library, "Type a library name."),
            (&self.top_cell, "Type a top cell name."),
        ]
        .into_iter()
        .find_map(|(value, wait)| value.is_empty().then_some(wait))
    }

    /// Reject an identity the project file could not persist, in one sentence
    /// naming the field that failed. This is the only validation authority for
    /// the three names: the dialog calls it on every keystroke to gate its
    /// primary action, and creation calls it again so a route that skipped the
    /// dialog cannot seed a project whose own `validate` would refuse it.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(wait) = self.missing() {
            return Err(wait.to_owned());
        }
        crate::state::ProjectDescriptor::validate_name(&self.name).map_err(project_name_refusal)?;
        validate_identity_segment("library", &self.root_library)?;
        validate_identity_segment("top cell", &self.top_cell)
    }
}

/// Why the project file refuses `name`, as a sentence.
pub(crate) fn project_name_refusal(error: rspice_project::ProjectDescriptorError) -> String {
    use rspice_project::ProjectDescriptorError as Refusal;
    match error {
        Refusal::EmptyName => "Type a project name.".to_owned(),
        Refusal::NameTooLong { grapheme_count } => {
            format!("The project name is {grapheme_count} characters long; the limit is 120.")
        }
        Refusal::SurroundingWhitespace => {
            "The project name cannot begin or end with a space.".to_owned()
        }
        Refusal::ControlCharacter(_) => {
            "The project name cannot contain a control character.".to_owned()
        }
        Refusal::PathSeparator(_) => "The project name cannot contain / or \\.".to_owned(),
        other => {
            let text = other.to_string();
            let mut letters = text.chars();
            letters.next().map_or_else(String::new, |first| {
                format!("{}{}.", first.to_uppercase(), letters.as_str())
            })
        }
    }
}

/// A project name as a file and folder name every system takes: the
/// characters Windows refuses folded to `_`, no trailing dot or space, and
/// a reserved device name given a `_` after it.
pub(crate) fn project_file_stem(name: &str) -> String {
    let folded: String = name
        .chars()
        .map(|character| {
            if character.is_control() || "<>:\"/\\|?*".contains(character) {
                '_'
            } else {
                character
            }
        })
        .collect();
    let trimmed = folded.trim_end_matches(['.', ' ']).trim_start();
    if trimmed.is_empty() {
        return "project".to_owned();
    }
    let device = trimmed
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let reserved = matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((device.starts_with("COM") || device.starts_with("LPT"))
            && device.len() == 4
            && device.as_bytes()[3].is_ascii_digit());
    if reserved {
        let (device, rest) = trimmed.split_at(device.len());
        format!("{device}_{rest}")
    } else {
        trimmed.to_owned()
    }
}

/// Why `value` cannot name a project's `field` (its library or top cell), as
/// one sentence.
pub(crate) fn validate_identity_segment(field: &str, value: &str) -> Result<(), String> {
    use rspice_design_model::cell_view::CellViewNameError;
    crate::state::workspace::validate_cell_view_name_segment(value).map_err(|error| match error {
        CellViewNameError::Empty => format!("Type a {field} name."),
        CellViewNameError::UnsupportedCharacter(_) => {
            format!("The {field} name can use only letters, numbers and underscores.")
        }
    })
}

/// How a new project under `params` states itself when it replaces the open
/// one.
pub fn new_project_announcement(params: &NewProjectParams) -> String {
    format!(
        "Created project {} (top cell {}/{}).",
        params.name, params.root_library, params.top_cell
    )
}

/// The project a netlist being opened as one is created as, with how the
/// replacement states itself.
///
/// The deck's file stem names the project when it is a valid project name.
/// The replacement states itself as the netlist that was opened, which is
/// what the reader asked for; a "Created project" line would describe a
/// project they never asked for.
pub fn netlist_project(display_name: &str) -> (NewProjectParams, String) {
    let params = project_named_after(display_name, "Netlist Project");
    let announcement = format!("Opened netlist project {} ({display_name}).", params.name);
    (params, announcement)
}

/// The project another program's schematic is imported into when none is
/// open, with how the replacement states itself: named after the drawing's
/// file, as [`netlist_project`] names a netlist's.
pub fn imported_schematic_project(display_name: &str) -> (NewProjectParams, String) {
    let params = project_named_after(display_name, "Imported Schematic");
    let announcement = format!(
        "Created project {} for the imported schematic {display_name}.",
        params.name
    );
    (params, announcement)
}

/// A new project named after the file stem of `display_name` when that is a
/// valid project name, and `fallback` otherwise.
fn project_named_after(display_name: &str, fallback: &str) -> NewProjectParams {
    let mut params = NewProjectParams {
        name: std::path::Path::new(display_name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| !stem.trim().is_empty())
            .unwrap_or(fallback)
            .to_owned(),
        ..NewProjectParams::default()
    };
    if params.validate().is_err() {
        fallback.clone_into(&mut params.name);
    }
    params
}

/// Refuse a new project while a run is in progress or `params` do not name a
/// valid one, answering the gesture with the refusal.
pub fn refuse_new_project(
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    params: &NewProjectParams,
) -> Result<(), String> {
    if model.simulation.execution.has_active_execution() {
        report_lifecycle_error(
            model,
            workbench,
            ProjectLifecycleError::ActiveRun,
            "New project blocked",
        );
        return Err(ProjectLifecycleError::ActiveRun.to_string());
    }
    if let Err(error) = params.validate() {
        workbench.prompt(format!("New project not created. {error}"));
        return Err(error);
    }
    Ok(())
}

/// Why New project cannot make a project's folder in `location`, as the line
/// under the Location field says it: the folder is not there, is a file, or
/// cannot be written to. Writing is tried, not inferred from permissions,
/// since a share or a medium can refuse what the attributes allow.
#[cfg(not(target_arch = "wasm32"))]
pub fn new_project_location_refusal(location: &Path) -> Option<String> {
    use crate::io::durable_file::open_lease::write_refusal;
    match std::fs::metadata(location) {
        Ok(metadata) if !metadata.is_dir() => {
            return Some("This is a file, not a folder.".to_owned());
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Some("This folder does not exist.".to_owned());
        }
        Err(error) => return Some(format!("This folder could not be read: {error}.")),
    }
    // The probe is made beside a name in the folder, so it lands in the
    // folder itself.
    match write_refusal(&location.join("project")) {
        Ok(None) => None,
        Ok(Some(_)) => Some("This folder cannot be written to.".to_owned()),
        Err(error) => Some(format!("This folder could not be written to: {error}.")),
    }
}

/// Why New project cannot use the project's own folder, which `file` is
/// written in: something of that name is already in the location.
#[cfg(not(target_arch = "wasm32"))]
pub fn new_project_folder_refusal(file: &Path) -> Option<String> {
    let folder = file.parent()?;
    let name = folder.file_name()?.to_string_lossy();
    let metadata = std::fs::metadata(folder).ok()?;
    if !metadata.is_dir() {
        return Some(format!(
            "A file named \u{201c}{name}\u{201d} is already here."
        ));
    }
    match std::fs::read_dir(folder) {
        Ok(mut entries) => entries
            .next()
            .is_some()
            .then(|| format!("\u{201c}{name}\u{201d} already exists here and is not empty.")),
        Err(_) => Some(format!(
            "\u{201c}{name}\u{201d} is already here and cannot be read."
        )),
    }
}

/// Make the folder New project writes `file` in. A folder that already holds
/// anything is refused, so a new project never lands among another one's
/// files. Returns whether the folder was made here, so a creation that goes
/// no further can take it away again.
#[cfg(not(target_arch = "wasm32"))]
pub fn make_project_folder(file: &Path) -> Result<bool, String> {
    let Some(folder) = file.parent() else {
        return Err("The location must be a full path to a folder.".to_owned());
    };
    match std::fs::read_dir(folder) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                return Err(format!(
                    "The folder \u{201c}{}\u{201d} already exists and is not empty; choose \
                     another name or location.",
                    folder.display()
                ));
            }
            Ok(false)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(folder).map_err(|error| {
                format!(
                    "The folder \u{201c}{}\u{201d} could not be made: {error}.",
                    folder.display()
                )
            })?;
            Ok(true)
        }
        Err(error) => Err(format!(
            "The folder \u{201c}{}\u{201d} could not be read: {error}.",
            folder.display()
        )),
    }
}

/// Attach the technology New project chose to the project it just created,
/// before anything is saved, so the project's first revision has it. A new
/// project has no technology history to audit; changing it later on
/// Dependencies is what records receipts. The binding is made again from
/// this session's catalog, so what is attached is what is there now.
pub fn attach_new_project_technology(
    model: &mut Model,
    technology: &crate::workbench::surfaces::project::AttachableTechnology,
) -> Result<(), String> {
    let binding = crate::workbench::surfaces::project::attachable_binding(model, technology)?;
    model
        .workspace
        .content
        .attach_technology(binding)
        .map(drop)
        .map_err(|error| error.to_string())
}

/// A new project, built off to the side before it replaces the open one.
pub struct NewProject {
    pub library_manager: crate::state::LibraryManager,
    pub workspace: crate::state::ProjectWorkspace,
    pub model_library_manager: crate::state::model_library::ModelLibraryManager,
    /// Why the session's PDK model catalog could not be restored, reported
    /// once the replacement has stated itself.
    pub model_restore_errors: Vec<String>,
}

/// Build the empty project `params` names: the session's PDK model catalog
/// restored for it, its libraries and workspace, and its drawing-sheet
/// default seeded from the reader's personal one.
pub fn build_new_project(model: &mut Model, params: &NewProjectParams) -> NewProject {
    let restored_model_catalog =
        crate::workbench::app_state::restore_session_model_library_manager(&mut model.pdk_config);
    let (model_library_manager, model_restore_errors) = match restored_model_catalog {
        Ok((manager, _loaded)) => (manager, Vec::new()),
        Err(errors) => (
            crate::workbench::app_state::default_model_library_manager(),
            errors,
        ),
    };
    let mut library_manager = crate::state::LibraryManager::with_primitives();
    let mut workspace = crate::state::ProjectWorkspace::new_empty_bootstrapped(
        &mut library_manager,
        &params.name,
        &params.root_library,
        &params.top_cell,
    );
    seed_new_project_drawing_sheet_default(model, &mut workspace);
    NewProject {
        library_manager,
        workspace,
        model_library_manager,
        model_restore_errors,
    }
}

/// Make a replacement project's libraries and workspace the open ones, with
/// `schematic` as the drawing in front, saved into the workspace. It keeps
/// no library in a folder of its own, so every lock the replaced project
/// held on a library file is let go.
pub fn install_project_drawing(
    model: &mut Model,
    library_manager: crate::state::LibraryManager,
    mut workspace: crate::state::ProjectWorkspace,
    schematic: crate::state::SchematicState,
) {
    workspace.save_active_schematic(&schematic);
    model.release_library_locks();
    model.library_files = Default::default();
    model.library_manager = library_manager;
    model.workspace = workspace;
    model.schematic = schematic;
}

/// Give a new project the session's first plan, with the data that plan
/// owns, and the model catalog it was built with. A new project has never
/// been saved, so it has no browser save name.
pub fn settle_new_project(
    model: &mut Model,
    platform: &mut PlatformState,
    model_library_manager: crate::state::model_library::ModelLibraryManager,
) {
    model.sim_setup =
        crate::workbench::app_state::SimSetupState::new_with_user_preferences(&model.preferences);
    // The new plan owns its variables, outputs and specifications, as the
    // session's first plan does. Without the payload every Run plan in a new
    // project was refused before it netlisted anything.
    if let Ok(plan) = model.sim_setup.stable_analysis_plan() {
        let plan_id = plan.id();
        model.workspace.content.migrate_active_plan_data(plan_id);
    }
    model.model_library_manager = model_library_manager;
    platform.browser_project_save_name = None;
}

/// Record why the session's PDK model catalog could not be restored for
/// `operation`.
pub fn emit_session_model_restore_errors(model: &mut Model, operation: &str, errors: Vec<String>) {
    for error in errors {
        model.record(
            LogSeverity::Warning,
            LogSource::Studio,
            format!(
                "The PDK model catalog was not restored for the {operation}; built-in models \
                 remain available: {error}"
            ),
        );
    }
}

fn seed_new_project_drawing_sheet_default(
    model: &Model,
    workspace: &mut crate::state::ProjectWorkspace,
) {
    let personal = model.preferences.drawing_sheet_personal_preferences();
    let project_default = personal
        .default_format
        .try_update(|draft| {
            draft.inheritance = crate::state::DrawingSheetInheritance::ProjectDefault;
            if let crate::state::AuthoredDrawingSheetSize::Custom { snapshot } =
                &mut draft.authored_size
            {
                // A project default is self-contained. Personal preset
                // identity is captured only when a sheet explicitly uses that
                // preset; the project's starting format retains exact
                // dimensions without depending on device-local authority.
                snapshot.preset_id = None;
                snapshot.source_preset_unavailable = false;
            }
        })
        .expect("validated personal drawing-sheet defaults can seed a project")
        .as_drawing_sheet_default();
    let mut settings = workspace
        .content
        .design_management
        .drawing_sheet_settings()
        .clone();
    settings.default_format = project_default;
    if settings != *workspace.content.design_management.drawing_sheet_settings() {
        let revision = workspace.content.design_management.revision();
        workspace
            .content
            .design_management
            .update_drawing_sheet_settings(revision, settings)
            .expect("a new project accepts its validated personal drawing-sheet default");
    }
}

/// The file name a save offers: the project's own file, the file the browser
/// opened it from, or else one named for the project, as New project names
/// the file it writes on the desktop. A project made in the browser has no
/// file until its first save, so that save is where its name comes from.
pub fn project_save_dialog_default_name(model: &Model, platform: &PlatformState) -> String {
    let project = &model.workspace.content.project;
    project
        .path
        .as_deref()
        .and_then(file_name_string)
        .or_else(|| platform.browser_project_save_name.clone())
        .unwrap_or_else(|| {
            let stem = project_file_stem(project.name());
            format!("{stem}.rspiceproj")
        })
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveRequestOutcome {
    CanonicalComplete,
    CanonicalPending(crate::product::TransactionId),
    CopyOnly,
    CopyPending,
    Cancelled,
    Failed(String),
}

impl SaveRequestOutcome {
    /// Whether the save began: it was neither cancelled nor refused.
    pub fn request_started(&self) -> bool {
        !matches!(self, Self::Cancelled | Self::Failed(_))
    }

    pub fn authorizes_immediate_destructive_action(&self) -> bool {
        matches!(self, Self::CanonicalComplete)
    }
}

/// A streamed mirror never acquires a canonical local binding implicitly.
/// Policy may authorize an explicit independent copy through Save As; it
/// never authorizes ordinary Save/Save All to retain or overwrite the mirror.
pub fn live_mirror_save_block(model: &Model, project_copy: bool) -> Option<&'static str> {
    let locks = &model.live_write_locks;
    if !locks.mirror {
        None
    } else if !locks.mirror_save_copy_allowed {
        Some("The live session's policy does not allow saving a copy of the host's project.")
    } else if !project_copy {
        Some("A live mirror cannot be saved in place. Use Save As to create an independent copy.")
    } else {
        None
    }
}

/// What a project save reads and writes: the lifecycle's parts, the status
/// bar it answers on, and the features' facts the design checks a save runs
/// read, taken when the save starts. A save changes none of those facts.
pub struct SaveParts<'a> {
    pub lifecycle: LifecycleParts<'a>,
    pub workbench: &'a mut WorkbenchSession,
    pub facts: SlotFacts,
}

impl LifecycleSource for SaveParts<'_> {
    fn lifecycle_view(&self) -> LifecycleView<'_> {
        self.lifecycle.lifecycle_view()
    }
}

impl LifecycleSourceMut for SaveParts<'_> {
    fn lifecycle_parts(&mut self) -> LifecycleParts<'_> {
        self.lifecycle.lifecycle_parts()
    }
}

/// A save the preference asks to be checked runs the model's design checks,
/// stating their prompt on the status bar.
impl LifecycleHost for SaveParts<'_> {
    fn run_active_design_checks(&mut self) -> Result<rspice_design::drc::DrcResult, String> {
        let (outcome, prompt) = self.lifecycle.model.run_active_design_checks(self.facts);
        if let Some(prompt) = prompt {
            self.workbench.prompt(prompt);
        }
        outcome
    }
}

/// Where a save writes on the desktop: refused for a live mirror, the open
/// project's own file, or the file the reader picks.
#[cfg(not(target_arch = "wasm32"))]
pub fn native_save_destination(
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    platform: &PlatformState,
) -> Result<(std::path::PathBuf, DestinationAuthority), SaveRequestOutcome> {
    if let Some(message) = live_mirror_save_block(model, false) {
        workbench.prompt(message);
        return Err(SaveRequestOutcome::Failed(message.to_owned()));
    }
    if let Some(path) =
        crate::workbench::lifecycle::project_lifecycle::canonical_native_path(platform)
    {
        return Ok((path, DestinationAuthority::Canonical));
    }
    let default_name = project_save_dialog_default_name(model, platform);
    match crate::io::show_save_project_dialog(Some(&default_name)) {
        Ok(path) => Ok((path, DestinationAuthority::UserSelected)),
        Err(ProjectIoError::Cancelled) => Err(SaveRequestOutcome::Cancelled),
        Err(error) => {
            let message = error.to_string();
            model.report_failure("Project save failed", message.clone());
            Err(SaveRequestOutcome::Failed(message))
        }
    }
}

/// Save `scope` to `path` under `authority`, then remember the file and
/// record the save, or answer why it failed.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_native_scope(
    mut parts: SaveParts<'_>,
    scope: SaveScope,
    path: &Path,
    authority: DestinationAuthority,
) -> Result<(), String> {
    // Read before the save, which forgets the sheets it writes with a symbol.
    let written_together =
        crate::workbench::lifecycle::project_lifecycle::documents_saved_with_their_sheets(
            &parts, scope,
        );
    // And the document a save of the one in front writes, named as its tab
    // names it: the project's name would claim a save of what it did not
    // write.
    let written_alone = (crate::workbench::lifecycle::project_lifecycle::effective_save_scope(
        parts.lifecycle.platform,
        scope,
    ) == SaveScope::ActiveDocument)
        .then(|| crate::workbench::lifecycle::project_lifecycle::active_document(&parts).label());
    // And the name, which a first save of a default-named project replaces.
    let name_before = parts
        .lifecycle
        .model
        .workspace
        .content
        .project
        .name()
        .to_owned();
    match crate::workbench::lifecycle::project_lifecycle::save_native(
        &mut parts, scope, path, authority,
    ) {
        Ok(()) => {
            let saved = documents_saved_together(&written_together)
                .or_else(|| written_alone.map(|document| format!("Saved {document}")))
                .unwrap_or_else(|| {
                    saved_prompt(
                        &name_before,
                        parts.lifecycle.model.workspace.content.project.name(),
                    )
                });
            parts.workbench.prompt(saved);
            let LifecycleParts {
                model, platform, ..
            } = parts.lifecycle;
            let canonical =
                crate::workbench::lifecycle::project_lifecycle::canonical_native_path(platform)
                    .unwrap_or_else(|| path.to_path_buf());
            platform.browser_project_save_name = None;
            remember_recent_file(
                model,
                platform,
                crate::services::recent_files::RecentKind::Project,
                &canonical,
            );
            model.record(
                LogSeverity::Info,
                LogSource::Studio,
                format!("Saved project: {}", canonical.display()),
            );
            Ok(())
        }
        Err(error) => {
            let message = error.to_string();
            // A file changed since this window opened it is a question, not a
            // failure: what differs is shown, and the reader chooses.
            if let Some(conflict) = crate::workbench::lifecycle::project_lifecycle::conflict_for(
                &parts.lifecycle,
                &error,
                path,
                authority,
            ) {
                parts.lifecycle.model.record(
                    LogSeverity::Warning,
                    LogSource::Studio,
                    format!(
                        "Not saved: {} changed on disk after this window opened it.",
                        path.display()
                    ),
                );
                parts.lifecycle.platform.project_lifecycle.save_conflict = Some(conflict);
                return Err(message);
            }
            report_lifecycle_error(
                parts.lifecycle.model,
                parts.workbench,
                error,
                "Project save failed",
            );
            Err(message)
        }
    }
}

/// What the status line says of a save: "Saved amp_v2". A first save that
/// named a default-named project after its file says so, with the name it
/// replaced.
pub fn saved_prompt(name_before: &str, name_after: &str) -> String {
    if name_before == name_after || name_before.trim().is_empty() {
        format!("Saved {name_after}")
    } else {
        format!("Saved {name_after}, named after its file (was \u{201c}{name_before}\u{201d})")
    }
}

/// What the status line says of a save that wrote a symbol and the sheets
/// its edits rewired with it: "Saved amp, top and filter", the symbol first,
/// each by the cell name its tab shows. `None` for a save of anything else.
#[cfg(not(target_arch = "wasm32"))]
fn documents_saved_together(
    documents: &[crate::workbench::lifecycle::project_lifecycle::ProjectDocumentId],
) -> Option<String> {
    use crate::workbench::lifecycle::project_lifecycle::ProjectDocumentId;

    let names: Vec<&str> = documents
        .iter()
        .filter_map(|document| match document {
            ProjectDocumentId::CellView(reference) => Some(reference.cell.as_str()),
            _ => None,
        })
        .collect();
    match names.as_slice() {
        [] | [_] => None,
        [first @ .., last] => Some(format!("Saved {} and {last}", first.join(", "))),
    }
}

/// Save `scope` through the browser, refused for a live mirror.
#[cfg(target_arch = "wasm32")]
pub fn save_scope_in_browser(parts: SaveParts<'_>, scope: SaveScope) -> SaveRequestOutcome {
    if let Some(message) = live_mirror_save_block(parts.lifecycle.model, false) {
        parts.workbench.prompt(message);
        return SaveRequestOutcome::Failed(message.to_owned());
    }
    start_browser_project_save(
        parts,
        scope,
        crate::workbench::lifecycle::project_lifecycle::BrowserSaveKind::Save,
    )
}

/// Save the project to a file the reader picks and carry on there: the same
/// project, saved to that file from then on. A browser without the file
/// picker downloads it and says so. Returns whether the save started.
#[cfg(target_arch = "wasm32")]
pub fn save_project_as_in_browser(parts: SaveParts<'_>) -> bool {
    start_browser_project_save(
        parts,
        SaveScope::AllDocuments,
        crate::workbench::lifecycle::project_lifecycle::BrowserSaveKind::SaveAs,
    )
    .request_started()
}

/// Save a copy of the project through the browser. Returns whether the save
/// started.
#[cfg(target_arch = "wasm32")]
pub fn save_project_copy_in_browser(parts: SaveParts<'_>) -> bool {
    start_browser_project_save(
        parts,
        SaveScope::AllDocuments,
        crate::workbench::lifecycle::project_lifecycle::BrowserSaveKind::Copy,
    )
    .request_started()
}

#[cfg(any(test, target_arch = "wasm32"))]
const fn browser_save_picker_is_safe(
    project_copy: bool,
    source_handle_id: Option<u64>,
    picker_supported: bool,
) -> bool {
    // A save picker is allowed to create or truncate the selected entry before
    // returning its handle. Consequently, `isSameEntry` is only a diagnostic
    // after selection; it cannot protect the active canonical file from a
    // project-copy picker. Use the copy-only download path whenever a live
    // canonical source handle exists.
    picker_supported && (!project_copy || source_handle_id.is_none())
}

#[cfg(any(test, target_arch = "wasm32"))]
fn accept_browser_canonical_display_name(
    current: &mut Option<String>,
    project_copy: bool,
    display_name: &str,
) {
    if !project_copy {
        *current = Some(display_name.to_owned());
    }
}

#[cfg(target_arch = "wasm32")]
fn start_browser_project_save(
    mut parts: SaveParts<'_>,
    scope: SaveScope,
    kind: crate::workbench::lifecycle::project_lifecycle::BrowserSaveKind,
) -> SaveRequestOutcome {
    use crate::workbench::lifecycle::project_lifecycle::BrowserSaveKind;

    let project_copy = kind == BrowserSaveKind::Copy;
    let suggested_name =
        project_save_dialog_default_name(parts.lifecycle.model, parts.lifecycle.platform);
    let mut prepared = match crate::workbench::lifecycle::project_lifecycle::prepare_browser_save(
        &mut parts,
        scope,
        kind,
        suggested_name,
    ) {
        Ok(prepared) => prepared,
        Err(error) => {
            let message = error.to_string();
            report_lifecycle_error(
                parts.lifecycle.model,
                parts.workbench,
                error,
                "Project save failed",
            );
            return SaveRequestOutcome::Failed(message);
        }
    };
    let LifecycleParts {
        model, platform, ..
    } = parts.lifecycle;

    let save_surface_supported = browser_save_picker_is_safe(
        project_copy,
        prepared.source_handle_id,
        if kind == BrowserSaveKind::Save {
            crate::workbench::lifecycle::project_lifecycle::browser_canonical_save_supported()
        } else {
            crate::workbench::lifecycle::project_lifecycle::browser_file_picker_supported()
        },
    );
    if prepared.handle_id.is_none()
        && prepared.save.intent().backend
            == crate::workbench::lifecycle::project_lifecycle::BrowserBindingBackend::ExternalFile
        && !save_surface_supported
    {
        let text = match String::from_utf8(prepared.save.take_bytes()) {
            Ok(text) => text,
            Err(error) => {
                crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(
                    platform,
                    prepared.save.transaction(),
                );
                model.report_failure(
                    "Project copy failed",
                    format!("the saved project was not UTF-8: {error}"),
                );
                return SaveRequestOutcome::Failed(format!(
                    "Serialized project was not UTF-8: {error}"
                ));
            }
        };
        let path = std::path::PathBuf::from(&prepared.suggested_name);
        match crate::workbench::browser::download::download_text_file(&path, &text) {
            Ok(()) => {
                crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(
                    platform,
                    prepared.save.transaction(),
                );
                match kind {
                    BrowserSaveKind::Copy => {
                        model.record(
                            LogSeverity::Info,
                            LogSource::Studio,
                            "Downloaded a copy of the project; the open project is unchanged.",
                        );
                    }
                    BrowserSaveKind::SaveAs => model.report_warning(
                        "Downloaded instead",
                        format!(
                            "This browser cannot save to a file you choose, so the project was \
                             downloaded as {}. The open project still saves where it did.",
                            prepared.suggested_name
                        ),
                    ),
                    BrowserSaveKind::Save => model.report_warning(
                        "Saved as a download instead",
                        "The project was downloaded as a copy, not saved; it still has unsaved \
                         changes.",
                    ),
                }
                return SaveRequestOutcome::CopyOnly;
            }
            Err(error) => {
                crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(
                    platform,
                    prepared.save.transaction(),
                );
                model.report_failure("Project download failed", error.clone());
                return SaveRequestOutcome::Failed(error);
            }
        }
    }

    let transaction = prepared.save.transaction();
    match crate::workbench::lifecycle::project_lifecycle::start_browser_project_write(
        prepared,
        !project_copy,
        move |prepared, result| {
            BROWSER_PROJECT_SAVE_RESULTS.with(|queue| {
                queue
                    .borrow_mut()
                    .push_back(BrowserProjectSaveCompletion { prepared, result });
            });
            crate::workbench::browser::file_import::request_browser_import_repaint();
        },
    ) {
        Ok(()) => {
            if project_copy {
                SaveRequestOutcome::CopyPending
            } else {
                SaveRequestOutcome::CanonicalPending(transaction)
            }
        }
        Err(error) => {
            let message = error.clone();
            crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(
                platform,
                transaction,
            );
            model.report_failure("Project save failed", error);
            SaveRequestOutcome::Failed(message)
        }
    }
}

#[cfg(target_arch = "wasm32")]
struct BrowserProjectSaveCompletion {
    prepared: crate::workbench::lifecycle::project_lifecycle::BrowserPreparedSave,
    result: crate::workbench::lifecycle::project_lifecycle::BrowserWriteResult,
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static BROWSER_PROJECT_SAVE_RESULTS: std::cell::RefCell<std::collections::VecDeque<BrowserProjectSaveCompletion>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

#[cfg(target_arch = "wasm32")]
pub fn poll_browser_project_save(mut parts: SaveParts<'_>) -> Option<SaveContinuationEvent> {
    let completion = BROWSER_PROJECT_SAVE_RESULTS.with(|queue| queue.borrow_mut().pop_front())?;
    let project_copy = completion.prepared.save.is_project_copy();
    let transaction = completion.prepared.save.transaction();
    let saved_scope = completion.prepared.save.scope();
    let saved_document = completion.prepared.save.saved_document().clone();
    let named_from = completion.prepared.named_from.clone();
    if !crate::workbench::lifecycle::project_lifecycle::browser_operation_context_is_current(
        parts.lifecycle.model,
        parts.lifecycle.platform,
        completion.prepared.save.context(),
    ) {
        let terminal = match &completion.result {
            crate::workbench::lifecycle::project_lifecycle::BrowserWriteResult::Saved { .. }
            | crate::workbench::lifecycle::project_lifecycle::BrowserWriteResult::SavedSessionOnly { .. } => {
                SaveContinuationEvent::PublishedButNotAdopted(
                    transaction,
                    "The project was saved after this tab lost control of it, so this tab did not take that save as its current version. Reopen the project before continuing."
                        .to_owned(),
                )
            }
            crate::workbench::lifecycle::project_lifecycle::BrowserWriteResult::Cancelled => {
                SaveContinuationEvent::Cancelled(transaction)
            }
            crate::workbench::lifecycle::project_lifecycle::BrowserWriteResult::ExternalChange { .. } => {
                SaveContinuationEvent::Conflict(transaction)
            }
            crate::workbench::lifecycle::project_lifecycle::BrowserWriteResult::Failed(error) => {
                SaveContinuationEvent::Failed(transaction, error.to_string())
            }
        };
        match &completion.result {
            crate::workbench::lifecycle::project_lifecycle::BrowserWriteResult::Saved {
                handle_id, ..
            }
            | crate::workbench::lifecycle::project_lifecycle::BrowserWriteResult::SavedSessionOnly {
                handle_id,
                ..
            } => crate::workbench::lifecycle::project_lifecycle::release_browser_handle_if_unowned(
                parts.lifecycle.platform,
                *handle_id,
            ),
            crate::workbench::lifecycle::project_lifecycle::BrowserWriteResult::Cancelled
            | crate::workbench::lifecycle::project_lifecycle::BrowserWriteResult::ExternalChange { .. }
            | crate::workbench::lifecycle::project_lifecycle::BrowserWriteResult::Failed(_) => {}
        }
        crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(
            parts.lifecycle.platform,
            transaction,
        );
        // A save always says how it ended, even one this tab no longer
        // takes: an action waiting on it hears only that it ended.
        match &terminal {
            SaveContinuationEvent::PublishedButNotAdopted(_, message) => {
                parts
                    .lifecycle
                    .model
                    .report_warning("Saved, but not taken here", message.clone());
            }
            SaveContinuationEvent::Conflict(_) => parts.lifecycle.model.report_failure(
                "Project save failed",
                "its file changed since it was opened here, so nothing was written.",
            ),
            SaveContinuationEvent::Failed(_, error) => parts
                .lifecycle
                .model
                .report_failure("Project save failed", error.clone()),
            _ => {}
        }
        return (!project_copy).then_some(terminal);
    }
    let mut continuation = None;
    match completion.result {
        crate::workbench::lifecycle::project_lifecycle::BrowserWriteResult::Saved {
            handle_id,
            binding_id,
            backend,
            project_id,
            generation,
            display_name,
            digest,
        } => match crate::workbench::lifecycle::project_lifecycle::complete_browser_save(
            &mut parts,
            completion.prepared,
            handle_id,
            rspice_project::lifecycle::BrowserSavePublication {
                receipt: rspice_project::persistence::BrowserBindingReceipt {
                    binding_id,
                    backend,
                    project_id,
                    accepted_generation: generation,
                    accepted_digest: digest,
                },
                display_name: display_name.clone(),
                durable: true,
            },
        ) {
            Ok(()) => {
                accept_browser_canonical_display_name(
                    &mut parts.lifecycle.platform.browser_project_save_name,
                    project_copy,
                    &display_name,
                );
                if !project_copy {
                    remember_browser_project(parts.lifecycle.model, parts.lifecycle.platform);
                }
                parts.lifecycle.model.record(
                    LogSeverity::Info,
                    LogSource::Studio,
                    if project_copy {
                        format!(
                            "Saved a copy of the project: {display_name}; the open project is \
                             unchanged."
                        )
                    } else {
                        format!("Saved project: {display_name}")
                    },
                );
                if !project_copy {
                    let name = parts.lifecycle.model.workspace.content.project.name();
                    parts
                        .workbench
                        .prompt(saved_prompt(named_from.as_deref().unwrap_or(name), name));
                    continuation = Some(canonical_save_continuation_event(
                        &parts,
                        transaction,
                        saved_scope,
                        &saved_document,
                    ));
                }
            }
            Err(error) => {
                let message = error.to_string().trim_end_matches('.').to_owned();
                report_lifecycle_error(
                    parts.lifecycle.model,
                    parts.workbench,
                    error,
                    "Project save did not finish",
                );
                if !project_copy {
                    continuation = Some(SaveContinuationEvent::PublishedButNotAdopted(
                        transaction,
                        format!(
                            "The project was saved, but this tab could not take the save as its current version: {message}. Reopen the project before continuing."
                        ),
                    ));
                }
            }
        },
        crate::workbench::lifecycle::project_lifecycle::BrowserWriteResult::SavedSessionOnly {
            handle_id,
            binding_id,
            backend,
            project_id,
            generation,
            display_name,
            digest,
            persistence_error,
        } => match crate::workbench::lifecycle::project_lifecycle::complete_browser_save(
            &mut parts,
            completion.prepared,
            handle_id,
            rspice_project::lifecycle::BrowserSavePublication {
                receipt: rspice_project::persistence::BrowserBindingReceipt {
                    binding_id,
                    backend,
                    project_id,
                    accepted_generation: generation,
                    accepted_digest: digest,
                },
                display_name: display_name.clone(),
                durable: false,
            },
        ) {
            Ok(()) => {
                accept_browser_canonical_display_name(
                    &mut parts.lifecycle.platform.browser_project_save_name,
                    project_copy,
                    &display_name,
                );
                if project_copy {
                    parts.lifecycle.model.record(
                        LogSeverity::Warning,
                        LogSource::Studio,
                        format!(
                            "Saved a copy of the project: {display_name}; browser storage was \
                             unavailable: {persistence_error}"
                        ),
                    );
                } else {
                    parts.lifecycle.model.report_warning(
                        "Project will not reopen on restart",
                        format!(
                            "Saved {display_name}, but browser storage failed: \
                             {persistence_error}"
                        ),
                    );
                }
                if !project_copy {
                    continuation = Some(canonical_save_continuation_event(
                        &parts,
                        transaction,
                        saved_scope,
                        &saved_document,
                    ));
                }
            }
            Err(error) => {
                let message = error.to_string().trim_end_matches('.').to_owned();
                report_lifecycle_error(
                    parts.lifecycle.model,
                    parts.workbench,
                    error,
                    "Project save did not finish",
                );
                if !project_copy {
                    continuation = Some(SaveContinuationEvent::PublishedButNotAdopted(
                        transaction,
                        format!(
                            "The project was saved, but this tab could not take the save as its current version: {message}. Reopen the project before continuing."
                        ),
                    ));
                }
            }
        },
        crate::workbench::lifecycle::project_lifecycle::BrowserWriteResult::Cancelled => {
            crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(
                parts.lifecycle.platform,
                transaction,
            );
            if !project_copy {
                continuation = Some(SaveContinuationEvent::Cancelled(transaction));
            }
        }
        crate::workbench::lifecycle::project_lifecycle::BrowserWriteResult::ExternalChange {
            observed_digest,
        } => {
            crate::workbench::lifecycle::project_lifecycle::record_browser_save_conflict(
                parts.lifecycle.model,
                parts.lifecycle.platform,
                &completion.prepared,
                observed_digest,
            );
            crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(
                parts.lifecycle.platform,
                transaction,
            );
            parts.lifecycle.model.report_failure(
                "Project save failed",
                "its file changed since it was opened here, so nothing was written. Keep the \
                 work here with Save as, or reopen the file from the recent list to take its \
                 changes.",
            );
            if !project_copy {
                continuation = Some(SaveContinuationEvent::Conflict(transaction));
            }
        }
        crate::workbench::lifecycle::project_lifecycle::BrowserWriteResult::Failed(error) => {
            crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(
                parts.lifecycle.platform,
                transaction,
            );
            parts
                .lifecycle
                .model
                .report_failure("Project save failed", error.to_string());
            if !project_copy {
                continuation = Some(SaveContinuationEvent::Failed(
                    transaction,
                    error.to_string(),
                ));
            }
        }
    }
    continuation
}

#[cfg(target_arch = "wasm32")]
fn canonical_save_continuation_event(
    parts: &SaveParts<'_>,
    transaction: crate::product::TransactionId,
    scope: SaveScope,
    saved_document: &crate::workbench::lifecycle::project_lifecycle::ProjectDocumentId,
) -> SaveContinuationEvent {
    if crate::workbench::lifecycle::project_lifecycle::saved_snapshot_authorizes_continuation(
        parts,
        scope,
        saved_document,
    ) {
        SaveContinuationEvent::Saved(transaction)
    } else {
        SaveContinuationEvent::SavedWithNewerChanges(transaction)
    }
}

#[cfg(target_arch = "wasm32")]
pub fn browser_file_operation_label(platform: &PlatformState) -> Option<String> {
    if let Some(kind) = crate::workbench::browser::file_import::active_text_import_kind() {
        return Some(format!(
            "Waiting for the browser {} picker or permission request to finish.",
            kind.label()
        ));
    }
    crate::workbench::lifecycle::project_lifecycle::operation_in_progress(platform)
        .then(|| "Waiting for the browser project file or permission request to finish.".to_owned())
}

/// Cancel app-side authority for an unresolved browser file operation. The
/// underlying JavaScript promise may still resolve, but transaction and import
/// lease generations make that completion unable to mutate current state.
#[cfg(target_arch = "wasm32")]
pub fn cancel_pending_browser_file_operation(
    platform: &mut PlatformState,
    workbench: &mut WorkbenchSession,
) -> bool {
    let import_cancelled =
        crate::workbench::browser::file_import::cancel_active_text_import().is_some();
    let lifecycle_cancelled =
        crate::workbench::lifecycle::project_lifecycle::cancel_pending_browser_operation(platform);
    let continuation_cancelled = workbench
        .confirmation_dialog
        .cancel_awaiting_canonical_save();
    let cancelled = import_cancelled || lifecycle_cancelled || continuation_cancelled;
    if cancelled {
        workbench.prompt("Cancelled the browser file operation.");
    }
    cancelled
}

/// Say how the reverted document's revert went: record it, or answer the
/// refusal or failure. Returns whether it was reverted.
pub fn report_revert(
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    token: &crate::workbench::lifecycle::project_lifecycle::RevertReviewToken,
    reverted: Result<(), ProjectLifecycleError>,
) -> bool {
    match reverted {
        Ok(()) => {
            // Said where Save says "Saved", so the line never keeps the
            // edit the revert just took back.
            workbench.prompt(format!("Reverted {}", token.document_label()));
            model.record(
                LogSeverity::Info,
                LogSource::Studio,
                format!("Reverted {}.", token.document_label()),
            );
            true
        }
        Err(error) => {
            report_lifecycle_error(model, workbench, error, "Revert failed");
            false
        }
    }
}

/// Whether Projects and files ▸ On startup keeps the project the restored
/// session reopened: it does when the reader reopens the last project, and
/// there is nothing to close when no project was reopened.
#[cfg(not(target_arch = "wasm32"))]
pub fn startup_keeps_project(model: &Model, platform: &PlatformState) -> bool {
    model.preferences.reopen_last_project() || !platform.project_lifecycle.is_open()
}

/// Record why "Start with no project" left the reopened project open: it has
/// unsaved changes.
#[cfg(not(target_arch = "wasm32"))]
pub fn report_startup_project_kept(model: &mut Model, platform: &PlatformState) {
    if platform.project_lifecycle.accepted().is_some() {
        model.record(
            LogSeverity::Info,
            LogSource::Studio,
            "The last project was reopened because it has unsaved changes.",
        );
    }
}

/// Refuse to close the open project while a run is in progress, answering
/// the gesture with the refusal. Returns whether it refused.
pub fn refuse_project_close(model: &mut Model, workbench: &mut WorkbenchSession) -> bool {
    if model.simulation.execution.has_active_execution() {
        report_lifecycle_error(
            model,
            workbench,
            ProjectLifecycleError::ActiveRun,
            "Close project blocked",
        );
        return true;
    }
    false
}

/// The empty project a close leaves open, built off to the side, with the
/// announcement that retires the closed project's execution context.
pub struct ClosedProject {
    pub library_manager: crate::state::LibraryManager,
    pub workspace: crate::state::ProjectWorkspace,
    pub announcement: String,
}

/// Build the empty project a close of the open one leaves behind.
pub fn build_closed_project(model: &Model) -> ClosedProject {
    let announcement = format!(
        "Closed project {}.",
        model.workspace.content.project.display_name()
    );
    let mut library_manager = crate::state::LibraryManager::with_primitives();
    let workspace = crate::state::ProjectWorkspace::new_bootstrapped(&mut library_manager);
    ClosedProject {
        library_manager,
        workspace,
        announcement,
    }
}

/// Give the empty project a close leaves open the session's first plan and
/// the session's PDK model catalog, restored again. It has never been
/// saved, so it has no browser save name. Returns why the catalog could not
/// be restored, reported once the close has stated itself.
pub fn settle_closed_project(model: &mut Model, platform: &mut PlatformState) -> Vec<String> {
    model.sim_setup =
        crate::workbench::app_state::SimSetupState::new_with_user_preferences(&model.preferences);
    let restored_model_catalog =
        crate::workbench::app_state::restore_session_model_library_manager(&mut model.pdk_config);
    let (model_library_manager, model_restore_errors) = match restored_model_catalog {
        Ok((manager, _loaded)) => (manager, Vec::new()),
        Err(errors) => (
            crate::workbench::app_state::default_model_library_manager(),
            errors,
        ),
    };
    model.model_library_manager = model_library_manager;
    platform.browser_project_save_name = None;
    model_restore_errors
}

/// A project read for opening, validated and taken apart before it replaces
/// the open one.
pub struct LoadedProject {
    /// Retires the replaced project's execution context.
    pub announcement: String,
    pub install: LoadedProjectInstall,
    pub restore: LoadedProjectRestore,
}

/// What a loaded project installs as the open one.
pub struct LoadedProjectInstall {
    library_manager: crate::state::LibraryManager,
    workspace: crate::state::ProjectWorkspace,
    sim_setup: crate::workbench::app_state::SimSetupState,
    model_library_manager: crate::state::model_library::ModelLibraryManager,
    library_files: rspice_app_state::workbench::app_state::model::LibraryFileSession,
}

/// What a loaded project brings back once it is installed.
pub struct LoadedProjectRestore {
    simulation_results: crate::io::ProjectSimulationResults,
    result_signal_sets: Vec<crate::state::result_presentation::SignalSet>,
    accepted_baseline: ProjectSnapshot,
    simulation_results_warning: Option<String>,
    workspace_migration_warning: Option<String>,
    execution_warnings: Vec<String>,
}

/// Validate a project read for opening against the replacement
/// `transaction` reserved for it, restore the execution context it was
/// saved with, and settle where it saves next. A refusal ends the
/// transaction and answers the open, and nothing is installed.
pub fn prepare_loaded_project(
    lifecycle: crate::workbench::lifecycle::project_lifecycle::LifecycleParts<'_>,
    workbench: &mut WorkbenchSession,
    mut project: ProjectSnapshot,
    origin: ProjectLoadOrigin<'_>,
    transaction: crate::product::TransactionId,
) -> Option<LoadedProject> {
    if let Err(error) = crate::workbench::lifecycle::project_lifecycle::validate_project_replacement(
        &lifecycle,
        transaction,
    ) {
        #[cfg(target_arch = "wasm32")]
        crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(
            lifecycle.platform,
            transaction,
        );
        #[cfg(not(target_arch = "wasm32"))]
        crate::workbench::lifecycle::project_lifecycle::cancel_transaction(lifecycle.platform);
        report_lifecycle_error(lifecycle.model, workbench, error, "Project open blocked");
        return None;
    }
    let crate::workbench::lifecycle::project_lifecycle::LifecycleParts {
        model, platform, ..
    } = lifecycle;
    let accepted_execution_context = project.file.execution_context.clone();
    let (simulation_plan, model_library_manager, mut execution_warnings) = match project
        .file
        .execution_context
        .take()
    {
        Some(context) => match crate::io::restore_execution_context(context) {
            Ok(restored) => restored,
            Err(error) => {
                model.report_failure(
                    "Project open failed",
                    format!("its saved simulation setup is invalid: {error}"),
                );
                #[cfg(target_arch = "wasm32")]
                crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(
                    platform,
                    transaction,
                );
                #[cfg(not(target_arch = "wasm32"))]
                crate::workbench::lifecycle::project_lifecycle::cancel_transaction(platform);
                return None;
            }
        },
        None => {
            let (manager, mut warnings) =
                match crate::workbench::app_state::restore_session_model_library_manager(
                    &mut model.pdk_config,
                ) {
                    Ok((manager, loaded)) => (
                        manager,
                        vec![format!(
                            "This project has no saved simulation setup, so it starts on a Transient analysis with the {loaded} model librar{} from PDK and model paths\u{2026}.",
                            if loaded == 1 { "y" } else { "ies" }
                        )],
                    ),
                    Err(errors) => {
                        let mut warnings = vec![
                                "This project has no saved simulation setup, so it starts on a Transient analysis with the built-in models."
                                    .to_owned(),
                            ];
                        warnings.extend(errors.into_iter().map(|error| {
                                format!(
                                    "A model library from PDK and model paths\u{2026} could not be read: {error}"
                                )
                            }));
                        (
                            crate::workbench::app_state::default_model_library_manager(),
                            warnings,
                        )
                    }
                };
            if manager.library_count() == 0 {
                warnings.push(
                    "The restored model catalog is empty; simulation model binding is unavailable"
                        .to_owned(),
                );
            }
            (
                crate::workbench::app_state::SimSetupState::new_with_user_preferences(
                    &model.preferences,
                ),
                manager,
                warnings,
            )
        }
    };
    project.ensure_library_model();
    match origin {
        #[cfg(not(target_arch = "wasm32"))]
        ProjectLoadOrigin::PersistentPath(_) => {
            platform.browser_project_save_name = None;
        }
        ProjectLoadOrigin::LiveSession(_) => {
            // The host's on-disk location is meaningless on this machine and
            // must never become a save target here.
            project.file.workspace.project.path = None;
            platform.browser_project_save_name = None;
        }
        #[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
        ProjectLoadOrigin::BrowserImport(name) | ProjectLoadOrigin::BrowserCanonical(name) => {
            project.file.workspace.project.path = None;
            platform.browser_project_save_name = Some(name.to_string());
        }
    }
    // Libraries kept in folders of their own are read before anything is
    // installed, so the open project and its saved baseline both hold them.
    // Edits a recovered copy holds go over them afterwards, as unsaved work.
    let unsaved_library_files = std::mem::take(&mut project.file.unsaved_library_files);
    let mut library_files = model.read_referenced_libraries(&mut project.file);
    execution_warnings.extend(not_reopened_warning(
        &crate::workbench::app_state::model::close_views_of_unread_libraries(
            &mut project.file,
            &library_files,
        ),
    ));
    let mut accepted_baseline = project.clone();
    accepted_baseline.file.execution_context = accepted_execution_context;
    model.restore_unsaved_library_files(
        &mut project.file,
        &mut library_files,
        unsaved_library_files,
    );
    let announcement = format!(
        "{} {} ({}).",
        origin.success_prefix(),
        project.file.workspace.project.display_name(),
        origin.display_label()
    );
    Some(LoadedProject {
        announcement,
        install: LoadedProjectInstall {
            library_manager: project.file.libraries,
            workspace: crate::state::ProjectWorkspace::from_parts(
                project.file.workspace,
                project.workspace_session,
            ),
            sim_setup: simulation_plan,
            model_library_manager,
            library_files,
        },
        restore: LoadedProjectRestore {
            simulation_results: project.file.simulation_results,
            result_signal_sets: project.file.result_signal_sets,
            accepted_baseline,
            simulation_results_warning: project.file.simulation_results_warning,
            workspace_migration_warning: project.file.workspace_migration_warning,
            execution_warnings,
        },
    })
}

/// What the open says of the views it did not reopen, each of a library it
/// could not read.
fn not_reopened_warning(closed: &[crate::state::CellViewRef]) -> Option<String> {
    if closed.is_empty() {
        return None;
    }
    let views = closed
        .iter()
        .map(crate::state::CellViewRef::display_path)
        .collect::<Vec<_>>()
        .join(", ");
    let libraries = closed
        .iter()
        .map(|view| format!("'{}'", view.library))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let (libraries, them) = match libraries.as_slice() {
        [one] => (format!("library {one}"), "it"),
        many => (format!("libraries {}", many.join(", ")), "them"),
    };
    Some(format!(
        "Did not reopen {views}: {libraries} could not be read. Relink {them} under Project \u{00b7} Dependencies."
    ))
}

/// Make a loaded project's libraries, workspace, plan and model catalog the
/// open ones.
pub fn install_loaded_project(model: &mut Model, install: LoadedProjectInstall) {
    model.library_manager = install.library_manager;
    model.workspace = install.workspace;
    model.sim_setup = install.sim_setup;
    model.model_library_manager = install.model_library_manager;
    model.release_library_locks();
    model.library_files = install.library_files;
    // Who else holds each library file is read once the project is open.
    model.check_library_files();
}

/// What an installed project's restore leaves for the shell and the report.
pub struct OpenedProject {
    pub result_signal_sets: Vec<crate::state::result_presentation::SignalSet>,
    pub accepted_baseline: ProjectSnapshot,
    pub report: OpenedProjectReport,
}

/// What an opened project has to say once it is open.
pub struct OpenedProjectReport {
    technology_block: Option<String>,
    workspace_migration_warning: Option<String>,
    simulation_results_warning: Option<String>,
    execution_warnings: Vec<String>,
}

/// Restore an installed project's simulation: a fresh simulation state, the
/// technology gate asked of the installed project, then the results it was
/// saved with.
pub fn restore_loaded_simulation(
    model: &mut Model,
    restore: LoadedProjectRestore,
) -> OpenedProject {
    let LoadedProjectRestore {
        simulation_results,
        result_signal_sets,
        accepted_baseline,
        mut simulation_results_warning,
        workspace_migration_warning,
        execution_warnings,
    } = restore;
    model.simulation = crate::state::SimulationState::default();
    // Asked of the one gate a run asks: a project with no technology runs
    // whatever its plan does not need one for. Asking whether it had a
    // binding at all told every such project its runs were blocked, and they
    // were not.
    let technology_block = model
        .technology_inputs()
        .technology_gate_block_reason()
        .err();
    if let Err(error) =
        crate::io::restore_simulation_results(simulation_results, &mut model.simulation)
        && simulation_results_warning.is_none()
    {
        simulation_results_warning = Some(format!(
            "Simulation results were not restored because their persisted data is invalid: {error}"
        ));
    }
    OpenedProject {
        result_signal_sets,
        accepted_baseline,
        report: OpenedProjectReport {
            technology_block,
            workspace_migration_warning,
            simulation_results_warning,
            execution_warnings,
        },
    }
}

/// Report an opened project: remember the file it came from, then say why
/// its runs are blocked, what its load lost, and what its plan's migration
/// dropped.
pub fn report_opened_project(
    model: &mut Model,
    platform: &mut PlatformState,
    origin: ProjectLoadOrigin<'_>,
    report: OpenedProjectReport,
) {
    if let Some(path) = origin.recent_path() {
        remember_recent_file(
            model,
            platform,
            crate::services::recent_files::RecentKind::Project,
            path,
        );
    }
    let not_installed = model
        .workspace
        .content
        .project
        .technology_binding()
        .and_then(|binding| model.technology_not_installed(binding));
    if let Some(notice) = not_installed {
        model.record(LogSeverity::Warning, LogSource::Studio, notice);
    } else if let Some(error) = report.technology_block {
        model.record(
            LogSeverity::Warning,
            LogSource::Studio,
            format!(
                "Simulation is blocked for this project: {error}. Attach a validated PDK \
                 revision under Project \u{00b7} Dependencies."
            ),
        );
    }
    for warning in report
        .workspace_migration_warning
        .into_iter()
        .chain(report.simulation_results_warning)
        .chain(report.execution_warnings)
    {
        model.record(LogSeverity::Warning, LogSource::Studio, warning);
    }
}

/// Outcome of applying a live-session host's project snapshot.
pub enum LiveProjectApply {
    Applied,
    /// A local run or lifecycle transaction owns the project right now;
    /// the caller re-applies once it clears.
    RetryLater,
    Rejected,
}

#[cfg(target_arch = "wasm32")]
#[derive(Debug)]
enum BrowserProjectImportResult {
    Transaction(BrowserProjectImportCompletion),
    CanonicalPromoted {
        context: crate::workbench::lifecycle::project_lifecycle::BrowserOperationContext,
        handle_id: u64,
        display_name: String,
        result: Result<(), String>,
    },
}

#[cfg(target_arch = "wasm32")]
#[derive(Debug)]
struct BrowserProjectImportCompletion {
    transaction: crate::product::TransactionId,
    context: crate::workbench::lifecycle::project_lifecycle::BrowserOperationContext,
    import_token: crate::workbench::browser::file_import::TextImportToken,
    payload: BrowserProjectImportPayload,
}

#[cfg(target_arch = "wasm32")]
#[derive(Debug)]
enum BrowserProjectImportPayload {
    Cancelled,
    Failed(String),
    Canonical(crate::workbench::lifecycle::project_lifecycle::BrowserOpenResult),
    Loaded(crate::workbench::browser::file_import::PickedTextFile),
    /// A recent project the browser keeps, read through its stored handle.
    Reopened {
        recent: std::path::PathBuf,
        result: crate::workbench::lifecycle::project_lifecycle::BrowserReopenResult,
    },
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static BROWSER_PROJECT_IMPORT_RESULTS: std::cell::RefCell<std::collections::VecDeque<BrowserProjectImportResult>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

#[cfg(target_arch = "wasm32")]
pub fn start_browser_project_import(
    transaction: crate::product::TransactionId,
    context: crate::workbench::lifecycle::project_lifecycle::BrowserOperationContext,
) -> Result<(), String> {
    let import_token = crate::workbench::browser::file_import::try_begin_text_import(
        crate::workbench::browser::file_import::BrowserTextImportKind::Project,
    )?;

    if crate::workbench::lifecycle::project_lifecycle::browser_open_file_picker_supported() {
        let canonical_context = context.clone();
        let started =
            crate::workbench::lifecycle::project_lifecycle::start_browser_open(move |result| {
                BROWSER_PROJECT_IMPORT_RESULTS.with(|queue| {
                    queue
                        .borrow_mut()
                        .push_back(BrowserProjectImportResult::Transaction(
                            BrowserProjectImportCompletion {
                                transaction,
                                context: canonical_context,
                                import_token,
                                payload: BrowserProjectImportPayload::Canonical(result),
                            },
                        ));
                });
                crate::workbench::browser::file_import::request_browser_import_repaint();
            });
        match started {
            Ok(()) => return Ok(()),
            Err(error) => {
                log::warn!(
                    "File System Access project open could not start; using the import-only picker fallback: {error}"
                );
            }
        }
    }

    crate::workbench::browser::file_import::pick_text_file(
        crate::io::project_io::PROJECT_FILTER.0,
        crate::io::project_io::PROJECT_FILTER.1,
        move |result| {
            let payload = match result {
                Ok(Some(file)) => BrowserProjectImportPayload::Loaded(file),
                Ok(None) => BrowserProjectImportPayload::Cancelled,
                Err(error) => BrowserProjectImportPayload::Failed(error),
            };
            BROWSER_PROJECT_IMPORT_RESULTS.with(|queue| {
                queue
                    .borrow_mut()
                    .push_back(BrowserProjectImportResult::Transaction(
                        BrowserProjectImportCompletion {
                            transaction,
                            context,
                            import_token,
                            payload,
                        },
                    ));
            });
        },
    );
    Ok(())
}

/// Reopen a recent project the browser keeps, through the file handle it
/// kept: the browser asks the reader's permission to read the file where it
/// must, and the project opens as the file is now.
#[cfg(target_arch = "wasm32")]
pub fn start_browser_recent_open(
    transaction: crate::product::TransactionId,
    context: crate::workbench::lifecycle::project_lifecycle::BrowserOperationContext,
    recent: &crate::services::recent_files::BrowserRecent,
) -> Result<(), String> {
    let import_token = crate::workbench::browser::file_import::try_begin_text_import(
        crate::workbench::browser::file_import::BrowserTextImportKind::Project,
    )?;
    let path = recent.path();
    crate::workbench::lifecycle::project_lifecycle::start_browser_binding_reopen(
        recent.binding_id,
        move |result| {
            BROWSER_PROJECT_IMPORT_RESULTS.with(|queue| {
                queue
                    .borrow_mut()
                    .push_back(BrowserProjectImportResult::Transaction(
                        BrowserProjectImportCompletion {
                            transaction,
                            context,
                            import_token,
                            payload: BrowserProjectImportPayload::Reopened {
                                recent: path,
                                result,
                            },
                        },
                    ));
            });
            crate::workbench::browser::file_import::request_browser_import_repaint();
        },
    );
    Ok(())
}

/// The recent entry the open project is listed under in the browser, once
/// the browser keeps its binding.
#[cfg(target_arch = "wasm32")]
pub fn browser_recent_of_open_project(
    platform: &PlatformState,
) -> Option<crate::services::recent_files::BrowserRecent> {
    use crate::services::recent_files::{BrowserRecent, BrowserStore};
    use crate::workbench::lifecycle::project_lifecycle::BrowserBindingBackend;

    let PersistenceBinding::Browser { binding, .. } = platform.project_lifecycle.binding()?;
    let receipt = binding.durable_receipt()?;
    Some(BrowserRecent {
        store: match receipt.backend {
            BrowserBindingBackend::ExternalFile => BrowserStore::File,
            BrowserBindingBackend::Opfs => BrowserStore::Storage,
        },
        binding_id: receipt.binding_id,
        file_name: binding.display_name.clone(),
    })
}

/// Remember the open project as a recent project once the browser keeps its
/// binding, so the list can reopen it through the handle it kept.
#[cfg(target_arch = "wasm32")]
fn remember_browser_project(model: &Model, platform: &mut PlatformState) {
    if let Some(recent) = browser_recent_of_open_project(platform) {
        remember_recent_file(
            model,
            platform,
            crate::services::recent_files::RecentKind::Project,
            &recent.path(),
        );
    }
}

/// A project the browser read for opening, for the shell to apply.
#[cfg(target_arch = "wasm32")]
pub enum BrowserProjectOpen {
    /// A copy imported from a file the reader picked.
    Import {
        project: ProjectSnapshot,
        name: String,
        transaction: crate::product::TransactionId,
    },
    /// The project a browser binding opened, saved back through it.
    Canonical(BrowserCanonicalOpen),
}

/// A project a browser binding opened, with the binding it saves through.
#[cfg(target_arch = "wasm32")]
pub struct BrowserCanonicalOpen {
    pub project: ProjectSnapshot,
    pub display_name: String,
    pub handle_id: u64,
    pub binding: PersistenceBinding,
    pub transaction: crate::product::TransactionId,
}

/// Take the next project the browser finished reading or promoting, if
/// any. A read that is stale, cancelled or failed ends its transaction and
/// opens nothing; a promotion records whether the project will reopen.
#[cfg(target_arch = "wasm32")]
pub(crate) fn poll_browser_project_import(
    model: &mut Model,
    platform: &mut PlatformState,
) -> Option<BrowserProjectOpen> {
    let event = BROWSER_PROJECT_IMPORT_RESULTS.with(|queue| queue.borrow_mut().pop_front())?;
    match event {
        BrowserProjectImportResult::CanonicalPromoted {
            context,
            handle_id,
            display_name,
            result,
        } => {
            if crate::workbench::lifecycle::project_lifecycle::complete_browser_binding_promotion(
                model, platform, &context, handle_id, &result,
            ) {
                match result {
                    Ok(()) => {
                        remember_browser_project(model, platform);
                        model.record(
                            LogSeverity::Info,
                            LogSource::Studio,
                            format!("{display_name} will reopen when the browser restarts."),
                        );
                    }
                    Err(error) => model.report_warning(
                        "Project will not reopen on restart",
                        format!(
                            "{display_name} will not reopen when the browser restarts: browser \
                             storage failed: {error}"
                        ),
                    ),
                };
            }
            None
        }
        BrowserProjectImportResult::Transaction(completion) => {
            let transaction = completion.transaction;
            if !crate::workbench::lifecycle::project_lifecycle::browser_operation_context_is_current(
                model,
                platform,
                &completion.context,
            ) {
                if let BrowserProjectImportPayload::Canonical(
                    crate::workbench::lifecycle::project_lifecycle::BrowserOpenResult::Opened {
                        handle_id,
                        ..
                    },
                )
                | BrowserProjectImportPayload::Reopened {
                    result:
                        crate::workbench::lifecycle::project_lifecycle::BrowserReopenResult::Opened {
                            handle_id,
                            ..
                        },
                    ..
                } = &completion.payload
                {
                    crate::workbench::lifecycle::project_lifecycle::release_browser_handle(
                        *handle_id,
                    );
                }
                finish_browser_project_import(completion.import_token);
                crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(
                    platform,
                    transaction,
                );
                return None;
            }
            match completion.payload {
                BrowserProjectImportPayload::Cancelled => {
                    finish_browser_project_import(completion.import_token);
                    crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(
                        platform,
                        transaction,
                    );
                    None
                }
                BrowserProjectImportPayload::Failed(error) => {
                    finish_browser_project_import(completion.import_token);
                    crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(
                        platform,
                        transaction,
                    );
                    model.report_failure("Project open failed", error);
                    None
                }
                BrowserProjectImportPayload::Loaded(file) => {
                    finish_browser_project_import(completion.import_token);
                    match crate::io::project_io::load_project_text(&file.contents, None) {
                        Ok(project) => Some(BrowserProjectOpen::Import {
                            project,
                            name: file.name,
                            transaction,
                        }),
                        Err(error) => {
                            crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(
                                platform,
                                transaction,
                            );
                            model.report_failure_with_cause(
                                "Project open failed",
                                error.to_string(),
                                error.cause(),
                            );
                            None
                        }
                    }
                }
                BrowserProjectImportPayload::Canonical(result) => {
                    finish_browser_project_import(completion.import_token);
                    prepare_browser_canonical_open(model, platform, transaction, result)
                        .map(BrowserProjectOpen::Canonical)
                }
                BrowserProjectImportPayload::Reopened { recent, result } => {
                    finish_browser_project_import(completion.import_token);
                    prepare_browser_recent_open(model, platform, transaction, &recent, result)
                        .map(BrowserProjectOpen::Canonical)
                }
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn finish_browser_project_import(token: crate::workbench::browser::file_import::TextImportToken) {
    let _ = crate::workbench::browser::file_import::finish_text_import(token);
}

/// Open the project the browser's binding read, ending the transaction and
/// answering the open when it cannot be read.
#[cfg(target_arch = "wasm32")]
fn prepare_browser_canonical_open(
    model: &mut Model,
    platform: &mut PlatformState,
    transaction: crate::product::TransactionId,
    result: crate::workbench::lifecycle::project_lifecycle::BrowserOpenResult,
) -> Option<BrowserCanonicalOpen> {
    let crate::workbench::lifecycle::project_lifecycle::BrowserOpenResult::Opened {
        handle_id,
        display_name,
        bytes,
    } = result
    else {
        match result {
            crate::workbench::lifecycle::project_lifecycle::BrowserOpenResult::Cancelled => {
                crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(
                    platform,
                    transaction,
                );
            }
            crate::workbench::lifecycle::project_lifecycle::BrowserOpenResult::Failed(error) => {
                crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(
                    platform,
                    transaction,
                );
                model.report_failure("Project open failed", error.to_string());
            }
            crate::workbench::lifecycle::project_lifecycle::BrowserOpenResult::Opened {
                ..
            } => unreachable!(),
        }
        return None;
    };
    let (project, binding) = match rspice_project::persistence::browser::BrowserBinding::open(
        bytes,
        display_name.clone(),
        crate::state::workspace::WorkspaceSourceFiles,
    ) {
        Ok((project, binding)) => (ProjectSnapshot::from_decoded(project), binding),
        Err(error) => {
            crate::workbench::lifecycle::project_lifecycle::release_browser_handle(handle_id);
            crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(
                platform,
                transaction,
            );
            model.report_failure("Project open failed", error.to_string());
            return None;
        }
    };
    Some(BrowserCanonicalOpen {
        project,
        display_name,
        handle_id,
        binding: PersistenceBinding::Browser { handle_id, binding },
        transaction,
    })
}

/// Open the recent project the browser read through its stored handle. One
/// it no longer keeps, or whose file is gone, marks its row missing and says
/// how to go on; one the reader would not let it read opens nothing.
#[cfg(target_arch = "wasm32")]
fn prepare_browser_recent_open(
    model: &mut Model,
    platform: &mut PlatformState,
    transaction: crate::product::TransactionId,
    recent: &Path,
    result: crate::workbench::lifecycle::project_lifecycle::BrowserReopenResult,
) -> Option<BrowserCanonicalOpen> {
    use crate::workbench::lifecycle::project_lifecycle::BrowserReopenResult;

    let name = recent.file_stem().map_or_else(
        || recent.display().to_string(),
        |stem| stem.to_string_lossy().into_owned(),
    );
    let refused = match result {
        BrowserReopenResult::Opened {
            handle_id,
            binding,
            bytes,
        } => {
            let refused = match rspice_project::persistence::browser::BrowserBinding::open(
                bytes,
                binding.display_name.clone(),
                crate::state::workspace::WorkspaceSourceFiles,
            ) {
                Ok((project, _))
                    if project.file.workspace.project.id().to_string()
                        == binding.receipt.project_id =>
                {
                    crate::services::recent_files::mark_missing(
                        &mut platform.recent_files,
                        recent,
                        false,
                    );
                    return Some(BrowserCanonicalOpen {
                        project: ProjectSnapshot::from_decoded(project),
                        display_name: binding.display_name.clone(),
                        handle_id,
                        binding: PersistenceBinding::Browser { handle_id, binding },
                        transaction,
                    });
                }
                Ok(_) => format!(
                    "{} now holds another project. Open it with Open project.",
                    binding.display_name
                ),
                Err(error) => format!("{} could not be read: {error}", binding.display_name),
            };
            crate::workbench::lifecycle::project_lifecycle::release_browser_handle(handle_id);
            refused
        }
        BrowserReopenResult::Missing(reason) => {
            crate::services::recent_files::mark_missing(&mut platform.recent_files, recent, true);
            format!(
                "{}: {reason}. Open the file again with Open project, or remove it from the \
                 recent list.",
                recent
                    .file_name()
                    .map_or_else(|| name.clone(), |file| file.to_string_lossy().into_owned())
            )
        }
        BrowserReopenResult::Denied(reason) => reason,
        BrowserReopenResult::Failed(reason) => reason,
    };
    crate::workbench::lifecycle::project_lifecycle::cancel_transaction_if(platform, transaction);
    model.report_failure(format!("Could not open {name}"), refused);
    None
}

/// Settle a browser binding's open once the shell has applied it: an open
/// that failed lets the browser's handle go, and an accepted one promotes
/// its binding record so it reopens when the browser restarts. Returns
/// whether the project opened.
#[cfg(target_arch = "wasm32")]
pub fn settle_browser_canonical_open(
    model: &Model,
    platform: &mut PlatformState,
    opened: bool,
    handle_id: u64,
    display_name: String,
    binding: PersistenceBinding,
) -> bool {
    if !opened {
        crate::workbench::lifecycle::project_lifecycle::release_browser_handle(handle_id);
        return false;
    }
    // A recent project reopened as the browser kept it has its record
    // already; writing it again would make another tab's save of the same
    // file meet a change that is not there.
    let PersistenceBinding::Browser { binding: kept, .. } = &binding;
    if kept.durable_receipt().is_some() {
        remember_browser_project(model, platform);
        return true;
    }
    // The project replacement is accepted before its binding record is
    // promoted. Promotion is separately context/CAS guarded, so IndexedDB can
    // never authorize an open that failed to apply or a project that has since
    // been replaced.
    let context = crate::workbench::lifecycle::project_lifecycle::begin_browser_binding_promotion(
        model, platform,
    );
    crate::workbench::lifecycle::project_lifecycle::start_browser_binding_persist(
        binding,
        move |result| {
            BROWSER_PROJECT_IMPORT_RESULTS.with(|queue| {
                queue
                    .borrow_mut()
                    .push_back(BrowserProjectImportResult::CanonicalPromoted {
                        context,
                        handle_id,
                        display_name,
                        result,
                    });
            });
            crate::workbench::browser::file_import::request_browser_import_repaint();
        },
    );
    true
}

/// Answer a lifecycle command that did not take effect, over the two parts
/// it answers through: the model's log and notices, and the status bar.
///
/// A guard that refused the command (no project, a run in progress, another
/// operation pending) answers the gesture; a project that could not be read
/// or written is a failure the session records and tells the user about.
pub fn report_lifecycle_error(
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    error: ProjectLifecycleError,
    context: &str,
) {
    match error {
        ProjectLifecycleError::InvalidState(_)
        | ProjectLifecycleError::Persistence(_)
        | ProjectLifecycleError::LibraryFiles(_) => {
            model.report_failure(context, error.to_string());
        }
        #[cfg(not(target_arch = "wasm32"))]
        ProjectLifecycleError::FileGone(_) | ProjectLifecycleError::FileReadOnly(_) => {
            model.report_failure(context, error.to_string());
        }
        _ => workbench.prompt(format!("{context}: {error}")),
    }
}

#[cfg(test)]
mod tests;
