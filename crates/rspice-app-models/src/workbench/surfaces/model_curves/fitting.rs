//! A fit of a model's parameters running off the page thread: on the pool
//! of task threads every run shares on desktop, in a worker of its own in
//! the browser. Dropping the handle stops it.

use rspice_simulation::model_curves::{CurveRunError, FitOutcome, FitRequest, FitStep};

/// What a fit answers.
pub(crate) type Fitted = Result<FitOutcome, CurveRunError>;

/// A fit under way.
#[derive(Debug)]
pub(crate) struct Fitting {
    #[cfg(not(target_arch = "wasm32"))]
    job: rspice_simulation::model_curves::FitJob,
    #[cfg(target_arch = "wasm32")]
    run: browser::WorkerFit,
}

impl Fitting {
    /// Start `request`; `ctx` is asked for a frame each time the error falls
    /// and when the answer is in.
    pub(crate) fn start(request: FitRequest, ctx: &egui::Context) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let ctx = ctx.clone();
            Self {
                job: rspice_simulation::model_curves::FitJob::start(request, move || {
                    ctx.request_repaint();
                }),
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self {
                run: browser::WorkerFit::start(&request, ctx),
            }
        }
    }

    /// The fit as it stood when the error last fell, once.
    pub(crate) fn step(&self) -> Option<FitStep> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.job.step()
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.run.step()
        }
    }

    /// The answer, once it is in; handed over once.
    pub(crate) fn take(&self) -> Option<Fitted> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.job.take()
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.run.take()
        }
    }

    /// Stop the fit.
    pub(crate) fn cancel(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.job.cancel();
        #[cfg(target_arch = "wasm32")]
        self.run.cancel();
    }
}

#[cfg(target_arch = "wasm32")]
mod browser {
    //! The browser's half: a module worker per fit, sent the request's text,
    //! telling of each fall of the error as it comes and answering with the
    //! fit's bytes. Stopping ends the worker, which is the only way to stop
    //! a fit the page cannot reach into.

    use std::cell::RefCell;
    use std::collections::HashMap;

    use js_sys::{Object, Reflect, Uint8Array};
    use rspice_simulation::model_curves::{
        CurveRunError, FitRequest, FitStep, MODEL_CURVES_PROTOCOL_VERSION, decode_fit_answer,
        decode_fit_step, encode_fit_request,
    };
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;

    use super::Fitted;

    /// A worker the page holds for one fit, how it last stood and what it
    /// answered.
    struct Held {
        worker: web_sys::Worker,
        _onmessage: Closure<dyn FnMut(web_sys::MessageEvent)>,
        _onerror: Closure<dyn FnMut(web_sys::ErrorEvent)>,
        step: Option<FitStep>,
        answer: Option<Fitted>,
    }

    thread_local! {
        static NEXT_ID: std::cell::Cell<u32> = const { std::cell::Cell::new(1) };
        /// Every worker fitting, by the id its handle holds.
        static HELD: RefCell<HashMap<u32, Held>> = RefCell::new(HashMap::new());
        /// The answers of fits whose worker never started.
        static UNSTARTED: RefCell<HashMap<u32, Fitted>> = RefCell::new(HashMap::new());
    }

    /// The handle of one fit's worker.
    #[derive(Debug)]
    pub(super) struct WorkerFit {
        id: u32,
    }

    impl WorkerFit {
        pub(super) fn start(request: &FitRequest, ctx: &egui::Context) -> Self {
            let id = NEXT_ID.with(|next| {
                let id = next.get();
                next.set(id.wrapping_add(1).max(1));
                id
            });
            if let Err(message) = spawn(id, request, ctx) {
                let answer = Err(CurveRunError::Request(message));
                if HELD.with(|held| held.borrow().contains_key(&id)) {
                    settle(id, answer);
                } else {
                    UNSTARTED.with(|unstarted| unstarted.borrow_mut().insert(id, answer));
                }
            }
            Self { id }
        }

        pub(super) fn step(&self) -> Option<FitStep> {
            HELD.with(|held| {
                held.borrow_mut()
                    .get_mut(&self.id)
                    .and_then(|run| run.step.take())
            })
        }

        pub(super) fn take(&self) -> Option<Fitted> {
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

    impl Drop for WorkerFit {
        fn drop(&mut self) {
            UNSTARTED.with(|unstarted| unstarted.borrow_mut().remove(&self.id));
            if let Some(run) = HELD.with(|held| held.borrow_mut().remove(&self.id)) {
                run.worker.terminate();
            }
        }
    }

    fn settle(id: u32, answer: Fitted) {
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
            .unwrap_or_else(|| "The fit's worker failed.".to_owned())
    }

    fn spawn(id: u32, request: &FitRequest, ctx: &egui::Context) -> Result<(), String> {
        let url = Reflect::get(
            &js_sys::global(),
            &JsValue::from_str("__RSPICE_SIM_WORKER_URL"),
        )
        .map_err(message_of)?
        .as_string()
        .filter(|url| !url.trim().is_empty())
        .ok_or_else(|| "The page has no worker to fit the model in.".to_owned())?;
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
                    Some("model-fit-step") => {
                        let step = property("step")
                            .and_then(|value| value.as_string())
                            .and_then(|text| decode_fit_step(&text).ok());
                        if let Some(step) = step {
                            HELD.with(|held| {
                                if let Some(run) = held.borrow_mut().get_mut(&id) {
                                    run.step = Some(step);
                                }
                            });
                            repaint.request_repaint();
                        }
                        return;
                    }
                    Some("model-fit-result") => property("response")
                        .ok_or_else(|| {
                            CurveRunError::Request("The fit's worker answered nothing.".to_owned())
                        })
                        .and_then(|response| decode(&response)),
                    Some("model-fit-error" | "error") => Err(CurveRunError::Request(
                        property("error")
                            .and_then(|value| value.as_string())
                            .unwrap_or_else(|| "The fit's worker failed.".to_owned()),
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
                        "The fit's worker failed.".to_owned()
                    } else {
                        message
                    })),
                );
                repaint.request_repaint();
            },
        ));
        worker.set_onerror(Some(onerror.as_ref().unchecked_ref()));

        let text = encode_fit_request(request)?;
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
            &JsValue::from_str("run-model-fit"),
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
                    step: None,
                    answer: None,
                },
            );
        });
        worker.post_message(&message).map_err(message_of)
    }

    /// The fit out of the worker's answer.
    fn decode(response: &JsValue) -> Fitted {
        let failed = |message: &str| Err(CurveRunError::Request(message.to_owned()));
        let protocol = Reflect::get(response, &JsValue::from_str("protocolVersion"))
            .ok()
            .and_then(|value| value.as_f64());
        if protocol != Some(f64::from(MODEL_CURVES_PROTOCOL_VERSION)) {
            return failed("The fit's worker answered in a protocol this page does not read.");
        }
        let Ok(bytes) = Reflect::get(response, &JsValue::from_str("answerBytes")) else {
            return failed("The fit's worker answered without its values.");
        };
        let bytes = Uint8Array::new(&bytes).to_vec();
        decode_fit_answer(&bytes).unwrap_or_else(|message| Err(CurveRunError::Request(message)))
    }
}
