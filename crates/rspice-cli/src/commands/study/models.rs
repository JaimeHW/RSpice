//! Seal the model bindings of a typed study before handing its tasks to the engine.

use super::{CliError, Config, Path, PathBuf, StudyDocument, Value, invalid};
use rspice_simulation::execution::HeadlessRunInput;

#[derive(Clone, Default)]
pub(super) struct BoundModels;

impl BoundModels {
    pub(super) fn source<'a>(&'a self, circuit: &'a str) -> &'a str {
        circuit
    }
    pub(super) fn install(&self, _input: &mut HeadlessRunInput<'_>) {}
    pub(super) fn paths(&self) -> impl Iterator<Item = &Path> {
        std::iter::empty()
    }
    pub(super) fn report(&self) -> Value {
        Value::Array(vec![])
    }
}

pub(super) fn bind_models(
    document: &StudyDocument,
    _circuit: &str,
    path: &Path,
    _include_search_paths: &[PathBuf],
    _config: &Config,
) -> Result<BoundModels, CliError> {
    if !document.circuit.models.is_empty() {
        return Err(invalid(
            path,
            "Model sources must be compiled before preparing this study".to_owned(),
            None,
        ));
    }
    Ok(BoundModels)
}
