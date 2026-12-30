//! How the characters of a source file are stored as bytes: told from its
//! bytes as the file is read, and used again as it is written, so that a file
//! is never converted behind its author's back.

use std::borrow::Cow;
use std::io;

/// The encoding of a source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextEncoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16LeBom,
    Utf16BeBom,
    /// UTF-16 without a byte order mark, as LTspice writes its component
    /// libraries.
    Utf16Le,
    /// One byte for each character, as older Windows programs write text:
    /// ISO-8859-1, with printed characters where that has control codes.
    Windows1252,
}

/// A character a file's encoding has no bytes for, and where it stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnencodableCharacter {
    pub character: char,
    pub encoding: TextEncoding,
    /// Counted from 1, as the column is.
    pub line: usize,
    pub column: usize,
}

impl std::fmt::Display for UnencodableCharacter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Line {} has the character \u{201c}{}\u{201d}, which {} cannot hold.",
            self.line,
            self.character,
            self.encoding.label()
        )
    }
}

impl std::error::Error for UnencodableCharacter {}

/// What Windows-1252 has at 0x80 to 0x9F. The five bytes it leaves unused
/// stand for the control codes of their number, so every byte is read as a
/// character of its own and written back as it was.
const WINDOWS_1252_HIGH: [char; 32] = [
    '\u{20AC}', '\u{81}', '\u{201A}', '\u{192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{2C6}', '\u{2030}', '\u{160}', '\u{2039}', '\u{152}', '\u{8D}', '\u{17D}', '\u{8F}',
    '\u{90}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{2DC}', '\u{2122}', '\u{161}', '\u{203A}', '\u{153}', '\u{9D}', '\u{17E}', '\u{178}',
];

/// The character Windows-1252 has at `byte`.
#[must_use]
pub fn windows_1252_character(byte: u8) -> char {
    match byte {
        0x80..=0x9F => WINDOWS_1252_HIGH[usize::from(byte - 0x80)],
        byte => char::from(byte),
    }
}

/// The byte Windows-1252 has for `character`, if it has one.
#[must_use]
pub fn windows_1252_byte(character: char) -> Option<u8> {
    match u32::from(character) {
        code @ (0..=0x7F | 0xA0..=0xFF) => u8::try_from(code).ok(),
        _ => WINDOWS_1252_HIGH
            .iter()
            .position(|held| *held == character)
            .and_then(|at| u8::try_from(at + 0x80).ok()),
    }
}

impl TextEncoding {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 with BOM",
            Self::Utf16LeBom => "UTF-16 LE with BOM",
            Self::Utf16BeBom => "UTF-16 BE with BOM",
            Self::Utf16Le => "UTF-16 LE",
            Self::Windows1252 => "Windows-1252",
        }
    }

    /// The text of `bytes` and the encoding it is stored in: a byte order
    /// mark names it, UTF-16 without one has a shape no other text has, valid
    /// UTF-8 is UTF-8, and anything else is Windows-1252.
    pub fn decode(bytes: &[u8]) -> io::Result<(String, Self)> {
        Self::decode_polled(Cow::Borrowed(bytes), |error| error, || Ok(()))
    }

    /// [`Self::decode`], asking `poll` every few thousand characters whether
    /// to go on.
    pub(crate) fn decode_polled<E>(
        bytes: Cow<'_, [u8]>,
        unreadable: impl Fn(io::Error) -> E,
        mut poll: impl FnMut() -> Result<(), E>,
    ) -> Result<(String, Self), E> {
        fn invalid(why: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
            io::Error::new(io::ErrorKind::InvalidData, why)
        }
        poll()?;
        if let Some(text) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
            let text = String::from_utf8(text.to_vec()).map_err(|e| unreadable(invalid(e)))?;
            poll()?;
            return Ok((text, Self::Utf8Bom));
        }
        let utf16 = if let Some(text) = bytes.strip_prefix(&[0xFF, 0xFE]) {
            Some((text, Self::Utf16LeBom))
        } else if let Some(text) = bytes.strip_prefix(&[0xFE, 0xFF]) {
            Some((text, Self::Utf16BeBom))
        } else if is_utf16_le_without_a_mark(&bytes) {
            Some((&*bytes, Self::Utf16Le))
        } else {
            None
        };
        if let Some((text, encoding)) = utf16 {
            if !text.len().is_multiple_of(2) {
                return Err(unreadable(invalid("UTF-16 data has odd number of bytes")));
            }
            let read = if encoding == Self::Utf16BeBom {
                u16::from_be_bytes
            } else {
                u16::from_le_bytes
            };
            let mut units = Vec::with_capacity(text.len() / 2);
            for chunk in text.chunks(8192) {
                poll()?;
                units.extend(chunk.chunks_exact(2).map(|pair| read([pair[0], pair[1]])));
            }
            poll()?;
            let text = String::from_utf16(&units).map_err(|e| unreadable(invalid(e)))?;
            poll()?;
            return Ok((text, encoding));
        }
        let decoded = match String::from_utf8(bytes.into_owned()) {
            Ok(text) => (text, Self::Utf8),
            Err(error) => {
                let bytes = error.into_bytes();
                let mut text = String::with_capacity(bytes.len());
                for chunk in bytes.chunks(4096) {
                    poll()?;
                    text.extend(chunk.iter().copied().map(windows_1252_character));
                }
                (text, Self::Windows1252)
            }
        };
        poll()?;
        Ok(decoded)
    }

    /// The first character of `text` this encoding has no bytes for.
    #[must_use]
    pub fn unencodable(self, text: &str) -> Option<UnencodableCharacter> {
        if self != Self::Windows1252 || text.is_ascii() {
            return None;
        }
        let (at, character) = text
            .char_indices()
            .find(|(_, character)| windows_1252_byte(*character).is_none())?;
        let before = &text[..at];
        let line_start = before.rfind(['\n', '\r']).map_or(0, |end| end + 1);
        Some(UnencodableCharacter {
            character,
            encoding: self,
            line: before.replace("\r\n", "\n").matches(['\n', '\r']).count() + 1,
            column: before[line_start..].chars().count() + 1,
        })
    }

    /// `text` as bytes in this encoding. A character it has no bytes for is
    /// refused, not replaced.
    pub fn encode(self, text: &str) -> Result<Vec<u8>, UnencodableCharacter> {
        let utf16 = |mark: &[u8], bytes: fn(u16) -> [u8; 2]| {
            let mut encoded = Vec::with_capacity(text.len().saturating_mul(2).saturating_add(2));
            encoded.extend_from_slice(mark);
            encoded.extend(text.encode_utf16().flat_map(bytes));
            encoded
        };
        match self {
            Self::Utf8 => Ok(text.as_bytes().to_vec()),
            Self::Utf8Bom => Ok([&[0xEF, 0xBB, 0xBF], text.as_bytes()].concat()),
            Self::Utf16LeBom => Ok(utf16(&[0xFF, 0xFE], u16::to_le_bytes)),
            Self::Utf16BeBom => Ok(utf16(&[0xFE, 0xFF], u16::to_be_bytes)),
            Self::Utf16Le => Ok(utf16(&[], u16::to_le_bytes)),
            Self::Windows1252 => match self.unencodable(text) {
                Some(refused) => Err(refused),
                None => Ok(text.chars().filter_map(windows_1252_byte).collect()),
            },
        }
    }
}

/// UTF-16LE without a byte order mark: every odd byte of the opening text is
/// zero and no even one is. No 8-bit or UTF-8 source has that shape, since a
/// SPICE source holds no NUL.
fn is_utf16_le_without_a_mark(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(512)];
    head.len() >= 4
        && bytes.len().is_multiple_of(2)
        && head
            .chunks_exact(2)
            .all(|pair| pair[0] != 0 && pair[1] == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file is written back byte for byte in the encoding it was read in,
    /// whichever that is.
    #[test]
    fn a_text_is_written_in_the_encoding_it_was_read_in() {
        let text = "* \u{a9} vendor\n.model QN NPN(BF=100)\n";
        let utf16 = |encode: fn(u16) -> [u8; 2]| text.encode_utf16().flat_map(encode);
        let every_byte = b"* ".iter().copied().chain(1..=255).collect::<Vec<_>>();
        for (bytes, encoding) in [
            (text.as_bytes().to_vec(), TextEncoding::Utf8),
            (
                [&[0xEF, 0xBB, 0xBF], text.as_bytes()].concat(),
                TextEncoding::Utf8Bom,
            ),
            (
                [0xFF, 0xFE]
                    .into_iter()
                    .chain(utf16(u16::to_le_bytes))
                    .collect(),
                TextEncoding::Utf16LeBom,
            ),
            (
                [0xFE, 0xFF]
                    .into_iter()
                    .chain(utf16(u16::to_be_bytes))
                    .collect(),
                TextEncoding::Utf16BeBom,
            ),
            (utf16(u16::to_le_bytes).collect(), TextEncoding::Utf16Le),
            (every_byte, TextEncoding::Windows1252),
        ] {
            let (read, told) = TextEncoding::decode(&bytes).expect("the text reads");
            assert_eq!(told, encoding);
            if encoding != TextEncoding::Windows1252 {
                assert_eq!(read, text);
            }
            assert_eq!(told.encode(&read).expect("the text is written"), bytes);
        }
        // 8-bit text never has the shape of UTF-16.
        let (read, told) = TextEncoding::decode(b"R1 a b 1k\n").expect("the text reads");
        assert_eq!((read.as_str(), told), ("R1 a b 1k\n", TextEncoding::Utf8));
    }

    /// The bytes 0x80 to 0x9F are the printed characters Windows programs
    /// wrote with them; a character with no byte is named by its line.
    #[test]
    fn windows_1252_text_reads_as_it_was_printed() {
        let (text, encoding) =
            TextEncoding::decode(b"* 5 \xb5A \x96 \x93typ\x94\n").expect("the text reads");
        assert_eq!(text, "* 5 \u{b5}A \u{2013} \u{201c}typ\u{201d}\n");
        let refused = encoding
            .encode(&format!("{text}R1 a b 1k ; 1 k\u{3a9}\r\n"))
            .expect_err("Windows-1252 has no ohm sign");
        assert_eq!((refused.line, refused.column), (2, 16));
        assert_eq!(
            refused.to_string(),
            "Line 2 has the character \u{201c}\u{3a9}\u{201d}, which Windows-1252 cannot hold."
        );
    }
}
