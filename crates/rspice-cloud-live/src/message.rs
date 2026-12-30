//! The messages, as they travel inside a frame: the length of a JSON header,
//! the header, and the bytes of a document if the message carries any.

use rspice_cloud_contract::Uuid;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::transfer::Digest;

/// One app in the session. A person with two windows has two.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Seat {
    pub account: Uuid,
    pub app: Uuid,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentKind {
    /// Everything about the project that no other document holds.
    Project,
    Sheet,
    /// A file that the project uses, such as a model or a source text.
    File,
    Result,
}

/// A state of a document that can be fetched whole.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Version {
    /// How many changes the document had seen in this session.
    pub number: u64,
    pub digest: Digest,
    pub size: u64,
}

/// A document in the host's list.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Entry {
    pub name: String,
    pub kind: DocumentKind,
    /// What a person calls it.
    pub title: String,
    /// Counts the document's changes in this session.
    pub number: u64,
    /// The last state that the host holds whole. The changes since lead from
    /// there to the present one.
    pub version: Version,
    /// The oldest state from which the changes that the host still has lead to
    /// the present one.
    pub steps_from: u64,
    /// Who made the last change. Nobody means that the host did.
    pub by: Option<Seat>,
}

/// A point on a sheet, or on something else that both windows show.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Point {
    /// The sheet, or the other thing in the words of the app.
    pub document: String,
    pub x: f32,
    pub y: f32,
    /// How often they have pressed so far, wherever that was. A press that is
    /// over before the next message still counts.
    pub presses: u32,
}

/// The part of a document that is on somebody's screen.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct View {
    pub document: String,
    /// The middle of it.
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// What somebody is at. It is for the others to see, and gives no right.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct Activity {
    /// The document that they look at.
    pub looks_at: Option<String>,
    /// What of it, where the others cannot tell that themselves: the graph of
    /// a result, or the line of a text.
    pub detail: Option<String>,
    /// The objects of a sheet that they selected.
    pub selected: Vec<u64>,
    /// The objects of a sheet that they are changing this moment. The others
    /// leave these alone.
    pub holds: Vec<u64>,
    /// How their window is arranged around the document, in the words of the
    /// app: for whoever follows them.
    pub window: Option<String>,
}

/// Where somebody's pointer and screen are.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub(crate) struct Place {
    pub at: Option<Point>,
    pub view: Option<View>,
}

/// Something that travels in pieces: a document, or one change to it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Item {
    pub document: String,
    /// The number of the change: the host's for what everybody hears, and the
    /// guest's own for what that guest offers.
    pub change: Option<u64>,
}

/// A piece that an app lacks: `PIECE_BYTES` from `offset`, or what is left.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Want {
    pub item: Item,
    pub digest: Digest,
    pub offset: u64,
}

/// What an app asks of the host.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", tag = "asks")]
pub(crate) enum Request {
    /// For the list of documents.
    Documents,
    /// For pieces of at most `PIECE_BYTES` together.
    Pieces { of: Vec<Want> },
    /// For the changes to a document since the state `after`.
    Steps { document: String, after: u64 },
    /// For what came of a change that the server may have held back: this
    /// person only looks now.
    Answer { document: String, change: u64 },
    /// To run the simulation.
    Run,
}

/// What goes with content, in both directions.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", tag = "is")]
pub(crate) enum Change {
    /// The host has a document whole. The content follows the header if it is
    /// small.
    Shared { entry: Entry, inline: bool },
    /// Somebody changed a document, and `number` counts it. The content follows
    /// if it is small.
    Step {
        document: String,
        number: u64,
        by: Option<Seat>,
        /// The number of the change of theirs that this is the answer to.
        answers: Option<u64>,
        digest: Digest,
        size: u64,
        inline: bool,
    },
    /// A guest offers a change, and `number` counts those of that guest. The
    /// content follows if it is small.
    Drawn {
        document: String,
        number: u64,
        digest: Digest,
        size: u64,
        inline: bool,
    },
    /// The piece that was asked for.
    Piece { want: Want },
    /// The app does not have that any more.
    NotThere { want: Want },
}

/// Why a change did not go in.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// The host lets this person look only.
    NotAllowed,
    /// Somebody else changed the same thing first.
    TooLate,
    /// The host's app could not read the change.
    NotReadable,
    /// The host has no such document.
    NotThere,
}

/// What came of a guest's change.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Answer {
    /// It is in, as the document's change of this number.
    Taken(u64),
    Refused(Refusal),
}

/// How a run on the host's computer stands.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "run")]
pub enum RunState {
    /// The host's app checks the project before it runs.
    Checking,
    /// The host has to confirm that it runs.
    Held,
    /// Nothing ran.
    NotStarted {
        reason: Option<String>,
    },
    Running {
        /// From 0 to 1.
        fraction: f64,
        doing: String,
    },
    Finished,
    Stopped,
    Failed {
        reason: String,
    },
}

impl RunState {
    /// Whether nothing more comes of the run.
    #[must_use]
    pub const fn is_over(&self) -> bool {
        !matches!(self, Self::Checking | Self::Held | Self::Running { .. })
    }
}

/// What only the host says.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", tag = "says")]
pub(crate) enum HostSays {
    /// A part of the list. The list starts over at `first`, and is complete
    /// after `last`.
    Documents {
        entries: Vec<Entry>,
        first: bool,
        last: bool,
    },
    Removed {
        document: String,
    },
    /// Asks a guest for pieces of a change.
    Pieces {
        of: Vec<Want>,
    },
    /// What came of a guest's change. If it went in, the change that everybody
    /// hears of says so too. This is for whoever missed that.
    Answered {
        document: String,
        change: u64,
        answer: Answer,
    },
    /// The numbers from `from` up to and without `to` are for new objects of
    /// this app. No other app in the session uses them.
    Ids {
        from: u64,
        to: u64,
    },
    Run {
        #[serde(flatten)]
        state: RunState,
    },
    /// Answers a request to run.
    RunAnswer {
        yes: bool,
    },
}

pub(crate) fn encode<T: Serialize>(header: &T, body: &[u8]) -> Vec<u8> {
    let header = serde_json::to_vec(header).expect("a message is plain data");
    let length = u32::try_from(header.len()).expect("a header is far below 4 GiB");
    let mut bytes = Vec::with_capacity(4 + header.len() + body.len());
    bytes.extend_from_slice(&length.to_be_bytes());
    bytes.extend_from_slice(&header);
    bytes.extend_from_slice(body);
    bytes
}

pub(crate) fn decode<T: DeserializeOwned>(content: &[u8]) -> Option<(T, &[u8])> {
    let (length, rest) = content.split_first_chunk()?;
    let length = usize::try_from(u32::from_be_bytes(*length)).ok()?;
    let (header, body) = rest.split_at_checked(length)?;
    Some((serde_json::from_slice(header).ok()?, body))
}
