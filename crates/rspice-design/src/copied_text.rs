//! Objects copied from a drawing, as text.
//!
//! Copy puts what it took on the platform's clipboard as JSON under a format
//! name and a version, as a stimulus file holds its stimuli. Another RSpice
//! window reads it there, a reader knows what it was given, and the text of
//! any other program is told apart from it.

use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// The version this build writes and reads.
const VERSION: u32 = 1;

#[derive(Serialize)]
struct Written<'a, T> {
    format: &'static str,
    version: u32,
    objects: &'a T,
}

#[derive(Deserialize)]
struct Read<T> {
    objects: T,
}

/// The two fields read before the rest, so text of another kind or of a
/// later version is named as such rather than as a parse error.
#[derive(Deserialize)]
struct Header {
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    version: Option<u32>,
}

/// `objects` as text of the kind `format` names.
pub fn write<T: Serialize>(format: &'static str, objects: &T) -> Result<String, String> {
    serde_json::to_string(&Written {
        format,
        version: VERSION,
        objects,
    })
    .map_err(|error| error.to_string())
}

/// The objects `text` holds, or why they cannot be read. `None` when it is
/// not text of the kind `format` names.
pub fn read<T: DeserializeOwned>(format: &str, text: &str) -> Option<Result<T, String>> {
    let version = version_as(format, text)?;
    Some(match version {
        Some(VERSION) => serde_json::from_str::<Read<T>>(text)
            .map(|read| read.objects)
            .map_err(|error| format!("What was copied is damaged: {error}.")),
        Some(version) if version > VERSION => {
            Err("It was copied in a newer RSpice, whose copies this one cannot read.".to_owned())
        }
        _ => Err("It was not copied by a version of RSpice this one knows.".to_owned()),
    })
}

/// Whether `text` says it is of the kind `format` names.
#[must_use]
pub fn is_of(format: &str, text: &str) -> bool {
    version_as(format, text).is_some()
}

/// The version `text` states, where it says it is of the kind `format`
/// names.
fn version_as(format: &str, text: &str) -> Option<Option<u32>> {
    if !text.trim_start().starts_with('{') {
        return None;
    }
    let header: Header = serde_json::from_str(text).ok()?;
    (header.format.as_deref() == Some(format)).then_some(header.version)
}
