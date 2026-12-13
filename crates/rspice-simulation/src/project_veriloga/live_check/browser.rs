//! The browser's check worker: one worker kept for checks, so each check
//! after the first costs only its reading. A check cannot be stopped inside
//! the worker, so letting go of a check the worker is still running ends the
//! worker, and the next check starts another.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;

use js_sys::{Object, Reflect};
use rspice_design::project_sources::ProjectSourceBundle;
use rspice_vocabulary::diagnostics::SourceDiagnostic;
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;

use super::{VerilogACheckRequest, VerilogACheckResponse};
use crate::js_error::js_error_message;

/// What stops a browser check: cancelled, or dropped with its last clone,
/// it ends the worker running the check, while that is still the check the
/// worker runs.
#[derive(Debug, Clone, Default)]
pub struct CheckCancellation {
    held: Arc<Held>,
}

/// The check's request id, once it is sent; 0 before.
#[derive(Debug, Default)]
struct Held {
    request: AtomicU32,
}

impl CheckCancellation {
    pub fn cancel(&self) {
        stop(self.held.request.load(Ordering::Relaxed));
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        stop(self.request.load(Ordering::Relaxed));
    }
}

/// The check the worker is running, and where its findings go.
struct Pending {
    id: u32,
    sender: mpsc::Sender<Vec<SourceDiagnostic>>,
    wake: Rc<dyn Fn()>,
}

struct CheckWorker {
    worker: web_sys::Worker,
    pending: Option<Pending>,
    /// The worker failed; the next check starts another.
    broken: bool,
    _onmessage: Closure<dyn FnMut(web_sys::MessageEvent)>,
    _onerror: Closure<dyn FnMut(web_sys::ErrorEvent)>,
}

impl Drop for CheckWorker {
    fn drop(&mut self) {
        self.worker.set_onmessage(None);
        self.worker.set_onerror(None);
        self.worker.terminate();
    }
}

thread_local! {
    static NEXT_REQUEST_ID: Cell<u32> = const { Cell::new(0) };
    static CHECK_WORKER: RefCell<Option<CheckWorker>> = const { RefCell::new(None) };
}

/// Send the check of `bundle` to the check worker. A check that cannot be
/// sent drops `sender` unanswered.
pub(super) fn start(
    bundle: ProjectSourceBundle,
    selected_module: Option<String>,
    cancellation: &CheckCancellation,
    sender: mpsc::Sender<Vec<SourceDiagnostic>>,
    wake: Rc<dyn Fn()>,
) {
    let id = allocate_request_id();
    cancellation.held.request.store(id, Ordering::Relaxed);
    let request = VerilogACheckRequest::new(id, bundle, selected_module);
    if let Err(error) = send(&request, sender, wake) {
        web_sys::console::warn_1(&JsValue::from_str(&format!(
            "The Verilog-A check could not start: {error}"
        )));
    }
}

fn send(
    request: &VerilogACheckRequest,
    sender: mpsc::Sender<Vec<SourceDiagnostic>>,
    wake: Rc<dyn Fn()>,
) -> Result<(), String> {
    let message = Object::new();
    Reflect::set(
        &message,
        &JsValue::from_str("type"),
        &JsValue::from_str("check-veriloga"),
    )
    .map_err(js_error_message)?;
    Reflect::set(
        &message,
        &JsValue::from_str("id"),
        &JsValue::from_f64(f64::from(request.id)),
    )
    .map_err(js_error_message)?;
    let encoded = serde_wasm_bindgen::to_value(request)
        .map_err(|error| format!("Could not encode the check request: {error}"))?;
    Reflect::set(&message, &JsValue::from_str("request"), &encoded).map_err(js_error_message)?;

    // One check at a time: a worker that failed, or is still on another
    // check, is ended, outside any of its own handlers.
    let stale = CHECK_WORKER.with(|slot| {
        let mut slot = slot.borrow_mut();
        slot.as_ref()
            .is_some_and(|worker| worker.broken || worker.pending.is_some())
            .then(|| slot.take())
            .flatten()
    });
    drop(stale);
    if CHECK_WORKER.with(|slot| slot.borrow().is_none()) {
        let worker = spawn()?;
        CHECK_WORKER.with(|slot| *slot.borrow_mut() = Some(worker));
    }
    CHECK_WORKER.with(|slot| {
        let mut slot = slot.borrow_mut();
        let worker = slot
            .as_mut()
            .ok_or_else(|| "The check worker is missing.".to_owned())?;
        worker
            .worker
            .post_message(&message)
            .map_err(js_error_message)?;
        worker.pending = Some(Pending {
            id: request.id,
            sender,
            wake,
        });
        Ok(())
    })
}

fn spawn() -> Result<CheckWorker, String> {
    let options = web_sys::WorkerOptions::new();
    options.set_type(web_sys::WorkerType::Module);
    let worker =
        web_sys::Worker::new_with_options(&worker_url()?, &options).map_err(js_error_message)?;
    let onmessage = Closure::<dyn FnMut(web_sys::MessageEvent)>::wrap(Box::new(
        |event: web_sys::MessageEvent| {
            let data = event.data();
            let id = numeric_property(&data, "id");
            match string_property(&data, "type").as_deref() {
                Some("veriloga-check-result") => answer(
                    id,
                    Reflect::get(&data, &JsValue::from_str("response"))
                        .map_err(js_error_message)
                        .and_then(|value| {
                            serde_wasm_bindgen::from_value::<VerilogACheckResponse>(value)
                                .map_err(|error| error.to_string())
                        }),
                ),
                Some("veriloga-check-error") | Some("error") => {
                    answer(id, Err(string_property(&data, "error").unwrap_or_default()))
                }
                _ => {}
            }
        },
    ));
    worker.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
    let onerror =
        Closure::<dyn FnMut(web_sys::ErrorEvent)>::wrap(Box::new(|event: web_sys::ErrorEvent| {
            answer(None, Err(event.message()))
        }));
    worker.set_onerror(Some(onerror.as_ref().unchecked_ref()));
    Ok(CheckWorker {
        worker,
        pending: None,
        broken: false,
        _onmessage: onmessage,
        _onerror: onerror,
    })
}

/// Hand the worker's answer to the check it is running, when it answers
/// that check (`id`, or no id for a failure of the worker itself). A check
/// the worker failed is dropped unanswered, and the worker is not used
/// again.
fn answer(id: Option<u32>, answer: Result<VerilogACheckResponse, String>) {
    let failed = answer.is_err();
    let Some(pending) = CHECK_WORKER.with(|slot| {
        let mut slot = slot.borrow_mut();
        let worker = slot.as_mut()?;
        let answers = worker
            .pending
            .as_ref()
            .is_some_and(|pending| id.is_none_or(|id| id == pending.id));
        if !answers {
            return None;
        }
        worker.broken |= failed;
        worker.pending.take()
    }) else {
        return;
    };
    match answer.and_then(|response| response.into_findings(pending.id)) {
        Ok(findings) => {
            let _ = pending.sender.send(findings);
        }
        Err(error) => web_sys::console::warn_1(&JsValue::from_str(&format!(
            "The Verilog-A check failed: {error}"
        ))),
    }
    (pending.wake)();
}

/// End the check worker if it is running the check `id`.
fn stop(id: u32) {
    if id == 0 {
        return;
    }
    let ended = CHECK_WORKER.with(|slot| {
        let mut slot = slot.borrow_mut();
        slot.as_ref()
            .and_then(|worker| worker.pending.as_ref())
            .is_some_and(|pending| pending.id == id)
            .then(|| slot.take())
            .flatten()
    });
    drop(ended);
}

fn allocate_request_id() -> u32 {
    NEXT_REQUEST_ID.with(|next| {
        let value = next.get().wrapping_add(1).max(1);
        next.set(value);
        value
    })
}

fn worker_url() -> Result<String, String> {
    Reflect::get(
        &js_sys::global(),
        &JsValue::from_str("__RSPICE_SIM_WORKER_URL"),
    )
    .map_err(js_error_message)?
    .as_string()
    .filter(|url| !url.trim().is_empty())
    .ok_or_else(|| "The worker URL is unavailable.".to_owned())
}

fn string_property(value: &JsValue, property: &str) -> Option<String> {
    Reflect::get(value, &JsValue::from_str(property))
        .ok()
        .and_then(|value| value.as_string())
}

fn numeric_property(value: &JsValue, property: &str) -> Option<u32> {
    Reflect::get(value, &JsValue::from_str(property))
        .ok()
        .and_then(|value| value.as_f64())
        .filter(|value| {
            value.is_finite()
                && *value >= 1.0
                && *value <= f64::from(u32::MAX)
                && value.fract() == 0.0
        })
        .map(|value| value as u32)
}
