//! Stimuli carried between projects: a stimulus file written and read, the
//! stimuli of another project copied in, and the stimuli a source copied
//! from another project brings when it is pasted; and a trace a run recorded
//! made a stimulus.
//!
//! Whatever the route, stimuli come in the one way
//! [`rspice_design::stimulus_library::exchange`] admits them, as one step of
//! the project's Undo, and a project opened read-only refuses them. A
//! stimulus that reads a file carries the file's bytes, read from the
//! project it comes from when it stores none of that file's own; they are
//! kept in this project's data folder, so the line names a file that is
//! here. Every refusal is asked before anything is written, and the files a
//! step kept go with it when it is undone.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rspice_design::schematic::clipboard::{ClipboardData, CopiedIn};
use rspice_design::stimulus_library::exchange::{self, Admitted, Arrival, ClashChoice};

use crate::state::stimulus_library::definition::{StimulusDefinition, StimulusId, StoredDataFile};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::KeptFile;

pub use rspice_design::stimulus_library::exchange::{EXCHANGE_EXTENSION, StimulusExchange};

/// The folder under a project's own folder that keeps its tables, as the
/// stimulus editor's import keeps them.
const DATA_FOLDER: &str = "data";

/// The text of a stimulus file holding the stimuli `chosen` names, in the
/// library's order, each with the table it reads; `None` when the library
/// holds none of them. Refused, naming the file, when a stimulus reads a
/// file of the project's that is not there.
pub fn stimulus_file_text(model: &Model, chosen: &[StimulusId]) -> Result<Option<String>, String> {
    let folder = model.workspace.content.project.data_root();
    let stimuli = StimulusExchange::of(&model.workspace.content.stimulus_library, chosen)
        .stimuli()
        .iter()
        .map(|stimulus| {
            let carried = carrying_its_table(stimulus, folder);
            missing_table(&carried).map_or(Ok(carried), Err)
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok((!stimuli.is_empty()).then(|| StimulusExchange::holding(stimuli).to_json()))
}

/// The stimuli a stimulus file's text holds, or why it holds none RSpice
/// reads.
pub fn stimuli_in_file(text: &str) -> Result<Vec<StimulusDefinition>, String> {
    StimulusExchange::from_json(text).map(|exchange| exchange.stimuli().to_vec())
}

/// The stimuli another project holds, read from its project file's text,
/// each with the table it reads from `folder`, the project's own, when it
/// stores none of that file's own.
pub fn stimuli_in_project(
    text: &str,
    folder: Option<&Path>,
) -> Result<Vec<StimulusDefinition>, String> {
    crate::io::project_io::load_project_text(text, None)
        .map(|project| {
            project
                .file
                .workspace
                .stimulus_library
                .definitions()
                .iter()
                .map(|stimulus| carrying_its_table(stimulus, folder))
                .collect()
        })
        .map_err(|error| format!("The file is not a project RSpice can open: {error}"))
}

/// `stimulus` holding the table its line names now: its stored bytes when
/// they are that file's, else the file read from `folder`, the project it is
/// in. Stored bytes of a file it no longer names are left behind. A table
/// neither holds is left out, and the stimulus is refused where it arrives.
fn carrying_its_table(stimulus: &StimulusDefinition, folder: Option<&Path>) -> StimulusDefinition {
    let mut carried = stimulus.clone();
    if !carried.reads_a_file() || carried.stored_table().is_some() {
        return carried;
    }
    carried.data_file = None;
    let reference = carried.file_reference();
    if let Some(bytes) = folder
        .filter(|_| is_the_projects(&reference))
        .and_then(|folder| std::fs::read(folder.join(&reference)).ok())
    {
        carried.data_file = Some(StoredDataFile::new(reference, bytes));
    }
    carried
}

/// Whether `reference` names a file in its project's folder: a relative
/// path, as an import keeps one. An absolute path is the reader's own file,
/// read where it is from any project.
fn is_the_projects(reference: &str) -> bool {
    !reference.is_empty() && !Path::new(reference).is_absolute()
}

/// Why `stimulus` cannot be carried to another project: it reads a file of
/// its project's that neither it nor that project's folder holds.
fn missing_table(stimulus: &StimulusDefinition) -> Option<String> {
    let reference = stimulus.file_reference();
    (stimulus.reads_a_file() && stimulus.stored_table().is_none() && is_the_projects(&reference))
        .then(|| {
            format!(
                "'{}' reads {reference}, which is not in the project it comes from. Import the \
                 file into the stimulus there, or point the stimulus at a file that is there.",
                stimulus.name()
            )
        })
}

/// How `incoming` meets this project's stimuli.
#[must_use]
pub fn arrivals(model: &Model, incoming: &[StimulusDefinition]) -> Vec<Arrival> {
    exchange::arrivals(&model.workspace.content.stimulus_library, incoming)
}

/// Bring `chosen` into the project as one step of Undo described as
/// `description`: every stimulus each choice keeps, under a new id or in
/// place of the one it replaces, with its table kept in the project's data
/// folder in the same step.
///
/// Refused, with the reason and nothing written, while the project is
/// read-only, when a replacement would change the quantity of a stimulus
/// sources follow, when a stimulus's table did not come with it, and when a
/// table cannot be kept.
pub fn bring_in(
    model: &mut Model,
    chosen: &[(Arrival, ClashChoice)],
    description: &str,
) -> Result<Admitted, String> {
    let plan = plan(model, chosen, false)?;
    model.publish_stimulus_library_keeping(
        plan.admitted.library.clone(),
        Vec::new(),
        plan.files,
        description,
    )?;
    Ok(plan.admitted)
}

/// Whether bringing `chosen` with a paste would be refused, and why:
/// asked when the question is answered, before anything floats.
pub fn paste_refusal(model: &Model, chosen: &[(Arrival, ClashChoice)]) -> Option<String> {
    plan(model, chosen, true).err()
}

/// What bringing `chosen` in does, worked out with nothing written.
struct Plan {
    /// The library it leaves, and what each stimulus answers to there.
    admitted: Admitted,
    /// The tables it keeps in the data folder.
    files: Vec<KeptFile>,
    /// The stimulus each one left out gives the pasted sources that followed
    /// it, its table kept here, by the id it came with.
    skipped: HashMap<StimulusId, StimulusDefinition>,
}

/// [`bring_in`]'s work, nothing written: each refusal asked first, then
/// where each table goes. With `onto_sources`, a stimulus left out that
/// is not already here keeps its table too, for the pasted sources that
/// take its values.
fn plan(
    model: &Model,
    chosen: &[(Arrival, ClashChoice)],
    onto_sources: bool,
) -> Result<Plan, String> {
    if let Some(refusal) = model.stimuli_refusal() {
        return Err(refusal.to_owned());
    }
    admit(model, chosen)?;
    let mut keeping = Keeping::new(model);
    let mut kept = Vec::with_capacity(chosen.len());
    let mut skipped = HashMap::new();
    for (arrival, choice) in chosen {
        if arrival.comes_in(*choice) {
            kept.push((with_file_kept(&mut keeping, arrival)?, *choice));
            continue;
        }
        if onto_sources && *choice == ClashChoice::Skip && arrival.already_here.is_none() {
            let values = skipped_copy(model, &mut keeping, arrival)?;
            skipped.insert(arrival.stimulus.id(), values);
        }
        kept.push((arrival.clone(), *choice));
    }
    Ok(Plan {
        admitted: admit(model, &kept)?,
        files: keeping.files,
        skipped,
    })
}

/// The library `chosen` would leave, without changing anything.
fn admit(model: &Model, chosen: &[(Arrival, ClashChoice)]) -> Result<Admitted, String> {
    exchange::admit(
        &model.workspace.content.stimulus_library,
        chosen,
        |stimulus| model.stimulus_uses(stimulus).count(),
        crate::state::stimulus_library::now_unix_ms,
    )
}

/// Where one step keeps tables in the project's data folder, chosen before
/// anything is written: under the file's own name, or the first numbered
/// name free, or on a file there holding the same bytes; never on a name
/// another table of the same step takes. An unsaved project has no folder:
/// the line names the file alone, and the stored bytes are what is read.
struct Keeping {
    folder: Option<PathBuf>,
    files: Vec<KeptFile>,
}

impl Keeping {
    fn new(model: &Model) -> Self {
        Self {
            folder: model
                .workspace
                .content
                .project
                .data_root()
                .map(|root| root.join(DATA_FOLDER)),
            files: Vec::new(),
        }
    }

    /// The reference a line names `stored`'s bytes by here.
    fn keep(&mut self, stored: &StoredDataFile) -> String {
        let name = Some(stored.file_name())
            .filter(|name| !name.trim_matches('.').is_empty())
            .unwrap_or("data");
        let Some(folder) = self.folder.clone() else {
            return name.to_owned();
        };
        let (stem, extension) = match name.rsplit_once('.') {
            Some((stem, extension)) if !stem.is_empty() => (stem, Some(extension)),
            _ => (name, None),
        };
        for attempt in 1_u32.. {
            let file = match (attempt, extension) {
                (1, _) => name.to_owned(),
                (_, Some(extension)) => format!("{stem}-{attempt}.{extension}"),
                (_, None) => format!("{stem}-{attempt}"),
            };
            let path = folder.join(&file);
            let planned = self.files.iter().find(|kept| {
                kept.path()
                    .as_os_str()
                    .eq_ignore_ascii_case(path.as_os_str())
            });
            let free = match planned {
                Some(kept) => kept.holds(stored.bytes()).then_some(false),
                None => match std::fs::read(&path) {
                    Ok(held) => (held == stored.bytes()).then_some(false),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(true),
                    Err(_) => None,
                },
            };
            match free {
                Some(true) => {
                    self.files
                        .push(KeptFile::new(path, stored.bytes().to_vec().into()));
                    return format!("{DATA_FOLDER}/{file}");
                }
                Some(false) => return format!("{DATA_FOLDER}/{file}"),
                None => {}
            }
        }
        unreachable!("the numbered names never run out")
    }
}

/// `arrival` with its table kept in this project's data folder and its line
/// naming the file there. A stimulus that reads no file is as it came, and
/// so is one whose table did not come with it when it names the file by an
/// absolute path, the reader's own; with a path in its project it is
/// refused, naming the file.
fn with_file_kept(keeping: &mut Keeping, arrival: &Arrival) -> Result<Arrival, String> {
    let stimulus = &arrival.stimulus;
    let Some(stored) = stimulus.stored_table() else {
        return missing_table(stimulus).map_or_else(|| Ok(arrival.clone()), Err);
    };
    let reference = keeping.keep(stored);
    let mut kept = arrival.clone();
    kept.stimulus.set_file_reference(&reference);
    Ok(kept)
}

/// A new PWL File stimulus made of a trace a run recorded, as one step of
/// Undo: named `name`, or the first free name after it, a current's when
/// `current` says so, its table `table` kept in the project's data folder as
/// an imported table is. Returns the name it was given.
///
/// Refused, with the reason, while the project is read-only and when the
/// engine would not read the table.
pub fn stimulus_from_trace(
    model: &mut Model,
    name: &str,
    current: bool,
    table: Vec<u8>,
) -> Result<String, String> {
    if let Some(refusal) = model.stimuli_refusal() {
        return Err(refusal.to_owned());
    }
    let mut library = model.workspace.content.stimulus_library.clone();
    let name = library.unique_name(name);
    let kind = if current {
        crate::state::ComponentType::CurrentSourcePwlFile
    } else {
        crate::state::ComponentType::VoltageSourcePwlFile
    };
    let mut stimulus = StimulusDefinition::new(
        name.clone(),
        kind,
        crate::state::stimulus_library::now_unix_ms,
    )
    .map_err(|error| error.to_string())?;
    let stored = StoredDataFile::new(format!("{name}.txt"), table);
    // The engine's own loader, reading the copy a run would read. The
    // browser keeps no copy to read; its run is refused there instead.
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(refusal) = crate::simulation::table_route::materialized(&stored)
        .ok()
        .and_then(|copy| {
            crate::simulation::table_route::engine_refusal(&copy.to_string_lossy(), None)
        })
    {
        return Err(refusal);
    }
    let mut keeping = Keeping::new(model);
    let reference = keeping.keep(&stored);
    stimulus.set_file_reference(&reference);
    stimulus.data_file = Some(stored.under(&reference));
    library
        .insert(stimulus)
        .map_err(|error| error.to_string())?;
    model.publish_stimulus_library_keeping(
        library,
        Vec::new(),
        keeping.files,
        format!("save trace as stimulus {name}"),
    )?;
    Ok(name)
}

/// The project a copy made in `model` was made in.
#[must_use]
pub fn copied_in(model: &Model) -> CopiedIn {
    let project = &model.workspace.content.project;
    CopiedIn {
        project: project.id(),
        file: project.path.clone(),
    }
}

/// The stimuli the sources among `components` follow, as `model`'s library
/// holds them, each with the table it reads: what a copy of those sources
/// carries, so a paste into another project can bring them.
#[must_use]
pub fn followed_stimuli(
    model: &Model,
    components: &[crate::state::Component],
) -> Vec<StimulusDefinition> {
    let followed: HashSet<StimulusId> = components
        .iter()
        .filter_map(|component| component.follows)
        .collect();
    let folder = model.workspace.content.project.data_root();
    model
        .workspace
        .content
        .stimulus_library
        .definitions()
        .iter()
        .filter(|stimulus| followed.contains(&stimulus.id()))
        .map(|stimulus| carrying_its_table(stimulus, folder))
        .collect()
}

/// What a paste of `clipboard` brings: each stimulus a copied source
/// follows, as the library meets it. Into the project the copy was made in,
/// only those it no longer holds; there its sources keep following what
/// they followed. Another project, a Save As copy too, meets each one by
/// what it says.
#[must_use]
pub fn stimuli_a_paste_brings(model: &Model, clipboard: &ClipboardData) -> Vec<Arrival> {
    let library = &model.workspace.content.stimulus_library;
    let same_project = clipboard.copied_in.as_ref() == Some(&copied_in(model));
    let followed: HashSet<StimulusId> = clipboard
        .components
        .iter()
        .filter_map(|component| component.follows)
        .filter(|stimulus| !(same_project && library.get(*stimulus).is_some()))
        .collect();
    let brought: Vec<StimulusDefinition> = clipboard
        .stimuli
        .iter()
        .filter(|stimulus| followed.contains(&stimulus.id()))
        .cloned()
        .collect();
    exchange::arrivals(library, &brought)
}

/// Bring what a paste carries, as `bringing` chose, and give back `objects`
/// with every source that followed one of them following what it answers to
/// here, and whether a step was taken. A source whose stimulus was left out
/// is given that stimulus's values as its own, so it drives what it drove
/// where it was copied; one already here follows the one here.
///
/// The stimuli come in as one step of Undo, the paste's first: the caller
/// lands the paste in the same step, or withdraws this one.
pub fn bring_with_paste(
    model: &mut Model,
    objects: &ClipboardData,
    bringing: &[(Arrival, ClashChoice)],
) -> Result<(ClipboardData, bool), String> {
    let mut objects = objects.clone();
    if bringing.is_empty() {
        return Ok((objects, false));
    }
    let plan = plan(model, bringing, true)?;
    let taken = model.publish_stimulus_library_keeping(
        plan.admitted.library.clone(),
        Vec::new(),
        plan.files,
        "bring stimuli with a paste",
    )?;
    for component in &mut objects.components {
        let Some(followed) = component.follows else {
            continue;
        };
        if let Some(here) = plan.admitted.ids.get(&followed) {
            component.follows = Some(*here);
        } else if let Some(stimulus) = plan.skipped.get(&followed) {
            let mut local = stimulus.drive_onto(component);
            local.follows = None;
            *component = local;
        }
    }
    objects.stimuli.clear();
    Ok((objects, taken))
}

/// The stimulus a skipped arrival's sources take their values from, its
/// table kept here so the values name a file that is. A file stimulus
/// cannot be skipped in a project with no folder for the file.
fn skipped_copy(
    model: &Model,
    keeping: &mut Keeping,
    arrival: &Arrival,
) -> Result<StimulusDefinition, String> {
    if arrival.stimulus.reads_a_file() && model.workspace.content.project.data_root().is_none() {
        return Err(format!(
            "'{}' reads a file, and a source given its values needs the file in the project's \
             folder. Save the project first, or rename the stimulus instead of skipping it.",
            arrival.stimulus.name()
        ));
    }
    with_file_kept(keeping, arrival).map(|kept| kept.stimulus)
}
