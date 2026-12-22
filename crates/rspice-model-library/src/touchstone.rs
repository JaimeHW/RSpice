//! Touchstone files among the project's model files.
//!
//! A Touchstone file holds a network's data and no model cards. The project
//! keeps it as it keeps a model file, linked or copied, so that an
//! S-parameter block can name it wherever the project goes. No run reads
//! cards from it: the block that names it does the reading.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{ModelCatalog, ModelLibrary};

/// What a Touchstone file's header says of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TouchstoneFile {
    pub ports: usize,
    /// The letter of the parameters it holds: S, Y, Z, H or G.
    pub kind: char,
}

impl TouchstoneFile {
    /// `2-port S data`.
    #[must_use]
    pub fn phrase(&self) -> String {
        format!("{}-port {} data", self.ports, self.kind)
    }
}

/// The Touchstone file `path` with the bytes `bytes`, read whole: what it
/// describes, `None` for a file of another kind, or why it cannot be read.
pub fn read_touchstone(path: &Path, bytes: &[u8]) -> Result<Option<TouchstoneFile>, String> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    if !rspice_touchstone::is_touchstone_name(&name) {
        return Ok(None);
    }
    rspice_touchstone::read(&name, bytes)
        .map(|network| {
            Some(TouchstoneFile {
                ports: network.ports,
                kind: network.kind.letter(),
            })
        })
        .map_err(|error| format!("'{name}' cannot be read as a Touchstone file: {error}"))
}

impl ModelLibrary {
    /// Whether this is a Touchstone file, which holds a network's data and
    /// no cards a run reads.
    #[must_use]
    pub fn is_touchstone(&self) -> bool {
        self.root_path
            .as_deref()
            .and_then(Path::file_name)
            .is_some_and(|name| rspice_touchstone::is_touchstone_name(&name.to_string_lossy()))
    }

    /// The name a block gives this Touchstone file: the name the project
    /// keeps it by with the file's own extension. `None` for a file of
    /// another kind.
    #[must_use]
    pub fn touchstone_name(&self) -> Option<String> {
        if !self.is_touchstone() {
            return None;
        }
        let extension = self.root_path.as_deref()?.extension()?.to_string_lossy();
        Some(format!("{}.{extension}", self.name))
    }

    /// What this Touchstone file's header says of it, without its data being
    /// read. `None` for a file of another kind.
    #[must_use]
    pub fn touchstone(&self) -> Option<TouchstoneFile> {
        if !self.is_touchstone() {
            return None;
        }
        let name = self.root_path.as_deref()?.file_name()?.to_string_lossy();
        let (ports, kind) = rspice_touchstone::header(&name, self.root_bytes()?)?;
        Some(TouchstoneFile {
            ports,
            kind: kind.letter(),
        })
    }

    /// The bytes read from the file itself, not those of the files it
    /// includes.
    #[must_use]
    pub fn root_bytes(&self) -> Option<&[u8]> {
        let root = self.root_path.as_deref()?;
        self.source_contents
            .iter()
            .find(|content| content.path == root)
            .map(|content| content.bytes.as_slice())
    }
}

impl ModelCatalog {
    /// The project's Touchstone files, in the order the project lists them.
    pub fn touchstone_files(&self) -> impl Iterator<Item = &ModelLibrary> {
        self.lookup_order()
            .into_iter()
            .filter(|library| library.is_touchstone())
    }

    /// The project's Touchstone files alone, for work that outlives the
    /// project's own catalogue.
    #[must_use]
    pub fn of_touchstone_files(&self) -> Self {
        let mut files = Self::default();
        for library in self.touchstone_files() {
            files.add_library(library.clone());
        }
        files
    }

    /// The Touchstone file a block names `name`.
    #[must_use]
    pub fn touchstone_file(&self, name: &str) -> Option<&ModelLibrary> {
        self.touchstone_files().find(|library| {
            library
                .touchstone_name()
                .is_some_and(|held| held.eq_ignore_ascii_case(name))
        })
    }
}
