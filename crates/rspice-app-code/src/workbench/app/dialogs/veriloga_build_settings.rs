//! Build settings: the open Verilog-A view's build profile, as a form.
//!
//! The profile is a document of the view's source bundle, and Compile reads
//! it without asking anything; this form is where it is changed. Saving
//! writes that document through the edit every source change takes, so it
//! marks the view's tab, voids the compile evidence of the old text, and is
//! refused on a read-only project. A view still on the compiler's built-in defaults gains the
//! document on its first save.
//!
//! Each table explains an invalid entry directly beneath its rows. Saving
//! waits for the user to fix or clear it, so a pending edit cannot be lost.
//! The footer reports problems that apply to the whole form.
//!
//! The entry module follows the draft's includes and preprocessor symbols.
//! Choosing another makes it the module this view compiles: the
//! profile names it, and the view binds it. A profile naming one module while
//! the view compiles another could only fail, so the save is one step, and
//! one Undo takes back the profile and the binding together.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use egui::{Context, Id};
use rspice_simulation::project_veriloga::build_profile::{
    VerilogABuildProfile, VerilogACheckProfile, is_include_folder, is_preprocessor_symbol,
    resolve_veriloga_build_profile,
};

use crate::ui::panels::WorkbenchIcon;
use crate::ui::widgets::{CommandForm, DialogChoice, FieldLine, FormRows, ListWords};
use crate::workbench::app_state::{
    Model, PlatformState, VerilogABuildSettingsHistoryEntry, VerilogAModuleBinding,
};
use crate::workbench::documents::source_editing::{
    self, SelectedVerilogASource, SourceEditingState,
};
use crate::workbench::{MessageCatalog, MessageId};

/// The label column, as wide as "If a target fails" needs. Every row starts
/// its control at this one x.
const LABEL_COLUMN: f32 = 112.0;

const ENTRY_MODULE_ID: &str = "workbench.veriloga-build.entry-module";
const PREVIEW_DELAY: Duration = Duration::from_millis(300);

/// The view metadata key naming the module a Verilog-A view compiles.
const MODULE_KEY: &str = "veriloga.module";

fn include_id() -> Id {
    Id::new("workbench.veriloga-build.include")
}

fn define_id() -> Id {
    Id::new("workbench.veriloga-build.define")
}

fn undefine_id() -> Id {
    Id::new("workbench.veriloga-build.undefine")
}

/// The form's draft: the profile as read, and what the reader has made of
/// each field it shows.
#[derive(Debug, Clone)]
pub struct VerilogABuildSettingsDraft {
    /// The closure the form was opened on. A save is bound to it, and refused
    /// if the source moved underneath.
    source: SelectedVerilogASource,
    /// The profile as read, carrying the policy the form does not show.
    profile: VerilogABuildProfile,
    /// The top modules the source declares: the entry module's choices.
    pub modules: Vec<String>,
    pub entry_module: String,
    pub preprocessing: PreprocessingDraft,
    /// Inputs that produced the last survey, including pending field text.
    surveyed: PreprocessingDraft,
    refresh_after: Option<f64>,
    survey_error: Option<String>,
    missing_folder: Option<String>,
    pub checks: VerilogACheckProfile,
    /// Why the last save was refused, when no field owns the reason.
    pub error: Option<String>,
}

impl VerilogABuildSettingsDraft {
    /// Previewing must not take a pending input away from the user.
    fn proposed_profile(&self, messages: &MessageCatalog) -> Result<VerilogABuildProfile, String> {
        let mut fields = self.preprocessing.clone();
        fields.take_pending(messages)?;
        let mut profile = self.profile.clone();
        fields.apply_to(&mut profile);
        profile.checks = self.checks;
        Ok(profile)
    }

    fn set_modules(&mut self, modules: Result<Vec<String>, String>) {
        self.modules.clear();
        self.survey_error = match modules {
            Ok(names) => {
                self.modules = names;
                if !self.modules.contains(&self.entry_module) {
                    // A sole replacement is unambiguous. Never silently pick
                    // the first of several candidates after a branch change.
                    self.entry_module = match self.modules.as_slice() {
                        [only] => only.clone(),
                        _ => String::new(),
                    };
                }
                None
            }
            Err(error) => Some(error),
        };
    }

    fn module_refusal(&self, messages: &MessageCatalog) -> Option<String> {
        if self.modules.is_empty() {
            Some(
                self.survey_error
                    .clone()
                    .unwrap_or_else(|| messages.text(MessageId::VerilogABuildSettingsNoModules)),
            )
        } else if !self.modules.contains(&self.entry_module) {
            Some(messages.text(MessageId::VerilogABuildSettingsChooseEntry))
        } else {
            None
        }
    }

    /// A saved profile is checked against exactly the branch it will compile,
    /// even when the user presses Save before the typing delay has elapsed.
    fn refresh(&mut self, model: &Model, profile: &VerilogABuildProfile) {
        self.refresh_after = None;
        if self.preprocessing == self.surveyed {
            return;
        }
        self.surveyed.clone_from(&self.preprocessing);
        let bundle = self.source.bundle();
        let project = model.workspace.content.project.data_root();
        self.missing_folder = missing_folder(&profile.include_paths, bundle.file_path(project));
        let modules = preview_modules(bundle, profile, project);
        self.set_modules(modules);
    }

    fn profile(
        &mut self,
        model: &Model,
        messages: &MessageCatalog,
    ) -> Result<VerilogABuildProfile, String> {
        let mut profile = self.proposed_profile(messages)?;
        self.refresh(model, &profile);
        // Source files can legitimately be unfinished while their settings
        // are edited. Plain Save retains the original binding in that case.
        if self.modules.is_empty() {
            return Ok(profile);
        }
        if let Some(reason) = self.module_refusal(messages) {
            return Err(reason);
        }
        if !self.source.bundle().shared_with().is_empty() {
            // Each view names its own entry. Narrowing a shared profile to
            // just this view would prevent its siblings from compiling.
            if !profile.entry_modules.is_empty()
                && !profile.entry_modules.contains(&self.entry_module)
            {
                profile.entry_modules.push(self.entry_module.clone());
            }
        } else if self.modules.len() > 1
            || !profile.entry_modules.is_empty()
            || self
                .source
                .selected_module()
                .is_none_or(|bound| bound != self.entry_module)
        {
            profile.entry_modules = vec![self.entry_module.clone()];
        }
        Ok(profile)
    }
}

/// Stage only this source in memory. Use the same include rules and retained
/// unsaved edits as a compile, without touching any project state or file.
fn preview_modules(
    source: &crate::state::ProjectSourceBundle,
    profile: &VerilogABuildProfile,
    project: Option<&std::path::Path>,
) -> Result<Vec<String>, String> {
    let mut preview = source.clone();
    let content = profile.to_toml()?;
    if let Some(path) = source.build_profile_path() {
        preview
            .replace_file_content(path, content)
            .map_err(|e| e.to_string())?;
    } else {
        let path = (0..=source.files().len() + 1)
            .map(|n| format!(".rspice/preview-{n}.toml"))
            .find(|path| !source.contains_file(path))
            .ok_or("Could not allocate a build profile for the preview.")?;
        let file =
            crate::state::ProjectSourceFile::try_new(path, content).map_err(|e| e.to_string())?;
        preview
            .add_build_profile_file(source.root().logical_path(), file)
            .map_err(|e| e.to_string())?;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if preview.file().is_some() {
        let id = preview.id();
        let mut sources =
            crate::state::workspace::ProjectSourceRegistry::try_from_bundles([preview])
                .map_err(|e| e.to_string())?;
        crate::state::workspace::read_source_file(&mut sources, id, project)?;
        return module_names(
            sources
                .get_bundle(id)
                .ok_or("The preview source is unavailable.")?,
        );
    }
    #[cfg(target_arch = "wasm32")]
    let _ = project;
    module_names(&preview)
}

fn module_names(bundle: &crate::state::ProjectSourceBundle) -> Result<Vec<String>, String> {
    crate::state::workspace::survey_veriloga_bundle(bundle)
        .map(|survey| survey.tops.into_iter().map(|module| module.name).collect())
}

/// The same preprocessor fields control import and subsequent compiles.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreprocessingDraft {
    pub include_paths: Vec<String>,
    pub include_draft: String,
    pub include_edit: Option<usize>,
    pub defines: Vec<(String, String)>,
    pub define_draft: String,
    pub define_edit: Option<usize>,
    pub(crate) undefines: Vec<String>,
    pub(crate) undefine_draft: String,
    pub(crate) undefine_edit: Option<usize>,
}

/// Keep a row's position while editing it. The original is retained until the
/// replacement validates, so Escape never loses the entry or its priority.
fn commit_entry<T>(entries: &mut Vec<T>, editing: &mut Option<usize>, value: T) {
    if let Some(entry) = editing.take().and_then(|index| entries.get_mut(index)) {
        *entry = value;
    } else {
        entries.push(value);
    }
}

impl PreprocessingDraft {
    pub(crate) fn apply_to(self, profile: &mut VerilogABuildProfile) {
        profile.include_paths = self.include_paths;
        profile.preprocessor.defines = self.defines.into_iter().collect::<BTreeMap<_, _>>();
        profile.preprocessor.undefines = self.undefines;
    }

    /// Apply pending table rows, including any in-place edits.
    pub(crate) fn take_pending(&mut self, messages: &MessageCatalog) -> Result<(), String> {
        if !self.include_draft.trim().is_empty() {
            self.add_include(messages)?;
        }
        if !self.define_draft.trim().is_empty() {
            self.add_define(messages)?;
        }
        if !self.undefine_draft.trim().is_empty() {
            self.add_undefine(messages)?;
        }
        Ok(())
    }

    pub(crate) fn has_invalid_entry(&self, messages: &MessageCatalog) -> bool {
        FieldRefusals::of(self, messages).any()
    }

    /// Check once during discovery, never on paint. A virtual bundle has no
    /// host directory. Relative names are resolved beside the source file.
    pub(crate) fn missing_folder(&self, root: Option<PathBuf>) -> Option<String> {
        missing_folder(&self.include_paths, root)
    }

    pub(crate) fn render(
        &mut self,
        rows: &mut FormRows<'_>,
        messages: &MessageCatalog,
        missing_folder: Option<&str>,
    ) -> bool {
        let refusals = FieldRefusals::of(self, messages);
        // The import stores the folders once it knows where the source goes.
        let whole = |folder: &std::path::Path| folder.to_path_buf();
        render_preprocessing_fields(rows, self, &refusals, messages, missing_folder, &whole)
    }

    fn include_refusal(&self, messages: &MessageCatalog) -> Option<String> {
        let path = self.include_draft.trim();
        if path.is_empty() {
            return None;
        }
        if !is_include_folder(path) {
            return Some(messages.text(MessageId::VerilogABuildSettingsIncludeInvalid));
        }
        self.include_paths
            .iter()
            .enumerate()
            .any(|(i, existing)| {
                Some(i) != self.include_edit && existing.eq_ignore_ascii_case(path)
            })
            .then(|| {
                messages.format(
                    MessageId::VerilogABuildSettingsIncludeTwice,
                    &[("path", path)],
                )
            })
    }

    fn define_refusal(&self, messages: &MessageCatalog) -> Option<String> {
        if self.define_draft.trim().is_empty() {
            return None;
        }
        let (name, _) = typed_define(&self.define_draft);
        symbol_refusal(name, messages).or_else(|| {
            if self
                .defines
                .iter()
                .enumerate()
                .any(|(i, (existing, _))| Some(i) != self.define_edit && existing == name)
            {
                Some(messages.format(
                    MessageId::VerilogABuildSettingsDefineTwice,
                    &[("name", name)],
                ))
            } else if self.undefines.iter().any(|existing| existing == name) {
                Some(messages.format(
                    MessageId::VerilogABuildSettingsDefinedAndUndefined,
                    &[("name", name)],
                ))
            } else {
                None
            }
        })
    }

    fn undefine_refusal(&self, messages: &MessageCatalog) -> Option<String> {
        let name = self.undefine_draft.trim();
        if name.is_empty() {
            return None;
        }
        symbol_refusal(name, messages).or_else(|| {
            if self
                .undefines
                .iter()
                .enumerate()
                .any(|(i, existing)| Some(i) != self.undefine_edit && existing == name)
            {
                Some(messages.format(
                    MessageId::VerilogABuildSettingsUndefineTwice,
                    &[("name", name)],
                ))
            } else if self.defines.iter().any(|(existing, _)| existing == name)
                || typed_define(&self.define_draft).0 == name
            {
                Some(messages.format(
                    MessageId::VerilogABuildSettingsDefinedAndUndefined,
                    &[("name", name)],
                ))
            } else {
                None
            }
        })
    }

    fn add_include(&mut self, messages: &MessageCatalog) -> Result<(), String> {
        if let Some(refusal) = self.include_refusal(messages) {
            return Err(refusal);
        }
        commit_entry(
            &mut self.include_paths,
            &mut self.include_edit,
            std::mem::take(&mut self.include_draft).trim().to_owned(),
        );
        Ok(())
    }

    fn add_define(&mut self, messages: &MessageCatalog) -> Result<(), String> {
        if let Some(refusal) = self.define_refusal(messages) {
            return Err(refusal);
        }
        let (name, value) = typed_define(&self.define_draft);
        commit_entry(
            &mut self.defines,
            &mut self.define_edit,
            (name.to_owned(), value.to_owned()),
        );
        self.define_draft.clear();
        Ok(())
    }

    fn add_undefine(&mut self, messages: &MessageCatalog) -> Result<(), String> {
        if let Some(refusal) = self.undefine_refusal(messages) {
            return Err(refusal);
        }
        commit_entry(
            &mut self.undefines,
            &mut self.undefine_edit,
            std::mem::take(&mut self.undefine_draft).trim().to_owned(),
        );
        Ok(())
    }
}

fn missing_folder(paths: &[String], root: Option<PathBuf>) -> Option<String> {
    let root = root.filter(|path| path.is_absolute() && !cfg!(target_arch = "wasm32"))?;
    let parent = root.parent()?;
    paths.iter().find_map(|path| {
        let folder = rspice_simulation::netlist_preparation::include_folder_from(
            parent,
            std::path::Path::new(path),
        );
        let missing = match folder.metadata() {
            Ok(info) => !info.is_dir(),
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        };
        missing.then(|| path.clone())
    })
}

/// The two cells share one draft so entering a bare name, pasting NAME=value
/// and editing either cell have the same validation. Only the first equals
/// sign is a separator. Subsequent ones belong to the macro expansion.
fn typed_define(typed: &str) -> (&str, &str) {
    let (name, value) = typed.split_once('=').unwrap_or((typed, ""));
    (name.trim(), value.trim())
}

/// Serialize a stored row for the table editor without losing an empty value.
fn define_entry((name, value): &(String, String)) -> String {
    if value.is_empty() {
        name.clone()
    } else {
        format!("{name}={value}")
    }
}

fn symbol_refusal(name: &str, messages: &MessageCatalog) -> Option<String> {
    if name.is_empty() {
        Some(messages.text(MessageId::VerilogABuildSettingsDefineShape))
    } else if !is_preprocessor_symbol(name) {
        Some(messages.format(
            MessageId::VerilogABuildSettingsSymbolInvalid,
            &[("name", name)],
        ))
    } else {
        None
    }
}

/// Whether Build settings has a profile to show: a Verilog-A view in front,
/// with its source.
pub fn veriloga_build_settings_available(model: &Model, platform: &PlatformState) -> bool {
    platform.project_lifecycle.is_open()
        && model.workspace.content.active_view_is_hdl_source()
        && model.workspace.active_source_bundle().is_some()
}

/// Open Build settings on the profile of the Verilog-A view in front.
pub fn open_veriloga_build_settings(
    model: &Model,
    form: &mut Option<VerilogABuildSettingsDraft>,
) -> Result<(), String> {
    let source = source_editing::selected_veriloga_source_in(model)?;
    let resolved = resolve_veriloga_build_profile(source.bundle())?;
    let profile = resolved.profile;
    // A source that does not parse yet still has settings to edit; its entry
    // module is then the one the view or the profile already names.
    let declared = module_names(source.bundle());
    let entry_module = source
        .selected_module()
        .map(str::to_owned)
        .or_else(|| profile.entry_modules.first().cloned())
        .unwrap_or_default();
    let preprocessing = PreprocessingDraft {
        include_paths: profile.include_paths.clone(),
        defines: profile
            .preprocessor
            .defines
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect(),
        undefines: profile.preprocessor.undefines.clone(),
        ..Default::default()
    };
    let project = model.workspace.content.project.data_root();
    let mut draft = VerilogABuildSettingsDraft {
        modules: Vec::new(),
        entry_module,
        missing_folder: preprocessing.missing_folder(source.bundle().file_path(project)),
        surveyed: preprocessing.clone(),
        preprocessing,
        refresh_after: None,
        survey_error: None,
        checks: profile.checks,
        error: None,
        source,
        profile,
    };
    draft.set_modules(declared);
    *form = Some(draft);
    Ok(())
}

/// Write the open form's profile, and close the form. Returns whether
/// anything changed.
///
/// The profile and the module the view binds are written as one step, which
/// one Undo takes back whole.
///
/// Refused, with the form left open, where the source is read-only, for an
/// entry a list's field still holds that the list refuses, for a profile the
/// build refuses, and for a source that moved since the form opened.
pub fn save_veriloga_build_settings(
    model: &mut Model,
    code: &mut SourceEditingState,
    form: &mut Option<VerilogABuildSettingsDraft>,
    messages: MessageCatalog,
) -> Result<bool, String> {
    let draft = form
        .as_mut()
        .ok_or_else(|| "Build settings is not open.".to_owned())?;
    if let Some(reason) = source_editing::read_only_reason(model, draft.source.bundle()) {
        return Err(messages.text(reason));
    }
    let profile = draft.profile(model, &messages)?;
    profile.to_toml()?;
    let rebind = module_rebind(model, draft)?;
    let bundle = draft.source.bundle().id();
    let before_graph = draft.source.bundle().source_graph();
    let before_revision = draft.source.bundle().revision();
    source_editing::write_veriloga_build_profile(model, code, &draft.source, &profile)?;
    let after_revision = model
        .workspace
        .content
        .project_sources
        .get_bundle(bundle)
        .map_or(before_revision, |bundle| bundle.revision());
    let binding = rebind.and_then(|rebind| rebind.apply(model));
    let changed = after_revision != before_revision || binding.is_some();
    model.record_veriloga_build_settings(VerilogABuildSettingsHistoryEntry {
        bundle,
        before_graph,
        before_revision,
        after_revision,
        binding,
    });
    *form = None;
    Ok(changed)
}

/// Make `module` the module the view in front compiles, in the one step
/// saving Build settings with it chosen makes.
pub fn choose_entry_module(
    model: &mut Model,
    code: &mut SourceEditingState,
    module: &str,
    messages: MessageCatalog,
) -> Result<(), String> {
    let mut form = None;
    open_veriloga_build_settings(model, &mut form)?;
    if let Some(draft) = form.as_mut() {
        module.clone_into(&mut draft.entry_module);
    }
    save_veriloga_build_settings(model, code, &mut form, messages).map(|_| ())
}

/// The view's module binding a save moves to the chosen entry module, when
/// the view binds another.
struct ModuleRebind {
    reference: crate::state::CellViewRef,
    module: String,
}

/// What the chosen entry module asks of the view's binding, checked before
/// anything is written so a save is never half made.
fn module_rebind(
    model: &Model,
    draft: &VerilogABuildSettingsDraft,
) -> Result<Option<ModuleRebind>, String> {
    let bound = draft.source.selected_module();
    if draft.modules.is_empty()
        || bound == Some(draft.entry_module.as_str())
        || (bound.is_none() && draft.source.bundle().shared_with().is_empty())
    {
        return Ok(None);
    }
    let reference = draft.source.view();
    let library = model
        .library_manager
        .get_library(&reference.library)
        .ok_or_else(|| format!("Library '{}' no longer exists.", reference.library))?;
    if library.read_only {
        return Err(format!(
            "Library '{}' is read-only, so {} cannot compile another module.",
            reference.library,
            reference.display_path()
        ));
    }
    Ok(Some(ModuleRebind {
        reference: reference.clone(),
        module: draft.entry_module.clone(),
    }))
}

impl ModuleRebind {
    /// Bind the view to the module. Returns the binding on each side, or
    /// `None` when the view is gone.
    fn apply(self, model: &mut Model) -> Option<VerilogAModuleBinding> {
        let mut metadata = model
            .library_manager
            .get_library(&self.reference.library)
            .and_then(|library| library.get_cell(&self.reference.cell))
            .and_then(|cell| cell.get_view(&self.reference.view))
            .map(|view| view.metadata.clone())?;
        let before = metadata.insert(MODULE_KEY.to_owned(), self.module.clone());
        {
            let mut edit = model
                .library_manager
                .edit_library(&self.reference.library)?;
            edit.replace_view_metadata(&self.reference.cell, &self.reference.view, metadata);
            edit.mark_view_modified(&self.reference.cell, &self.reference.view);
        }
        model.workspace.content.project_metadata_dirty = true;
        Some(VerilogAModuleBinding {
            view: self.reference,
            before,
            after: self.module,
        })
    }
}

/// The refusal each table shows, read once per frame.
struct FieldRefusals {
    include: Option<String>,
    define: Option<String>,
    undefine: Option<String>,
}

impl FieldRefusals {
    fn of(draft: &PreprocessingDraft, messages: &MessageCatalog) -> Self {
        Self {
            include: draft.include_refusal(messages),
            define: draft.define_refusal(messages),
            undefine: draft.undefine_refusal(messages),
        }
    }

    fn any(&self) -> bool {
        self.include.is_some() || self.define.is_some() || self.undefine.is_some()
    }
}

/// Why a list refused what was typed into it, on the line under it.
fn refusal_line(rows: &mut FormRows<'_>, field: Id, refusal: Option<&String>) {
    if let Some(refusal) = refusal {
        rows.field_line(Some(field), FieldLine::Error(refusal));
    }
}

/// The folder the reader picks for Include folders. A test opens no picker
/// on the screen it runs on.
#[cfg(all(not(any(test, feature = "test-support")), not(target_arch = "wasm32")))]
fn pick_include_folder(title: &str) -> Option<std::path::PathBuf> {
    crate::io::native_window::FileDialog::new()
        .set_title(title)
        .pick_folder()
}

#[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
fn pick_include_folder(_: &str) -> Option<std::path::PathBuf> {
    None
}

/// Draw Build settings while it is open, over its draft, the model and the
/// reader's messages. Returns `Some(compile)` when the reader saved a draft
/// that can be saved, with the draft kept open for the save: `compile` when
/// they asked to save and compile. A compile asked for while another runs
/// waits for it.
pub(in crate::workbench) fn render_veriloga_build_settings(
    build_settings: &mut Option<VerilogABuildSettingsDraft>,
    model: &Model,
    messages: &MessageCatalog,
    ctx: &Context,
) -> Option<bool> {
    let mut draft = build_settings.take()?;
    // The form belongs to one source. If that source is gone, so is the
    // form: there is nothing left for it to save to.
    model
        .workspace
        .content
        .project_sources
        .get_bundle(draft.source.bundle().id())?;
    let read_only = source_editing::read_only_reason(model, draft.source.bundle());
    let refusals = FieldRefusals::of(&draft.preprocessing, messages);
    let now = ctx.input(|i| i.time);
    if draft.preprocessing == draft.surveyed {
        draft.refresh_after = None;
    } else if !refusals.any() {
        if let Some(at) = draft.refresh_after.filter(|at| *at > now) {
            ctx.request_repaint_after(Duration::from_secs_f64(at - now));
        } else if let Ok(profile) = draft.proposed_profile(messages) {
            draft.refresh(model, &profile);
        }
    }
    let refusal = if draft.preprocessing == draft.surveyed {
        draft.module_refusal(messages)
    } else {
        None
    };
    let can_save =
        read_only.is_none() && !refusals.any() && (refusal.is_none() || draft.modules.is_empty());
    let can_compile = can_save && refusal.is_none() && draft.refresh_after.is_none();
    let status = if let Some(reason) = read_only {
        Some(messages.text(reason))
    } else if refusals.any() {
        None
    } else {
        draft.error.clone().or(refusal)
    };
    let title = messages.text(MessageId::VerilogABuildSettingsTitle);
    let primary = messages.text(MessageId::VerilogABuildSettingsPrimary);
    let save = messages.text(MessageId::VerilogABuildSettingsSave);
    let description = messages.text(MessageId::VerilogABuildSettingsDescription);

    let project_folder = model.workspace.content.project.data_root();
    let source_file = draft.source.bundle().file_path(project_folder);
    let stored = |folder: &std::path::Path| {
        crate::state::workspace::stored_source_include_path(
            folder,
            source_file.as_deref().and_then(std::path::Path::parent),
            project_folder,
        )
    };
    let mut edited = false;
    let choice = CommandForm::new(&title, &primary)
        .describe(&description)
        .secondary(&save)
        .label_column(LABEL_COLUMN)
        .primary_enabled(can_compile)
        .secondary_enabled(can_save)
        .fields_enabled(read_only.is_none())
        .status(match status.as_deref() {
            // Why the whole form is grey is a fact about it, not an error.
            Some(message) if read_only.is_some() => Ok(Some(message)),
            Some(message) => Err(message),
            None => Ok(None),
        })
        .show(ctx, |rows| {
            edited = form_body(rows, &mut draft, &refusals, messages, &stored);
            None
        });
    if edited {
        draft.error = None;
        if draft.preprocessing != draft.surveyed {
            // Committed edits refresh on the next frame. Free typing gets a
            // short pause, so a long model is not parsed on every keystroke.
            let fields = &draft.preprocessing;
            let typing = !fields.include_draft.is_empty()
                || !fields.define_draft.is_empty()
                || !fields.undefine_draft.is_empty();
            let delay = if typing {
                PREVIEW_DELAY
            } else {
                Duration::ZERO
            };
            draft.refresh_after = Some(now + delay.as_secs_f64());
            ctx.request_repaint_after(delay);
        }
    }
    match choice {
        DialogChoice::Primary if can_compile && draft.preprocessing == draft.surveyed => {
            *build_settings = Some(draft);
            Some(true)
        }
        DialogChoice::Secondary if can_save => {
            *build_settings = Some(draft);
            Some(false)
        }
        DialogChoice::Ghost | DialogChoice::Cancelled => None,
        DialogChoice::None | DialogChoice::Primary | DialogChoice::Secondary => {
            *build_settings = Some(draft);
            None
        }
    }
}

fn render_preprocessing_fields(
    rows: &mut FormRows<'_>,
    draft: &mut PreprocessingDraft,
    refusals: &FieldRefusals,
    messages: &MessageCatalog,
    missing_folder: Option<&str>,
    stored: &dyn Fn(&std::path::Path) -> PathBuf,
) -> bool {
    let text = |id| messages.text(id);
    let mut edited = false;
    let remove = text(MessageId::VerilogABuildSettingsRemove);
    let apply = text(MessageId::CommonApply);
    let cancel = text(MessageId::CommonCancel);
    let (include_hint, choose_folder) = (
        text(MessageId::VerilogABuildSettingsIncludeHint),
        text(MessageId::VerilogABuildSettingsChooseFolder),
    );
    let up = text(MessageId::NetlistIncludeSearchPathMoveUp);
    let down = text(MessageId::NetlistIncludeSearchPathMoveDown);
    let reorder = text(MessageId::VerilogABuildSettingsReorder);
    let edit = rows.editable_table(
        &text(MessageId::VerilogABuildSettingsIncludePaths),
        include_id(),
        &draft.include_paths,
        &mut draft.include_draft,
        &mut draft.include_edit,
        ListWords {
            hint: &include_hint,
            remove: &remove,
            pick: (!cfg!(target_arch = "wasm32"))
                .then_some((WorkbenchIcon::Folder, choose_folder.as_str())),
        },
        Some([&up, &down, &reorder]),
        [&apply, &cancel],
        None,
    );
    edited |= edit.field.changed() || edit.add || edit.remove.is_some();
    if let Some((from, to)) = edit.moved
        && from < draft.include_paths.len()
        && from != to
    {
        let folder = draft.include_paths.remove(from);
        let slot = to.min(draft.include_paths.len());
        draft.include_paths.insert(slot, folder);
        edited = true;
    }
    if let Some(index) = edit.remove {
        draft.include_paths.remove(index);
    }
    if edit.add {
        let _ = draft.add_include(messages);
    }
    // The folder picked goes in as typed, so a folder the list holds is
    // refused the same way.
    if edit.pick
        && let Some(folder) = pick_include_folder(&choose_folder)
    {
        draft.include_draft = stored(&folder).display().to_string();
        let _ = draft.add_include(messages);
        edited = true;
    }
    refusal_line(rows, include_id(), refusals.include.as_ref());
    if refusals.include.is_none()
        && let Some(path) = missing_folder
    {
        let warning = messages.format(
            MessageId::VerilogABuildSettingsFolderMissing,
            &[("path", path)],
        );
        rows.field_line(Some(include_id()), FieldLine::Derived(&warning));
    }

    let define_hint = text(MessageId::VerilogABuildSettingsDefineHint);
    let value_hint = text(MessageId::VerilogABuildSettingsValueHint);
    let entries = draft.defines.iter().map(define_entry).collect::<Vec<_>>();
    let edit = rows.editable_table(
        &text(MessageId::VerilogABuildSettingsDefines),
        define_id(),
        &entries,
        &mut draft.define_draft,
        &mut draft.define_edit,
        ListWords {
            hint: &define_hint,
            remove: &remove,
            pick: None,
        },
        None,
        [&apply, &cancel],
        Some(&value_hint),
    );
    edited |= edit.field.changed() || edit.add || edit.remove.is_some();
    if let Some(index) = edit.remove {
        draft.defines.remove(index);
    }
    if edit.add {
        let _ = draft.add_define(messages);
    }
    refusal_line(rows, define_id(), refusals.define.as_ref());

    let undefine_hint = text(MessageId::VerilogABuildSettingsUndefineHint);
    let edit = rows.editable_table(
        &text(MessageId::VerilogABuildSettingsUndefines),
        undefine_id(),
        &draft.undefines,
        &mut draft.undefine_draft,
        &mut draft.undefine_edit,
        ListWords {
            hint: &undefine_hint,
            remove: &remove,
            pick: None,
        },
        None,
        [&apply, &cancel],
        None,
    );
    edited |= edit.field.changed() || edit.add || edit.remove.is_some();
    if let Some(index) = edit.remove {
        draft.undefines.remove(index);
    }
    if edit.add {
        let _ = draft.add_undefine(messages);
    }
    refusal_line(rows, undefine_id(), refusals.undefine.as_ref());
    edited
}

/// The form's rows, in the order a build reads them. Returns whether the
/// reader changed anything this frame.
fn form_body(
    rows: &mut FormRows<'_>,
    draft: &mut VerilogABuildSettingsDraft,
    refusals: &FieldRefusals,
    messages: &MessageCatalog,
    stored: &dyn Fn(&std::path::Path) -> PathBuf,
) -> bool {
    let text = |id| messages.text(id);
    let mut edited = false;

    let entry_label = text(MessageId::VerilogAEntryModule);
    if draft.modules.len() > 1 && draft.refresh_after.is_some() && !refusals.any() {
        rows.group_enabled(false, |rows| {
            rows.select(
                &entry_label,
                ENTRY_MODULE_ID,
                &text(MessageId::VerilogABuildSettingsRefreshing),
                &[],
            );
        });
    } else if draft.modules.len() > 1
        && let Some(index) = rows.select(
            &entry_label,
            ENTRY_MODULE_ID,
            &draft.entry_module,
            &draft.modules,
        )
        && let Some(module) = draft.modules.get(index)
    {
        draft.entry_module = module.clone();
        edited = true;
    } else if draft.modules.len() == 1
        && draft
            .source
            .selected_module()
            .is_some_and(|bound| bound != draft.entry_module)
    {
        rows.value_mono(&entry_label, &draft.entry_module);
    }

    edited |= render_preprocessing_fields(
        rows,
        &mut draft.preprocessing,
        refusals,
        messages,
        draft.missing_folder.as_deref(),
        stored,
    );
    let [units, convergence, discontinuities, hidden, portability] = [
        MessageId::VerilogABuildSettingsUnitsRanges,
        MessageId::VerilogABuildSettingsConvergence,
        MessageId::VerilogABuildSettingsDiscontinuities,
        MessageId::VerilogABuildSettingsHiddenState,
        MessageId::VerilogABuildSettingsPortability,
    ]
    .map(text);
    let hints = [
        MessageId::VerilogABuildSettingsUnitsRangesHint,
        MessageId::VerilogABuildSettingsConvergenceHint,
        MessageId::VerilogABuildSettingsDiscontinuitiesHint,
        MessageId::VerilogABuildSettingsHiddenStateHint,
        MessageId::VerilogABuildSettingsPortabilityHint,
    ]
    .map(text);
    let checks = &mut draft.checks;
    edited |= rows.checks_with_hints(
        &text(MessageId::VerilogABuildSettingsChecks),
        &mut [
            (units.as_str(), &mut checks.units_and_ranges),
            (convergence.as_str(), &mut checks.convergence),
            (discontinuities.as_str(), &mut checks.discontinuities),
            (hidden.as_str(), &mut checks.hidden_state),
            (portability.as_str(), &mut checks.portability),
        ],
        &hints.each_ref().map(String::as_str),
    );
    edited
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::UiTextLocale;

    #[test]
    fn pending_macro_cells_validate_together_and_preserve_the_expansion() {
        let messages = MessageCatalog::new(UiTextLocale::EnglishUnitedStates);
        let mut fields = PreprocessingDraft {
            define_draft: "=1".into(),
            ..Default::default()
        };
        assert!(fields.has_invalid_entry(&messages));
        fields.define_draft = "FLAG=".into();
        fields.take_pending(&messages).unwrap();
        assert_eq!(fields.defines[0].1, "");
        fields.define_draft = "MATCH=(a == b)".into();
        fields.undefine_draft = "MATCH".into();
        assert!(fields.has_invalid_entry(&messages));
        fields.undefine_draft.clear();
        fields.take_pending(&messages).unwrap();
        assert_eq!(fields.defines[1].1, "(a == b)");
        assert_eq!(define_entry(&fields.defines[1]), "MATCH=(a == b)");
    }
}
