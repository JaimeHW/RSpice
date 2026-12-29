//! Immutable PAT source data, including its authored B marker.

use std::{fmt, sync::Arc};

/// A PAT bit string. Construction checks the text once, so repeated samples
/// can inspect a few bits without validating the entire pattern each time.
/// Programmatic sources can retain invalid text for diagnostics.
#[derive(Clone, Default, serde::Deserialize)]
#[serde(from = "String")]
pub struct PatData {
    text: Arc<str>,
    valid: bool,
}

impl PatData {
    /// Parsed cards normalize the B marker. Direct API callers retain
    /// the exact text they supplied.
    pub(crate) fn from_card(text: &str) -> Self {
        let mut data = Self::from(text);
        if text.starts_with('b') {
            Arc::make_mut(&mut data.text)[..1].make_ascii_uppercase();
        }
        data
    }

    /// The original text, including the B or b marker.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The nonempty ASCII 0/1 payload, or None for an invalid pattern.
    pub fn bits(&self) -> Option<&[u8]> {
        self.valid.then(|| &self.text.as_bytes()[1..])
    }
}

impl From<&str> for PatData {
    fn from(text: &str) -> Self {
        let bytes = text.as_bytes();
        // ASCII 0 and 1 differ only in the low bit. Reducing the
        // differences lets long payloads be checked a vector at a time.
        let valid = bytes.len() >= 2
            && matches!(bytes[0], b'B' | b'b')
            && bytes[1..]
                .iter()
                .fold(0u8, |mask, &bit| mask | (bit ^ b'0'))
                <= 1;
        Self {
            text: text.into(),
            valid,
        }
    }
}

impl From<String> for PatData {
    fn from(text: String) -> Self {
        Self::from(text.as_str())
    }
}

impl std::ops::Deref for PatData {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for PatData {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl<T: AsRef<str> + ?Sized> PartialEq<T> for PatData {
    fn eq(&self, other: &T) -> bool {
        self.as_str() == other.as_ref()
    }
}

impl Eq for PatData {}

impl PartialEq<PatData> for &str {
    fn eq(&self, other: &PatData) -> bool {
        *self == other.as_str()
    }
}

impl PartialEq<PatData> for String {
    fn eq(&self, other: &PatData) -> bool {
        self.as_str() == other.as_str()
    }
}

impl fmt::Display for PatData {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.as_str(), output)
    }
}

// Checkpoint identity and source descriptions use the original string.
impl fmt::Debug for PatData {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), output)
    }
}

impl serde::Serialize for PatData {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{
        Deserialize,
        de::value::{Error, StrDeserializer},
    };

    #[test]
    fn pat_data_preserves_text_and_revalidates_decoded_patterns() {
        assert_eq!(PatData::from_card("b010"), "B010");
        for text in ["B10", "b00", "B1X", "B", "", "10", "bé"] {
            let pattern = PatData::from(text);
            let restored = PatData::deserialize(StrDeserializer::<Error>::new(text)).unwrap();
            assert_eq!(pattern, restored);
            assert_eq!(restored, text);
            assert_eq!(format!("{pattern:?}"), format!("{text:?}"));
            let bits = match text {
                "B10" | "b00" => Some(&text.as_bytes()[1..]),
                _ => None,
            };
            assert_eq!(pattern.bits(), bits);
            assert_eq!(restored.bits(), bits);
            assert!(Arc::ptr_eq(&pattern.text, &pattern.clone().text));
        }
    }
}
