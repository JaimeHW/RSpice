//! Characteristic curves at the worker boundary: the request's text in, the
//! answer back as bytes the page takes over rather than copies.
//!
//! The page cancels a request by ending the worker, so the solve here runs to
//! its end with nothing to poll.

use rspice_simulation::model_curves::{
    MODEL_CURVES_PROTOCOL_VERSION, decode_request, encode_answer, run,
};

pub(crate) fn run_worker_request_value(
    request: wasm_bindgen::JsValue,
) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue> {
    use js_sys::{Object, Reflect, Uint8Array};
    use wasm_bindgen::JsValue;

    let protocol = Reflect::get(&request, &JsValue::from_str("protocolVersion"))?
        .as_f64()
        .ok_or_else(|| JsValue::from_str("The curve request has no protocol version."))?;
    if protocol != f64::from(MODEL_CURVES_PROTOCOL_VERSION) {
        return Err(JsValue::from_str(&format!(
            "The curve request is written for protocol {protocol}, which this worker does not read."
        )));
    }
    let text = Reflect::get(&request, &JsValue::from_str("request"))?
        .as_string()
        .ok_or_else(|| JsValue::from_str("The curve request carries no text."))?;
    let request = decode_request(&text).map_err(|error| JsValue::from_str(&error))?;
    let answer = run(&request, &rspice_core::NoAbort);
    let encoded = encode_answer(&answer).map_err(|error| JsValue::from_str(&error))?;
    let length = u32::try_from(encoded.len())
        .map_err(|_| JsValue::from_str("The curves are too large to hand back to the page."))?;
    let bytes = Uint8Array::new_with_length(length);
    bytes.copy_from(&encoded);
    let response = Object::new();
    Reflect::set(
        &response,
        &JsValue::from_str("protocolVersion"),
        &JsValue::from_f64(f64::from(MODEL_CURVES_PROTOCOL_VERSION)),
    )?;
    Reflect::set(&response, &JsValue::from_str("answerBytes"), &bytes)?;
    Ok(response.into())
}
