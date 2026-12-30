//! An open project as the documents of a live session, and back.
//!
//! What often changes, or is large, is a document of its own: each sheet, each
//! source and model file, each result. The rest of the project is one more,
//! and names the others. A sheet goes out once as a whole and then change by
//! change. What only the host's computer has, such as the folder of a file,
//! stays there.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read as _, Write as _};

use flate2::write::DeflateEncoder;
use rspice_app_publish::Progress;
use rspice_cloud_live::{Content, Digest, DocumentKind};
use rspice_design::schematic::change::{Change, Drawing, Pages};
use rspice_design::schematic::owned::Schematic;
use rspice_formats::project_results::{ProjectSimulationRun, TextWithSamples};
use serde_json::Value;

use crate::io::ProjectSnapshot;
use crate::io::project_io::{load_project_text, serialize_project_file};
use crate::io::schematic_io::{load_schematic_text, serialize_schematic_compact};
use crate::product::RunId;
use crate::state::{CellViewRef, CrossSheetPortDefinition, OpenCellView, SchematicState, SheetId};

pub(crate) const PROJECT: &str = "project";
const SHEET: &str = "sheet/";
const SOURCE: &str = "source/";
const MODELS: &str = "models/";
const RESULT: &str = "result/";

/// Where the project has the pages of each drawing, and what is on them.
const CATALOGS: &str = "/workspace/design_management/sheet_catalogs";
const ASSIGNMENTS: &str = "object_assignments";

/// More than this no app can hold, whatever a content says that it unpacks to.
const LARGEST_UNPACKED: u64 = if cfg!(target_arch = "wasm32") {
    1 << 30
} else {
    8 << 30
};

/// A document as the host shares it.
pub(crate) struct Document {
    pub name: String,
    pub kind: DocumentKind,
    pub title: String,
    pub content: Content,
}

/// The document of the drawing under the key `view`.
pub(crate) fn sheet_name(view: &str) -> String {
    format!("{SHEET}{view}")
}

/// The key of the drawing that the document holds.
pub(crate) fn sheet_of(document: &str) -> Option<&str> {
    document.strip_prefix(SHEET)
}

/// The document of the result of `run`.
pub(crate) fn result_name(run: &impl std::fmt::Display) -> String {
    format!("{RESULT}{run}")
}

/// The run whose result the document holds.
pub(crate) fn run_of(document: &str) -> Option<RunId> {
    document.strip_prefix(RESULT)?.parse().ok()
}

fn pack(value: &impl serde::Serialize) -> Result<Content, String> {
    let mut packed = packer();
    serde_json::to_writer(&mut packed, value).map_err(|error| error.to_string())?;
    finish(packed)
}

fn packer() -> DeflateEncoder<Vec<u8>> {
    DeflateEncoder::new(Vec::new(), flate2::Compression::fast())
}

fn finish(packed: DeflateEncoder<Vec<u8>>) -> Result<Content, String> {
    Ok(packed.finish().map_err(|error| error.to_string())?.into())
}

fn unpack<T: serde::de::DeserializeOwned>(content: &[u8]) -> Result<T, String> {
    let mut text = Vec::new();
    flate2::read::DeflateDecoder::new(content)
        .take(LARGEST_UNPACKED)
        .read_to_end(&mut text)
        .map_err(|error| error.to_string())?;
    serde_json::from_slice(&text).map_err(|error| error.to_string())
}

/// `value` with the fields of every object in one order, so that the same
/// state always has the same content.
fn pack_in_order(mut value: Value) -> Result<Content, String> {
    value.sort_all_objects();
    pack(&value)
}

/// Which results the host's app holds for current, and which not.
pub(crate) type Judged = HashMap<RunId, bool>;

#[derive(serde::Deserialize, serde::Serialize)]
struct PackedProject {
    file: Value,
    current_results: Judged,
}

/// The project without its sheets, which are shared one by one, and without
/// its results: its sources, its model files and the rest. The digest is the
/// same as long as only what is on the sheets changes.
pub(crate) fn from_project(
    mut project: ProjectSnapshot,
    current_results: Judged,
) -> Result<(Digest, Vec<Document>), String> {
    let file = &mut project.file;
    file.simulation_results = Default::default();
    file.result_signal_sets.clear();
    // Where a person stands in the project, and how they look at results, is
    // their own.
    let workspace = &mut file.workspace;
    workspace.visualization_documents.clear();
    workspace.visualization_documents_changed_at.clear();
    let top = workspace.project.top_reference();
    let top_type = file
        .libraries
        .get_library(&top.library)
        .and_then(|library| library.get_cell(&top.cell))
        .and_then(|cell| cell.get_view(&top.view))
        .map(|view| view.view_type);
    if let Some(top_type) = top_type {
        workspace.open_views = vec![OpenCellView::new(top.clone(), top_type)];
        workspace.active_view = top;
    }
    let sheets = &mut workspace.design_management;
    let drawings: Vec<String> = sheets.sheet_catalogs().keys().cloned().collect();
    for drawing in drawings {
        if let Some(pages) = sheets.sheet_catalog_mut(&drawing)
            && let Some(first) = pages.sheets().first().map(|page| page.id())
        {
            pages.set_active(first).map_err(|error| error.to_string())?;
        }
    }
    file.leave_this_computer()
        .map_err(|error| error.to_string())?;
    let text = serialize_project_file(&project).map_err(|error| error.to_string())?;
    let mut value: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
    drop(text);

    let mut documents = Vec::new();
    if let Some(Value::Object(sheets)) = value.pointer_mut("/workspace/schematic_buffers") {
        for sheet in sheets.values_mut() {
            *sheet = Value::Null;
        }
    }
    // Which object is on which page goes with each sheet.
    if let Some(Value::Object(sheets)) = value.pointer_mut(CATALOGS) {
        for sheet in sheets.values_mut() {
            sheet[ASSIGNMENTS] = Value::Object(serde_json::Map::new());
        }
    }
    let mut take = |list: Option<&mut Value>, prefix: &str, named: &str, titled: &str| {
        let Some(Value::Array(list)) = list else {
            return Ok(());
        };
        for held in list {
            let text = |field: &str| held.get(field).and_then(Value::as_str).map(str::to_owned);
            let Some(name) = text(named) else {
                continue;
            };
            let title = text(titled).unwrap_or_else(|| name.clone());
            let name = format!("{prefix}{name}");
            let content = pack_in_order(std::mem::replace(held, Value::String(name.clone())))?;
            documents.push(Document {
                name,
                kind: DocumentKind::File,
                title,
                content,
            });
        }
        Ok::<_, String>(())
    };
    take(
        value.pointer_mut("/workspace/project_sources/bundles"),
        SOURCE,
        "id",
        "name",
    )?;
    take(
        value.pointer_mut("/execution_context/model_libraries"),
        MODELS,
        "name",
        "name",
    )?;
    let packed = |file| {
        let project = PackedProject {
            file,
            current_results: current_results.clone(),
        };
        pack_in_order(serde_json::to_value(project).map_err(|error| error.to_string())?)
    };
    let mut says: Vec<String> = (documents.iter())
        .map(|document| format!("{} {:?}", document.name, Digest::of(&document.content)))
        .collect();
    let mut without_sheets = value.clone();
    // A new object on a sheet counts these on. The project goes out again with
    // the numbers of now when the host's app holds a result for current.
    for counts in ["/workspace/project", "/workspace/design_management"] {
        if let Some(counted) = without_sheets.pointer_mut(counts) {
            counted["revision"] = Value::Null;
        }
    }
    if let Some(Value::Object(sheets)) = without_sheets.pointer_mut(CATALOGS) {
        for sheet in sheets.values_mut() {
            sheet["revision"] = Value::Null;
        }
    }
    says.push(format!("{:?}", Digest::of(&packed(without_sheets)?)));
    // Last, so that whoever has it has what it names.
    documents.push(Document {
        name: PROJECT.to_owned(),
        kind: DocumentKind::Project,
        title: project.file.workspace.project.name().to_owned(),
        content: packed(value)?,
    });
    Ok((Digest::of(says.join("\n").as_bytes()), documents))
}

/// The project that `documents` hold, or `None` while one that it names has
/// not arrived. The sheets `here` are as this app has them already.
pub(crate) fn to_project(
    documents: &BTreeMap<String, Content>,
    mut here: HashMap<String, Drawing>,
) -> Result<Option<(ProjectSnapshot, Judged)>, String> {
    let Some(project) = documents.get(PROJECT) else {
        return Ok(None);
    };
    let PackedProject {
        file: mut value,
        current_results,
    } = unpack(project)?;
    let mut pages = HashMap::new();
    if let Some(Value::Object(sheets)) = value.pointer_mut("/workspace/schematic_buffers") {
        for (view, sheet) in sheets {
            let mut packed = if let Some(here) = here.remove(view) {
                PackedSheet {
                    file: sheet_file(&Schematic::from_document(here.document))?,
                    pages: here.pages,
                }
            } else if let Some(content) = documents.get(&sheet_name(view)) {
                unpack(content)?
            } else {
                return Ok(None);
            };
            *sheet = packed.file["schematic"].take();
            pages.insert(view.clone(), packed.pages);
        }
    }
    if let Some(Value::Object(catalogs)) = value.pointer_mut(CATALOGS) {
        for (view, catalog) in catalogs {
            put_on_pages(catalog, pages.remove(view).unwrap_or_default())?;
        }
    }
    for list in [
        "/workspace/project_sources/bundles",
        "/execution_context/model_libraries",
    ] {
        if let Some(Value::Array(list)) = value.pointer_mut(list) {
            for held in list {
                match held.as_str().map(|name| documents.get(name)) {
                    Some(Some(content)) => *held = unpack(content)?,
                    Some(None) => return Ok(None),
                    None => {}
                }
            }
        }
    }
    let text = value.to_string();
    drop(value);
    load_project_text(&text, None)
        .map(|project| Some((project, current_results)))
        .map_err(|error| error.to_string())
}

/// Say in `catalog`, the pages of a drawing, what is on them. A sheet may have
/// gone on since the project was packed: what is on a page that the project
/// does not have yet has none, and a connection between two pages goes with an
/// object that it began or ended at.
fn put_on_pages(catalog: &mut Value, mut pages: Pages) -> Result<(), String> {
    let there: HashSet<SheetId> = (catalog["sheets"].as_array().into_iter().flatten())
        .filter_map(|page| serde_json::from_value(page["id"].clone()).ok())
        .collect();
    pages.retain(|_, page| there.contains(page));
    if let Some(Value::Array(ports)) = catalog.get_mut("cross_sheet_ports") {
        ports.retain(|port| {
            serde_json::from_value::<CrossSheetPortDefinition>(port["definition"].clone())
                .is_ok_and(|connection| connection.stands_on(&pages))
        });
    }
    catalog[ASSIGNMENTS] = serde_json::to_value(pages).map_err(|error| error.to_string())?;
    Ok(())
}

/// What others see as the name of the drawing under the key `view`.
pub(crate) fn sheet_title(view: &str) -> String {
    CellViewRef::from_key(view).map_or_else(|| view.to_owned(), |view| view.cell)
}

/// A drawing, and which page of it each object is on.
pub(crate) struct Sheet {
    pub drawing: SchematicState,
    pub pages: Pages,
}

impl Sheet {
    pub fn into_drawing(self) -> Drawing {
        Drawing {
            document: self.drawing.document().clone(),
            pages: self.pages,
        }
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
struct PackedSheet {
    file: Value,
    pages: Pages,
}

/// The drawing under the key `view` as others get it.
pub(crate) fn from_sheet(view: &str, drawing: &Drawing) -> Result<Document, String> {
    let shared = rspice_project::drawing_for_another_person(&Schematic::from_document(
        drawing.document.clone(),
    ))
    .map_err(|error| error.to_string())?;
    let packed = PackedSheet {
        file: sheet_file(&shared)?,
        pages: drawing.pages.clone(),
    };
    Ok(Document {
        name: sheet_name(view),
        kind: DocumentKind::Sheet,
        title: sheet_title(view),
        content: pack_in_order(serde_json::to_value(packed).map_err(|error| error.to_string())?)?,
    })
}

fn sheet_file(drawing: &Schematic) -> Result<Value, String> {
    let file = serialize_schematic_compact(drawing).map_err(|error| error.to_string())?;
    serde_json::from_slice(&file).map_err(|error| error.to_string())
}

pub(crate) fn to_sheet(content: &[u8]) -> Result<Sheet, String> {
    let packed: PackedSheet = unpack(content)?;
    Ok(Sheet {
        drawing: load_schematic_text(&packed.file.to_string(), None)
            .map_err(|error| error.to_string())?,
        pages: packed.pages,
    })
}

/// What somebody did to a sheet, which [`Change`] is already as others see it.
pub(crate) fn from_change(change: &Change) -> Result<Content, String> {
    pack(change)
}

pub(crate) fn to_change(content: &[u8]) -> Result<Change, String> {
    unpack(content)
}

/// A result with its samples, as others get it. A browser may still be
/// fetching them.
pub(crate) async fn from_result(mut run: ProjectSimulationRun) -> Result<Content, String> {
    rspice_project::result_for_another_person(&mut run).map_err(|error| error.to_string())?;
    let text = TextWithSamples::of(|text| Ok(serde_json::to_writer(text, &run)?))
        .map_err(|error| error.to_string())?;
    drop(run);
    let reads = Progress::default();
    let mut packed = packer();
    for piece in text.pieces() {
        let text = reads.read(|| piece.text()).await;
        packed
            .write_all(&text.map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;
    }
    finish(packed)
}

pub(crate) fn to_result(content: &[u8]) -> Result<ProjectSimulationRun, String> {
    unpack(content)
}

#[cfg(test)]
mod tests {
    use rspice_app_services::workbench::lifecycle::project_lifecycle::{
        LifecycleSource, LifecycleView, SignalSetSource, snapshot,
    };
    use rspice_design::drc::DrcWaiver;
    use rspice_design::schematic::change::DrawingView;
    use rspice_project::publication::ProjectPublication;
    use rspice_project::{change_by_another_person, change_for_another_person};

    use super::*;
    use crate::state::{ComponentType, Point, WireJunctionPolicy};
    use crate::workbench::app_state::{Model, PlatformState};
    use crate::workbench::state::Workspace;

    const FOLDER: &str = "C:\\Users\\Ann Lee\\kit";

    struct NoPresentation;

    impl SignalSetSource for NoPresentation {
        fn saved_signal_sets(&self) -> Vec<crate::state::result_presentation::SignalSet> {
            Vec::new()
        }
    }

    /// A drawing that names a file on this computer, with a finding that Ann
    /// accepted.
    fn drawing() -> SchematicState {
        let mut drawing = SchematicState::default();
        let part = drawing.add_component(ComponentType::Resistor, Point::new(2, 4));
        drawing.add_component(ComponentType::Capacitor, Point::new(8, 4));
        drawing
            .waive(DrcWaiver {
                rule: "DRC-FLOATING-NODE".to_owned(),
                object: format!("component:{part}"),
                reason: "It is a test point.".to_owned(),
                author: "Ann Lee".to_owned(),
                waived_at_ms: 1,
            })
            .unwrap();
        let mut document = drawing.document().clone();
        document.components[0].params = format!("file={FOLDER}\\r.csv");
        SchematicState::from_document(document)
    }

    fn text(content: &[u8]) -> String {
        unpack::<Value>(content).unwrap().to_string()
    }

    #[test]
    fn what_a_guest_does_leaves_what_only_the_host_has() {
        let mine = Drawing {
            document: drawing().document().clone(),
            pages: Pages::new(),
        };
        let shared = from_sheet("sheet", &mine).unwrap().content;
        assert!(!text(&shared).contains("Ann Lee"), "{}", text(&shared));

        let found = to_sheet(&shared).unwrap().drawing;
        let mut theirs = found.clone();
        theirs.add_component(ComponentType::Inductor, Point::new(14, 4));
        let mut document = theirs.document().clone();
        document.components[0].value = "2k".to_owned();
        document.components[1].value = "22p".to_owned();
        // Not even an app that somebody changed makes Ann's look elsewhere.
        document.components[2].params = r"file=\\server\share\l.csv".to_owned();
        document.document_policy.wire_junctions = WireJunctionPolicy::AnyAngle;
        let pages = Pages::new();
        let between = |before, after| {
            Change::between(
                DrawingView {
                    document: before,
                    pages: &pages,
                },
                DrawingView {
                    document: after,
                    pages: &pages,
                },
            )
        };
        let sent = from_change(&between(found.document(), &document)).unwrap();

        let change = to_change(&sent).unwrap();
        let change = change_by_another_person(change, &mine.document).unwrap();
        let mut merged = Schematic::from_document(mine.document.clone());
        merged.take_in(&change, &mut Pages::new()).unwrap();
        let (merged, mine) = (merged.document(), &mine.document);
        assert_eq!(merged.components.len(), 3);
        assert_eq!(merged.components[0].value, "2k");
        assert_eq!(merged.components[0].params, mine.components[0].params);
        assert_eq!(merged.components[1].value, "22p");
        assert_eq!(merged.components[2].params, "file=l.csv");
        assert_eq!(merged.waivers, mine.waivers);

        let back = change_for_another_person(&between(mine, merged)).unwrap();
        assert!(!text(&from_change(&back).unwrap()).contains("Ann Lee"));
        assert_eq!(back.objects().len(), 3);
    }

    #[test]
    fn a_project_comes_back_whole_from_its_documents() {
        let mut model = Model::session_start();
        model.schematic = drawing();
        let front = model.drawing_in_front().unwrap();
        let parts: Vec<u64> = (model.schematic.document().components.iter())
            .map(|part| part.id)
            .collect();
        let content = &mut model.workspace.content;
        (content.design_management)
            .bootstrap_for_cell_view(&front, "Sheet 1", parts)
            .unwrap();
        let _ = model.sync_active_schematic_to_workspace();
        let platform = PlatformState::default();
        let judged = Judged::from([(RunId::new(), true), (RunId::new(), false)]);
        let share = |model: &Model| {
            let view = LifecycleView {
                model,
                platform: &platform,
                workspace: Workspace::Design,
                presentation: &NoPresentation,
            };
            let project = snapshot(&view.lifecycle_view()).unwrap();
            let (digest, documents) = from_project(project, judged.clone()).unwrap();
            (digest, named(documents))
        };
        let (digest, mut documents) = share(&model);
        assert!(!text(&documents[PROJECT]).contains("Ann Lee"));
        // The page that Ann published the project as is not the guest's.
        let page = ProjectPublication {
            slug: Some("k7m2p9wr4tsx".to_owned()),
            ..ProjectPublication::default()
        };
        model.workspace.content.set_publication(page);
        assert_eq!(share(&model).0, digest);

        // Nothing opens before every sheet is there.
        assert!(to_project(&documents, HashMap::new()).unwrap().is_none());
        for (view, buffer) in &model.workspace.content.schematic_buffers {
            let drawing = Drawing {
                document: buffer.document().clone(),
                pages: model.pages_of(view),
            };
            let sheet = from_sheet(view, &drawing).unwrap();
            documents.insert(sheet.name, sheet.content);
        }
        let (opened, theirs) = to_project(&documents, HashMap::new())
            .unwrap()
            .expect("every sheet is there");
        assert_eq!(theirs, judged);
        let catalogs = &opened.file.workspace.design_management;
        let pages = catalogs.sheet_catalog(&front).unwrap();
        assert_eq!(pages.object_assignments().len(), 2);
        assert_eq!(pages.object_assignments(), &model.pages_of(&front));
        let (_, again) = from_project(opened, theirs).unwrap();
        for (name, content) in named(again) {
            assert_eq!(text(&content), text(&documents[&name]), "{name}");
        }

        // What is drawn goes out with the sheet, and leaves the project as it
        // was.
        (model.schematic).add_component(ComponentType::Inductor, Point::new(14, 4));
        let _ = model.sync_active_schematic_to_workspace();
        assert_eq!(model.pages_of(&front).len(), 3);
        assert_eq!(share(&model).0, digest);
        model.workspace.content.project.description = "A filter".to_owned();
        assert_ne!(share(&model).0, digest);
    }

    fn named(documents: Vec<Document>) -> BTreeMap<String, Content> {
        (documents.into_iter())
            .map(|document| (document.name, document.content))
            .collect()
    }
}
