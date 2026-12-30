//! An open project as the documents of a live session, and back.
//!
//! What often changes, or is large, is a document of its own: each sheet, each
//! source and model file, each result. The rest of the project is one more,
//! and names the others. What only the host's computer has, such as the folder
//! of a file, stays there.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read as _, Write as _};

use rspice_cloud_live::{Content, DocumentKind};
use rspice_design::schematic::owned::Schematic;
use rspice_formats::project_results::{ProjectSimulationRun, TextWithSamples};
use serde_json::Value;

use crate::io::ProjectSnapshot;
use crate::io::project_io::{load_project_text, serialize_project_file};
use crate::io::schematic_io::{load_schematic_text, serialize_schematic_compact};
use crate::product::RunId;
use crate::state::{CellViewRef, OpenCellView, SchematicState, SheetId};

pub(crate) const PROJECT: &str = "project";
const SHEET: &str = "sheet/";
const SOURCE: &str = "source/";
const MODELS: &str = "models/";
const RESULT: &str = "result/";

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
    pack_with(|packed| serde_json::to_writer(packed, value).map_err(|error| error.to_string()))
}

fn pack_with(
    write: impl FnOnce(&mut flate2::write::DeflateEncoder<Vec<u8>>) -> Result<(), String>,
) -> Result<Content, String> {
    let mut packed = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    write(&mut packed)?;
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
/// its results: its sources, its model files and the rest.
pub(crate) fn from_project(
    mut project: ProjectSnapshot,
    current_results: Judged,
) -> Result<Vec<Document>, String> {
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
    // Last, so that whoever has it has what it names.
    documents.push(Document {
        name: PROJECT.to_owned(),
        kind: DocumentKind::Project,
        title: project.file.workspace.project.name().to_owned(),
        content: pack_in_order(
            serde_json::to_value(PackedProject {
                file: value,
                current_results,
            })
            .map_err(|error| error.to_string())?,
        )?,
    });
    Ok(documents)
}

/// The project that `documents` hold, or `None` while one that it names has
/// not arrived.
pub(crate) fn to_project(
    documents: &BTreeMap<String, Content>,
) -> Result<Option<(ProjectSnapshot, Judged)>, String> {
    let Some(project) = documents.get(PROJECT) else {
        return Ok(None);
    };
    let PackedProject {
        file: mut value,
        current_results,
    } = unpack(project)?;
    if let Some(Value::Object(sheets)) = value.pointer_mut("/workspace/schematic_buffers") {
        for (view, sheet) in sheets {
            let Some(content) = documents.get(&sheet_name(view)) else {
                return Ok(None);
            };
            let mut packed: PackedSheet = unpack(content)?;
            *sheet = packed.file["schematic"].take();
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

/// What others see as the name of the drawing under the key `view`.
pub(crate) fn sheet_title(view: &str) -> String {
    CellViewRef::from_key(view).map_or_else(|| view.to_owned(), |view| view.cell)
}

/// A drawing, and which page of it each object is on.
pub(crate) struct Sheet {
    pub drawing: SchematicState,
    pub pages: BTreeMap<u64, SheetId>,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct PackedSheet {
    file: Value,
    pages: BTreeMap<u64, SheetId>,
}

/// The drawing under the key `view` as others get it.
pub(crate) fn from_sheet(
    view: &str,
    drawing: &Schematic,
    pages: &BTreeMap<u64, SheetId>,
) -> Result<Document, String> {
    let packed = PackedSheet {
        file: shared_sheet(drawing)?,
        pages: pages.clone(),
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

fn shared_sheet(drawing: &Schematic) -> Result<Value, String> {
    let shared =
        rspice_project::drawing_for_another_person(drawing).map_err(|error| error.to_string())?;
    sheet_file(&shared)
}

fn read_sheet(packed: PackedSheet) -> Result<Sheet, String> {
    Ok(Sheet {
        drawing: load_schematic_text(&packed.file.to_string(), None)
            .map_err(|error| error.to_string())?,
        pages: packed.pages,
    })
}

pub(crate) fn to_sheet(content: &[u8]) -> Result<Sheet, String> {
    read_sheet(unpack(content)?)
}

/// The sheet that somebody drew on what was shared of `mine`. What they left
/// alone is as `mine` has it, with what the others do not see.
pub(crate) fn to_my_sheet(content: &[u8], mine: &Schematic) -> Result<Sheet, String> {
    let mut packed: PackedSheet = unpack(content)?;
    let mut mine = Schematic::from_document(mine.document().clone());
    mine.strip_runtime_connections_for_save();
    keep(&mut packed.file, &shared_sheet(&mine)?, &sheet_file(&mine)?);
    read_sheet(packed)
}

/// Put `mine` back wherever `drawn` still is what was `shared` of it.
fn keep(drawn: &mut Value, shared: &Value, mine: &Value) {
    if drawn == shared {
        *drawn = mine.clone();
        return;
    }
    match (drawn, shared, mine) {
        (Value::Object(drawn), Value::Object(shared), Value::Object(mine)) => {
            for (field, value) in drawn {
                if let (Some(shared), Some(mine)) = (shared.get(field), mine.get(field)) {
                    keep(value, shared, mine);
                }
            }
        }
        (Value::Array(drawn), Value::Array(shared), Value::Array(mine))
            if shared.len() == mine.len() =>
        {
            let id = |value: &Value| value.get("id").map(Value::to_string);
            let by_id: BTreeMap<String, usize> = (shared.iter().enumerate())
                .filter_map(|(at, value)| Some((id(value)?, at)))
                .collect();
            for value in drawn {
                let at = match id(value) {
                    Some(id) => by_id.get(&id).copied(),
                    None => shared.iter().position(|shared| shared == value),
                };
                if let Some(at) = at {
                    keep(value, &shared[at], &mine[at]);
                }
            }
        }
        _ => {}
    }
}

/// A result with its samples, as others get it.
pub(crate) fn from_result(mut run: ProjectSimulationRun) -> Result<Content, String> {
    rspice_project::result_for_another_person(&mut run).map_err(|error| error.to_string())?;
    let text = TextWithSamples::of(|text| Ok(serde_json::to_writer(text, &run)?))
        .map_err(|error| error.to_string())?;
    drop(run);
    pack_with(|packed| {
        for piece in text.pieces() {
            packed
                .write_all(&piece.text()?)
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    })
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

    use super::*;
    use crate::state::{ComponentType, Point};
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
    fn a_guests_drawing_leaves_what_only_the_host_has() {
        let mine = drawing();
        let shared = from_sheet("sheet", mine.editor_ref().design, &BTreeMap::new())
            .unwrap()
            .content;
        assert!(!text(&shared).contains("Ann Lee"), "{}", text(&shared));

        let mut theirs = to_sheet(&shared).unwrap().drawing;
        theirs.add_component(ComponentType::Inductor, Point::new(14, 4));
        let mut document = theirs.document().clone();
        document.components[1].value = "22p".to_owned();
        let theirs = SchematicState::from_document(document);
        let drawn = from_sheet("sheet", theirs.editor_ref().design, &BTreeMap::new())
            .unwrap()
            .content;

        let merged = to_my_sheet(&drawn, mine.editor_ref().design)
            .unwrap()
            .drawing;
        let (merged, mine) = (merged.document(), mine.document());
        assert_eq!(merged.components.len(), 3);
        assert_eq!(merged.components[0], mine.components[0]);
        assert_eq!(merged.components[1].value, "22p");
        assert_eq!(merged.waivers, mine.waivers);
    }

    #[test]
    fn a_project_comes_back_whole_from_its_documents() {
        let mut model = Model::session_start();
        model.schematic = drawing();
        let _ = model.sync_active_schematic_to_workspace();
        let platform = PlatformState::default();
        let view = LifecycleView {
            model: &model,
            platform: &platform,
            workspace: Workspace::Design,
            presentation: &NoPresentation,
        };
        let project = snapshot(&view.lifecycle_view()).unwrap();
        let judged = Judged::from([(RunId::new(), true), (RunId::new(), false)]);
        let mut documents: BTreeMap<String, Content> = (from_project(project, judged.clone())
            .unwrap())
        .into_iter()
        .map(|document| (document.name, document.content))
        .collect();
        assert!(!text(&documents[PROJECT]).contains("Ann Lee"));

        // Nothing opens before every sheet is there.
        assert!(to_project(&documents).unwrap().is_none());
        let buffers = &model.workspace.content.schematic_buffers;
        for (view, buffer) in buffers {
            let sheet = from_sheet(view, buffer, &BTreeMap::new()).unwrap();
            documents.insert(sheet.name, sheet.content);
        }
        let (opened, theirs) = to_project(&documents)
            .unwrap()
            .expect("every sheet is there");
        assert_eq!(theirs, judged);
        let again: BTreeMap<String, Content> = (from_project(opened, theirs).unwrap())
            .into_iter()
            .map(|document| (document.name, document.content))
            .collect();
        for (name, content) in again {
            assert_eq!(text(&content), text(&documents[&name]), "{name}");
        }
    }
}
