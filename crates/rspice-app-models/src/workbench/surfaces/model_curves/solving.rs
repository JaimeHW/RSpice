//! One request's curves solving off the page thread: on the pool of task
//! threads every run shares on desktop, in a worker of its own in the
//! browser. Dropping the last handle stops it.

use rspice_simulation::model_curves::{CurveKey, CurveRequest, CurveRunError, CurveSet};

pub(super) type Answer = Result<CurveSet, CurveRunError>;

/// A request being solved.
#[derive(Debug)]
pub(super) struct Solving {
    key: CurveKey,
    #[cfg(not(target_arch = "wasm32"))]
    job: rspice_simulation::model_curves::CurveJob,
    #[cfg(target_arch = "wasm32")]
    run: browser::WorkerRun,
}

impl Solving {
    /// Start solving `request`; `ctx` is asked for a frame when the answer is
    /// in.
    pub(super) fn start(request: CurveRequest, ctx: &egui::Context) -> Self {
        let key = request.key();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let ctx = ctx.clone();
            Self {
                key,
                job: rspice_simulation::model_curves::CurveJob::start(request, move || {
                    ctx.request_repaint();
                }),
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self {
                key,
                run: browser::WorkerRun::start(&request, ctx),
            }
        }
    }

    pub(super) fn key(&self) -> &CurveKey {
        &self.key
    }

    /// The answer, once it is in; handed over once.
    pub(super) fn take(&self) -> Option<Answer> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.job.take()
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.run.take()
        }
    }

    /// Stop solving. The answer that follows says the curves were cancelled.
    pub(super) fn cancel(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.job.cancel();
        #[cfg(target_arch = "wasm32")]
        self.run.cancel();
    }
}

#[cfg(target_arch = "wasm32")]
mod browser {
    //! The browser's half: a module worker per request, sent the request's
    //! text and answering with the curves' bytes. Cancelling ends the worker,
    //! which is the only way to stop a solve the page cannot reach into.

    use std::cell::RefCell;
    use std::collections::HashMap;

    use js_sys::{Object, Reflect, Uint8Array};
    use rspice_simulation::model_curves::{
        CurveRequest, CurveRunError, MODEL_CURVES_PROTOCOL_VERSION, decode_answer, encode_request,
    };
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;

    use super::Answer;

    /// A worker the page holds for one request, and what it answered.
    struct Held {
        worker: web_sys::Worker,
        _onmessage: Closure<dyn FnMut(web_sys::MessageEvent)>,
        _onerror: Closure<dyn FnMut(web_sys::ErrorEvent)>,
        answer: Option<Answer>,
    }

    thread_local! {
        static NEXT_ID: std::cell::Cell<u32> = const { std::cell::Cell::new(1) };
        /// Every worker solving, by the id its handle holds: a handle is sent
        /// between frames with the page's state, a worker never leaves the
        /// page's thread.
        static HELD: RefCell<HashMap<u32, Held>> = RefCell::new(HashMap::new());
        /// The answers of requests whose worker never started.
        static UNSTARTED: RefCell<HashMap<u32, Answer>> = RefCell::new(HashMap::new());
    }

    /// The handle of one request's worker.
    #[derive(Debug)]
    pub(super) struct WorkerRun {
        id: u32,
    }

    impl WorkerRun {
        pub(super) fn start(request: &CurveRequest, ctx: &egui::Context) -> Self {
            let id = NEXT_ID.with(|next| {
                let id = next.get();
                next.set(id.wrapping_add(1).max(1));
                id
            });
            let run = Self { id };
            if let Err(message) = spawn(id, request, ctx) {
                let answer = Err(CurveRunError::Request(message));
                if HELD.with(|held| held.borrow().contains_key(&id)) {
                    settle(id, answer);
                } else {
                    UNSTARTED.with(|unstarted| unstarted.borrow_mut().insert(id, answer));
                }
            }
            run
        }

        pub(super) fn take(&self) -> Option<Answer> {
            if let Some(answer) =
                UNSTARTED.with(|unstarted| unstarted.borrow_mut().remove(&self.id))
            {
                return Some(answer);
            }
            HELD.with(|held| {
                held.borrow_mut()
                    .get_mut(&self.id)
                    .and_then(|run| run.answer.take())
            })
        }

        pub(super) fn cancel(&self) {
            HELD.with(|held| {
                if let Some(run) = held.borrow_mut().get_mut(&self.id)
                    && run.answer.is_none()
                {
                    run.worker.terminate();
                    run.answer = Some(Err(CurveRunError::Cancelled));
                }
            });
        }
    }

    impl Drop for WorkerRun {
        fn drop(&mut self) {
            UNSTARTED.with(|unstarted| unstarted.borrow_mut().remove(&self.id));
            if let Some(run) = HELD.with(|held| held.borrow_mut().remove(&self.id)) {
                run.worker.terminate();
            }
        }
    }

    fn settle(id: u32, answer: Answer) {
        HELD.with(|held| {
            if let Some(run) = held.borrow_mut().get_mut(&id)
                && run.answer.is_none()
            {
                run.answer = Some(answer);
                run.worker.terminate();
            }
        });
    }

    fn message_of(error: JsValue) -> String {
        error
            .as_string()
            .or_else(|| {
                error
                    .dyn_ref::<js_sys::Error>()
                    .map(|error| String::from(error.message()))
            })
            .unwrap_or_else(|| "The curves worker failed.".to_owned())
    }

    fn spawn(id: u32, request: &CurveRequest, ctx: &egui::Context) -> Result<(), String> {
        let url = Reflect::get(
            &js_sys::global(),
            &JsValue::from_str("__RSPICE_SIM_WORKER_URL"),
        )
        .map_err(message_of)?
        .as_string()
        .filter(|url| !url.trim().is_empty())
        .ok_or_else(|| "The page has no worker to solve curves in.".to_owned())?;
        let options = web_sys::WorkerOptions::new();
        options.set_type(web_sys::WorkerType::Module);
        let worker = web_sys::Worker::new_with_options(&url, &options).map_err(message_of)?;

        let repaint = ctx.clone();
        let onmessage = Closure::<dyn FnMut(web_sys::MessageEvent)>::wrap(Box::new(
            move |event: web_sys::MessageEvent| {
                let data = event.data();
                let property = |name: &str| Reflect::get(&data, &JsValue::from_str(name)).ok();
                if property("id").and_then(|value| value.as_f64()) != Some(f64::from(id)) {
                    return;
                }
                let answer = match property("type")
                    .and_then(|value| value.as_string())
                    .as_deref()
                {
                    Some("model-curves-result") => property("response")
                        .ok_or_else(|| {
                            CurveRunError::Request("The curves worker answered nothing.".to_owned())
                        })
                        .and_then(|response| decode(&response)),
                    Some("model-curves-error" | "error") => Err(CurveRunError::Request(
                        property("error")
                            .and_then(|value| value.as_string())
                            .unwrap_or_else(|| "The curves worker failed.".to_owned()),
                    )),
                    _ => return,
                };
                settle(id, answer);
                repaint.request_repaint();
            },
        ));
        worker.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
        let repaint = ctx.clone();
        let onerror = Closure::<dyn FnMut(web_sys::ErrorEvent)>::wrap(Box::new(
            move |event: web_sys::ErrorEvent| {
                let message = event.message();
                settle(
                    id,
                    Err(CurveRunError::Request(if message.is_empty() {
                        "The curves worker failed.".to_owned()
                    } else {
                        message
                    })),
                );
                repaint.request_repaint();
            },
        ));
        worker.set_onerror(Some(onerror.as_ref().unchecked_ref()));

        let text = encode_request(request)?;
        let inner = Object::new();
        Reflect::set(
            &inner,
            &JsValue::from_str("protocolVersion"),
            &JsValue::from_f64(f64::from(MODEL_CURVES_PROTOCOL_VERSION)),
        )
        .map_err(message_of)?;
        Reflect::set(
            &inner,
            &JsValue::from_str("request"),
            &JsValue::from_str(&text),
        )
        .map_err(message_of)?;
        let message = Object::new();
        Reflect::set(
            &message,
            &JsValue::from_str("type"),
            &JsValue::from_str("run-model-curves"),
        )
        .map_err(message_of)?;
        Reflect::set(
            &message,
            &JsValue::from_str("id"),
            &JsValue::from_f64(f64::from(id)),
        )
        .map_err(message_of)?;
        Reflect::set(&message, &JsValue::from_str("request"), &inner).map_err(message_of)?;
        HELD.with(|held| {
            held.borrow_mut().insert(
                id,
                Held {
                    worker: worker.clone(),
                    _onmessage: onmessage,
                    _onerror: onerror,
                    answer: None,
                },
            );
        });
        worker.post_message(&message).map_err(message_of)
    }

    /// The curves out of the worker's answer.
    fn decode(response: &JsValue) -> Answer {
        let failed = |message: &str| Err(CurveRunError::Request(message.to_owned()));
        let protocol = Reflect::get(response, &JsValue::from_str("protocolVersion"))
            .ok()
            .and_then(|value| value.as_f64());
        if protocol != Some(f64::from(MODEL_CURVES_PROTOCOL_VERSION)) {
            return failed("The curves worker answered in a protocol this page does not read.");
        }
        let Ok(bytes) = Reflect::get(response, &JsValue::from_str("answerBytes")) else {
            return failed("The curves worker answered without its curves.");
        };
        let bytes = Uint8Array::new(&bytes).to_vec();
        decode_answer(&bytes).unwrap_or_else(|message| Err(CurveRunError::Request(message)))
    }
}
