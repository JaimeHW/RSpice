//! Model files handed to the worker: each entry file is read with the files it
//! includes, and answered with what it holds or why it was not read.

use rspice_simulation::model_import::{
    BROWSER_MODEL_IMPORT_PROTOCOL_VERSION, BrowserModelImportWorkerMetadata, HandedFiles,
    MAX_MODEL_IMPORT_RESPONSE_BYTES, read_handed_model_file,
};

pub(crate) fn run_worker_request_value(
    request: wasm_bindgen::JsValue,
) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue> {
    use js_sys::{Array, Object, Reflect, Uint8Array};
    use wasm_bindgen::JsValue;

    let metadata = Reflect::get(&request, &JsValue::from_str("metadata"))?
        .as_string()
        .ok_or_else(|| JsValue::from_str("The model-import request has no metadata."))?;
    let metadata: BrowserModelImportWorkerMetadata = serde_json::from_str(&metadata)
        .map_err(|error| JsValue::from_str(&format!("Invalid model-import metadata: {error}")))?;
    if metadata.protocol_version != BROWSER_MODEL_IMPORT_PROTOCOL_VERSION {
        return Err(JsValue::from_str(&format!(
            "Unsupported model-import protocol {}.",
            metadata.protocol_version
        )));
    }
    let buffers = Reflect::get(&request, &JsValue::from_str("buffers"))?;
    if !Array::is_array(&buffers) {
        return Err(JsValue::from_str(
            "Model-import request buffers are not an array.",
        ));
    }
    let buffers = Array::from(&buffers);
    if usize::try_from(buffers.length()).ok() != Some(metadata.file_names.len()) {
        return Err(JsValue::from_str(
            "Model-import file metadata does not match the transferred buffers.",
        ));
    }
    let mut files = Vec::with_capacity(metadata.file_names.len());
    for (index, name) in metadata.file_names.iter().enumerate() {
        let value =
            buffers.get(u32::try_from(index).map_err(|_| {
                JsValue::from_str("Model-import buffer index exceeds browser limits.")
            })?);
        let view = Uint8Array::new(&value);
        files.push((name.clone(), view.to_vec()));
    }

    let handed =
        HandedFiles::new(files, metadata.naming).map_err(|error| JsValue::from_str(&error))?;
    let read = metadata
        .entries
        .iter()
        .map(|entry| read_handed_model_file(&handed, entry))
        .collect::<Vec<_>>();
    let encoded = serde_json::to_vec(&read).map_err(|error| {
        JsValue::from_str(&format!("Could not encode the model files: {error}"))
    })?;
    if encoded.len() > MAX_MODEL_IMPORT_RESPONSE_BYTES {
        return Err(JsValue::from_str(
            "The model files are too large to add together. Add fewer at a time.",
        ));
    }
    let length = u32::try_from(encoded.len())
        .map_err(|_| JsValue::from_str("The model files exceed browser array limits."))?;
    let bytes = Uint8Array::new_with_length(length);
    bytes.copy_from(&encoded);
    let response = Object::new();
    Reflect::set(
        &response,
        &JsValue::from_str("protocolVersion"),
        &JsValue::from_f64(f64::from(BROWSER_MODEL_IMPORT_PROTOCOL_VERSION)),
    )?;
    Reflect::set(&response, &JsValue::from_str("modelFileBytes"), &bytes)?;
    Ok(response.into())
}
