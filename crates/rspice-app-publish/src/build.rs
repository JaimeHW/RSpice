//! Writes the page.

use std::collections::BTreeMap;
use std::sync::Arc;

use rspice_project::publication::{OpensWith, PageChoices, PublishedEntry};
use rspice_project::without_folders;
use rspice_publication::check::{
    MAX_NAME, MAX_PAGE_BYTES, MAX_PARAGRAPH, MAX_PART_BYTES, PageError, valid_slug,
};
use rspice_publication::format::{
    Content, Drawing, FORMAT, Figure, FigureRef, FileKind, FileRef, Item, Measured, Opens, Page,
    ResultSet, Shape, Sheet, TextFile,
};
use rspice_publication::pack::LongFile;
use rspice_publication::{Packed, Packer};

use crate::badges::Sheets;
use crate::contents::{Contents, NOTES, PROJECT, SCHEMATIC};
use crate::drawing::{self, ConnectorReferences, Scale};
use crate::here;
use crate::outline::shows;
use crate::results::listed::Listed;
use crate::results::shown::Reads;
use crate::results::{self, Progress, Spelling, Writer, values};
use crate::texts::{Origin, Text};
use crate::{BuildError, Largest, card, paragraphs, project};

/// A sheet's share of the work, compared with the samples of the curves.
const SHEET_WORK: u64 = 20_000;
/// A result's share besides its samples.
const RESULT_WORK: u64 = 1_000;
/// How much more work a sample is in the project file, where it is text that
/// is packed.
const TEXT_WORK: u64 = 6;

/// A page ready to be published.
pub struct Built {
    pub packed: Packed,
    /// How many bytes of the page each entry of the list is, by its id. The
    /// samples a result has in the project file count for the result.
    pub bytes: BTreeMap<String, u64>,
    /// The ticked results that show nothing after all, by name, and why.
    pub left_out: Vec<(String, String)>,
    /// The runs that the project file on the page does not hold, and why.
    pub not_in_project: Vec<(String, String)>,
    /// What the next version is compared with once this one is published.
    pub entries: BTreeMap<String, PublishedEntry>,
}

/// The page as it is written.
struct Build<'a> {
    contents: &'a Contents,
    choices: &'a PageChoices,
    out: Writer<'a>,
    bytes: BTreeMap<String, u64>,
    page: Page,
    /// Where each sheet of the circuit is on the page.
    placed: Vec<Option<(u32, Scale)>>,
    /// What the off-sheet connectors of each sheet of the circuit letter.
    references: Arc<[ConnectorReferences]>,
    first_sheet: Option<Drawing>,
    /// The figures' places, by result and view.
    figures: BTreeMap<(String, String), FigureRef>,
    /// What the figures are drawn from.
    reads: Reads,
    left_out: Vec<(String, String)>,
    not_in_project: Vec<(String, String)>,
}

impl Contents {
    /// Writes the page `choices` describes. `address` is the last part of the
    /// page's address, when it has one already: the project file on the page
    /// names it as what a copy is based on.
    pub async fn build(
        &self,
        choices: &PageChoices,
        address: Option<&str>,
        progress: &Progress,
    ) -> Result<Built, BuildError> {
        let mut build = Build {
            contents: self,
            choices,
            out: Writer {
                packer: Packer::new(),
                beyond: 0,
                progress,
                circuit: &self.circuit,
            },
            bytes: BTreeMap::new(),
            page: self.empty_page(choices),
            placed: vec![None; self.circuit.sheets.len()],
            references: vec![ConnectorReferences::new(); self.circuit.sheets.len()].into(),
            first_sheet: None,
            figures: BTreeMap::new(),
            reads: Reads::default(),
            left_out: Vec::new(),
            not_in_project: Vec::new(),
        };
        let written = build.all(address).await;
        let Build {
            out,
            bytes,
            page,
            left_out,
            not_in_project,
            ..
        } = build;
        written.map_err(|error| self.too_large(error, &bytes))?;
        let packed = (out.packer)
            .finish(page)
            .map_err(|error| self.too_large(error.into(), &bytes))?;
        Ok(Built {
            packed,
            bytes,
            left_out,
            not_in_project,
            entries: self.outline(choices).as_published(choices),
        })
    }

    fn empty_page(&self, choices: &PageChoices) -> Page {
        let based_on = &self.file.workspace.publication.based_on;
        Page {
            format: FORMAT,
            title: choices.title.trim().to_owned(),
            author: choices.author.trim().to_owned(),
            summary: choices.summary.trim().to_owned(),
            licence: choices.licence,
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            based_on: based_on
                .clone()
                .filter(|from| !choices.hides_based_on && valid_slug(&from.slug)),
            sheets: Vec::new(),
            results: Vec::new(),
            notes: Vec::new(),
            texts: Vec::new(),
            project: None,
            opens: Opens::default(),
            card: None,
            store: Vec::new(),
            parts: Vec::new(),
        }
    }

    /// Says how large a page that is too large would be, and what of it is
    /// the most.
    fn too_large(&self, error: BuildError, bytes: &BTreeMap<String, u64>) -> BuildError {
        let largest = (self.results.iter())
            .filter_map(|result| {
                Some(Largest {
                    id: result.id.clone(),
                    name: result.name.clone(),
                    bytes: *bytes.get(&result.id)?,
                })
            })
            .max_by_key(|largest| largest.bytes);
        match error {
            BuildError::Page(PageError::PageTooLarge { size }) => BuildError::TooLarge {
                bytes: size,
                largest,
                each: bytes.clone(),
            },
            BuildError::ProjectTooLarge { .. } => BuildError::ProjectTooLarge { largest },
            error => error,
        }
    }
}

impl<'a> Build<'a> {
    async fn all(&mut self, address: Option<&str>) -> Result<(), BuildError> {
        let ticked = |id: &str| self.choices.ticked.contains(id);
        let results: Vec<&'a Listed> = self.contents.ticked_results(self.choices).collect();
        let work: Vec<u64> = results.iter().map(|result| self.work_of(result)).collect();
        let of_results: u64 = work.iter().sum();
        let sheets = match ticked(SCHEMATIC) {
            true => self.contents.circuit.sheets.len() as u64 * SHEET_WORK,
            false => 0,
        };
        // The curves are written once for the page and once for its project,
        // and the last step is the link's picture.
        let with_project = ticked(PROJECT);
        let of_project = if with_project {
            of_results * TEXT_WORK
        } else {
            0
        };
        let progress = self.out.progress;
        progress.expect(sheets + of_results + of_project + 1);

        if ticked(SCHEMATIC) {
            self.schematic().await?;
        }
        for (result, work) in results.iter().zip(&work) {
            let done = progress.done();
            self.result(result).await?;
            progress.reach(done + work);
        }
        let size = self.out.size();
        if size > PAGE_LIMIT {
            return Err(PageError::PageTooLarge { size }.into());
        }
        if ticked(NOTES) {
            self.page.notes = paragraphs(&self.choices.note);
        }
        self.texts().await?;
        if with_project {
            self.project(address, &results, &work).await?;
        }
        self.page.opens = self.opens();
        if let Some(sheet) = &self.first_sheet
            && let Ok(picture) = card::draw(sheet)
        {
            self.page.card = Some(self.out.packer.add(FileKind::Png, &picture)?);
        }
        progress.advance(1);
        Ok(())
    }

    /// Writes with `write` and counts what it added for the entry `id`.
    async fn count<T>(
        &mut self,
        id: &str,
        write: impl AsyncFnOnce(&mut Self) -> Result<T, BuildError>,
    ) -> Result<T, BuildError> {
        self.out.progress.pause().await?;
        let before = self.out.size();
        let written = write(self).await;
        *self.bytes.entry(id.to_owned()).or_default() += self.out.size() - before;
        written
    }

    async fn schematic(&mut self) -> Result<(), BuildError> {
        self.count(SCHEMATIC, async |build| {
            let contents = build.contents;
            let circuit = &contents.circuit;
            // Every sheet has its place before one of them says what a block
            // on it opens.
            let mut drawn = Vec::new();
            for index in 0..circuit.sheets.len() {
                build.out.progress.pause().await?;
                drawn.push(drawing::draw(
                    &contents.model,
                    contents.labels,
                    circuit,
                    index,
                )?);
                build.out.progress.advance(SHEET_WORK);
            }
            build.references = drawn
                .iter_mut()
                .map(|sheet| {
                    let references = sheet.as_mut().map(|sheet| &mut sheet.references);
                    references.map(std::mem::take).unwrap_or_default()
                })
                .collect();
            let mut place = 0;
            for (placed, sheet) in build.placed.iter_mut().zip(&drawn) {
                *placed = sheet.as_ref().map(|sheet| {
                    place += 1;
                    (place - 1, sheet.scale)
                });
            }
            for (index, sheet) in drawn.into_iter().enumerate() {
                let Some(sheet) = sheet else { continue };
                let mut drawing = sheet.drawing;
                finish(&mut drawing, &build.placed);
                let master = &circuit.masters[circuit.sheets[index].master];
                build.page.sheets.push(Sheet {
                    name: clipped(&circuit.sheets[index].name, MAX_NAME),
                    depth: depth_under(build.page.sheets.last(), master.depth),
                    copies: master.copies.clone(),
                    drawing: build.out.packer.add_json(&drawing)?,
                });
                build.first_sheet.get_or_insert(drawing);
            }
            Ok(())
        })
        .await
    }

    async fn result(&mut self, result: &Listed) -> Result<(), BuildError> {
        self.count(&result.id, async |build| build.write_result(result).await)
            .await
    }

    async fn write_result(&mut self, result: &Listed) -> Result<(), BuildError> {
        let contents = self.contents;
        let model = &contents.model;
        let run = &model.simulation.retained.runs[result.run];
        let analysis = &run.analyses[result.analysis];
        let spelling = Spelling {
            digits: contents.digits(),
            quantities: model.preferences.quantity_presentation_policy(),
        };
        let sheets = Sheets {
            model,
            labels: contents.labels,
            circuit: &contents.circuit,
            placed: self.placed.clone(),
            references: Arc::clone(&self.references),
        };
        let place = self.page.results.len() as u32;
        let mut set = ResultSet {
            name: clipped(&result.name, MAX_NAME),
            about: clipped(&contents.how_made(result), MAX_PARAGRAPH),
            note: Vec::new(),
            note_figure: 0,
            stale: contents.is_older(run),
            figures: Vec::new(),
            values: values::measured(run, &result.members, spelling.digits),
        };
        let mut why = None;
        let Some(open) = &contents.sheets else {
            return Ok(());
        };
        here::bring_in(run).await;
        let mut reader = open();
        for view in &result.views {
            if !shows(self.choices, &result.id, &view.id) {
                continue;
            }
            self.out.progress.pause().await?;
            let drawn = match here::read(&mut *reader, view.request) {
                Ok(sheet) => {
                    // A family is drawn from the analysis its window opens on.
                    let shown = run.analyses.get(sheet.analysis).unwrap_or(analysis);
                    let drawn =
                        results::figures(&sheet, shown, &spelling, &sheets, &mut self.out).await;
                    if drawn.is_ok() {
                        let runs = &model.simulation.retained.runs;
                        self.reads.view(runs, result, view.request, &sheet);
                    }
                    drawn
                }
                Err(reason) => Err(BuildError::Nothing(reason)),
            };
            let drawn = match drawn {
                Ok(drawn) => drawn,
                Err(BuildError::Nothing(reason)) => {
                    why.get_or_insert(reason);
                    continue;
                }
                Err(error) => return Err(error),
            };
            if !drawn.is_empty() {
                let figure = FigureRef {
                    result: place,
                    figure: set.figures.len() as u32,
                };
                (self.figures).insert((result.id.clone(), view.id.clone()), figure);
            }
            for drawn in drawn {
                let name = match drawn.part {
                    "" => view.name.clone(),
                    part => format!("{}, {part}", view.name),
                };
                set.figures.push(Figure {
                    name: clipped(&name, MAX_NAME),
                    picture: drawn.picture,
                    lists: drawn.lists,
                    on_circuit: drawn.on_circuit,
                    content: drawn.content,
                });
            }
        }
        // The name of its one kind of view says nothing the result does not.
        if let [only] = set.figures.as_mut_slice() {
            only.name.clone_from(&set.name);
        }
        if set.figures.is_empty() {
            let why = why.unwrap_or_else(|| "There is nothing to show".to_owned());
            self.left_out
                .push((result.name.clone(), why.trim_end_matches('.').to_owned()));
            return Ok(());
        }
        let retained = &model.simulation.retained;
        (self.reads).values(&retained.runs, &retained.executed_decks, result);
        if let Some(note) = self.choices.result_notes.get(&result.id) {
            set.note = paragraphs(&note.text);
            let beside = (self.figures).get(&(result.id.clone(), note.figure.clone()));
            set.note_figure = beside.map_or(0, |beside| beside.figure);
        }
        set.values.iter_mut().for_each(fit_value);
        set.figures.iter_mut().for_each(fit_figure);
        self.page.results.push(set);
        Ok(())
    }

    async fn texts(&mut self) -> Result<(), BuildError> {
        let contents = self.contents;
        let choices = self.choices;
        let is_ticked = |text: &Text| text.refused.is_none() && choices.ticked.contains(&text.id);
        for text in &contents.texts.list {
            if !is_ticked(text) {
                // The page says that the circuit needs a model that it does
                // not have. What the author wrote and left out is not named.
                if text.is_needed && !matches!(text.origin, Origin::Netlist | Origin::Deck(_)) {
                    self.page.texts.push(TextFile {
                        name: clipped(&text.name, MAX_NAME),
                        language: text.language(),
                        about: text.refused.clone().unwrap_or_default(),
                        file: None,
                    });
                }
                continue;
            }
            self.count(&text.id, async |build| {
                for file in contents.texts.files_of(text, is_ticked).iter() {
                    let stored = build.text_file(&file.text)?;
                    build.page.texts.push(TextFile {
                        name: clipped(&file.name, MAX_NAME),
                        language: file.language,
                        about: clipped(&file.about, MAX_PARAGRAPH),
                        file: Some(stored),
                    });
                }
                Ok(())
            })
            .await?;
        }
        Ok(())
    }

    fn text_file(&mut self, text: &str) -> Result<FileRef, BuildError> {
        // A file with nothing in it is a file of one empty line.
        let text = if text.is_empty() { "\n" } else { text };
        Ok(self.out.packer.add(FileKind::Text, text.as_bytes())?)
    }

    async fn project(
        &mut self,
        address: Option<&str>,
        results: &[&Listed],
        work: &[u64],
    ) -> Result<(), BuildError> {
        let progress = self.out.progress;
        progress.pause().await?;
        let reduced =
            project::write(self.contents, self.choices, &self.reads, address, progress).await?;
        self.not_in_project = reduced.refused;
        let all: u64 = work.iter().sum();
        let (from, samples) = (progress.done(), reduced.text.sample_count().max(1));
        let too_long = |error| match error {
            PageError::FileTooLarge { .. } => BuildError::ProjectTooLarge { largest: None },
            error => error.into(),
        };
        let mut file = LongFile::new(FileKind::Project);
        let (mut written, mut of_samples) = (0, 0);
        for piece in reduced.text.pieces() {
            let text = progress.read(|| piece.text()).await?;
            file.write(&text).map_err(too_long)?;
            if file.size() > project::LONGEST {
                return Err(BuildError::ProjectTooLarge { largest: None });
            }
            if piece.samples() > 0 {
                written += piece.samples() as u64;
                of_samples += text.len() as u64;
            }
            let done = (all * TEXT_WORK) as f64 * written as f64 / samples as f64;
            progress.reach(from + done as u64);
        }
        let share_of_samples = of_samples as f64 / file.size().max(1) as f64;
        let before = self.out.packer.size();
        let stored = self.out.packer.add_long(file).map_err(too_long)?;
        self.page.project = Some(stored);
        let added = self.out.packer.size() - before;
        // Each result has the part of the file that its samples are, as nearly
        // as their number says it.
        let of_results = (added as f64 * share_of_samples) as u64;
        for (result, work) in results.iter().zip(work) {
            let share = (of_results as f64 * *work as f64 / all.max(1) as f64) as u64;
            *self.bytes.entry(result.id.clone()).or_default() += share;
        }
        self.bytes
            .insert(PROJECT.to_owned(), added.saturating_sub(of_results));
        progress.reach(from + all * TEXT_WORK);
        Ok(())
    }

    /// The figure or the sheet the author chose; the first sheet when none is
    /// chosen or the chosen one is not on the page.
    fn opens(&self) -> Opens {
        let sheet = |index: usize| self.placed.get(index).copied().flatten().map(|(at, _)| at);
        let first_sheet = (!self.page.sheets.is_empty()).then_some(0);
        let chosen = match &self.choices.opens {
            Some(OpensWith::Sheet(id)) => (0..self.placed.len())
                .find(|index| self.contents.sheet_id(*index) == *id)
                .and_then(sheet)
                .map(|sheet| Opens {
                    sheet: Some(sheet),
                    figure: None,
                }),
            Some(OpensWith::Figure { result, figure }) => (self.figures)
                .get(&(result.clone(), figure.clone()))
                .map(|figure| Opens {
                    sheet: first_sheet,
                    figure: Some(*figure),
                }),
            None => None,
        };
        chosen.unwrap_or_else(|| Opens {
            sheet: first_sheet,
            figure: (first_sheet.is_none() && !self.page.results.is_empty()).then_some(FigureRef {
                result: 0,
                figure: 0,
            }),
        })
    }

    /// The work a result is: mostly the samples it reads.
    fn work_of(&self, result: &Listed) -> u64 {
        let run = &self.contents.model.simulation.retained.runs[result.run];
        let members = result.members.iter();
        let samples: u64 = members
            .flat_map(|member| &run.analyses[*member].waveforms)
            .map(|wave| wave.y.len() as u64)
            .sum();
        samples + RESULT_WORK
    }
}

/// A sheet can be left out because it is empty, and the ones under it are
/// then one step under the sheet before them.
fn depth_under(above: Option<&Sheet>, depth: usize) -> u8 {
    let deepest = above.map_or(0, |above| usize::from(above.depth) + 1);
    depth.min(deepest).min(usize::from(u8::MAX)) as u8
}

/// Names the sheets of the page that blocks open, and leaves folders out of
/// the words on the sheet.
fn finish(drawing: &mut Drawing, placed: &[Option<(u32, Scale)>]) {
    for item in &mut drawing.items {
        let shapes = match item {
            Item::Part {
                value,
                opens,
                shapes,
                ..
            } => {
                *value = without_folders(value).into_owned();
                *opens = opens.and_then(|index| Some(placed.get(index as usize)?.as_ref()?.0));
                shapes
            }
            Item::Net { shapes, .. } | Item::Other { shapes } => shapes,
        };
        for shape in shapes {
            if let Shape::Text { text, .. } = shape {
                *text = without_folders(text).into_owned();
            }
        }
    }
}

/// `text` without folders and as long as the page allows. The end of a name
/// that long says nothing that its beginning does not.
fn clipped(text: &str, limit: usize) -> String {
    let text = without_folders(text);
    match text.char_indices().nth(limit) {
        Some(_) => text.chars().take(limit - 1).chain(['\u{2026}']).collect(),
        None => text.into_owned(),
    }
}

fn fit(text: &mut String, limit: usize) {
    *text = clipped(text, limit);
}

fn fit_value(value: &mut Measured) {
    fit(&mut value.name, MAX_NAME);
    for text in [&mut value.value, &mut value.limit, &mut value.why] {
        fit(text, MAX_PARAGRAPH);
    }
}

fn fit_figure(figure: &mut Figure) {
    for list in &mut figure.lists {
        fit(&mut list.name, MAX_NAME);
        fit(&mut list.about, MAX_PARAGRAPH);
        for row in &mut list.rows {
            for text in [&mut row.name, &mut row.value, &mut row.part, &mut row.net] {
                fit(text, MAX_NAME);
            }
            fit(&mut row.about, MAX_PARAGRAPH);
        }
    }
    figure
        .on_circuit
        .notes
        .iter_mut()
        .for_each(|note| fit(&mut note.text, MAX_NAME));
    if let Content::Strips(strips) = &mut figure.content {
        for trace in strips.strips.iter_mut().flat_map(|strip| &mut strip.traces) {
            fit(&mut trace.name, MAX_NAME);
            trace
                .runs
                .iter_mut()
                .for_each(|run| fit(&mut run.name, MAX_NAME));
        }
    }
}

/// "310 MB", with one decimal under ten.
pub fn megabytes(bytes: u64) -> String {
    let megabytes = bytes as f64 / 1e6;
    match megabytes < 10.0 {
        true => format!("{megabytes:.1} MB"),
        false => format!("{megabytes:.0} MB"),
    }
}

pub(crate) const PAGE_LIMIT: u64 = MAX_PAGE_BYTES;
pub(crate) const FILE_LIMIT: u64 = MAX_PART_BYTES as u64;
