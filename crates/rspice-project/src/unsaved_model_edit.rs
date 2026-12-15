//! The model being edited in the Models workspace with changes not saved,
//! as a recovery checkpoint holds it.
//!
//! A model edit is saved into the project's own models by the editor's
//! Save, not by the project's. Until then the project's autosave keeps it,
//! so a crash loses none of it, and keeping the autosave's work opens the
//! editor on it again as it was left.

use rspice_model_library::DatasheetCurve;
use serde::{Deserialize, Serialize};

/// A model edit with changes not saved.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UnsavedModelEdit {
    /// The part it edits, by its catalog key, or its own key for a model
    /// written from nothing.
    pub key: String,
    /// The model's name.
    pub name: String,
    /// The card its curves are drawn from: its own name, or its first size
    /// bin's.
    pub card: String,
    /// The library the part was read from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library: Option<String>,
    /// Recovery must never retarget a draft to another corner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<rspice_model_library::ModelEditSite>,
    /// A subcircuit, not a model card.
    #[serde(default)]
    pub subcircuit: bool,
    /// Never saved: a model written here, or a copy not yet in the project.
    #[serde(default)]
    pub new: bool,
    /// The text as it was left.
    pub text: String,
    /// The text as it was last saved.
    #[serde(default)]
    pub saved: String,
    /// The datasheet points as they were left.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<DatasheetCurve>,
    /// The datasheet points as they were last saved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub saved_points: Vec<DatasheetCurve>,
}
