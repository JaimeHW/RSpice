//! The open project, read for its page.

use std::collections::HashSet;

use rspice_app_runs::simulation::controller::prepared_run::DesignDeckRequest;
use rspice_app_services::workbench::lifecycle::project_lifecycle::{self, LifecycleSource};
use rspice_app_state::state::{ProjectDescriptor, SimulationRun};
use rspice_app_state::workbench::app_state::model::Model;
use rspice_app_workbench::workbench::framework::ports::ResultsPort;
use rspice_design::schematic::component_display::SchematicParameterLabelVisibility;
use rspice_design_model::cell_view::CellViewRef;
use rspice_project::ProjectFile;
use rspice_project::publication::PageChoices;
use rspice_results_ui::sheet_view::OpenSheets;
use rspice_simulation_contract::run_setup::TestSetup;

use crate::circuit::{Circuit, drawing_of};
use crate::drawing;
use crate::here;
use crate::made;
use crate::outline::{
    Entry, EntryKind, EntryPart, EntryState, Outline, count, part_id, shows, since_last_version,
};
use crate::results::listed::{Listed, list};
use crate::results::shown::names;
use crate::results::{Progress, values};
use crate::texts::{Origin, Text, Texts, gather};
use crate::{BuildError, joined, paragraphs};

pub(crate) const SCHEMATIC: &str = "schematic";
pub(crate) const NOTES: &str = "notes";
pub(crate) const PROJECT: &str = "project";

/// What a page is made from, where the application is.
#[derive(Clone, Copy)]
pub struct Reads<'a> {
    pub project: &'a dyn LifecycleSource,
    pub results: &'a dyn ResultsPort,
    /// Which values the canvas writes beside a part.
    pub labels: SchematicParameterLabelVisibility,
}

/// The project as it is now. Taking it is quick and is done where the
/// application is; [`Self::open`] can run on any thread.
pub struct Capture {
    file: ProjectFile,
    model: Model,
    sheets: Option<OpenSheets>,
    netlist: Option<Result<DesignDeckRequest, String>>,
    labels: SchematicParameterLabelVisibility,
}

impl Capture {
    pub fn of(reads: Reads<'_>) -> Result<Self, BuildError> {
        let file = project_lifecycle::snapshot(reads.project)
            .map_err(|error| BuildError::Project(error.to_string()))?
            .file;
        let model = reads.project.lifecycle_view().model.clone();
        let circuit = Circuit::read(&model);
        let has_drawing = has_drawing(&model, &circuit);
        Ok(Self {
            file,
            sheets: reads.results.open_sheets(model.clone()),
            netlist: has_drawing.then(|| {
                DesignDeckRequest::of(&model).map_err(|_| "The schematic has errors".to_owned())
            }),
            labels: reads.labels,
            model,
        })
    }

    /// Reads what could go on the page.
    pub async fn open(self, progress: &Progress) -> Result<Contents, BuildError> {
        progress.pause().await?;
        let circuit = Circuit::read(&self.model);
        progress.pause().await?;
        let texts = gather(&self.model, self.netlist);
        progress.pause().await?;
        let mut results = list(&self.model);
        progress.expect(results.iter().map(|result| result.views.len() as u64).sum());
        let mut reader = self.sheets.as_ref().map(|open| open());
        for result in &mut results {
            let mut why = None;
            let mut opens = false;
            let run = &self.model.simulation.retained.runs[result.run];
            here::bring_in(run).await;
            result.views.retain_mut(|view| {
                if progress.is_cancelled() || result.refused.is_some() {
                    return false;
                }
                progress.advance(1);
                if opens && !view.is_wanted {
                    return false;
                }
                let read = match &mut reader {
                    Some(reader) => here::read(&mut **reader, view.request),
                    None => Err("The results are not open".to_owned()),
                };
                match &read {
                    Ok(sheet) => {
                        opens |= view.is_opening;
                        view.signals = names(sheet, run);
                    }
                    Err(reason) => {
                        why.get_or_insert(reason.trim_end_matches('.').to_owned());
                    }
                }
                read.is_ok()
            });
            if result.refused.is_none() && result.views.is_empty() {
                result.refused = why.or_else(|| Some("There is nothing to show".to_owned()));
            }
            progress.pause().await?;
        }
        drop(reader);
        Ok(Contents {
            has_drawing: has_drawing(&self.model, &circuit),
            file: self.file,
            model: self.model,
            sheets: self.sheets,
            labels: self.labels,
            circuit,
            results,
            texts,
        })
    }
}

fn has_drawing(model: &Model, circuit: &Circuit) -> bool {
    circuit.sheets.iter().any(|sheet| {
        let master = &circuit.masters[sheet.master];
        drawing_of(model, &master.reference)
            .is_some_and(|drawing| !drawing::is_empty(drawing.document()))
    })
}

/// Everything that could go on the page of a project.
pub struct Contents {
    pub(crate) file: ProjectFile,
    pub(crate) model: Model,
    pub(crate) sheets: Option<OpenSheets>,
    pub(crate) labels: SchematicParameterLabelVisibility,
    pub(crate) circuit: Circuit,
    pub(crate) has_drawing: bool,
    pub(crate) results: Vec<Listed>,
    pub(crate) texts: Texts,
}

impl Contents {
    /// What the author chose for the last version; for a page that is new,
    /// everything that is ready, except the models someone else wrote. The
    /// author's name is left empty: nothing in a project says it.
    #[must_use]
    pub fn choices(&self) -> PageChoices {
        let published = &self.file.workspace.publication;
        published
            .choices
            .clone()
            .unwrap_or_else(|| self.first_choices())
    }

    /// What a page that is new starts with.
    #[must_use]
    pub fn first_choices(&self) -> PageChoices {
        let mut choices = PageChoices {
            title: self.title(),
            summary: String::new(),
            ..PageChoices::default()
        };
        let (mut others, mut ready) = (Vec::new(), Vec::new());
        for text in &self.texts.list {
            match text.origin.is_by_someone_else(&text.about) {
                true => others.push(text.id.as_str()),
                false => ready.push(text.id.as_str()),
            }
        }
        for entry in self.outline(&choices).entries {
            if !entry.can_be_ticked() && entry.id != PROJECT && entry.id != NOTES {
                continue;
            }
            if others.contains(&entry.id.as_str()) {
                continue;
            }
            if entry.kind == EntryKind::Result {
                let parts = entry.parts.iter();
                (choices.ticked).extend(parts.map(|part| part_id(&entry.id, &part.id)));
            }
            choices.ticked.insert(entry.id);
        }
        choices
    }

    /// The project's name, or its netlist's while the project has none but the
    /// one every new project gets.
    fn title(&self) -> String {
        let project = &self.file.workspace.project;
        let decks = self.texts.list.iter();
        let mut decks = decks.filter(|text| matches!(text.origin, Origin::Deck(_)));
        match decks.next() {
            Some(deck) if project.name() == ProjectDescriptor::default().name() => {
                let name = deck.name.as_str();
                let (stem, _) = name.rsplit_once('.').unwrap_or((name, ""));
                stem.to_owned()
            }
            _ => project.name().to_owned(),
        }
    }

    /// The page's list as `choices` leaves it.
    #[must_use]
    pub fn outline(&self, choices: &PageChoices) -> Outline {
        let mut entries = Vec::new();
        if self.has_drawing {
            entries.push(self.schematic());
        }
        entries.extend(self.results.iter().map(|result| self.result(result)));
        entries.push(notes(choices));
        entries.extend(self.texts.list.iter().map(text));
        entries.push(self.project(choices));
        since_last_version(&self.file.workspace.publication, entries)
    }

    fn schematic(&self) -> Entry {
        let sheets: Vec<EntryPart> = (0..self.circuit.sheets.len())
            .map(|index| EntryPart {
                id: self.sheet_id(index),
                name: self.circuit.sheets[index].name.clone(),
                signals: Vec::new(),
            })
            .collect();
        Entry {
            id: SCHEMATIC.to_owned(),
            kind: EntryKind::Schematic,
            name: "Schematic".to_owned(),
            about: count(sheets.len(), "sheet"),
            state: EntryState::Ready,
            is_new: false,
            is_older: false,
            is_by_someone_else: false,
            parts: sheets,
        }
    }

    /// The drawing the sheet is a page of, and which page where it has more.
    pub(crate) fn sheet_id(&self, index: usize) -> String {
        let sheet = &self.circuit.sheets[index];
        let key = self.circuit.masters[sheet.master].reference.key();
        match sheet.page {
            Some(page) => format!("{key}#{}", page.as_uuid()),
            None => key,
        }
    }

    fn result(&self, result: &Listed) -> Entry {
        let run = &self.model.simulation.retained.runs[result.run];
        let measured = values::measured(run, &result.members, self.digits()).len();
        let tables = result.views.iter().filter(|view| view.is_table).count();
        let graphs = result.views.len() - tables;
        let about = [(graphs, "graph"), (tables, "table"), (measured, "value")]
            .into_iter()
            .filter(|(number, _)| *number > 0)
            .map(|(number, what)| count(number, what))
            .collect::<Vec<_>>()
            .join(", ");
        let state = match &result.refused {
            Some(reason) => EntryState::LeftOut(reason.clone()),
            None if self.is_older(run) => {
                EntryState::Warning("Older than the schematic".to_owned())
            }
            None => EntryState::Ready,
        };
        Entry {
            id: result.id.clone(),
            kind: EntryKind::Result,
            name: result.name.clone(),
            about: match result.refused {
                Some(_) => String::new(),
                None => about,
            },
            is_older: matches!(state, EntryState::Warning(_)),
            state,
            is_new: false,
            is_by_someone_else: false,
            parts: (result.views.iter())
                .map(|view| EntryPart {
                    id: view.id.clone(),
                    // The page calls the only figure of a result by the
                    // result's name.
                    name: match result.views.len() {
                        1 => result.name.clone(),
                        _ => view.name.clone(),
                    },
                    signals: view.signals.clone(),
                })
                .collect(),
        }
    }

    pub(crate) fn digits(&self) -> usize {
        self.model
            .preferences
            .result_presentation_policy()
            .displayed_significant_digits()
            .get()
            .into()
    }

    /// Whether the schematic, or a Verilog-A module it places, was changed
    /// after the run.
    pub(crate) fn is_older(&self, run: &SimulationRun) -> bool {
        self.model.design_changed_since(run.run_id) == Some(true)
            || self.model.veriloga_changed_since(run)
    }

    /// How the result was made: "0 to 5 ms, step 1 µs".
    pub(crate) fn how_made(&self, result: &Listed) -> String {
        let run = &self.model.simulation.retained.runs[result.run];
        let analysis = &run.analyses[result.analysis];
        let authored = (analysis.provenance()).map(|from| from.authored_source_instance_id());
        let setup = run
            .setup
            .as_ref()
            .and_then(|setup| TestSetup::read(setup).ok());
        let ran = authored.zip(setup.as_ref()).and_then(|(authored, setup)| {
            let instances = setup.document.analysis_plan.instances();
            instances.iter().find(|ran| ran.id() == authored)
        });
        made::words(run, result, ran)
    }

    fn project(&self, choices: &PageChoices) -> Entry {
        // The file is the project, so it cannot leave out a drawing.
        let unused = self.unused_drawings();
        let state = if self.has_drawing && !choices.ticked.contains(SCHEMATIC) {
            EntryState::LeftOut("It holds the schematic, which is not ticked".to_owned())
        } else if unused.is_empty() {
            EntryState::Ready
        } else {
            EntryState::Warning(format!(
                "Also holds {}, which the circuit does not use",
                joined(&unused)
            ))
        };
        Entry {
            id: PROJECT.to_owned(),
            kind: EntryKind::Project,
            name: "Project file, to open in RSpice".to_owned(),
            about: String::new(),
            state,
            is_new: false,
            is_older: false,
            is_by_someone_else: false,
            parts: Vec::new(),
        }
    }

    /// The drawings of the project that no sheet of the page shows, by name.
    fn unused_drawings(&self) -> Vec<String> {
        let shown: HashSet<String> = (self.circuit.masters.iter())
            .map(|master| master.reference.key().to_ascii_lowercase())
            .collect();
        let drawings = self.file.workspace.schematic_buffers.iter();
        let mut unused: Vec<String> = drawings
            .filter(|(key, drawing)| {
                !shown.contains(&key.to_ascii_lowercase()) && !drawing::is_empty(drawing.document())
            })
            .map(|(key, _)| match CellViewRef::from_key(key) {
                Some(reference) => reference.cell,
                None => key.clone(),
            })
            .collect();
        unused.sort_unstable();
        unused
    }

    /// The results on the page, each with its views on it.
    pub(crate) fn ticked_results<'a>(
        &'a self,
        choices: &'a PageChoices,
    ) -> impl Iterator<Item = &'a Listed> + 'a {
        self.results.iter().filter(|result| {
            result.refused.is_none()
                && result
                    .views
                    .iter()
                    .any(|view| shows(choices, &result.id, &view.id))
        })
    }
}

fn notes(choices: &PageChoices) -> Entry {
    let written = paragraphs(&choices.note).len();
    Entry {
        id: NOTES.to_owned(),
        kind: EntryKind::Notes,
        name: "Notes".to_owned(),
        about: match written {
            0 => String::new(),
            written => count(written, "paragraph"),
        },
        state: match written {
            0 => EntryState::LeftOut("Nothing is written yet".to_owned()),
            _ => EntryState::Ready,
        },
        is_new: false,
        is_older: false,
        is_by_someone_else: false,
        parts: Vec::new(),
    }
}

fn text(text: &Text) -> Entry {
    Entry {
        id: text.id.clone(),
        kind: match text.origin {
            Origin::Netlist => EntryKind::Netlist,
            _ => EntryKind::File,
        },
        name: text.name.clone(),
        about: text.about.clone(),
        state: match &text.refused {
            Some(reason) => EntryState::LeftOut(reason.clone()),
            None => EntryState::Ready,
        },
        is_new: false,
        is_older: false,
        is_by_someone_else: text.origin.is_by_someone_else(&text.about),
        parts: Vec::new(),
    }
}
