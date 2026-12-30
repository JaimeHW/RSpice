//! The files of a page, joined into a few parts.
//!
//! A page can have thousands of small files. RSpice uploads them in parts of
//! up to 64 MiB, and the server sends each one from its place in a part.

use std::{
    collections::HashMap,
    io::{Read, Write},
};

use flate2::write::GzEncoder;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{
    check::{self, MAX_DESCRIPTION_BYTES, MAX_PAGE_BYTES, MAX_PART_BYTES, PageError},
    format::{FileKind, FileRef, Page, Part, StoredFile},
};

/// A part is closed once the next file would make it longer than this. A
/// longer file gets a part of its own.
const PART_BYTES: usize = 64 * 1024 * 1024;
/// Shorter files are not worth packing.
const PACK_FROM: usize = 256;

/// Collects the files of a page.
#[derive(Default)]
pub struct Packer {
    parts: Vec<Vec<u8>>,
    store: Vec<StoredFile>,
    known: HashMap<[u8; 32], FileRef>,
    size: u64,
}

impl Packer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes added so far. The difference before and after a result is what
    /// that result adds to the page.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Adds a file, or finds the same one added before.
    pub fn add(&mut self, kind: FileKind, bytes: &[u8]) -> Result<FileRef, PageError> {
        let digest = Sha256::new()
            .chain_update([kind as u8])
            .chain_update(bytes)
            .finalize()
            .into();
        if let Some(&index) = self.known.get(&digest) {
            return Ok(index);
        }
        let index = self.add_new(kind, bytes)?;
        self.known.insert(digest, index);
        Ok(index)
    }

    /// Adds a drawing, the rows of a table or the events of a signal.
    pub fn add_json(&mut self, value: &impl Serialize) -> Result<FileRef, PageError> {
        self.add(FileKind::Json, &json(value)?)
    }

    /// Adds a text that was packed while it was written.
    pub fn add_long(&mut self, file: LongFile) -> Result<FileRef, PageError> {
        let packed = file.encoder.finish().map_err(unpackable)?;
        self.store(file.kind, &packed, true, file.size)
    }

    pub(crate) fn next(&self) -> FileRef {
        self.store.len() as FileRef
    }

    pub(crate) fn add_new(&mut self, kind: FileKind, bytes: &[u8]) -> Result<FileRef, PageError> {
        let packed = matches!(kind, FileKind::Json | FileKind::Text | FileKind::Project)
            .then(|| bytes.len() >= PACK_FROM)
            .unwrap_or_default()
            .then(|| pack(bytes))
            .filter(|packed| packed.len() < bytes.len());
        let gzip = packed.is_some();
        let stored = packed.as_deref().unwrap_or(bytes);
        self.store(kind, stored, gzip, bytes.len() as u64)
    }

    /// Keeps a file. `size` is its length after unpacking.
    fn store(
        &mut self,
        kind: FileKind,
        stored: &[u8],
        gzip: bool,
        size: u64,
    ) -> Result<FileRef, PageError> {
        let too_large = PageError::FileTooLarge { size };
        if stored.is_empty() {
            return Err(PageError::Empty { at: "file".into() });
        }
        if stored.len() > MAX_PART_BYTES as usize {
            return Err(too_large);
        }
        let size = u32::try_from(size).map_err(|_| too_large)?;
        if self
            .parts
            .last()
            .is_none_or(|part| part.len() + stored.len() > PART_BYTES)
        {
            self.parts.push(Vec::new());
        }
        let part = self.parts.len() - 1;
        let bytes = &mut self.parts[part];
        self.store.push(StoredFile {
            kind,
            gzip,
            part: part as u16,
            at: bytes.len() as u32,
            length: stored.len() as u32,
            size,
        });
        bytes.extend_from_slice(stored);
        self.size += stored.len() as u64;
        if self.size > MAX_PAGE_BYTES * 4 {
            // Far too large to publish, and soon too large for the memory.
            return Err(PageError::PageTooLarge { size: self.size });
        }
        Ok(self.next() - 1)
    }

    /// Completes a page. Its `store` and `parts` are filled in here.
    pub fn finish(self, mut page: Page) -> Result<Packed, PageError> {
        page.store = self.store;
        page.parts = self
            .parts
            .iter()
            .map(|bytes| Part {
                size: bytes.len() as u32,
                sha256: hex(&Sha256::digest(bytes)),
            })
            .collect();
        check::check(&page)?;
        let description = json(&page)?;
        if description.len() > MAX_DESCRIPTION_BYTES {
            return Err(PageError::DescriptionTooLarge);
        }
        let packed = Packed {
            description: pack(&description),
            parts: self.parts,
            page,
        };
        if packed.size() > MAX_PAGE_BYTES {
            return Err(PageError::PageTooLarge {
                size: packed.size(),
            });
        }
        Ok(packed)
    }
}

/// A text that is packed while it is written, so a long one is never held
/// whole.
pub struct LongFile {
    kind: FileKind,
    encoder: GzEncoder<Vec<u8>>,
    size: u64,
}

impl LongFile {
    pub fn new(kind: FileKind) -> Self {
        Self {
            kind,
            encoder: encoder(),
            size: 0,
        }
    }

    /// Adds the next piece, and refuses once the file cannot fit in a page.
    pub fn write(&mut self, piece: &[u8]) -> Result<(), PageError> {
        self.encoder.write_all(piece).map_err(unpackable)?;
        self.size += piece.len() as u64;
        if self.encoder.get_ref().len() > MAX_PART_BYTES as usize || self.size > u32::MAX.into() {
            return Err(PageError::FileTooLarge { size: self.size });
        }
        Ok(())
    }

    /// Bytes after unpacking.
    pub fn size(&self) -> u64 {
        self.size
    }
}

/// A page that is ready to upload or to show.
#[derive(Clone, Debug, PartialEq)]
pub struct Packed {
    pub page: Page,
    /// The page as JSON with gzip.
    pub description: Vec<u8>,
    pub parts: Vec<Vec<u8>>,
}

impl Packed {
    /// Bytes to upload.
    pub fn size(&self) -> u64 {
        self.description.len() as u64 + self.parts.iter().map(|part| part.len() as u64).sum::<u64>()
    }

    /// A file as it is stored, which can be with gzip.
    pub fn stored(&self, index: FileRef) -> Option<(&StoredFile, &[u8])> {
        let file = self.page.store.get(index as usize)?;
        let start = file.at as usize;
        let bytes = self
            .parts
            .get(usize::from(file.part))?
            .get(start..start + file.length as usize)?;
        Some((file, bytes))
    }

    /// A file's own bytes.
    pub fn file(&self, index: FileRef) -> Option<Vec<u8>> {
        let (file, bytes) = self.stored(index)?;
        if file.gzip {
            unpack(bytes, file.size as usize).ok()
        } else {
            Some(bytes.to_vec())
        }
    }
}

/// Reads and checks the description of a page.
pub fn read(description: &[u8]) -> Result<Page, PageError> {
    let bytes = unpack(description, MAX_DESCRIPTION_BYTES)?;
    let page =
        serde_json::from_slice(&bytes).map_err(|error| PageError::Unreadable(error.to_string()))?;
    check::check(&page)?;
    Ok(page)
}

/// Unpacks gzip, and refuses to go on after `limit` bytes.
pub fn unpack(bytes: &[u8], limit: usize) -> Result<Vec<u8>, PageError> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(bytes)
        .take(limit as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|error| PageError::Unreadable(error.to_string()))?;
    if out.len() > limit {
        return Err(PageError::DescriptionTooLarge);
    }
    Ok(out)
}

fn encoder() -> GzEncoder<Vec<u8>> {
    GzEncoder::new(Vec::new(), flate2::Compression::default())
}

fn unpackable(error: std::io::Error) -> PageError {
    PageError::Unreadable(error.to_string())
}

fn pack(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = encoder();
    encoder
        .write_all(bytes)
        .and_then(|()| encoder.finish())
        .expect("writing to memory does not fail")
}

fn json(value: &impl Serialize) -> Result<Vec<u8>, PageError> {
    serde_json::to_vec(value).map_err(|error| PageError::Unreadable(error.to_string()))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
