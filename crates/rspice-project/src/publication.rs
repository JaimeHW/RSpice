//! What the project keeps of its published page.

use std::collections::{BTreeMap, BTreeSet};

use rspice_publication::format::{BasedOn, Licence};
use serde::{Deserialize, Serialize};

/// The page this project is published as: what its author chose for it, what
/// the last version held, and the page the project itself came from.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectPublication {
    /// What the author chose, which the next version starts from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices: Option<PageChoices>,
    /// The version published last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<PublishedVersion>,
    /// The page this project was downloaded from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub based_on: Option<BasedOn>,
}

impl ProjectPublication {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// What the author chose for the page. An entry of the page's list is named
/// by its id.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageChoices {
    pub title: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    #[serde(default)]
    pub licence: Licence,
    /// The entries that go on the page.
    pub ticked: BTreeSet<String>,
    /// What the page shows first; the first sheet when it is not said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opens: Option<OpensWith>,
    /// The note on each result that has one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub result_notes: BTreeMap<String, ResultNote>,
    /// The note on the whole project; an empty line starts a paragraph.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// The page does not say which page the project came from.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hides_based_on: bool,
}

/// What a page shows first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum OpensWith {
    /// A sheet of the schematic, by its id.
    Sheet(String),
    /// A figure of a result.
    Figure { result: String, figure: String },
}

/// The note on a result and the figure it is shown beside.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultNote {
    pub text: String,
    /// The first figure when it names none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub figure: String,
}

/// What the page's list held when a version was published, so the next one
/// can say what is new and what is gone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishedVersion {
    pub number: u32,
    pub entries: BTreeMap<String, PublishedEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishedEntry {
    pub name: String,
    /// Whether the entry was on the page.
    pub on_page: bool,
}
