//! What the project keeps of its published page.

use std::collections::{BTreeMap, BTreeSet};

use rspice_publication::format::{BasedOn, Licence};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The page this project is published as: what its author chose for it, what
/// the last version held, and the page the project itself came from.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectPublication {
    /// What the author chose, which the next version starts from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices: Option<PageChoices>,
    /// The page's address: the part after the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// A version that may have arrived at the server without its answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingVersion>,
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

    /// Belong to no page any more: the next version makes a new one. What the
    /// author chose stays.
    pub fn forget_page(&mut self) {
        self.slug = None;
        self.pending = None;
        self.version = None;
    }
}

/// The last request of a version on its way, which goes into the project
/// before it goes to the server. When the answer is lost, the same request
/// under the same key says whether the version was published, so it is never
/// published twice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingVersion {
    pub key: String,
    /// The newest version that the author knew, or nothing for a new page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<u32>,
    pub listed: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub what_changed: String,
    /// The uploaded files, as the server names them.
    pub description: Uuid,
    pub parts: Vec<Uuid>,
    /// What the page's list holds once the version is published.
    pub entries: BTreeMap<String, PublishedEntry>,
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
