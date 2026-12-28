//! The model being edited in the Models workspace with changes not saved,
//! as a recovery checkpoint holds it.
//!
//! A model edit is saved into the project's own models by the editor's
//! Save, not by the project's. Until then the project's autosave keeps it,
//! so a crash loses none of it, and keeping the autosave's work opens the
//! editor on it again as it was left.

use rspice_model_library::DatasheetCurve;
use serde::{Deserialize, Serialize};

/// One size bin of a transistor being edited: its card, where it was read
/// from, and its text as it stands and as it was last saved.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SizeBinEdit {
    /// The bin's own name, as `nmos_3p3.4`.
    pub card: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<rspice_model_library::ModelEditSite>,
    pub text: String,
    pub saved: String,
}

/// A model edit with changes not saved.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UnsavedModelEdit {
    /// The part it edits, by its catalog key, or its own key for a model
    /// written from nothing.
    pub key: String,
    /// The model's name.
    pub name: String,
    /// The card its text is: its own name, or the open size bin's.
    pub card: String,
    /// The size bins of a transistor written as several cards, by their
    /// numbers; none for a model written as one card.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bins: Vec<SizeBinEdit>,
    /// Which of them is open: its text is the edit's own.
    #[serde(default)]
    pub bin: usize,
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
