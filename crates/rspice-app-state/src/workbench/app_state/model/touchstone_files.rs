//! The Touchstone file an S-parameter block names, found as the netlister
//! finds it.

use std::borrow::Cow;

use rspice_design::schematic::component::Component;
use rspice_design::schematic::nport_catalog::{missing_file, nport_value, setting};
use rspice_design::schematic::nport_facts::{NPortFacts, nport_facts};

use super::Model;

impl Model {
    /// The bytes of the Touchstone file a block's sheet names `stored`: the
    /// project's model file of that name, else the file itself, a relative
    /// one from the project's folder.
    pub fn touchstone_bytes(&self, stored: &str) -> Result<Cow<'_, [u8]>, String> {
        if let Some(bytes) = self
            .model_library_manager
            .catalog()
            .touchstone_file(stored)
            .and_then(rspice_model_library::ModelLibrary::root_bytes)
        {
            return Ok(Cow::Borrowed(bytes));
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let path = self.workspace.content.project.data_root().map_or_else(
                || std::path::PathBuf::from(stored),
                |root| root.join(stored),
            );
            if path.is_file() {
                return std::fs::read(&path)
                    .map(Cow::Owned)
                    .map_err(|error| format!("'{stored}' cannot be read: {error}."));
            }
        }
        Err(missing_file(stored))
    }

    /// What the Touchstone file `stored` holds, or why a block cannot use it.
    pub fn touchstone_facts(&self, stored: &str) -> Result<NPortFacts, String> {
        nport_facts(stored, &self.touchstone_bytes(stored)?)
    }

    /// Redraw an S-parameter block for the port count of a file whose name
    /// does not state it. Any other part, and a file that cannot be read, is
    /// left alone.
    pub fn read_nport_ports(&self, component: &mut Component) -> Result<(), String> {
        if !component
            .library_cell
            .as_ref()
            .is_some_and(|binding| binding.is_builtin_nport())
        {
            return Ok(());
        }
        let params = rspice_design::parameters::parse_params_string(&component.params);
        let stored = nport_value(&params, setting::FILE);
        let named = matches!(
            rspice_touchstone::ports_from_file_name(&stored),
            Ok(Some(_))
        );
        if named || stored.is_empty() {
            return Ok(());
        }
        match self.touchstone_facts(&stored) {
            Ok(facts) => {
                rspice_design::schematic::nport_catalog::conform_nport_to(component, facts.ports)
            }
            Err(_) => Ok(()),
        }
    }
}
