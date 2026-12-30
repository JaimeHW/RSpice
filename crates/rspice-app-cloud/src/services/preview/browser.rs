//! The preview in the browser version of RSpice: a frame over the window,
//! whose addresses a worker answers from this tab's memory.

use std::cell::RefCell;
use std::rc::Rc;

use js_sys::{Object, Reflect, Uint8Array};
use rspice_publication::{pack, page};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast as _, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    HtmlIFrameElement, MessageEvent, MessagePort, RegistrationOptions, ServiceWorkerContainer,
    ServiceWorkerRegistration,
};

use super::{Draft, Shown};

/// How often to look whether the worker runs, and how often at most.
const LOOK_MS: u32 = 50;
const LOOKS: usize = 200;

/// A page that a frame over the window shows until this is dropped.
pub struct Preview {
    frame: HtmlIFrameElement,
    top: f32,
    workers: ServiceWorkerContainer,
    answers: Closure<dyn FnMut(MessageEvent)>,
    running: Rc<Running>,
}

#[derive(Default)]
struct Running {
    registration: RefCell<Option<ServiceWorkerRegistration>>,
    failed: RefCell<bool>,
    closed: RefCell<bool>,
}

impl Preview {
    /// Show `draft` in a frame over the window.
    pub fn show(draft: Draft) -> Result<Self, String> {
        Self::open(draft).map_err(|error| {
            log::warn!("the preview did not open: {error:?}");
            "This browser cannot show the preview.".to_owned()
        })
    }

    fn open(draft: Draft) -> Result<Self, JsValue> {
        let window = web_sys::window().ok_or("no window")?;
        let document = window.document().ok_or("no document")?;
        let simulation = Reflect::get(&window, &"__RSPICE_SIM_WORKER_URL".into())?
            .as_string()
            .ok_or("no worker address")?;
        let worker = web_sys::Url::new_with_base("preview-worker.js", &simulation)?;
        worker.set_search(&web_sys::Url::new(&simulation)?.search());
        let scope = web_sys::Url::new_with_base("preview/", &simulation)?.pathname();
        let shown = Shown::new(draft, scope.trim_end_matches('/'));
        let address = shown.address();

        let navigator = window.navigator();
        // A page without a safe connection, and some private windows, have
        // no workers.
        if !Reflect::has(&navigator, &"serviceWorker".into())? {
            return Err("no service workers".into());
        }
        let workers = navigator.service_worker();
        let answers = Closure::new(move |event: MessageEvent| {
            if let Err(error) = answer(&shown, &event) {
                log::warn!("the preview did not answer: {error:?}");
            }
        });
        let listener = answers.as_ref().unchecked_ref();
        workers.add_event_listener_with_callback("message", listener)?;
        workers.start_messages();

        let frame: HtmlIFrameElement = document.create_element("iframe")?.dyn_into()?;
        frame.set_attribute("title", "Preview of the page")?;
        document.body().ok_or("no body")?.append_child(&frame)?;
        let running = Rc::new(Running::default());
        let preview = Self {
            frame: frame.clone(),
            top: 0.0,
            workers: workers.clone(),
            answers,
            running: Rc::clone(&running),
        };
        wasm_bindgen_futures::spawn_local(async move {
            match start(&workers, &worker.href(), &scope).await {
                Ok(registration) if *running.closed.borrow() => {
                    let _ = registration.unregister();
                }
                Ok(registration) => {
                    *running.registration.borrow_mut() = Some(registration);
                    frame.set_src(&address);
                }
                Err(error) => {
                    log::warn!("the preview did not start: {error:?}");
                    *running.failed.borrow_mut() = true;
                }
            }
        });
        Ok(preview)
    }

    /// Whether the page can be shown. Some browsers say so only once it is
    /// tried.
    pub fn is_open(&self) -> bool {
        !*self.running.failed.borrow()
    }

    /// Keep the frame below the first `top` pixels of the window.
    pub fn place_below(&mut self, top: f32) {
        if self.top == top {
            return;
        }
        self.top = top;
        let style = format!(
            "position:fixed;left:0;top:{top}px;width:100%;height:calc(100% - {top}px);border:0;\
             background:#1a2024"
        );
        if let Err(error) = self.frame.set_attribute("style", &style) {
            log::warn!("the preview was not placed: {error:?}");
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.frame.remove();
        *self.running.closed.borrow_mut() = true;
        let listener = self.answers.as_ref().unchecked_ref();
        let _ = (self.workers).remove_event_listener_with_callback("message", listener);
        if let Some(registration) = self.running.registration.borrow_mut().take() {
            let _ = registration.unregister();
        }
    }
}

/// Start the worker, and wait until it answers.
async fn start(
    workers: &ServiceWorkerContainer,
    address: &str,
    scope: &str,
) -> Result<ServiceWorkerRegistration, JsValue> {
    let options = RegistrationOptions::new();
    options.set_scope(scope);
    let registration = JsFuture::from(workers.register_with_options(address, &options)).await?;
    let registration: ServiceWorkerRegistration = registration.dyn_into()?;
    for _ in 0..LOOKS {
        if registration.active().is_some() {
            return Ok(registration);
        }
        gloo_timers::future::TimeoutFuture::new(LOOK_MS).await;
    }
    Err("the worker did not start".into())
}

/// Answer the worker's question for one address.
fn answer(shown: &Shown, event: &MessageEvent) -> Result<(), JsValue> {
    let data = event.data();
    let Some(path) = Reflect::get(&data, &"preview".into())?.as_string() else {
        return Ok(());
    };
    let port: MessagePort = event.ports().get(0).dyn_into()?;
    let Some(file) = shown.file(&path) else {
        return port.post_message(&JsValue::NULL);
    };
    let bytes = if file.gzip {
        // The browser unpacks only what comes over a network.
        pack::unpack(&file.bytes, usize::MAX - 1)
            .map_err(|error| JsValue::from(error.to_string()))?
            .into()
    } else {
        file.bytes
    };
    let headers = Object::new();
    for (name, value) in [
        ("Content-Type", file.content_type),
        ("Content-Security-Policy", page::EMBED_POLICY),
        ("X-Content-Type-Options", "nosniff"),
        ("Referrer-Policy", "no-referrer"),
        ("Cache-Control", "no-store"),
    ] {
        Reflect::set(&headers, &name.into(), &value.into())?;
    }
    let body = Uint8Array::from(bytes.as_ref());
    let answer = Object::new();
    Reflect::set(&answer, &"headers".into(), &headers)?;
    Reflect::set(&answer, &"body".into(), &body)?;
    port.post_message_with_transferable(&answer, &js_sys::Array::of1(&body.buffer()))
}
