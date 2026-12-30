//! A part's text written where it is kept, in place.
//!
//! A model file is the engineer's own, or a vendor's: saving one part of it
//! changes only the lines that part was read from. Every other byte of the
//! file stays as it was, its line endings and its encoding with it, and the
//! lines written take the line ending the part's own lines had. The library
//! is then read again from the bytes it keeps, so what it lists is what the
//! file now says.
//!
//! A subcircuit the project writes itself is kept the same way: as its text,
//! in a library of its own.

use std::borrow::Cow;
use std::path::Path;

use rspice_core_base::source_location::display_source_path;
use rspice_core_netlist::library::{LibParser, ResolvedLibDependency};
use rspice_core_netlist::netlist::{windows_1252_byte, windows_1252_character};
use rspice_vocabulary::product::{ContentDigest, ModelSourceId, ObjectRevision};
use sha2::{Digest as _, Sha256};

use crate::catalog::refuse_unimportable_parse;
use crate::{
    ModelCatalog, ModelLibrary, ModelSourceAuthority, ModelSourceContent, ModelSourcePin,
    SourceBytes, project_owned_source_path,
};

/// The exact member and definition selected when the editor was opened.
/// The line is zero-based and includes any leading lines saved by the editor.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ModelEditSite {
    pub member: ModelSourcePin,
    pub section: Option<String>,
    pub first_line: usize,
}

/// One part's text as it was read from its file, and as it is to be written.
#[derive(Debug, Clone, Copy)]
pub struct PartTextEdit<'a> {
    /// The name the part's `.model` or `.subckt` line gives it in the file.
    pub card: &'a str,
    pub subcircuit: bool,
    /// The text as it was read from the file, or as it was last written.
    pub was: &'a str,
    /// The text to write in its place.
    pub text: &'a str,
}

/// One line of a file: where it starts, where its text ends, and where the
/// next line starts. Between the last two stands its line ending.
#[derive(Debug, Clone, Copy)]
struct Line {
    start: usize,
    end: usize,
    next: usize,
}

/// `bytes`, the file `file`, with the lines of the part `edit` names, as
/// they read `edit.was`, replaced by `edit.text`. A name alone is sufficient
/// only when the member contains exactly one such declaration.
///
/// Refused, with a sentence, when the file no longer holds the part as it
/// was read; when the text renames it to a name the file already declares;
/// and when the file's encoding cannot hold the text. A UTF-16 file stays
/// UTF-16, in its own byte order.
pub fn splice_part_text(
    bytes: &[u8],
    file: &str,
    edit: PartTextEdit<'_>,
) -> Result<Vec<u8>, String> {
    splice_part_text_at(bytes, file, edit, None)
}

/// Replace just the span selected by the parser. Even identical cards in
/// two different corners must never be interchangeable.
pub fn splice_part_text_at(
    bytes: &[u8],
    file: &str,
    edit: PartTextEdit<'_>,
    site: Option<&ModelEditSite>,
) -> Result<Vec<u8>, String> {
    let kind = if edit.subcircuit {
        "subcircuit"
    } else {
        "model"
    };
    let changed = || {
        format!(
            "The text of {} in {file} is no longer as it was opened. Open the {kind} again to \
             edit it as it is now.",
            edit.card
        )
    };
    if site.is_some_and(|site| digest_of(bytes) != site.member.digest) {
        return Err(changed());
    }
    let first_line = site.map(|site| site.first_line);
    match Utf16::of(bytes) {
        Some(wide) => {
            let text = wide
                .decode(bytes)
                .ok_or_else(|| format!("{file} is not whole UTF-16 text."))?;
            splice(text.as_bytes(), file, edit, first_line, kind, &changed)
                .map(|written| wide.encode(&String::from_utf8_lossy(&written)))
        }
        None => splice(bytes, file, edit, first_line, kind, &changed),
    }
}

/// [`splice_part_text_at`] in a file of UTF-8 or Windows-1252 text, whose part
/// starts at `first_line` where the parser said so.
fn splice(
    bytes: &[u8],
    file: &str,
    edit: PartTextEdit<'_>,
    first_line: Option<usize>,
    kind: &str,
    changed: &dyn Fn() -> String,
) -> Result<Vec<u8>, String> {
    let bom = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        3
    } else {
        0
    };
    let lines = lines_of(bytes, bom);
    // A file that is not UTF-8 is Windows-1252, a byte for each character.
    let single_byte = std::str::from_utf8(&bytes[bom..]).is_err();
    let text_of = |line: &Line| {
        let bytes = &bytes[line.start..line.end];
        if single_byte {
            Cow::Owned(bytes.iter().copied().map(windows_1252_character).collect())
        } else {
            String::from_utf8_lossy(bytes)
        }
    };
    let was = edit
        .was
        .trim_end_matches(['\r', '\n'])
        .lines()
        .collect::<Vec<_>>();
    let opener = was
        .iter()
        .position(|line| opens(line, edit.subcircuit, edit.card))
        .ok_or_else(changed)?;
    let start = if let Some(first_line) = first_line {
        first_line
    } else {
        let mut matching = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| opens(&text_of(line), edit.subcircuit, edit.card));
        let (first, _) = matching
            .next()
            .ok_or_else(|| format!("{file} no longer holds the {kind} {}.", edit.card))?;
        if matching.next().is_some() {
            return Err(format!(
                "More than one {kind} named {} in {file}. Reopen the intended section before saving.",
                edit.card
            ));
        }
        first.checked_sub(opener).ok_or_else(changed)?
    };
    if start >= lines.len() || was.len() > lines.len() - start {
        return Err(changed());
    }
    let range = start..start + was.len();
    if !lines[range.clone()]
        .iter()
        .zip(&was)
        .all(|(line, was)| text_of(line) == *was)
    {
        return Err(changed());
    }

    let text = edit.text.replace("\r\n", "\n");
    let text = text.trim_end_matches('\n');
    let renamed = text
        .lines()
        .find_map(|line| declared(line, edit.subcircuit))
        .filter(|name| !name.eq_ignore_ascii_case(edit.card));
    if let Some(name) = renamed
        && lines
            .iter()
            .enumerate()
            .any(|(at, line)| !range.contains(&at) && opens(&text_of(line), edit.subcircuit, name))
    {
        return Err(format!("{file} already holds a {kind} named {name}."));
    }
    let encoded = |line: &str| {
        if !single_byte {
            return Ok(line.as_bytes().to_vec());
        }
        line.chars()
            .map(|character| {
                windows_1252_byte(character).ok_or_else(|| {
                    format!(
                        "{file} is written as Windows-1252 text, which has no \u{201c}{character}\u{201d}."
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()
    };

    // The part's own line ending, else the file's first, else a newline.
    let ending = |line: &Line| &bytes[line.end..line.next];
    let eol = Some(ending(&lines[start]))
        .filter(|ending| !ending.is_empty())
        .or_else(|| lines.iter().map(ending).find(|ending| !ending.is_empty()))
        .unwrap_or(b"\n");
    let mut written = Vec::with_capacity(bytes.len() + text.len());
    written.extend_from_slice(&bytes[..lines[start].start]);
    for (at, line) in text.split('\n').enumerate() {
        if at > 0 {
            written.extend_from_slice(eol);
        }
        written.extend(encoded(line)?);
    }
    written.extend_from_slice(&bytes[lines[range.end - 1].end..]);
    Ok(written)
}

/// Every line of `bytes` from `from`, as `str::lines` splits text: at a
/// newline, a carriage return before it belonging to the line ending.
fn lines_of(bytes: &[u8], from: usize) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut start = from;
    while start < bytes.len() {
        let line = match bytes[start..].iter().position(|byte| *byte == b'\n') {
            Some(at) => {
                let newline = start + at;
                let end = if newline > start && bytes[newline - 1] == b'\r' {
                    newline - 1
                } else {
                    newline
                };
                Line {
                    start,
                    end,
                    next: newline + 1,
                }
            }
            None => Line {
                start,
                end: bytes.len(),
                next: bytes.len(),
            },
        };
        start = line.next;
        lines.push(line);
    }
    lines
}

/// Whether `line` opens the `.model` card or the `.subckt` block `name`.
fn opens(line: &str, subcircuit: bool, name: &str) -> bool {
    declared(line, subcircuit).is_some_and(|declared| declared.eq_ignore_ascii_case(name))
}

/// The name `line` declares, when it opens a `.model` card or, for a
/// subcircuit, a `.subckt` block.
fn declared(line: &str, subcircuit: bool) -> Option<&str> {
    let mut words = line.split_whitespace();
    let opener = if subcircuit { ".subckt" } else { ".model" };
    words
        .next()
        .filter(|word| word.eq_ignore_ascii_case(opener))?;
    words.next()
}

/// How a file of UTF-16 text is written.
#[derive(Debug, Clone, Copy)]
struct Utf16 {
    little_endian: bool,
    marked: bool,
}

impl Utf16 {
    /// How `bytes` are written, when they are UTF-16 text as the library
    /// reader decides it.
    fn of(bytes: &[u8]) -> Option<Self> {
        let marked = |little_endian| {
            Some(Self {
                little_endian,
                marked: true,
            })
        };
        if bytes.starts_with(&[0xFF, 0xFE]) {
            return marked(true);
        }
        if bytes.starts_with(&[0xFE, 0xFF]) {
            return marked(false);
        }
        let head = &bytes[..bytes.len().min(512)];
        (head.len() >= 4
            && bytes.len().is_multiple_of(2)
            && head
                .chunks_exact(2)
                .all(|pair| pair[0] != 0 && pair[1] == 0))
        .then_some(Self {
            little_endian: true,
            marked: false,
        })
    }

    /// The text of `bytes`, or `None` where they are not whole UTF-16 text
    /// and writing them back would lose some.
    fn decode(self, bytes: &[u8]) -> Option<String> {
        let body = &bytes[if self.marked { 2 } else { 0 }..];
        if !body.len().is_multiple_of(2) {
            return None;
        }
        let units = body
            .chunks_exact(2)
            .map(|pair| {
                if self.little_endian {
                    u16::from_le_bytes([pair[0], pair[1]])
                } else {
                    u16::from_be_bytes([pair[0], pair[1]])
                }
            })
            .collect::<Vec<_>>();
        String::from_utf16(&units).ok()
    }

    /// `text` as this file writes it. A file without a byte order mark takes
    /// one where its text could no longer be told from bytes without it.
    fn encode(self, text: &str) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(2 * text.len() + 2);
        if self.marked {
            let mark = [0xFF, 0xFE];
            bytes.extend(if self.little_endian {
                mark
            } else {
                [mark[1], mark[0]]
            });
        }
        for unit in text.encode_utf16() {
            bytes.extend(if self.little_endian {
                unit.to_le_bytes()
            } else {
                unit.to_be_bytes()
            });
        }
        if Self::of(&bytes).is_none() {
            bytes.splice(0..0, [0xFF, 0xFE]);
        }
        bytes
    }
}

fn digest_of(bytes: &[u8]) -> ContentDigest {
    ContentDigest::from_bytes(Sha256::digest(bytes).into())
}

impl ModelLibrary {
    /// This library with its file `member` holding `bytes`, read again from
    /// the bytes it keeps: what it lists is what its files now say, every
    /// file but `member` as it was. A library the project owns takes its
    /// next revision.
    ///
    /// A library holding a model card the project wrote is saved through
    /// its revision, never here: reading it again would lose the details the
    /// project keeps of the card.
    pub fn with_member_bytes(&self, member: &Path, bytes: Vec<u8>) -> Result<Self, String> {
        let root = self.root_path.clone().ok_or_else(|| {
            format!(
                "The model file '{}' does not say which file it is.",
                self.name
            )
        })?;
        if !self.model_definition_metadata.is_empty() {
            return Err(format!(
                "The project keeps '{}' as model cards of its own, so it is saved card by card.",
                self.name
            ));
        }
        let bytes = SourceBytes::from(bytes);
        let decoded = bytes.read().map_err(|error| {
            format!(
                "'{}' would not be text RSpice can read: {error}",
                display_source_path(member)
            )
        })?;
        ModelCatalog::validate_model_source_dialect(member, decoded)?;
        let digest = bytes.digest();
        let mut after = self.clone();
        let kept = || {
            format!(
                "The project keeps no text of '{}'. Reload the model file, then save again.",
                display_source_path(member)
            )
        };
        after
            .source_contents
            .iter_mut()
            .find(|content| content.path == member)
            .ok_or_else(kept)?
            .bytes = bytes;
        after
            .source_closure
            .iter_mut()
            .find(|pin| pin.path == member)
            .ok_or_else(kept)?
            .digest = digest;
        let root_digest = |was| if member == root { digest } else { was };
        after.source_authority = match self.source_authority {
            ModelSourceAuthority::External => ModelSourceAuthority::External,
            ModelSourceAuthority::RetainedImport { source_id, digest } => {
                ModelSourceAuthority::RetainedImport {
                    source_id,
                    digest: root_digest(digest),
                }
            }
            ModelSourceAuthority::ProjectOwned {
                source_id,
                revision,
                digest,
            } => {
                let revision = revision
                    .next()
                    .map_err(|error| format!("'{}' cannot be saved: {error}", self.name))?;
                after.version = revision.get().to_string();
                ModelSourceAuthority::ProjectOwned {
                    source_id,
                    revision,
                    digest: root_digest(digest),
                }
            }
        };
        let section = self
            .corners
            .values()
            .find(|corner| corner.is_default)
            .map(|corner| corner.name.clone());
        after.read_kept_bytes(&root, section.as_deref())
    }

    /// A library `name` the project owns, keeping `text`, one subcircuit
    /// as the engineer wrote it, as its one file.
    pub fn project_text(name: &str, text: &str) -> Result<Self, String> {
        crate::catalog::validate_project_library_name(name)?;
        let source_id = ModelSourceId::new();
        let root = project_owned_source_path(source_id);
        let mut bytes = text
            .replace("\r\n", "\n")
            .trim_end_matches('\n')
            .as_bytes()
            .to_vec();
        bytes.push(b'\n');
        let bytes = SourceBytes::from(bytes);
        let digest = bytes.digest();
        let mut library = Self::new(name);
        library.root_path = Some(root.clone());
        library.source_authority = ModelSourceAuthority::ProjectOwned {
            source_id,
            revision: ObjectRevision::INITIAL,
            digest,
        };
        library.source_closure = vec![ModelSourcePin {
            path: root.clone(),
            digest,
        }];
        library.source_contents = vec![ModelSourceContent {
            path: root.clone(),
            bytes,
        }];
        library.version = ObjectRevision::INITIAL.get().to_string();
        library.read_kept_bytes(&root, None)
    }

    /// This library as the bytes it keeps, rooted at `root`, read: the
    /// section `section` of them the one a test reads when it says nothing,
    /// where they still declare it.
    fn read_kept_bytes(self, root: &Path, section: Option<&str>) -> Result<Self, String> {
        let sources = self
            .source_contents
            .iter()
            .map(|content| (content.path.clone(), content.bytes.to_vec()))
            .collect::<Vec<_>>();
        let dependencies = self
            .source_edges
            .iter()
            .map(|edge| ResolvedLibDependency {
                owner: edge.owner.clone(),
                requested_path: edge.requested_path.clone(),
                target: edge.target.clone(),
            })
            .collect::<Vec<_>>();
        let result = LibParser::new(root.parent().unwrap_or_else(|| Path::new("/")))
            .parse_authenticated_closure(root.to_path_buf(), sources, dependencies)?;
        let subject = format!("'{}'", self.name);
        refuse_unimportable_parse(&result, &subject)?;
        let section = section.filter(|name| result.get_section(name).is_some());
        let name = self.name.clone();
        self.with_parsed_catalog(&result, root, section, &name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit<'a>(card: &'a str, was: &'a str, text: &'a str) -> PartTextEdit<'a> {
        PartTextEdit {
            card,
            subcircuit: false,
            was,
            text,
        }
    }

    #[test]
    fn identical_cards_need_the_original_member_revision_and_line() {
        let file = b".lib tt\n.model dx D\n.endl tt\n.lib ff\n.model dx D\n.endl ff\n";
        let change = edit("dx", ".model dx D", ".model dx D(is=7p)");
        assert!(splice_part_text(file, "d.lib", change).is_err());
        let site = ModelEditSite {
            member: ModelSourcePin {
                path: "d.lib".into(),
                digest: digest_of(file),
            },
            section: Some("ff".into()),
            first_line: 4,
        };
        let saved = splice_part_text_at(file, "d.lib", change, Some(&site)).unwrap();
        assert_eq!(
            saved,
            b".lib tt\n.model dx D\n.endl tt\n.lib ff\n.model dx D(is=7p)\n.endl ff\n"
        );
        assert!(splice_part_text_at(&saved, "d.lib", change, Some(&site)).is_err());
    }

    /// Only the part's lines change: the rest of the file, its other line
    /// endings, its byte-order mark and its unended last line with it, is
    /// as it was byte for byte, and the lines written end as the part's
    /// own did.
    #[test]
    fn the_rest_of_the_file_stays_as_it_was_byte_for_byte() {
        let file = b"\xEF\xBB\xBF* vendor\r\n.model a D(IS=1f)\r\n.model b D(IS=2f\r\n+ N=1.1)\n\
                     * \xB5 is a micro sign in Windows-1252, not UTF-8\r\n.model c D(IS=3f)";
        let written = splice_part_text(
            file,
            "vendor.lib",
            edit(
                "b",
                ".model b D(IS=2f\n+ N=1.1)",
                ".model b D(IS=5f\n+ N=1.2\n+ RS=1)\n",
            ),
        )
        .expect("the part is written");
        assert_eq!(
            written,
            b"\xEF\xBB\xBF* vendor\r\n.model a D(IS=1f)\r\n.model b D(IS=5f\r\n+ N=1.2\r\n+ RS=1)\n\
              * \xB5 is a micro sign in Windows-1252, not UTF-8\r\n.model c D(IS=3f)"
                .to_vec()
        );
    }

    /// A subcircuit is its block from `.subckt` to `.ends`, and lines the
    /// text last wrote above it are its too.
    #[test]
    fn a_subcircuit_is_its_block_and_what_was_written_with_it() {
        let file = "* amps\n* a note\n.subckt amp in out\nR1 in out 1k\n.ends amp\n.end\n";
        let written = splice_part_text(
            file.as_bytes(),
            "amps.lib",
            PartTextEdit {
                card: "amp",
                subcircuit: true,
                was: "* a note\n.subckt amp in out\nR1 in out 1k\n.ends amp",
                text: ".subckt amp in out\nR1 in out 2k\n.ends amp",
            },
        )
        .expect("the subcircuit is written");
        assert_eq!(
            String::from_utf8(written).expect("text"),
            "* amps\n.subckt amp in out\nR1 in out 2k\n.ends amp\n.end\n"
        );
    }

    /// A part whose lines are no longer as they were read is not written
    /// over, and neither is a rename to a name the file declares already.
    #[test]
    fn a_part_changed_since_it_was_read_or_renamed_onto_another_is_refused() {
        let file = b".model a D(IS=1f)\n.model b D(IS=9f)\n";
        let changed = splice_part_text(file, "f.lib", edit("b", ".model b D(IS=2f)", ".model b D"))
            .expect_err("b changed since it was read");
        assert!(changed.contains("no longer as it was opened"), "{changed}");
        let clash = splice_part_text(file, "f.lib", edit("b", ".model b D(IS=9f)", ".model a D"))
            .expect_err("a is taken");
        assert_eq!(clash, "f.lib already holds a model named a.");
        let gone = splice_part_text(file, "f.lib", edit("z", ".model z D", ".model z D"))
            .expect_err("no z");
        assert_eq!(gone, "f.lib no longer holds the model z.");
    }

    /// A file that is not UTF-8 is written a byte for each character, every
    /// line around the part keeping its own, and takes no character it has no
    /// byte for. A UTF-16 file stays UTF-16, in its own byte order, with its
    /// mark or without one.
    #[test]
    fn a_file_is_written_only_in_its_own_encoding() {
        let latin = b"* \xB5 25\xB0C\r\n.model a D(IS=1f) ; \xB5A\r\n.model b D(IS=1\xB5)\r\n";
        let was = ".model a D(IS=1f) ; \u{b5}A";
        assert_eq!(
            splice_part_text(
                latin,
                "l.lib",
                edit("a", was, ".model a D(IS=2\u{b5}) ; 25\u{b0}C"),
            )
            .expect("Windows-1252 has both characters"),
            b"* \xB5 25\xB0C\r\n.model a D(IS=2\xB5) ; 25\xB0C\r\n.model b D(IS=1\xB5)\r\n"
        );
        assert_eq!(
            splice_part_text(
                latin,
                "l.lib",
                edit("a", was, ".model a D(IS=1f) ; \u{3a9}")
            )
            .expect_err("Windows-1252 has no ohm sign"),
            "l.lib is written as Windows-1252 text, which has no \u{201c}\u{3a9}\u{201d}."
        );
        type EncodeUnit = fn(u16) -> [u8; 2];
        let wide = |text: &str, mark: &[u8], unit: EncodeUnit| {
            let units = text.encode_utf16().flat_map(unit);
            mark.iter().copied().chain(units).collect::<Vec<_>>()
        };
        let forms: [(&[u8], EncodeUnit); 3] = [
            (&[0xFF, 0xFE], u16::to_le_bytes),
            (&[0xFE, 0xFF], u16::to_be_bytes),
            (&[], u16::to_le_bytes),
        ];
        for (mark, unit) in forms {
            assert_eq!(
                splice_part_text(
                    &wide("* w\r\n.model a D(IS=1f)\r\n* end\r\n", mark, unit),
                    "w.lib",
                    edit("a", ".model a D(IS=1f)", ".model a D(IS=2f)\n+ N=1"),
                ),
                Ok(wide(
                    "* w\r\n.model a D(IS=2f)\r\n+ N=1\r\n* end\r\n",
                    mark,
                    unit
                ))
            );
        }
        // Without a mark, text the reader could not tell for UTF-16 takes one.
        assert_eq!(
            splice_part_text(
                &wide(".model a D(IS=1f)\n", &[], u16::to_le_bytes),
                "w.lib",
                edit("a", ".model a D(IS=1f)", ".model a D(RS=1) ; 1 \u{3a9}"),
            ),
            Ok(wide(
                ".model a D(RS=1) ; 1 \u{3a9}\n",
                &[0xFF, 0xFE],
                u16::to_le_bytes
            ))
        );
    }

    /// A subcircuit the project keeps as its text lists the subcircuit and
    /// no model of its own, the cards inside it staying inside it; saved
    /// again it takes its next revision, read from the new text.
    #[test]
    fn a_subcircuit_kept_as_text_reads_back_and_takes_its_next_revision() {
        let text =
            "* a buffer\n.subckt buf in out\n.model sw D(IS=1f)\nE1 out 0 in 0 1\n.ends buf\n";
        let library = ModelLibrary::project_text("buf project", text).expect("kept");
        assert!(library.models.is_empty(), "{:?}", library.models.keys());
        assert_eq!(
            library.subcircuits.get("buf").map(|buf| buf.ports.clone()),
            Some(vec!["in".to_owned(), "out".to_owned()])
        );
        library
            .validate_project_owned_retained_closure()
            .expect("the kept text is its whole closure");
        let root = library.root_path.clone().expect("a root");
        let bytes = splice_part_text(
            &library.source_contents[0].bytes,
            "buf project",
            PartTextEdit {
                card: "buf",
                subcircuit: true,
                was: ".subckt buf in out\n.model sw D(IS=1f)\nE1 out 0 in 0 1\n.ends buf",
                text: ".subckt buf in out ref\nE1 out ref in ref 2\n.ends buf",
            },
        )
        .expect("written");
        let saved = library.with_member_bytes(&root, bytes).expect("read again");
        assert_eq!(
            saved.subcircuits.get("buf").map(|buf| buf.ports.len()),
            Some(3)
        );
        assert_eq!(
            saved.project_source_revision().map(ObjectRevision::get),
            Some(2)
        );
        saved
            .validate_project_owned_retained_closure()
            .expect("the revision keeps its bytes");
        assert_eq!(
            String::from_utf8_lossy(&saved.source_contents[0].bytes),
            "* a buffer\n.subckt buf in out ref\nE1 out ref in ref 2\n.ends buf\n"
        );
    }
}
