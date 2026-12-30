//! Add model file…: the model files an engineer picks or drops, read off the
//! interface thread, listed on one sheet, and added to the project's models.
//!
//! The toolbar, the Models menu, the palette and a drop on the Models page or
//! the Design canvas all start the same reading. The sheet opens at once and
//! says how many files are read while the reader works; Cancel stops it.
//!
//! A browser knows no file by its path: its picker, and a drop on its page,
//! hand over the files themselves, and the project always keeps a copy of
//! them. A picked file another one includes comes with that one. A file whose
//! include was not handed over says which one, and Add model folder… hands
//! over a whole folder, whose model files the engineer ticks first.
//!
//! Once read, the sheet is a plain list of the files, one row each, drawn as
//! the Models navigator draws its rows: the file's icon, its name, and what
//! it holds in one phrase. A file that cannot be added says so in place of
//! the phrase, with why on a second line. A file whose name the project has
//! already asks on its row what becomes of the two: it takes the place of the
//! project's, both are kept, or, unless the engineer says otherwise, it is
//! left out. The navigator names what each file holds once it is added. Under
//! the list stand only the choices that apply, each made once for every file:
//! whether the files on this computer are copied into the project or linked
//! where they are, and the design library the cells of the Verilog-A files
//! are made in. Add puts every file that can be added into the project.

use crate::diagnostics::display_source_path;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use egui::{Context, Rect, Sense, Stroke, Ui, Vec2, WidgetInfo, WidgetType, pos2, vec2};
use rspice_ui_kit::arranged::Noted as _;

use crate::diagnostics::{LogSeverity, LogSource};
use crate::state::model_library::file_reading::{
    HandedModelFiles, ModelFileRead, ModelFileReading, ReadModelFile, SkippedDefinition,
};
use crate::state::model_library::{
    MODEL_SOURCE_EXTENSIONS, ModelLibrary, ModelLibraryManager, ModelSourceAuthority, copy_of,
    model_file_name, same_file_name,
};
use crate::state::workspace::{VerilogACopy, WhenTaken};
use crate::ui::panels::elide_text;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::scroll_room;
use crate::ui::widgets::{
    CHECK_BOX_SIDE, CheckState, DIALOG_BODY_INSET, Dialog, DialogChoice, DialogSize,
    DialogTransactionTone, PROBLEM_MARK_SIDE, Problem, SettingGrid, list_row_height,
    paint_check_box, paint_problem_mark, select, select_width,
};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::publish_model_library_set_candidate;
use crate::workbench::design_system::WorkbenchIcon;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::{ImportVerilogAFiles, VerilogAFileToImport};
use crate::workbench::models::ModelsFeature;
#[cfg(target_arch = "wasm32")]
use rspice_app_services::workbench::browser::model_files::ModelFilePick;

/// How wide the sheet stands, whatever it lists: a process kit's library
/// says what it holds on one line beside its name.
const SHEET_WIDTH: f32 = 520.0;
/// How many one-line rows the list of files shows before it scrolls.
const FILE_ROWS: f32 = 10.0;
/// How many of the definitions a run passes over the row of a file names. The
/// row's hover says the rest.
const SKIPPED_SHOWN: usize = 3;
/// How many rows the list of a folder's model files shows before it scrolls.
const FOLDER_ROWS: f32 = 16.0;
/// What the row of a file that cannot be added says in place of what it
/// holds.
const NOT_ADDED: &str = "Not added";
/// Why a file the project has as it is now is not added.
const HELD: &str = "It is already in the project.";
/// How the refusal of a file the reader could not read starts, before the
/// reader's own words.
const NOT_READ: &str = "It was not read: ";
/// The side of a row's icon, and of the slot its tick stands in, as a row of
/// the Models navigator has them.
const LEAD_SIDE: f32 = 15.0;
/// From a row's tick to its icon, and from its icon to its name.
const LEAD_GAP: f32 = 8.0;
/// The least air between a row's name and what it holds.
const PHRASE_GAP: f32 = 24.0;
/// The air between a refused row's name and why under it.
const REASON_GAP: f32 = 1.0;
/// The air between what a file holds and the choice under it.
const ASK_GAP: f32 = tokens::SP_2;
/// The air above and below the list.
const LIST_PAD: f32 = tokens::SP_2;
/// The air above and below the Keep files options, between the rule under
/// the list and what follows them.
const OPTIONS_PAD: f32 = 10.0;
/// The air between one Keep files option and the next.
const OPTION_GAP: f32 = tokens::SP_4;
/// How far an option's hover reaches past its mark and words, across and
/// down; less than half the air between two options, so no two touch.
const OPTION_REACH: Vec2 = vec2(tokens::SP_3, 3.0);
/// The labels of the choices under the list. The label column is as wide as
/// the widest, whichever of them shows.
const KEEP_LABEL: &str = "Keep files";
const LIBRARY_LABEL: &str = "Library";
/// What can become of a file whose name the project has already.
const REPLACE: &str = "Replace the project's file";
const KEEP_BOTH: &str = "Keep both";
const SKIP: &str = "Skip";
/// The label of the row that ticks every file of a folder at once.
const ALL_FILES: &str = "All files";

/// The extensions the picker offers beside those of SPICE and Spectre model
/// sources: Verilog-A, and Touchstone data.
const OTHER_EXTENSIONS: [&str; 19] = [
    "va", "vams", "s1p", "s2p", "s3p", "s4p", "s5p", "s6p", "s7p", "s8p", "s9p", "s10p", "s11p",
    "s12p", "s13p", "s14p", "s15p", "s16p", "ts",
];

/// The extensions a model file is written under, for the picker, which
/// offers every file too.
const MODEL_FILE_EXTENSIONS: &[&str] = &{
    let mut all = [""; MODEL_SOURCE_EXTENSIONS.len() + OTHER_EXTENSIONS.len()];
    let mut at = 0;
    while at < all.len() {
        all[at] = if at < MODEL_SOURCE_EXTENSIONS.len() {
            MODEL_SOURCE_EXTENSIONS[at]
        } else {
            OTHER_EXTENSIONS[at - MODEL_SOURCE_EXTENSIONS.len()]
        };
        at += 1;
    }
    all
};

/// The files the picker offers.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const MODEL_FILE: crate::io::file_exchange::FileKind =
    crate::io::file_exchange::FileKind {
        label: "Model file",
        extensions: MODEL_FILE_EXTENSIONS,
        subject: "The model file",
        fallback_name: "model file",
    };

/// What Add model file… keeps between frames: the reading in flight, then
/// the files it read, until the sheet is closed.
#[derive(Debug, Clone, Default)]
pub struct ModelFilesState {
    /// The browser's picker, until it hands the files over, and the project
    /// they were asked for.
    #[cfg(target_arch = "wasm32")]
    picking: Option<(crate::product::ProjectId, ModelFilePick)>,
    /// A folder's files, until the engineer has ticked the ones to add.
    choosing: Option<FolderChoice>,
    /// The files handed over that the sheet lists: one dropped after them
    /// joins them.
    handed: Option<HandedModelFiles>,
    reading: Option<ModelFileReading>,
    read: Option<Vec<ModelFileRead>>,
    /// What a copy of each file read comes to in the project folder, as the
    /// folder was when they were read and as `same_name` says.
    copying: Vec<Copying>,
    /// The model file of the project each file read could take the place of.
    rivals: Vec<Option<Rival>>,
    /// What becomes of each file read whose name the project has already.
    same_name: Vec<WhenTaken>,
    /// Whether the project keeps a copy of each file it could link where it
    /// is, one choice for them all.
    copy: bool,
    /// The design library the cells of the Verilog-A files are made in.
    library: String,
}

impl ModelFilesState {
    /// Whether model files are on their way in: the engineer ticks those of
    /// a folder to add, or the sheet is up.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.choosing.is_some() || self.has_sheet()
    }

    /// Whether the sheet is up: files are being read, or wait to be added.
    const fn has_sheet(&self) -> bool {
        self.reading.is_some() || self.read.is_some()
    }

    /// Whether the sheet lists files picked or dropped one by one, which one
    /// dropped now joins.
    #[must_use]
    pub fn takes_dropped_files(&self) -> bool {
        self.has_sheet() && self.handed.is_some()
    }

    /// What the copies come to for the library chosen: a library kept in a
    /// folder of its own takes a Verilog-A file's text into its own files, so
    /// nothing is copied beside the project for it.
    fn copying(&self, model: &Model) -> Option<&[Copying]> {
        (!model.library_manager.is_referenced(&self.library)).then_some(&self.copying)
    }

    /// Whether the files are read and the sheet lists them.
    #[must_use]
    pub const fn is_read(&self) -> bool {
        self.read.is_some()
    }
}

/// A model file of the project that a file read could take the place of:
/// one called the same, or one whose name it would take and whose parts it
/// defines, as the next version of a maker's file does.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rival {
    /// The model library the project has of it.
    library: String,
    /// What it is called.
    file: String,
}

/// The model file of `held` each of the files `read` could take the place
/// of, none twice. A file the project holds as it is now, or reads where it
/// is, has none.
fn rivals(read: &[ModelFileRead], held: &ModelLibraryManager) -> Vec<Option<Rival>> {
    let mut given = BTreeSet::new();
    let mut rival = |file: &ModelFileRead| {
        let library = file.outcome.as_ref().ok()?.library.as_ref()?;
        let path = library.root_path.as_deref().unwrap_or(&file.path);
        let held = held.lookup_order();
        let read_before = |kept: &ModelLibrary| {
            can_link(kept) && can_link(library) && kept.root_path == library.root_path
        };
        if held
            .iter()
            .any(|kept| read_before(kept) || is_same_file(kept, library))
        {
            return None;
        }
        let stem = path.file_stem()?.to_string_lossy();
        let could = |kept: &&&ModelLibrary| {
            let root = kept.root_path.as_deref();
            let root = root.filter(|_| !kept.source_authority.is_project_owned());
            !given.contains(&kept.name)
                && root.is_some_and(|root| {
                    same_file_name(root, path)
                        || kept.name.eq_ignore_ascii_case(&stem) && share_a_part(kept, library)
                })
        };
        let mut kept = held.iter().filter(could).collect::<Vec<_>>();
        kept.sort_by_key(|kept| !share_a_part(kept, library));
        let kept = kept.first()?;
        given.insert(kept.name.clone());
        Some(Rival {
            library: kept.name.clone(),
            file: file_name(kept.root_path.as_deref()?),
        })
    };
    read.iter().map(&mut rival).collect()
}

/// Whether two model files define a model or a subcircuit of one name.
fn share_a_part(one: &ModelLibrary, other: &ModelLibrary) -> bool {
    let names = |library: &ModelLibrary| {
        let models = library.models.keys();
        models
            .chain(library.subcircuits.keys())
            .map(|name| name.to_ascii_lowercase())
            .collect::<HashSet<_>>()
    };
    !names(one).is_disjoint(&names(other))
}

/// What a copy of a file into the project folder comes to, for the
/// Verilog-A files.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Copying {
    /// None is made: the file is not a Verilog-A file on this computer
    /// outside the project folder, or the project has no folder yet.
    None,
    /// The file is copied with those it includes.
    Free,
    /// The project reads a copy of the file as it is now.
    Held,
    /// The folder has another file of one of their names, or a file above
    /// brings one.
    Met(Met),
}

/// A copy that meets another file of its name, and what becomes of it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Met {
    choice: WhenTaken,
    /// Whether the copy can take the place of the other file: not of one that
    /// a file above brings.
    can_replace: bool,
    /// The files of the project folder it takes the places of.
    over: Vec<PathBuf>,
    /// Whether it is not added though the engineer chose to add it.
    refused: bool,
    /// What its row says of it.
    note: String,
}

/// What copying each of the files `read` into the folder of `model`'s project
/// comes to, each after the ones above it. `choices` says what becomes of
/// each one that meets another file of its name there.
fn copying(
    read: &[ModelFileRead],
    writable: &[String],
    choices: &[WhenTaken],
    model: &Model,
) -> Vec<Copying> {
    let project = model.workspace.content.project.data_root();
    let mut before = Vec::new();
    let plan = |file: &ModelFileRead| {
        let read = file.outcome.as_ref().ok()?;
        let closure = read.veriloga.as_ref().filter(|_| read.handed.is_none())?;
        let name = file_name(&file.path);
        VerilogACopy::plan(
            &name,
            file.path.parent()?,
            closure,
            &BTreeSet::new(),
            project?,
        )
    };
    read.iter()
        .enumerate()
        .map(|(index, file)| {
            let planned = refusal(file, writable).is_none().then(|| plan(file));
            let Some(copy) = planned.flatten() else {
                return Copying::None;
            };
            let Some(there) = copy.clash(&before).map(str::to_owned) else {
                before.push(copy);
                return Copying::Free;
            };
            if is_held(&copy, model) {
                return Copying::Held;
            }
            let above = copy.clash_with_copies(&before).is_some();
            let choice = match choices.get(index) {
                Some(WhenTaken::Replace) if above => WhenTaken::Skip,
                chosen => chosen.copied().unwrap_or_default(),
            };
            let (met, copy) = meet(copy, &there, choice, above, &before, model);
            if !met.refused && choice != WhenTaken::Skip {
                before.push(copy);
            }
            Copying::Met(met)
        })
        .collect()
}

/// Whether a source of the project is kept in the file `copy` goes to, which
/// holds what the copy would write there, as every file it includes does.
fn is_held(copy: &VerilogACopy, model: &Model) -> bool {
    let same = |from: &Path, to: &Path| matches!((std::fs::read(from), std::fs::read(to)), (Ok(from), Ok(to)) if from == to);
    copy.files
        .first()
        .is_some_and(|(_, _, to)| !model.sources_kept_in(to).is_empty())
        && copy.files_to_write().all(|(_, from, to)| same(from, to))
}

/// What becomes of `copy`, which meets the file `there` in the project
/// folder, or one that a file `above` brings, once the engineer made
/// `choice`; and the copy as it is then made.
fn meet(
    copy: VerilogACopy,
    there: &str,
    choice: WhenTaken,
    above: bool,
    before: &[VerilogACopy],
    model: &Model,
) -> (Met, VerilogACopy) {
    let own = copy.files.first().map(|(name, _, _)| name.clone());
    let own = own.unwrap_or_default();
    let mut met = Met {
        choice,
        can_replace: !above,
        over: Vec::new(),
        refused: false,
        note: String::new(),
    };
    match choice {
        WhenTaken::Skip => {
            met.note = if above {
                format!(
                    "A file above brings another {there} into the project folder, so this file is \
                     not added."
                )
            } else if copy.isolated || there == own {
                format!("The project folder already has {there}, so this file is not added.")
            } else {
                format!(
                    "It includes {there}, and the project folder has another file of that name, \
                     so this file is not added."
                )
            };
            (met, copy)
        }
        WhenTaken::Replace => {
            let over = copy.written_over();
            let (names, over): (Vec<_>, Vec<_>) =
                over.map(|(name, _, to)| (name.clone(), to.clone())).unzip();
            let unsaved = model.unsaved_source_file(over.iter().map(PathBuf::as_path));
            met.note = match unsaved {
                Some(unsaved) => format!(
                    "{} has changes on the Code page that are not saved, so it is not replaced. \
                     Save it, then add this file.",
                    file_name(unsaved)
                ),
                None => match names.as_slice() {
                    [included] if *included != own => {
                        format!("Its {included} takes the place of another in the project folder.")
                    }
                    [one] => format!("Takes the place of {one} in the project folder."),
                    [first @ .., last] => format!(
                        "Takes the places of {} and {last} in the project folder.",
                        first.join(", ")
                    ),
                    [] => format!("Takes the place of {there} in the project folder."),
                },
            };
            met.refused = unsaved.is_some();
            met.over = over;
            (met, copy)
        }
        WhenTaken::KeepBoth => {
            let folder = copy.destination.clone();
            let copy = copy.kept_beside(before);
            met.note = if copy.destination == folder {
                let kept = copy.files.first().map(|(_, _, to)| file_name(to));
                format!(
                    "Kept beside {there} in the project folder, as {}.",
                    kept.unwrap_or_default()
                )
            } else {
                format!(
                    "Kept in a folder of its own in the project folder, {}.",
                    file_name(&copy.destination)
                )
            };
            (met, copy)
        }
    }
}

/// The files of a folder, and which of its model files are ticked to add.
#[derive(Debug, Clone)]
struct FolderChoice {
    folder: HandedModelFiles,
    files: Vec<String>,
    ticked: Vec<bool>,
}

impl ModelsFeature {
    /// Add model file…: ask for model files, as many as the engineer picks,
    /// and read them for the sheet. A browser hands them over once its own
    /// file picker closes.
    pub(in crate::workbench) fn add_model_files(cx: &mut Cx<'_, ModelsFeature>) {
        #[cfg(target_arch = "wasm32")]
        Self::pick_in_browser(cx, || ModelFilePick::files(MODEL_FILE_EXTENSIONS));
        #[cfg(not(target_arch = "wasm32"))]
        {
            let paths = crate::io::file_exchange::pick_source_paths(MODEL_FILE);
            Self::read_model_files(cx, paths);
        }
    }

    /// Add model folder…, which a browser offers: its picker hands over every
    /// file of a folder.
    #[cfg(target_arch = "wasm32")]
    pub(in crate::workbench) fn add_model_folder(cx: &mut Cx<'_, ModelsFeature>) {
        Self::pick_in_browser(cx, ModelFilePick::folder);
    }

    /// Read `paths` for the sheet, off the interface thread: picked, or
    /// dropped on the Models page or the Design canvas. A path with no file
    /// is said at once and not read.
    pub fn read_model_files(cx: &mut Cx<'_, ModelsFeature>, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if Self::cannot_add(cx) {
            return;
        }
        let (paths, missing): (Vec<_>, Vec<_>) = paths.into_iter().partition(|path| path.is_file());
        for path in missing {
            cx.model.report_warning(
                "Model file not added",
                format!(
                    "{} was not added: there is no file there.",
                    file_name(&path)
                ),
            );
        }
        if paths.is_empty() {
            return;
        }
        cx.state.model_files.handed = None;
        let reading = ModelFileReading::start(paths, cx.model.model_library_manager.clone(), || {});
        Self::list_once_read(cx, reading);
    }

    /// Read the files handed over for the sheet, as a browser's picker and a
    /// drop that names no path hand them over: each one on its own, as a file
    /// chosen on this computer is, so the sheet lists every file handed over.
    /// One dropped while the sheet lists others so joins them, so an include
    /// left out can follow. Of a folder's model files the engineer ticks the
    /// ones to add, unless it holds one alone.
    pub fn add_handed_files(cx: &mut Cx<'_, ModelsFeature>, handed: HandedModelFiles) {
        if handed.is_folder() {
            if !Self::cannot_add(cx) {
                Self::add_folder(cx, handed);
            }
            return;
        }
        let state = &mut cx.state.model_files;
        let held = if state.takes_dropped_files() {
            state.handed.take()
        } else {
            None
        };
        let handed = match held {
            Some(held) => {
                state.read = None;
                if let Some(reading) = state.reading.take() {
                    reading.cancel();
                }
                held.with(handed)
            }
            None if Self::cannot_add(cx) => return,
            None => handed,
        };
        cx.state.model_files.handed = Some(handed.clone());
        let every = handed.names();
        Self::read_handed(cx, handed.reading(every));
    }

    fn add_folder(cx: &mut Cx<'_, ModelsFeature>, folder: HandedModelFiles) {
        let files = folder.model_files();
        match files.as_slice() {
            [] => cx.model.report_failure(
                "Model files not added",
                "The folder holds no model file. A model file's name ends in .lib, .mod, .sub, \
                 .inc, .spice, .ngspice, .scs, .va or another extension SPICE models are written \
                 under.",
            ),
            [_] => {
                cx.state.model_files.handed = None;
                Self::read_handed(cx, folder.reading(files));
            }
            _ => {
                cx.state.model_files.choosing = Some(FolderChoice {
                    folder,
                    ticked: vec![false; files.len()],
                    files,
                });
            }
        }
    }

    fn read_handed(cx: &mut Cx<'_, ModelsFeature>, handed: HandedModelFiles) {
        let reading =
            ModelFileReading::start_handed(handed, cx.model.model_library_manager.clone(), || {});
        Self::list_once_read(cx, reading);
    }

    /// Whether model files cannot be added now, saying why on the status
    /// bar.
    fn cannot_add(cx: &mut Cx<'_, ModelsFeature>) -> bool {
        let refusal = if cx.state.reading_model_files() {
            super::pdk_workflow::MODEL_OPERATION_RUNNING
        } else if cx.model.safe_mode.project_read_only() {
            "Model files cannot be added while the project is open read-only."
        } else {
            return false;
        };
        cx.wb.prompt_warning(refusal);
        true
    }

    /// Open the sheet on what `reading` reads.
    fn list_once_read(cx: &mut Cx<'_, ModelsFeature>, reading: Result<ModelFileReading, String>) {
        match reading {
            Ok(reading) => cx.state.model_files.reading = Some(reading),
            Err(error) => cx
                .model
                .report_failure("Model files not read", sentence(&error)),
        }
    }

    /// Open a browser's picker, which answers once the engineer has chosen.
    #[cfg(target_arch = "wasm32")]
    fn pick_in_browser(cx: &mut Cx<'_, ModelsFeature>, pick: impl FnOnce() -> ModelFilePick) {
        if !Self::cannot_add(cx) {
            let project = cx.model.workspace.content.project.id();
            cx.state.model_files.picking = Some((project, pick()));
        }
    }

    /// Take what the browser's picker handed over, once it has.
    #[cfg(target_arch = "wasm32")]
    fn take_picked_in_browser(cx: &mut Cx<'_, ModelsFeature>) {
        let Some((project, picked)) = cx
            .state
            .model_files
            .picking
            .as_ref()
            .and_then(|(project, pick)| Some((*project, pick.take()?)))
        else {
            return;
        };
        cx.state.model_files.picking = None;
        match picked {
            Ok(None) => {}
            Ok(Some(_)) if project != cx.model.workspace.content.project.id() => {
                cx.model.report_failure(
                    "Model files not added",
                    "The project changed while the files were chosen. Choose them again.",
                );
            }
            Ok(Some(handed)) => Self::add_handed_files(cx, handed),
            Err(error) => cx.model.report_failure("Model files not read", error),
        }
    }

    /// Take a finished reading onto the sheet, and draw the sheet while it
    /// is up.
    pub(in crate::workbench) fn show_model_file_sheet(
        cx: &mut Cx<'_, ModelsFeature>,
        ctx: &Context,
    ) {
        #[cfg(target_arch = "wasm32")]
        Self::take_picked_in_browser(cx);
        // A frame without the sheet sorts no library.
        if !cx.state.model_files.has_sheet() {
            return;
        }
        let writable = writable_libraries(cx.model);
        let state = &mut cx.state.model_files;
        if let Some(reading) = &state.reading
            && let Some(read) = reading.take()
        {
            let cancelled = reading.is_cancelled();
            state.reading = None;
            if !cancelled && !read.is_empty() {
                // A process library that reads other files or has sections
                // stays where its files are; files on their own travel with
                // the project.
                state.copy = read
                    .iter()
                    .filter_map(linkable)
                    .all(|read| read.contents.copied_by_default());
                state.library = cell_library(cx.model, &writable);
                state.same_name = vec![WhenTaken::Skip; read.len()];
                state.copying = copying(&read, &writable, &state.same_name, cx.model);
                state.rivals = rivals(&read, &cx.model.model_library_manager);
                state.read = Some(read);
            }
        }
        if !state.has_sheet() {
            return;
        }
        let progress = state.reading.as_ref().map(ModelFileReading::progress);
        if progress.is_some() {
            // The count moves and the files arrive without a pointer moving.
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        let copying = state.copying(cx.model).map(<[_]>::to_vec);
        let copied = copying.as_deref().filter(|_| state.copy);
        let places = state.read.as_ref().map_or_else(Vec::new, |read| {
            let held = &cx.model.model_library_manager;
            places(
                read,
                &writable,
                held,
                copied,
                &state.rivals,
                &state.same_name,
            )
        });
        let addable = places.iter().filter(|place| place.is_added()).count();
        let listed = state
            .read
            .as_ref()
            .map_or_else(|| progress.map_or(0, |(_, total)| total), Vec::len);
        let mut dialog = Dialog::new("Add model files", add_label(addable, listed))
            .description(
                "Each file is listed with what a run reads from it, and the Add button brings \
                 the files into the project.",
            )
            .size(DialogSize::Transaction)
            .width_from_content(SHEET_WIDTH)
            .flush_body()
            .overlay_scrollbar()
            .primary_enabled(addable > 0)
            .ghost("Cancel");
        if let Some((done, total)) = progress {
            dialog = dialog.transaction_state(
                DialogTransactionTone::Progress,
                "Reading model files",
                format!("{done} of {total} files read."),
            );
        }
        let mut chose = false;
        let choice = dialog.show(ctx, |ui| {
            chose = sheet_body(ui, state, &places, copying.as_deref(), &writable);
        });
        if chose && let Some(read) = &state.read {
            state.copying = self::copying(read, &writable, &state.same_name, cx.model);
        }
        match choice {
            DialogChoice::Primary => add_read_files(cx),
            DialogChoice::Ghost | DialogChoice::Cancelled => {
                let state = &mut cx.state.model_files;
                if let Some(reading) = state.reading.take() {
                    reading.cancel();
                }
                state.read = None;
                state.handed = None;
            }
            DialogChoice::Secondary | DialogChoice::None => {}
        }
    }

    /// Which of a folder's model files to add, while the engineer is asked.
    pub(in crate::workbench) fn show_folder_choice(cx: &mut Cx<'_, ModelsFeature>, ctx: &Context) {
        let Some(choice) = &mut cx.state.model_files.choosing else {
            return;
        };
        let ticked = choice.ticked.iter().filter(|on| **on).count();
        let pressed = Dialog::new("Add model folder", "Read")
            .description("Tick the model files to add. The files they include come with them.")
            .size(DialogSize::Transaction)
            .width_from_content(SHEET_WIDTH)
            .flush_body()
            .overlay_scrollbar()
            .primary_enabled(ticked > 0)
            .ghost("Cancel")
            .show(ctx, |ui| folder_body(ui, choice));
        match pressed {
            DialogChoice::Primary => {
                if let Some(choice) = cx.state.model_files.choosing.take() {
                    let chosen = choice
                        .files
                        .into_iter()
                        .zip(choice.ticked)
                        .filter_map(|(file, ticked)| ticked.then_some(file))
                        .collect();
                    cx.state.model_files.handed = None;
                    Self::read_handed(cx, choice.folder.reading(chosen));
                }
            }
            DialogChoice::Ghost | DialogChoice::Cancelled => {
                cx.state.model_files.choosing = None;
            }
            DialogChoice::Secondary | DialogChoice::None => {}
        }
    }
}

/// The Add button's label, with how many files it adds.
fn add_label(addable: usize, listed: usize) -> String {
    match addable {
        0 if listed > 1 => "Add files".to_owned(),
        0 | 1 => "Add file".to_owned(),
        many => format!("Add {many} files"),
    }
}

/// The model files of a folder, each by its path in the folder behind its
/// tick, under a row that ticks them all. A press anywhere on a row ticks it
/// or clears it.
fn folder_body(ui: &mut Ui, choice: &mut FolderChoice) {
    ui.spacing_mut().item_spacing = Vec2::ZERO;
    let rows = choice
        .files
        .iter()
        .zip(&choice.ticked)
        .map(|(file, on)| FileRow {
            tick: Some(CheckState::from(*on)),
            lead: Lead::Icon(icon_of(Path::new(file))),
            name: file.clone(),
            phrase: String::new(),
            reason: None,
            note: None,
            ask: None,
            hover: None,
        })
        .collect::<Vec<_>>();
    // A kit's folder can hold dozens of model files: the first row ticks
    // them all at once, ticked when every file is and mixed when some are.
    let ticked = choice.ticked.iter().filter(|on| **on).count();
    let all = CheckState::of(ticked, choice.ticked.len());
    let head = FileRow {
        tick: Some(all),
        lead: Lead::Blank,
        name: ALL_FILES.to_owned(),
        phrase: String::new(),
        reason: None,
        note: None,
        ask: None,
        hover: None,
    };
    match file_list(
        ui,
        "models.model-files.folder",
        FOLDER_ROWS,
        Some(&head),
        &rows,
    ) {
        Some(Pressed::Head) => choice.ticked.fill(all.pressed()),
        Some(Pressed::Row(index)) => {
            if let Some(tick) = choice.ticked.get_mut(index) {
                *tick = !*tick;
            }
        }
        // A file of a folder is ticked or not: it has no choice to make.
        Some(Pressed::Choice(..)) | None => {}
    }
}

/// The design libraries a cell can be made in, by name.
fn writable_libraries(model: &Model) -> Vec<String> {
    model
        .library_manager
        .libraries_sorted()
        .into_iter()
        .filter(|library| !library.read_only)
        .map(|library| library.name.clone())
        .collect()
}

/// The library a Verilog-A file's cells are made in unless the engineer
/// says otherwise, as File > Import chooses it: the open design's, else the
/// project's top library, else the first that can be written.
fn cell_library(model: &Model, writable: &[String]) -> String {
    [
        &model.workspace.content.active_view.library,
        &model.workspace.content.project.root_library,
    ]
    .into_iter()
    .find(|library| writable.contains(*library))
    .or_else(|| writable.first())
    .cloned()
    .unwrap_or_default()
}

/// Whether the project can link `library`'s file where it is: a file handed
/// over by its bytes is kept as a copy, which is all there is of it.
fn can_link(library: &ModelLibrary) -> bool {
    library.source_authority == ModelSourceAuthority::External
}

/// What `file` holds, when the project could link it where it is rather
/// than keep a copy.
fn linkable(file: &ModelFileRead) -> Option<&ReadModelFile> {
    file.outcome
        .as_ref()
        .ok()
        .filter(|read| read.library.as_ref().is_some_and(can_link))
}

/// What Add does with one of the files read.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Place {
    /// It cannot be added, for this.
    Refused(String),
    /// The project has a file of its name and this one is left out, as this
    /// says.
    Skipped(String),
    /// A Verilog-A file: its cells go into the design library chosen.
    Cells,
    /// A model file: a new model library of the project, of this name.
    New(String),
    /// A model file in the place of the one the project has: its model
    /// library of this name.
    Over(String),
}

impl Place {
    /// Why the file cannot be added, where it cannot.
    fn refused(&self) -> Option<&str> {
        match self {
            Self::Refused(why) => Some(why),
            Self::Skipped(_) | Self::Cells | Self::New(_) | Self::Over(_) => None,
        }
    }

    /// Whether Add brings the file into the project.
    const fn is_added(&self) -> bool {
        !matches!(self, Self::Refused(_) | Self::Skipped(_))
    }

    /// What the row of the file `path` says of the name it takes, where the
    /// project or a file above has that name already: `rival` is the model
    /// file it could take the place of.
    fn note(&self, path: &Path, rival: Option<&Rival>) -> Option<String> {
        match (self, rival) {
            (Self::Over(_), Some(rival)) => {
                Some(format!("Takes the place of {} in the project.", rival.file))
            }
            (Self::Over(_), None) => Some(
                "It has changed since the project read it, so the project reads it again."
                    .to_owned(),
            ),
            (Self::New(called), Some(rival)) => Some(format!(
                "Kept beside {} in the project, as {called}.",
                rival.file
            )),
            (Self::New(called), None) => {
                let own = [path.file_stem(), path.file_name()];
                let own = own.into_iter().flatten().any(|own| *own == **called);
                (!own).then(|| format!("Added as {called}."))
            }
            (Self::Skipped(why), _) => Some(why.clone()),
            (Self::Refused(_) | Self::Cells, _) => None,
        }
    }
}

/// Where each of the files `read` together goes in a project that holds the
/// model files `held`. A file whose name one of those has, or a file above
/// takes, gets the next name [`model_file_name`] has for it; a file the
/// project holds as it is now is not added again; and one that changed since
/// the project read it is read again under the name it has. `copied` is what
/// the copies come to, while the files are copied, and `rivals` the model
/// files that those read could take the places of, which `choices` settles.
fn places(
    read: &[ModelFileRead],
    writable: &[String],
    held: &ModelLibraryManager,
    copied: Option<&[Copying]>,
    rivals: &[Option<Rival>],
    choices: &[WhenTaken],
) -> Vec<Place> {
    let held = held.catalog();
    let mut above: Vec<(&Path, String)> = Vec::new();
    let mut places = Vec::with_capacity(read.len());
    for (index, file) in read.iter().enumerate() {
        let met = || match copied?.get(index)? {
            Copying::Held => Some(Place::Refused(HELD.to_owned())),
            Copying::Met(met) if met.refused => Some(Place::Refused(met.note.clone())),
            Copying::Met(met) if met.choice == WhenTaken::Skip => {
                Some(Place::Skipped(met.note.clone()))
            }
            Copying::None | Copying::Free | Copying::Met(_) => None,
        };
        if let Some(out) = refusal(file, writable).map(Place::Refused).or_else(met) {
            places.push(out);
            continue;
        }
        let read = file.outcome.as_ref().ok();
        let Some(library) = read.and_then(|read| read.library.as_ref()) else {
            places.push(Place::Cells);
            continue;
        };
        let path = library.root_path.as_deref().unwrap_or(&file.path);
        places.push(if above.iter().any(|(listed, _)| *listed == path) {
            Place::Refused("It is in the list above already.".to_owned())
        } else if held.libraries().any(|kept| is_same_file(kept, library)) {
            Place::Refused(HELD.to_owned())
        } else {
            let read_before = held
                .get_library(&library.name)
                .is_some_and(|kept| kept.root_path == library.root_path);
            let rival = rivals.get(index).and_then(Option::as_ref);
            let choice = choices.get(index).copied().unwrap_or_default();
            let place = if let Some(rival) = rival.filter(|_| choice == WhenTaken::Skip) {
                Place::Skipped(format!(
                    "The project already has {}, so this file is not added.",
                    rival.file
                ))
            } else if let Some(rival) = rival.filter(|_| choice == WhenTaken::Replace) {
                Place::Over(rival.library.clone())
            } else if read_before {
                Place::Over(library.name.clone())
            } else {
                let mut listed = above.iter();
                let alike = held.has_file_called(path)
                    || listed.any(|(listed, _)| same_file_name(listed, path));
                Place::New(model_file_name(path, alike, |name| {
                    let mut given = above.iter();
                    held.has_name(name) || given.any(|(_, given)| given.eq_ignore_ascii_case(name))
                }))
            };
            if let Place::New(name) | Place::Over(name) = &place {
                above.push((path, name.clone()));
            }
            place
        });
    }
    places
}

/// Whether the project's model file `kept` is the file `read` as it is now:
/// one file name, and the same bytes in it and in the files it includes.
fn is_same_file(kept: &ModelLibrary, read: &ModelLibrary) -> bool {
    let name = |library: &ModelLibrary| {
        let root = library.root_path.as_deref();
        root.map(|root| file_name(root).to_ascii_lowercase())
    };
    let digests = |library: &ModelLibrary| {
        let pins = library.source_closure.iter();
        pins.map(|pin| pin.digest).collect::<HashSet<_>>()
    };
    name(kept) == name(read) && digests(kept) == digests(read)
}

/// Why `file` is not added for what it holds, when it is not.
fn refusal(file: &ModelFileRead, writable: &[String]) -> Option<String> {
    let read = match &file.outcome {
        Ok(read) => read,
        Err(error) => return Some(sentence(&format!("{NOT_READ}{error}"))),
    };
    let closure = read.veriloga.as_ref()?;
    if let Some(missing) = closure.missing().next() {
        return Some(match read.handed {
            None => format!("{} is not beside it, so it cannot be read.", missing.path),
            Some(naming) => format!(
                "It includes {}, which is not {}. {}",
                missing.path,
                naming.looked_among(),
                naming.how_to_add()
            ),
        });
    }
    if let Err(reason) = &closure.modules {
        return Some(sentence(&format!("It cannot be read: {reason}")));
    }
    writable
        .is_empty()
        .then(|| "No design library can be written for its cells.".to_owned())
}

/// What a refused file's row says of `refused`, why the file `name` is not
/// added: its first sentence. A file the reader could not read says the
/// reader's words, and an include its own file names says "It includes",
/// as a Verilog-A file's does. The whole of it is said on hover, and on the
/// Console when the files are added.
fn reason_line(name: &str, refused: &str) -> String {
    let Some(error) = refused.strip_prefix(NOT_READ) else {
        return first_sentence(refused).to_owned();
    };
    let line = first_sentence(error);
    // "opa1656.lib:2 includes 'parts/stage.inc', which is not among the
    // files dropped." on the row of opa1656.lib.
    let own = line
        .strip_prefix(name)
        .and_then(|rest| rest.strip_prefix(':'))
        .map(|rest| rest.trim_start_matches(|c: char| c.is_ascii_digit()))
        .and_then(|rest| rest.strip_prefix(" includes "));
    match own {
        Some(rest) => format!("It includes {rest}"),
        // A sentence that starts with a file's name keeps its case.
        None if line
            .split(' ')
            .next()
            .is_some_and(|word| word.contains('.')) =>
        {
            line.to_owned()
        }
        None => sentence(line),
    }
}

/// The first sentence of `text`.
fn first_sentence(text: &str) -> &str {
    text.find(". ").map_or(text, |end| &text[..=end])
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// `text` as a sentence: its first letter capital and a full stop at its
/// end.
fn sentence(text: &str) -> String {
    let mut chars = text.trim().chars();
    let mut out = chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect::<String>())
        .unwrap_or_default();
    if !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

/// Each definition of the file `name` that a run passes over: which, where
/// and why.
fn skipped_lines(name: &str, skipped: &[SkippedDefinition]) -> Vec<String> {
    let line = |skipped: &SkippedDefinition| {
        let what = skipped.name.as_deref().unwrap_or("A definition");
        let file = skipped.file.as_deref().map(file_name);
        let file = file.filter(|file| file != name);
        let place = [file, skipped.line.map(|line| format!("line {line}"))];
        let place = place.into_iter().flatten().collect::<Vec<_>>().join(", ");
        let place = if place.is_empty() {
            place
        } else {
            format!(" ({place})")
        };
        let why = skipped.reason.trim().trim_end_matches('.');
        format!("{what}{place} is skipped: {why}.")
    };
    skipped.iter().map(line).collect()
}

/// What a file that can be added holds, in one phrase: how many of each
/// kind, a Verilog-A file's module by its name. The parameters a file sets
/// count too: a run reads a foundry's switches file for nothing else.
fn holds(read: &ReadModelFile) -> String {
    let contents = &read.contents;
    if let Some(touchstone) = &contents.touchstone {
        return touchstone.phrase();
    }
    if read.veriloga.is_some() {
        return match contents.veriloga_modules.as_slice() {
            [] => "Nothing a run reads".to_owned(),
            [module] => format!("Verilog-A module {module}"),
            modules => format!("{} Verilog-A modules", modules.len()),
        };
    }
    let counts = [
        (contents.models.len(), "model", "models"),
        (contents.subcircuits.len(), "subcircuit", "subcircuits"),
        (contents.sections.len(), "section", "sections"),
        (contents.parameters.len(), "parameter", "parameters"),
        (
            contents.veriloga_modules.len(),
            "Verilog-A module",
            "Verilog-A modules",
        ),
        (contents.skipped.len(), "skipped", "skipped"),
    ];
    let phrase = counts
        .into_iter()
        .filter(|(count, ..)| *count > 0)
        .map(|(count, one, many)| format!("{count} {}", if count == 1 { one } else { many }))
        .collect::<Vec<_>>()
        .join(" \u{b7} ");
    if phrase.is_empty() {
        "Nothing a run reads".to_owned()
    } else {
        phrase
    }
}

/// The icon of a file by its kind: Verilog-A, or a model file.
fn icon_of(path: &Path) -> WorkbenchIcon {
    let veriloga = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("va") || extension.eq_ignore_ascii_case("vams")
        });
    if veriloga {
        WorkbenchIcon::VerilogA
    } else {
        WorkbenchIcon::File
    }
}

/// How the sheet names `file`, one of the files `read` together: as a file
/// of them that includes it names it, from that file's folder; by its path
/// in the folder it was handed over from; or by its name.
fn listed_name(read: &[ModelFileRead], file: &ModelFileRead) -> String {
    let plain = |path: &Path| display_source_path(path).replace('\\', "/");
    let own = plain(&file.path);
    // A file handed over by its name alone is the one an include of that
    // name finds, in whatever folder the include names.
    let by_name = file.path.is_relative() && !own.contains('/');
    let names_it = |path: &Path| {
        plain(path).eq_ignore_ascii_case(&own)
            || (by_name
                && path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case(&own)))
    };
    let included = read.iter().find_map(|reader| {
        if std::ptr::eq(reader, file) {
            return None;
        }
        let read = reader.outcome.as_ref().ok()?;
        let (_, path) = read
            .contents
            .includes
            .iter()
            .find(|(_, path)| names_it(path))?;
        Some((reader, path))
    });
    match included {
        Some((reader, _)) if file.path.is_absolute() => as_named(reader.path.parent(), &file.path),
        Some((reader, path)) => as_named(reader.path.parent(), path),
        None if file.path.is_relative() => own,
        None => file_name(&file.path),
    }
}

/// `path` as the file in `folder` that reads it names it: from that
/// folder, in forward slashes; whole where it is somewhere else. A file
/// found on this computer comes back written as the system resolved it
/// (`\\?\C:\...`), so the two are also compared as they read.
fn as_named(folder: Option<&Path>, path: &Path) -> String {
    let Some(folder) = folder else {
        return display_source_path(path);
    };
    if let Ok(relative) = path.strip_prefix(folder) {
        return relative.to_string_lossy().replace('\\', "/");
    }
    let plain = |path: &Path| display_source_path(path).replace('\\', "/");
    let whole = plain(path);
    let folder = plain(folder);
    match whole
        .strip_prefix(folder.trim_end_matches('/'))
        .and_then(|rest| rest.strip_prefix('/'))
    {
        Some(relative) if !relative.is_empty() => relative.to_owned(),
        _ => display_source_path(path),
    }
}

/// What stands before a row's name.
#[derive(Debug, Clone, Copy)]
enum Lead {
    /// The file's kind.
    Icon(WorkbenchIcon),
    /// The warning's mark, in place of the icon of a file that cannot be
    /// added.
    Refused,
    /// Nothing: the icon column stands empty, as on the row that ticks
    /// every file at once.
    Blank,
}

/// What becomes of a file whose name the project has already, as its row asks.
#[derive(Debug, Clone, Copy)]
struct NameChoice {
    chosen: WhenTaken,
    can_replace: bool,
}

impl NameChoice {
    /// The choices the row offers, each as it is said.
    fn offered(self) -> (Vec<WhenTaken>, Vec<String>) {
        let choices = [
            (WhenTaken::Replace, REPLACE),
            (WhenTaken::KeepBoth, KEEP_BOTH),
            (WhenTaken::Skip, SKIP),
        ];
        choices
            .into_iter()
            .filter(|(choice, _)| self.can_replace || *choice != WhenTaken::Replace)
            .map(|(choice, said)| (choice, said.to_owned()))
            .unzip()
    }
}

/// One row of a list of files.
#[derive(Debug)]
struct FileRow {
    /// A tick before the icon, where the files are chosen: mixed on the row
    /// that ticks them all when some are.
    tick: Option<CheckState>,
    lead: Lead,
    name: String,
    /// What the file holds, at the row's right end: "Not added" in the
    /// warning's tone for a file that cannot be added; nothing where the
    /// file is not read yet.
    phrase: String,
    /// Why the file cannot be added, on a second line under its name.
    reason: Option<String>,
    /// What becomes of a file whose name the project has already, and what a
    /// run passes over in it, there.
    note: Option<String>,
    /// The choice of that, at the row's right end under what the file holds.
    ask: Option<NameChoice>,
    /// What the pointer resting on the row says: where the file is, and
    /// the whole of a reason the second line says the start of.
    hover: Option<String>,
}

impl FileRow {
    /// The row of `file`, one of the files `read` together, which goes to
    /// `place`; `rival` is the model file it could take the place of, `met`
    /// how its copy meets another file, and `choice` what the engineer chose
    /// of the two.
    fn of(
        read: &[ModelFileRead],
        file: &ModelFileRead,
        place: &Place,
        rival: Option<&Rival>,
        met: Option<&Met>,
        choice: WhenTaken,
    ) -> Self {
        let refused = place.refused();
        let ask = match (met, rival) {
            (Some(met), _) => Some(NameChoice {
                chosen: met.choice,
                can_replace: met.can_replace,
            }),
            (None, Some(_)) if refused.is_none() => Some(NameChoice {
                chosen: choice,
                can_replace: true,
            }),
            (None, _) => None,
        };
        let name = listed_name(read, file);
        let located = file
            .path
            .is_absolute()
            .then(|| display_source_path(&file.path));
        let added = file.outcome.as_ref().ok().filter(|_| refused.is_none());
        match (added, refused) {
            (Some(read), _) => {
                let becomes = place
                    .note(&file.path, rival)
                    .or_else(|| met.map(|met| met.note.clone()));
                let skipped = skipped_lines(&file_name(&file.path), &read.contents.skipped);
                let more = skipped.len().saturating_sub(SKIPPED_SHOWN);
                let rest = (more > 0).then(|| format!("{more} more are skipped."));
                let hidden = skipped.iter().skip(SKIPPED_SHOWN).cloned();
                let hover = located.into_iter().chain(hidden).collect::<Vec<_>>();
                let shown = skipped.iter().take(SKIPPED_SHOWN).cloned();
                let note = becomes.into_iter().chain(shown).chain(rest);
                let note = note.collect::<Vec<_>>();
                Self {
                    tick: None,
                    lead: Lead::Icon(icon_of(&file.path)),
                    name,
                    phrase: holds(read),
                    reason: None,
                    note: (!note.is_empty()).then(|| note.join("\n")),
                    ask,
                    hover: (!hover.is_empty()).then(|| hover.join("\n")),
                }
            }
            (None, refused) => {
                let refused = refused.unwrap_or_default();
                let line = reason_line(&file_name(&file.path), refused);
                let whole = (line != refused).then(|| refused.to_owned());
                let hover = [located, whole].into_iter().flatten().collect::<Vec<_>>();
                Self {
                    tick: None,
                    lead: Lead::Refused,
                    name,
                    phrase: NOT_ADDED.to_owned(),
                    reason: Some(line),
                    note: None,
                    ask,
                    hover: (!hover.is_empty()).then(|| hover.join("\n")),
                }
            }
        }
    }
}

/// The files read, one row each, then the choices that apply to them. Whether
/// the engineer has just chosen what becomes of a file whose name the project
/// has.
fn sheet_body(
    ui: &mut Ui,
    state: &mut ModelFilesState,
    places: &[Place],
    copying: Option<&[Copying]>,
    writable: &[String],
) -> bool {
    let Some(read) = &state.read else {
        return false;
    };
    ui.spacing_mut().item_spacing = Vec2::ZERO;
    let rival = |index: usize| state.rivals.get(index).and_then(Option::as_ref);
    let copy_of = |index: usize| copying.and_then(|copying| copying.get(index));
    let met = |index: usize| match copy_of(index) {
        Some(Copying::Met(met)) if state.copy => Some(met),
        _ => None,
    };
    let rows = read
        .iter()
        .zip(places)
        .enumerate()
        .map(|(index, (file, place))| {
            let choice = state.same_name.get(index).copied().unwrap_or_default();
            FileRow::of(read, file, place, rival(index), met(index), choice)
        })
        .collect::<Vec<_>>();
    // A file that only its copy stands in the way of can still be linked.
    let added = || {
        read.iter()
            .zip(places)
            .enumerate()
            .filter(|(index, (_, place))| {
                place.refused().is_none()
                    || matches!(copy_of(*index), Some(Copying::Met(_) | Copying::Held))
            })
            .filter_map(|(index, (file, _))| Some((index, file.outcome.as_ref().ok()?)))
    };
    let linked = added()
        .filter(|(index, read)| {
            read.library.as_ref().is_some_and(can_link)
                || !matches!(copy_of(*index), None | Some(Copying::None))
        })
        .count();
    let veriloga = added().any(|(_, read)| read.veriloga.is_some());
    let pressed = file_list(ui, "models.model-files.files", FILE_ROWS, None, &rows);
    let mut chose = false;
    if let Some(Pressed::Choice(index, choice)) = pressed
        && let Some(held) = state.same_name.get_mut(index)
    {
        chose = *held != choice;
        *held = choice;
    }
    if linked == 0 && !veriloga {
        return chose;
    }
    // A rule from edge to edge closes the list over the choices.
    let t = Tokens::get(ui.ctx());
    ui.painter().hline(
        ui.max_rect().x_range(),
        ui.cursor().top() + 0.5,
        Stroke::new(1.0, t.color.border),
    );
    let grid = SettingGrid::new(ui, &[KEEP_LABEL, LIBRARY_LABEL], 0.0);
    if linked > 0 {
        let options = keep_options(linked > 1);
        stacked_choice(ui, &grid, KEEP_LABEL, options, &mut state.copy);
    }
    if veriloga {
        choice_row(
            ui,
            &grid,
            LIBRARY_LABEL,
            "The design library the cells of the Verilog-A files are made in.",
            |ui| {
                let width = ui.available_width();
                if let Some(index) = select(
                    ui,
                    "models.model-files.library",
                    LIBRARY_LABEL,
                    &state.library,
                    writable,
                    width,
                ) && let Some(chosen) = writable.get(index)
                {
                    state.library.clone_from(chosen);
                }
            },
        );
    }
    chose
}

/// What a press on a list of files chose.
enum Pressed {
    /// The row above the files.
    Head,
    /// The row of the file at this index.
    Row(usize),
    /// What becomes of the file at this index, whose name the project has.
    Choice(usize, WhenTaken),
}

/// `rows` one under another: as tall as they are, up to `most` one-line
/// rows, then scrolling, with the room the scroll bar floats in kept clear
/// at their right end; under `head`, where there is one, which stands
/// above them as one of them and does not scroll. Returns the row pressed,
/// of rows with a tick, or the choice made on one.
fn file_list(
    ui: &mut Ui,
    id: &str,
    most: f32,
    head: Option<&FileRow>,
    rows: &[FileRow],
) -> Option<Pressed> {
    let t = Tokens::get(ui.ctx());
    let limit = most * list_row_height(&t, false);
    let width = ui.available_width();
    let tall = rows
        .iter()
        .map(|row| row_height(ui, row, width))
        .sum::<f32>();
    let room = if tall > limit { scroll_room(ui) } else { 0.0 };
    let mut pressed = None;
    ui.add_space(LIST_PAD);
    if let Some(head) = head
        && file_row(ui, head, 0.0).0.clicked()
    {
        pressed = Some(Pressed::Head);
    }
    egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height(limit)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            for (index, row) in rows.iter().enumerate() {
                let (response, choice) = ui.push_id(index, |ui| file_row(ui, row, room)).inner;
                if response.clicked() {
                    pressed = Some(Pressed::Row(index));
                }
                if let Some(choice) = choice {
                    pressed = Some(Pressed::Choice(index, choice));
                }
            }
        })
        .noted(ui.ctx());
    ui.add_space(LIST_PAD);
    pressed
}

/// Where a row's name starts, from the row's left edge.
fn name_left(row: &FileRow) -> f32 {
    let tick = if row.tick.is_some() {
        LEAD_SIDE + LEAD_GAP
    } else {
        0.0
    };
    DIALOG_BODY_INSET + tick + LEAD_SIDE + LEAD_GAP
}

/// The line under a row's name, why its file is not added or what becomes
/// of one whose name is taken, laid out to the room there in a row `width`
/// wide whose right end keeps `room` clear.
fn reason_galley(
    ui: &Ui,
    row: &FileRow,
    width: f32,
    room: f32,
) -> Option<std::sync::Arc<egui::Galley>> {
    let t = Tokens::get(ui.ctx());
    let ask = row.ask.map_or(0.0, |ask| ask_width(ui, ask) + LEAD_GAP);
    let wrap = (width - room - DIALOG_BODY_INSET - name_left(row) - ask).max(1.0);
    row.reason.as_ref().or(row.note.as_ref()).map(|reason| {
        ui.painter()
            .layout(reason.clone(), reason_font(), t.color.text_dim, wrap)
    })
}

/// How wide the choice of what becomes of a file stands: every choice whole.
fn ask_width(ui: &Ui, ask: NameChoice) -> f32 {
    select_width(ui, &ask.offered().1)
}

/// How tall `row` stands in a list `width` wide: a navigator row's line,
/// and the lines under its name.
fn row_height(ui: &Ui, row: &FileRow, width: f32) -> f32 {
    let t = Tokens::get(ui.ctx());
    let reason = reason_galley(ui, row, width, 0.0);
    list_row_height(&t, false) + under_height(&t, row, reason.as_deref())
}

/// How tall what stands under a row's name is: the lines there, or the choice
/// beside them where that is taller.
fn under_height(t: &Tokens, row: &FileRow, reason: Option<&egui::Galley>) -> f32 {
    let lines = reason.map_or(0.0, |galley| galley.size().y);
    let ask = if row.ask.is_some() {
        t.metrics.ctl_h + ASK_GAP
    } else {
        0.0
    };
    lines.max(ask)
}

/// One row, as the Models navigator draws one: the pointer's hover across
/// it and no rule; the tick where it has one, the icon or the warning's
/// mark, the name, and at the right end, `room` clear of it, what the file
/// holds. Why a file cannot be added, or what becomes of one whose name is
/// taken, stands under its name, and the choice of that beside it. Returns
/// the choice made there too.
fn file_row(ui: &mut Ui, row: &FileRow, room: f32) -> (egui::Response, Option<WhenTaken>) {
    let t = Tokens::get(ui.ctx());
    let width = ui.available_width().max(1.0);
    let reason = reason_galley(ui, row, width, room);
    let under = under_height(&t, row, reason.as_deref());
    let height = list_row_height(&t, false) + under;
    let sense = if row.tick.is_some() {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), sense);
    let spoken = match (&row.reason, row.phrase.is_empty()) {
        (Some(reason), _) => {
            Problem::Warning.announce(&format!("{}, {NOT_ADDED}. {reason}", row.name))
        }
        (None, true) => row.name.clone(),
        (None, false) => format!("{}, {}", row.name, row.phrase),
    };
    let spoken = match &row.note {
        Some(note) => format!("{spoken}. {note}"),
        None => spoken,
    };
    response.widget_info(|| match row.tick {
        Some(tick) => WidgetInfo::selected(
            WidgetType::Checkbox,
            ui.is_enabled(),
            tick == CheckState::On,
            &spoken,
        ),
        None => WidgetInfo::labeled(WidgetType::Label, ui.is_enabled(), &spoken),
    });
    let font = name_font();
    let name_h = ui.fonts_mut(|fonts| fonts.row_height(&font));
    // A row of two lines centres its name and what is under it together.
    let middle = if under > 0.0 {
        rect.center().y - (name_h + REASON_GAP + under) * 0.5 + name_h * 0.5
    } else {
        rect.center().y
    };
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if response.hovered() {
            painter.rect_filled(rect, 0.0, t.color.bg_hover);
        }
        let mut left = rect.left() + DIALOG_BODY_INSET;
        if let Some(tick) = row.tick {
            paint_check_box(
                painter,
                Rect::from_center_size(
                    pos2(left + LEAD_SIDE * 0.5, middle),
                    Vec2::splat(CHECK_BOX_SIDE),
                ),
                tick,
                ui.is_enabled(),
                response.hovered(),
            );
            left += LEAD_SIDE + LEAD_GAP;
        }
        let slot =
            Rect::from_min_size(pos2(left, middle - LEAD_SIDE * 0.5), Vec2::splat(LEAD_SIDE));
        match row.lead {
            Lead::Icon(icon) => icon.paint(painter, slot, t.color.text_dim),
            Lead::Refused => paint_problem_mark(
                painter,
                Rect::from_center_size(slot.center(), Vec2::splat(PROBLEM_MARK_SIDE)),
                Problem::Warning,
            ),
            Lead::Blank => {}
        }
        left = slot.right() + LEAD_GAP;
        let right = rect.right() - DIALOG_BODY_INSET - room;
        let span = (right - left).max(0.0);
        let mut name_room = span;
        if !row.phrase.is_empty() {
            let ink = if row.reason.is_some() {
                t.color.warn
            } else {
                t.color.text_dim
            };
            // The name keeps at least half the row where both do not fit.
            let named = text_width(ui, &row.name, &font).min(span * 0.5);
            let shown = elide_text(ui, &row.phrase, &font, (span - named - PHRASE_GAP).max(0.0));
            let galley = painter.layout_no_wrap(shown, font.clone(), ink);
            painter.galley(
                pos2(right - galley.size().x, middle - galley.size().y * 0.5),
                galley.clone(),
                ink,
            );
            name_room = (span - galley.size().x - PHRASE_GAP).max(0.0);
        }
        painter.text(
            pos2(left, middle),
            egui::Align2::LEFT_CENTER,
            elide_text(ui, &row.name, &font, name_room),
            font,
            t.color.text,
        );
        if let Some(galley) = reason {
            // Level with the choice beside it where that is the taller.
            let top = middle + name_h * 0.5 + REASON_GAP + (under - galley.size().y) * 0.5;
            painter.galley(pos2(left, top), galley, t.color.text_dim);
        }
    }
    let choice = row.ask.and_then(|ask| {
        let (choices, said) = ask.offered();
        let right = rect.right() - DIALOG_BODY_INSET - room;
        let width = ask_width(ui, ask);
        let top = middle + name_h * 0.5 + REASON_GAP + (under - t.metrics.ctl_h + ASK_GAP) * 0.5;
        let well = Rect::from_min_size(pos2(right - width, top), vec2(width, t.metrics.ctl_h));
        let mut control = ui.new_child(egui::UiBuilder::new().max_rect(well));
        let at = choices.iter().position(|choice| *choice == ask.chosen);
        let picked = select(
            &mut control,
            "models.model-files.same-name",
            &format!("What becomes of {}", row.name),
            at.and_then(|at| said.get(at)).map_or("", String::as_str),
            &said,
            width,
        );
        picked.and_then(|index| choices.get(index).copied())
    });
    let response = match &row.hover {
        Some(words) => response.on_hover_text(words),
        None => response,
    };
    theme::paint_focus_ring(ui, &response, rect);
    (response, choice)
}

/// The two ways of keeping the files, each a name and what it means for
/// them, `several` or one.
const fn keep_options(several: bool) -> [(&'static str, &'static str); 2] {
    if several {
        [
            ("Copy into project", "The files move with the project."),
            (
                "Link by path",
                "Read where they are; edits there reach the next run.",
            ),
        ]
    } else {
        [
            ("Copy into project", "The file moves with the project."),
            (
                "Link by path",
                "Read where it is; edits there reach the next run.",
            ),
        ]
    }
}

/// A choice of two ways for every file: `label` in the grid's label column,
/// and in its control column the two `options` one under the other, each its
/// radio mark, its name and what it means under the name, wrapped at the
/// body's right inset. A press anywhere on an option, or Space or Enter on
/// it, chooses it: the first sets `first`, the second clears it.
fn stacked_choice(
    ui: &mut Ui,
    grid: &SettingGrid,
    label: &str,
    options: [(&'static str, &'static str); 2],
    first: &mut bool,
) {
    let t = Tokens::get(ui.ctx());
    let enabled = ui.is_enabled();
    let font = name_font();
    let name_h = ui.fonts_mut(|fonts| fonts.row_height(&font));
    let width = ui.available_width();
    let left = ui.cursor().left();
    let mark_left = left + grid.control_left();
    let words_left = mark_left + CHECK_BOX_SIDE + LEAD_GAP;
    let wrap = (left + width - DIALOG_BODY_INSET - words_left).max(1.0);
    let options = options.map(|(name, meaning)| {
        let galley =
            ui.painter()
                .layout(meaning.to_owned(), reason_font(), t.color.text_faint, wrap);
        (name, meaning, galley)
    });
    let tall = options
        .iter()
        .map(|(_, _, galley)| name_h + REASON_GAP + galley.size().y)
        .sum::<f32>()
        + OPTION_GAP * (options.len() - 1) as f32
        + 2.0 * OPTIONS_PAD;
    let (rect, group) = ui.allocate_exact_size(vec2(width, tall), Sense::hover());
    group.widget_info(|| WidgetInfo::labeled(WidgetType::RadioGroup, enabled, label));
    ui.ctx().accesskit_node_builder(group.id, |node| {
        node.set_role(egui::accesskit::Role::RadioGroup);
        node.set_label(label);
    });
    // The label stands level with the first option's name.
    let level = rect.top() + OPTIONS_PAD + name_h * 0.5;
    ui.painter().text(
        pos2(rect.left() + DIALOG_BODY_INSET, level),
        egui::Align2::LEFT_CENTER,
        label,
        font.clone(),
        t.color.text,
    );
    let host = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .accessibility_parent(group.id),
    );
    let mut top = rect.top() + OPTIONS_PAD;
    for (index, (name, meaning, galley)) in options.into_iter().enumerate() {
        let sets = index == 0;
        let chosen = sets == *first;
        // The option spans the column to the right inset, where its words
        // wrap, so the hover lies on it as on a row.
        let right = left + width - DIALOG_BODY_INSET;
        let height = name_h + REASON_GAP + galley.size().y;
        let target = Rect::from_min_max(pos2(mark_left, top), pos2(right, top + height))
            .expand2(OPTION_REACH);
        let response = host.interact(target, group.id.with(index), Sense::click());
        response
            .widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, enabled, chosen, name));
        host.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(egui::accesskit::Role::RadioButton);
            node.set_label(name);
            node.set_description(meaning);
            node.set_selected(chosen);
        });
        if response.clicked() {
            *first = sets;
        }
        let painter = host.painter();
        if response.hovered() {
            painter.rect_filled(target, t.radius, t.color.bg_hover);
        }
        let middle = top + name_h * 0.5;
        paint_keep_mark(
            painter,
            Rect::from_center_size(
                pos2(mark_left + CHECK_BOX_SIDE * 0.5, middle),
                Vec2::splat(CHECK_BOX_SIDE),
            ),
            chosen,
            response.hovered(),
        );
        painter.text(
            pos2(words_left, middle),
            egui::Align2::LEFT_CENTER,
            name,
            font.clone(),
            if chosen {
                t.color.text
            } else {
                t.color.text_dim
            },
        );
        painter.galley(
            pos2(words_left, top + name_h + REASON_GAP),
            galley,
            t.color.text_faint,
        );
        theme::paint_focus_ring(&host, &response, target);
        top += height + OPTION_GAP;
    }
}

/// An option's radio mark in `rect`: the accent's ring with its dot while
/// chosen, and an empty faint ring while not, a shade brighter under the
/// pointer.
fn paint_keep_mark(painter: &egui::Painter, rect: Rect, chosen: bool, hovered: bool) {
    let t = Tokens::get(painter.ctx());
    let radius = rect.width().min(rect.height()) * 0.5 - 0.5;
    if chosen {
        painter.circle_stroke(rect.center(), radius, Stroke::new(1.0, t.color.accent));
        painter.circle_filled(rect.center(), radius * (3.5 / 6.5), t.color.accent);
    } else {
        let edge = if hovered {
            t.color.text_dim
        } else {
            t.color.text_faint
        };
        painter.circle_stroke(rect.center(), radius, Stroke::new(1.0, edge));
    }
}

/// One choice under the list, on the Preferences grid without its rule:
/// `label`, whose hover says `help`, and what `control` draws from the
/// grid's control column to the body's right inset, where the options
/// above it wrap.
fn choice_row(
    ui: &mut Ui,
    grid: &SettingGrid,
    label: &str,
    help: &str,
    control: impl FnOnce(&mut Ui),
) {
    let t = Tokens::get(ui.ctx());
    let pad = t.metrics.bar_pad;
    let control_height = t.metrics.ctl_h;
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), control_height + 2.0 * pad),
        Sense::hover(),
    );
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Label, ui.is_enabled(), label));
    let words = ui.painter().text(
        pos2(rect.left() + DIALOG_BODY_INSET, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        name_font(),
        t.color.text,
    );
    ui.interact(words, response.id.with("label"), Sense::hover())
        .on_hover_text(help);
    let value = Rect::from_min_max(
        pos2(rect.left() + grid.control_left(), rect.top() + pad),
        pos2(
            rect.right() - DIALOG_BODY_INSET,
            rect.top() + pad + control_height,
        ),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(value)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    control(&mut child);
}

/// The face of a row's name and of what it holds, and of a choice's label.
fn name_font() -> egui::FontId {
    theme::sans(tokens::FS_1, FontWeight::Regular)
}

/// The face of why a file cannot be added.
fn reason_font() -> egui::FontId {
    theme::sans(tokens::FS_0, FontWeight::Regular)
}

fn text_width(ui: &Ui, text: &str, font: &egui::FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::WHITE)
        .size()
        .x
}

/// A model file Add brought into the project.
struct Added {
    name: String,
    path: PathBuf,
    /// Whether it took the place of one the project had.
    over: bool,
    skipped: Vec<SkippedDefinition>,
}

/// Add every file the sheet read into the project, each as a model library
/// of its own and all of them as one step of Undo, and say which were not
/// added and why.
fn add_read_files(cx: &mut Cx<'_, ModelsFeature>) {
    let Some(read) = cx.state.model_files.read.take() else {
        return;
    };
    cx.state.model_files.handed = None;
    let copy = cx.state.model_files.copy;
    let writable = writable_libraries(cx.model);
    let state = &cx.state.model_files;
    let copied = state.copying(cx.model).filter(|_| copy).map(<[_]>::to_vec);
    let held = &cx.model.model_library_manager;
    let places = places(
        &read,
        &writable,
        held,
        copied.as_deref(),
        &state.rivals,
        &state.same_name,
    );
    let cells_in = std::mem::take(&mut cx.state.model_files.library);
    let mut candidate = cx.model.model_library_manager.clone();
    let mut added = Vec::new();
    let mut failed = Vec::new();
    let mut veriloga = Vec::new();
    for (index, (file, place)) in read.into_iter().zip(places).enumerate() {
        let name = file_name(&file.path);
        if let Place::Skipped(why) = &place {
            let line = format!("{name} was left out. {why}");
            cx.model.record(LogSeverity::Info, LogSource::Studio, line);
            continue;
        }
        if let Some(refused) = place.refused() {
            cx.model.record(
                LogSeverity::Warning,
                LogSource::Studio,
                format!("{name} was not added. {refused}"),
            );
            continue;
        }
        // A file that was not read has its refusal.
        let Ok(read) = file.outcome else {
            continue;
        };
        let over = matches!(place, Place::Over(_));
        let (Some(mut library), Place::New(called) | Place::Over(called)) = (read.library, place)
        else {
            let copying = copied.as_ref().and_then(|copied| copied.get(index));
            let (when_taken, told_of) = match copying {
                Some(Copying::Met(met)) => (met.choice, met.over.clone()),
                _ => Default::default(),
            };
            veriloga.push(VerilogAFileToImport {
                path: file.path,
                library: cells_in.clone(),
                copy,
                when_taken,
                told_of,
                handed_sources: read.handed_sources,
            });
            continue;
        };
        if copy && can_link(&library) {
            library = match copy_of(&library) {
                Ok(copied) => copied,
                Err(error) => {
                    failed.push((name, error));
                    continue;
                }
            };
        }
        candidate.replace_library(&called, library);
        added.push(Added {
            name,
            path: file.path,
            over,
            skipped: read.contents.skipped,
        });
    }
    let step = match added.as_slice() {
        [only] => {
            let what = if only.over { "replace" } else { "add" };
            format!("{what} model file {}", display_source_path(&only.path))
        }
        many => format!("add {} model files", many.len()),
    };
    let published = if added.is_empty() {
        Ok(())
    } else if cx.platform.project_lifecycle.is_open() {
        publish_model_library_set_candidate(cx.model, candidate, step).map(|_| ())
    } else {
        cx.model.model_library_manager = candidate;
        Ok(())
    };
    if let Err(error) = published {
        failed.extend(added.drain(..).map(|added| (added.name, error.clone())));
    }
    report_not_added(cx.model, &failed);
    if !veriloga.is_empty() {
        cx.wb.outbox.push(ImportVerilogAFiles { files: veriloga });
    }
    for line in added
        .iter()
        .flat_map(|added| passed_over(&added.name, &added.skipped))
    {
        cx.model
            .record(LogSeverity::Warning, LogSource::Studio, line);
    }
    if !added.is_empty() {
        let receipt = [("Added", false), ("Replaced", true)]
            .into_iter()
            .filter_map(|(did, over)| {
                let names = added.iter().filter(|added| added.over == over);
                let names = names.map(|added| added.name.as_str()).collect::<Vec<_>>();
                (!names.is_empty()).then(|| format!("{did} {}.", names.join(", ")))
            })
            .collect::<Vec<_>>()
            .join(" ");
        cx.model
            .record(LogSeverity::Info, LogSource::Studio, receipt.clone());
        cx.wb.prompt(receipt);
    }
}

/// Say in one notice which files Add could not bring in, and why: a cause
/// that several share, once for them all. The sheet that listed them has
/// closed.
pub fn report_not_added(model: &mut Model, failed: &[(String, String)]) {
    let title = match failed {
        [] => return,
        [_] => "Model file not added",
        _ => "Model files not added",
    };
    let mut causes: Vec<(&str, Vec<&str>)> = Vec::new();
    for (name, why) in failed {
        match causes.iter_mut().find(|(cause, _)| cause == why) {
            Some((_, names)) => names.push(name),
            None => causes.push((why, vec![name])),
        }
    }
    let said = causes
        .iter()
        .map(|(why, names)| match names.as_slice() {
            [one] => format!("{one} was not added: {why}"),
            [first @ .., last] => {
                format!("{} and {last} were not added: {why}", first.join(", "))
            }
            [] => String::new(),
        })
        .collect::<Vec<_>>();
    model.report_warning(title, said.join(" "));
}

/// What the Console says of each definition a run passes over in the file
/// `name`, once it is added: which, where, and why.
fn passed_over<'a>(
    name: &'a str,
    skipped: &'a [SkippedDefinition],
) -> impl Iterator<Item = String> + 'a {
    skipped.iter().map(move |skipped| {
        let file = skipped
            .file
            .as_deref()
            .map_or_else(|| name.to_owned(), file_name);
        let place = match skipped.line {
            Some(line) => format!("{file}:{line}"),
            None => file,
        };
        let what = skipped.name.as_deref().unwrap_or("a definition");
        format!(
            "A run passes over {what} at {place}: {}.",
            skipped.reason.trim().trim_end_matches('.')
        )
    })
}
