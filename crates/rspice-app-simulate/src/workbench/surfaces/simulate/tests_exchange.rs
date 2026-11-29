//! Export setup and Import setup: one test's whole setup in a file of its
//! own, to keep or to carry to another project, and a file read back as a
//! new test.
//!
//! An import adds a test named after the file, numbered past the names the
//! project holds, and opens it. It reads what it can: an analysis plan it
//! cannot read refuses the file, and any other part it cannot read, a model
//! library the project does not hold or a run it does not keep is left out
//! and said, so a file from another project or another build still brings
//! what it can.

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::product::{ObjectRevision, SimulationPlanId};
use crate::simulation::plan::SimulationPlan;
use crate::state::SimulationPlanPayload;
use crate::workbench::app_state::{Model, SimulationPlanImportDocument, SimulationPlanName};
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, record_plan_refusal};

#[cfg(test)]
mod tests;

/// What the file says it is, and the version of its layout this build
/// writes and reads.
const FORMAT: &str = "rspice.test-setup";
const VERSION: u16 = 1;

/// The file's extension, and the name the chooser files it under. A file
/// saved as plain JSON opens too.
const EXTENSION: &str = "rspice-test";
const JSON_EXTENSION: &str = "json";
const FILTER_LABEL: &str = "RSpice test setup";

/// The whole file: what it is, then the test and what its pages hold.
#[derive(serde::Serialize)]
struct TestSetupFile<'a> {
    format: &'a str,
    version: u16,
    test: SimulationPlanImportDocument,
    pages: SimulationPlanPayload,
}

/// The test `id`'s setup as a file's text.
pub(crate) fn export_test_setup(model: &Model, id: SimulationPlanId) -> Result<String, String> {
    let test = model
        .sim_setup
        .export_plan(id)
        .map_err(|error| error.to_string())?;
    let pages = model
        .workspace
        .content
        .plan_data(id)
        .cloned()
        .unwrap_or_default();
    serde_json::to_string_pretty(&TestSetupFile {
        format: FORMAT,
        version: VERSION,
        test,
        pages,
    })
    .map_err(|error| format!("The setup could not be written: {error}."))
}

/// A file read as a test's setup, and each part of it that could not be.
#[derive(Debug)]
pub(crate) struct ReadSetup {
    pub(crate) test: SimulationPlanImportDocument,
    pub(crate) pages: SimulationPlanPayload,
    pub(crate) unread: Vec<String>,
}

/// Read `text` as a test setup file.
pub(crate) fn read_test_setup(text: &str) -> Result<ReadSetup, String> {
    let value: Value = serde_json::from_str(text)
        .map_err(|_| "The file is not a test setup: it does not read as JSON.".to_owned())?;
    if value.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err("The file is not an RSpice test setup.".to_owned());
    }
    let version = value.get("version").and_then(Value::as_u64).unwrap_or(0);
    if version > u64::from(VERSION) {
        return Err("The file was written by a newer RSpice; update RSpice to read it.".to_owned());
    }
    let empty = Value::Object(serde_json::Map::new());
    let test = value.get("test").unwrap_or(&empty);
    let pages = value.get("pages").unwrap_or(&empty);
    let analysis_plan = test
        .get("analysis_plan")
        .cloned()
        .ok_or_else(|| "The file holds no analyses.".to_owned())
        .and_then(|plan| {
            serde_json::from_value::<SimulationPlan>(plan)
                .map_err(|error| format!("The file's analyses could not be read: {error}."))
        })?;
    let mut unread = Vec::new();
    let test = SimulationPlanImportDocument {
        source_plan_id: part(test, "source_plan_id", "", &mut Vec::new())
            .unwrap_or_else(SimulationPlanId::new),
        source_revision: part(test, "source_revision", "", &mut Vec::new())
            .unwrap_or(ObjectRevision::INITIAL),
        name: SimulationPlanName::default(),
        analysis_plan,
        reference_pvt: part(test, "reference_pvt", "reference corner", &mut unread)
            .unwrap_or_default(),
        run_set: part(test, "run_set", "corners and sweeps", &mut unread).unwrap_or_default(),
        model_bindings: items(test, "model_bindings", "model libraries", &mut unread),
        design_configuration: part(
            test,
            "design_configuration",
            "design configuration",
            &mut unread,
        )
        .unwrap_or_default(),
        save_policy: part(test, "save_policy", "saving settings", &mut unread).unwrap_or_default(),
        options: part(test, "options", "solver options", &mut unread).unwrap_or_default(),
        soa_checks: part(
            test,
            "soa_checks",
            "safe operating area checks",
            &mut unread,
        ),
    };
    let pages = SimulationPlanPayload {
        design_variables: items(pages, "design_variables", "variables", &mut unread),
        saved_outputs: items(pages, "saved_outputs", "outputs", &mut unread),
        capture_groups: items(pages, "capture_groups", "saving groups", &mut unread),
        specs: items(pages, "specs", "specification rows", &mut unread),
        specification_definitions: items(
            pages,
            "specification_definitions",
            "specifications",
            &mut unread,
        ),
        specification_policy: part(
            pages,
            "specification_policy",
            "specification settings",
            &mut unread,
        )
        .unwrap_or_default(),
        regression_baseline_run: part(
            pages,
            "regression_baseline_run",
            "regression baseline",
            &mut unread,
        )
        .flatten(),
        regression_tolerances: items(
            pages,
            "regression_tolerances",
            "regression tolerances",
            &mut unread,
        ),
    };
    Ok(ReadSetup {
        test,
        pages,
        unread,
    })
}

/// The part `key` of `parent`; `None` when it is absent, or when it does
/// not read, which `unread` then says under `what`.
fn part<T: DeserializeOwned>(
    parent: &Value,
    key: &str,
    what: &str,
    unread: &mut Vec<String>,
) -> Option<T> {
    let value = parent.get(key)?;
    match serde_json::from_value(value.clone()) {
        Ok(read) => Some(read),
        Err(_) => {
            unread.push(format!("The {what} could not be read."));
            None
        }
    }
}

/// The list `key` of `parent`, each item that reads; `unread` says how many
/// did not, under `what`.
fn items<T: DeserializeOwned>(
    parent: &Value,
    key: &str,
    what: &str,
    unread: &mut Vec<String>,
) -> Vec<T> {
    let Some(value) = parent.get(key) else {
        return Vec::new();
    };
    let Some(listed) = value.as_array() else {
        unread.push(format!("The {what} could not be read."));
        return Vec::new();
    };
    let read = listed
        .iter()
        .filter_map(|item| serde_json::from_value(item.clone()).ok())
        .collect::<Vec<T>>();
    let lost = listed.len() - read.len();
    if lost > 0 {
        unread.push(format!(
            "{lost} of the {} {what} could not be read.",
            listed.len()
        ));
    }
    read
}

/// Add the test the file `text` holds as a new test named after `stem`, and
/// open it: one step. Returns what was left out.
pub(crate) fn import_test_setup(
    cx: &mut Cx<'_, SimulateFeature>,
    stem: &str,
    text: &str,
) -> Result<Vec<String>, String> {
    let ReadSetup {
        mut test,
        mut pages,
        mut unread,
    } = read_test_setup(text)?;
    // A model library this project does not hold is left out, to bind on
    // the Models page.
    let manager = &cx.model.model_library_manager;
    test.model_bindings.retain(|binding| {
        let held = manager
            .validate_simulation_plan_bindings(std::slice::from_ref(binding))
            .is_ok();
        if !held {
            unread.push(format!(
                "The model library {} is not in this project; bind one on the Models page.",
                binding.library_name
            ));
        }
        held
    });
    if let rspice_simulation_contract::design_configuration::DesignConfiguration::Named(id) =
        test.design_configuration
        && cx
            .model
            .workspace
            .content
            .configuration_sets
            .find(id)
            .is_none()
    {
        test.design_configuration = Default::default();
        unread.push(
            "The design configuration the file names is not in this project; the test uses \
             the one used for runs."
                .to_owned(),
        );
    }
    if let Some(run) = pages.regression_baseline_run
        && !cx
            .model
            .simulation
            .retained
            .runs
            .iter()
            .any(|kept| kept.run_id == run)
    {
        pages.regression_baseline_run = None;
        unread.push(
            "The regression baseline is a run this project does not keep; choose one in \
             Verify."
                .to_owned(),
        );
    }
    let name = cx.model.sim_setup.unused_plan_name(stem);
    test.name = SimulationPlanName::new(name).map_err(|error| error.to_string())?;
    cx.model.import_test(test, &pages)?;
    super::tests_list::opened(cx);
    Ok(unread)
}

/// Say what an import left out: on the status bar, and each on the
/// Console.
fn report_unread(cx: &mut Cx<'_, SimulateFeature>, unread: &[String]) {
    if unread.is_empty() {
        return;
    }
    for line in unread {
        cx.model.record_plan_receipt(line.clone());
    }
    cx.wb.prompt(unread.join(" "));
}

/// The file name a test's setup is offered under: its name with what a
/// file name cannot hold put aside.
fn file_name(name: &str) -> String {
    let stem = name
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || matches!(character, ' ' | '-' | '_' | '.') {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    let stem = stem.trim();
    let stem = if stem.is_empty() { "test" } else { stem };
    format!("{stem}.{EXTENSION}")
}

/// Export the test `id`'s setup to a file the reader chooses.
pub(crate) fn export_to_file(cx: &mut Cx<'_, SimulateFeature>, id: SimulationPlanId) {
    let name = cx
        .model
        .sim_setup
        .plan_name(id)
        .map_or_else(String::new, ToString::to_string);
    let saved = export_test_setup(cx.model, id)
        .and_then(|text| save_file(&file_name(&name), text.into_bytes()));
    if let Err(error) = saved {
        record_plan_refusal(cx, error);
    }
}

/// Choose a setup file to import; on the desktop it is read and imported
/// at once, in the browser when the chooser answers.
pub(crate) fn import_from_file(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>) {
    match choose_file(ctx) {
        Some(Ok((stem, text))) => finish_import(cx, &stem, &text),
        Some(Err(error)) => record_plan_refusal(cx, error),
        None => {}
    }
}

fn finish_import(cx: &mut Cx<'_, SimulateFeature>, stem: &str, text: &str) {
    match import_test_setup(cx, stem, text) {
        Ok(unread) => report_unread(cx, &unread),
        Err(error) => record_plan_refusal(cx, error),
    }
}

/// Collect what the browser's chooser read since the last frame.
pub(crate) fn poll(ctx: &egui::Context, cx: &mut Cx<'_, SimulateFeature>) {
    match chooser::take(ctx) {
        Some(Ok((stem, text))) => finish_import(cx, &stem, &text),
        Some(Err(error)) => record_plan_refusal(cx, error),
        None => {}
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn save_file(name: &str, bytes: Vec<u8>) -> Result<(), String> {
    let Some(path) = rfd::FileDialog::new()
        .add_filter(FILTER_LABEL, &[EXTENSION, JSON_EXTENSION])
        .set_file_name(name)
        .save_file()
    else {
        return Ok(());
    };
    // Published whole or not at all, over what the destination held when
    // it was chosen.
    let expected = crate::io::durable_file::observe_expected_content(&path)
        .map_err(|error| format!("The file could not be written: {error}."))?;
    crate::io::durable_file::compare_exchange_bytes(&path, expected, &bytes)
        .map_err(|error| format!("The file could not be written: {error}."))
}

#[cfg(target_arch = "wasm32")]
fn save_file(name: &str, bytes: Vec<u8>) -> Result<(), String> {
    let name = name.to_owned();
    wasm_bindgen_futures::spawn_local(async move {
        if let Some(file) = rfd::AsyncFileDialog::new()
            .add_filter(FILTER_LABEL, &[EXTENSION, JSON_EXTENSION])
            .set_file_name(&name)
            .save_file()
            .await
        {
            let _ = file.write(&bytes).await;
        }
    });
    Ok(())
}

/// The file's name without its extension, which an imported test is named
/// after.
fn stem_of(name: &str) -> String {
    std::path::Path::new(name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name)
        .to_owned()
}

/// A chosen file's name and text, or why it could not be read; `None`
/// when no file was chosen, or not yet.
type Chosen = Option<Result<(String, String), String>>;

#[cfg(not(target_arch = "wasm32"))]
fn choose_file(_ctx: &egui::Context) -> Chosen {
    let path = rfd::FileDialog::new()
        .add_filter(FILTER_LABEL, &[EXTENSION, JSON_EXTENSION])
        .pick_file()?;
    let stem = stem_of(&path.to_string_lossy());
    Some(
        std::fs::read(&path)
            .map(|bytes| (stem, String::from_utf8_lossy(&bytes).into_owned()))
            .map_err(|error| format!("The file could not be read: {error}.")),
    )
}

#[cfg(target_arch = "wasm32")]
fn choose_file(ctx: &egui::Context) -> Chosen {
    chooser::start(ctx);
    None
}

/// The browser's chooser answers on a later frame; what it read waits here
/// until a frame collects it.
mod chooser {
    #[cfg(target_arch = "wasm32")]
    type Mailbox = std::sync::Arc<std::sync::Mutex<super::Chosen>>;

    #[cfg(target_arch = "wasm32")]
    fn mailbox_id() -> egui::Id {
        egui::Id::new("simulate.tests.import-setup")
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn start(ctx: &egui::Context) {
        let id = mailbox_id();
        if ctx.data(|data| data.get_temp::<Mailbox>(id)).is_some() {
            return;
        }
        let mailbox: Mailbox = std::sync::Arc::new(std::sync::Mutex::new(None));
        ctx.data_mut(|data| data.insert_temp(id, mailbox.clone()));
        let repaint = ctx.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let picked = rfd::AsyncFileDialog::new()
                .add_filter(
                    super::FILTER_LABEL,
                    &[super::EXTENSION, super::JSON_EXTENSION],
                )
                .pick_file()
                .await;
            let result = match picked {
                Some(file) => {
                    let stem = super::stem_of(&file.file_name());
                    let bytes = file.read().await;
                    Some(Ok((stem, String::from_utf8_lossy(&bytes).into_owned())))
                }
                None => None,
            };
            if let Ok(mut slot) = mailbox.lock() {
                *slot = result;
            }
            repaint.request_repaint();
        });
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn take(ctx: &egui::Context) -> super::Chosen {
        let id = mailbox_id();
        let mailbox = ctx.data(|data| data.get_temp::<Mailbox>(id))?;
        let taken = mailbox.lock().ok().and_then(|mut slot| slot.take());
        if taken.is_some() || std::sync::Arc::strong_count(&mailbox) == 1 {
            ctx.data_mut(|data| data.remove::<Mailbox>(id));
        }
        taken
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) const fn take(_ctx: &egui::Context) -> super::Chosen {
        None
    }
}
