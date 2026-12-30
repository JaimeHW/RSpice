//! The clipboard's text for a menu's Paste in the browser, and a picture put
//! there.
//!
//! A browser hands a page the clipboard on the keyboard's paste, as a paste
//! event. A menu's Paste has no such event: the page has to ask the
//! asynchronous clipboard for its text, which the browser may give, ask the
//! reader about first, or refuse: on a page that is not a secure context,
//! when the reader or a site setting declines, or in a browser without the
//! call. The answer arrives after the frame that asked.

use wasm_bindgen::{JsCast, JsValue};

/// Ask the browser's clipboard for its text. `answer` is given the text, or
/// `None` when the browser refused.
pub fn read_text(answer: impl FnOnce(Option<String>) + 'static) {
    let Some(promise) = read_text_promise() else {
        answer(None);
        return;
    };
    wasm_bindgen_futures::spawn_local(async move {
        let text = wasm_bindgen_futures::JsFuture::from(promise)
            .await
            .ok()
            .and_then(|text| text.as_string());
        answer(text);
    });
}

/// Put a PNG picture on the browser's clipboard. `answer` is told whether the
/// browser took it.
pub fn write_png(png: &[u8], answer: impl FnOnce(bool) + 'static) {
    let Some(promise) = write_png_promise(png) else {
        answer(false);
        return;
    };
    wasm_bindgen_futures::spawn_local(async move {
        answer(wasm_bindgen_futures::JsFuture::from(promise).await.is_ok());
    });
}

/// `navigator.clipboard.readText()`, where the page may call it.
fn read_text_promise() -> Option<js_sys::Promise> {
    let clipboard = clipboard()?;
    call(&clipboard, "readText", &js_sys::Array::new())
}

/// `navigator.clipboard.write([new ClipboardItem({"image/png": …})])`, where
/// the page may call it.
fn write_png_promise(png: &[u8]) -> Option<js_sys::Promise> {
    const MIME: &str = "image/png";
    let clipboard = clipboard()?;
    let options = web_sys::BlobPropertyBag::new();
    options.set_type(MIME);
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(png));
    let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &options).ok()?;
    let formats = js_sys::Object::new();
    js_sys::Reflect::set(&formats, &JsValue::from_str(MIME), &blob).ok()?;
    let window = web_sys::window()?;
    let item = js_sys::Reflect::get(&window, &JsValue::from_str("ClipboardItem"))
        .ok()?
        .dyn_into::<js_sys::Function>()
        .ok()?;
    let item = js_sys::Reflect::construct(&item, &js_sys::Array::of1(&formats)).ok()?;
    let items = js_sys::Array::of1(&item);
    call(&clipboard, "write", &js_sys::Array::of1(&items))
}

/// `navigator.clipboard`, on a page that may use it. Each step here and in
/// [`call`] is looked up rather than bound, so a browser without one refuses
/// instead of throwing.
fn clipboard() -> Option<JsValue> {
    let window = web_sys::window()?;
    if !window.is_secure_context() {
        return None;
    }
    let navigator = js_sys::Reflect::get(&window, &JsValue::from_str("navigator")).ok()?;
    let clipboard = js_sys::Reflect::get(&navigator, &JsValue::from_str("clipboard")).ok()?;
    (!clipboard.is_undefined() && !clipboard.is_null()).then_some(clipboard)
}

fn call(on: &JsValue, method: &str, arguments: &js_sys::Array) -> Option<js_sys::Promise> {
    js_sys::Reflect::get(on, &JsValue::from_str(method))
        .ok()?
        .dyn_into::<js_sys::Function>()
        .ok()?
        .apply(on, arguments)
        .ok()?
        .dyn_into::<js_sys::Promise>()
        .ok()
}
