//! Model files handed over to a browser's page, read in its worker: the page
//! draws while a process library is read, and Cancel stops the worker.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
use rspice_simulation::model_import::{
    BROWSER_MODEL_IMPORT_PROTOCOL_VERSION, BrowserModelImportWorkerMetadata, HandedFiles,
    ReadModelFile,
};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

use super::{
    ModelFileRead, ModelFileReading, ModelLibraryManager, handed_library, is_veriloga,
    read_handed_file,
};

/// What a worker that failed without a reason is said to have done.
const STOPPED: &str = "the reader stopped unexpectedly";

/// A worker that is reading: the flag its reading is cancelled by, and what
/// ends the wait for its answer.
struct Running {
    cancel: Arc<AtomicBool>,
    stop: Function,
}

thread_local! {
    static RUNNING: RefCell<Vec<Running>> = const { RefCell::new(Vec::new()) };
}

/// Read `entries` of `files` for `reading`, and call `finished` once it
/// holds what they became.
pub(super) fn start(
    reading: ModelFileReading,
    files: HandedFiles,
    entries: Vec<String>,
    catalog: ModelLibraryManager,
    finished: impl Fn() + 'static,
) {
    wasm_bindgen_futures::spawn_local(async move {
        let reads = read(&reading.cancel, &files, entries, &catalog).await;
        reading.done.store(reads.len(), Ordering::Relaxed);
        if let Ok(mut slot) = reading.outcome.lock() {
            *slot = Some(if reading.is_cancelled() {
                Vec::new()
            } else {
                reads
            });
        }
        finished();
    });
}

/// Let the worker go that reads for the reading `cancel` cancels.
pub(super) fn stop(cancel: &Arc<AtomicBool>) {
    let stopped = RUNNING.with(|running| {
        let mut running = running.borrow_mut();
        let at = running
            .iter()
            .position(|one| Arc::ptr_eq(&one.cancel, cancel))?;
        Some(running.swap_remove(at))
    });
    if let Some(running) = stopped {
        let _ = running.stop.call0(&JsValue::UNDEFINED);
    }
}

/// Every entry read: the model files by the worker, and the Verilog-A files
/// here, which are short and need their includes' text.
async fn read(
    cancel: &Arc<AtomicBool>,
    files: &HandedFiles,
    entries: Vec<String>,
    catalog: &ModelLibraryManager,
) -> Vec<ModelFileRead> {
    let models = entries
        .iter()
        .filter(|entry| !is_veriloga(Path::new(entry)))
        .cloned()
        .collect::<Vec<_>>();
    let answered = if models.is_empty() {
        Ok(Vec::new())
    } else {
        read_in_worker(cancel, files, &models).await
    };
    let mut read = match answered {
        Ok(read) if read.len() == models.len() => models.into_iter().zip(read).collect(),
        Ok(_) => refused(models, STOPPED),
        Err(reason) => refused(models, &reason),
    };
    entries
        .into_iter()
        .map(|entry| {
            let outcome = match read.remove(&entry) {
                Some(read) => read.map(|read| handed_library(catalog, files, read)),
                None => read_handed_file(catalog, files, &entry),
            };
            ModelFileRead {
                path: PathBuf::from(entry),
                outcome,
            }
        })
        .collect()
}

fn refused(entries: Vec<String>, reason: &str) -> HashMap<String, Result<ReadModelFile, String>> {
    entries
        .into_iter()
        .map(|entry| (entry, Err(reason.to_owned())))
        .collect()
}

async fn read_in_worker(
    cancel: &Arc<AtomicBool>,
    files: &HandedFiles,
    entries: &[String],
) -> Result<Vec<Result<ReadModelFile, String>>, String> {
    let (message, transfer) = request(files, entries)?;
    let options = web_sys::WorkerOptions::new();
    options.set_type(web_sys::WorkerType::Module);
    let worker = web_sys::Worker::new_with_options(&worker_url()?, &options)
        .map_err(|error| message_of(&error))?;
    let mut parts = None;
    let answer = Promise::new(&mut |resolve, reject| parts = Some((resolve, reject)));
    let (resolve, reject) = parts.ok_or(STOPPED)?;
    let onmessage = {
        let reject = reject.clone();
        Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |event: web_sys::MessageEvent| {
            let data = event.data();
            match field(&data, "type").as_string().as_deref() {
                Some("model-import-result") => {
                    let _ = resolve.call1(&JsValue::UNDEFINED, &field(&data, "response"));
                }
                Some("model-import-error" | "error") => {
                    let _ = reject.call1(&JsValue::UNDEFINED, &field(&data, "error"));
                }
                _ => {}
            }
        })
    };
    let onerror = {
        let reject = reject.clone();
        Closure::<dyn FnMut(web_sys::ErrorEvent)>::new(move |event: web_sys::ErrorEvent| {
            let _ = reject.call1(&JsValue::UNDEFINED, &JsValue::from_str(&event.message()));
        })
    };
    worker.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
    worker.set_onerror(Some(onerror.as_ref().unchecked_ref()));
    RUNNING.with(|running| {
        running.borrow_mut().push(Running {
            cancel: Arc::clone(cancel),
            stop: reject,
        });
    });
    let answered = match worker.post_message_with_transfer(&message, &transfer) {
        Ok(()) => wasm_bindgen_futures::JsFuture::from(answer)
            .await
            .map_err(|error| message_of(&error)),
        Err(error) => Err(message_of(&error)),
    };
    RUNNING.with(|running| {
        running
            .borrow_mut()
            .retain(|one| !Arc::ptr_eq(&one.cancel, cancel));
    });
    worker.terminate();
    drop((onmessage, onerror));
    decoded(&answered?)
}

/// The message that asks for `entries` of `files`, and the buffers it hands
/// over rather than copies.
fn request(files: &HandedFiles, entries: &[String]) -> Result<(Object, Array), String> {
    let buffers = Array::new();
    let transfer = Array::new();
    let mut file_names = Vec::new();
    for (name, bytes) in files.files() {
        let view = Uint8Array::from(bytes);
        transfer.push(&view.buffer());
        buffers.push(&view);
        file_names.push(name.to_owned());
    }
    let metadata = serde_json::to_string(&BrowserModelImportWorkerMetadata {
        protocol_version: BROWSER_MODEL_IMPORT_PROTOCOL_VERSION,
        naming: files.naming(),
        entries: entries.to_vec(),
        file_names,
    })
    .map_err(|error| error.to_string())?;
    let asked = object(&[
        ("metadata", JsValue::from_str(&metadata)),
        ("buffers", buffers.into()),
    ])?;
    let message = object(&[
        ("type", JsValue::from_str("run-model-import")),
        ("id", JsValue::from_f64(1.0)),
        ("request", asked.into()),
    ])?;
    Ok((message, transfer))
}

fn decoded(response: &JsValue) -> Result<Vec<Result<ReadModelFile, String>>, String> {
    let protocol = field(response, "protocolVersion").as_f64();
    if protocol != Some(f64::from(BROWSER_MODEL_IMPORT_PROTOCOL_VERSION)) {
        return Err(
            "the page and its reader are of different versions; reload the page".to_owned(),
        );
    }
    let bytes = field(response, "modelFileBytes")
        .dyn_into::<Uint8Array>()
        .map_err(|_| STOPPED.to_owned())?;
    serde_json::from_slice(&bytes.to_vec()).map_err(|error| error.to_string())
}

fn object(fields: &[(&str, JsValue)]) -> Result<Object, String> {
    let object = Object::new();
    for (name, value) in fields {
        Reflect::set(&object, &JsValue::from_str(name), value)
            .map_err(|error| message_of(&error))?;
    }
    Ok(object)
}

fn worker_url() -> Result<String, String> {
    field(&js_sys::global(), "__RSPICE_SIM_WORKER_URL")
        .as_string()
        .filter(|url| !url.trim().is_empty())
        .ok_or_else(|| "the page names no worker to read it".to_owned())
}

fn field(value: &JsValue, name: &str) -> JsValue {
    Reflect::get(value, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
}

fn message_of(error: &JsValue) -> String {
    error
        .as_string()
        .or_else(|| field(error, "message").as_string())
        .filter(|message| !message.trim().is_empty())
        .unwrap_or_else(|| STOPPED.to_owned())
}
