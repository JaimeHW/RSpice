//! The bytes of one file a library keeps, held once.
//!
//! A process kit is tens of megabytes, and its library is copied whenever the
//! project is: for the unsaved-work check after an edit, for a run, for the
//! curves beside a model. Every copy shares these bytes, and with them what
//! is worked out from them: their digest, and the text a run reads. They
//! never change; an edited file is other bytes.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rspice_vocabulary::product::ContentDigest;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use sha2::{Digest as _, Sha256};

/// A file's bytes, shared by every copy of the library that keeps them.
///
/// Written as one base64 string. Serde writes a byte vector as an array of
/// numbers, one to a line in a saved project, which made a project twenty
/// times the size of the model files it carries. A project saved with the
/// array still opens.
#[derive(Clone)]
pub struct SourceBytes(Arc<Kept>);

struct Kept {
    /// The file's text as a run reads it, or with replacement marks where no
    /// run reads the bytes as text.
    text: Arc<str>,
    /// The bytes, where they are not the text's own: in another encoding, or
    /// after a byte-order mark.
    encoded: Option<Box<[u8]>>,
    /// Why no run reads the bytes as text, when none does.
    unread: Option<String>,
    digest: OnceLock<ContentDigest>,
}

impl SourceBytes {
    /// The SHA-256 of the bytes, taken once.
    #[must_use]
    pub fn digest(&self) -> ContentDigest {
        *self
            .0
            .digest
            .get_or_init(|| ContentDigest::from_bytes(Sha256::digest(&**self).into()))
    }

    /// The text a run reads, or why it reads none.
    pub fn read(&self) -> Result<&str, &str> {
        match &self.0.unread {
            Some(why) => Err(why),
            None => Ok(&self.0.text),
        }
    }

    /// The text to show, which marks each byte that is not text. Holding it
    /// copies nothing.
    #[must_use]
    pub fn text(&self) -> &Arc<str> {
        &self.0.text
    }
}

impl From<Vec<u8>> for SourceBytes {
    fn from(bytes: Vec<u8>) -> Self {
        let (text, unread) = match rspice_core_netlist::netlist::decode_source_bytes(&bytes) {
            Ok(text) => (text, None),
            Err(error) => (
                String::from_utf8_lossy(&bytes).into_owned(),
                Some(error.to_string()),
            ),
        };
        let encoded = (text.as_bytes() != bytes).then(|| bytes.into_boxed_slice());
        Self(Arc::new(Kept {
            text: text.into(),
            encoded,
            unread,
            digest: OnceLock::new(),
        }))
    }
}

impl Deref for SourceBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.0
            .encoded
            .as_deref()
            .unwrap_or_else(|| self.0.text.as_bytes())
    }
}

impl PartialEq for SourceBytes {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || **self == **other
    }
}

impl Eq for SourceBytes {}

impl Hash for SourceBytes {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.digest().hash(state);
    }
}

impl Serialize for SourceBytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(&**self))
    }
}

impl<'de> Deserialize<'de> for SourceBytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Bytes;
        impl<'de> de::Visitor<'de> for Bytes {
            type Value = Vec<u8>;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a model file's bytes as a base64 string")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Vec<u8>, E> {
                STANDARD.decode(text).map_err(E::custom)
            }

            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<u8>, A::Error> {
                let mut bytes = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(byte) = seq.next_element()? {
                    bytes.push(byte);
                }
                Ok(bytes)
            }
        }
        deserializer.deserialize_any(Bytes).map(Self::from)
    }
}

impl fmt::Debug for SourceBytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "SourceBytes({} bytes)", self.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bytes come back exactly in every encoding a model file is kept
    /// in, beside the text a run reads of them, and a copy shares both.
    #[test]
    fn a_files_bytes_are_held_exactly_beside_the_text_a_run_reads() {
        let utf16 = "\u{feff}.end\n".encode_utf16().flat_map(u16::to_le_bytes);
        for (bytes, text) in [
            (b".model d1 D\r\n".to_vec(), ".model d1 D\r\n"),
            ("* 1 \u{b5}A\n".as_bytes().to_vec(), "* 1 \u{b5}A\n"),
            (b"* 1 \xb5A\n".to_vec(), "* 1 \u{b5}A\n"),
            (b"\xEF\xBB\xBF.end\n".to_vec(), ".end\n"),
            (utf16.collect(), ".end\n"),
        ] {
            let kept = SourceBytes::from(bytes.clone());
            assert_eq!(kept[..], bytes[..]);
            assert_eq!(kept.read(), Ok(text));
            let digest = ContentDigest::from_bytes(Sha256::digest(&bytes).into());
            assert_eq!(kept.digest(), digest);
            let copy = kept.clone();
            assert!(Arc::ptr_eq(kept.text(), copy.text()));
            assert_eq!(copy, SourceBytes::from(bytes));
        }
        // An odd byte after a UTF-16 mark is no text a run reads.
        let odd = SourceBytes::from(b"\xFF\xFEa".to_vec());
        assert!(odd.read().is_err());
        assert_eq!(odd[..], *b"\xFF\xFEa");
    }
}
