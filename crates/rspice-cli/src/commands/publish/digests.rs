//! Hash only on request, during the original write. An abandoned transaction
//! may have staged bytes, so publish hashes only for confirmed outputs.
use super::destinations;
use rspice_vocabulary::product::ContentDigest;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Default)]
pub(super) struct Digests(Mutex<BTreeMap<PathBuf, ContentDigest>>);

impl Digests {
    pub(super) fn published(&self, outputs: &[PathBuf]) -> Vec<serde_json::Value> {
        let mut hashes = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        outputs
            .iter()
            .filter_map(|path| {
                let hash = hashes.remove(path)?;
                Some(serde_json::json!({"path":path.display().to_string(),"sha256":hash}))
            })
            .collect()
    }
}
struct HashingWriter<'a> {
    writer: &'a mut dyn Write,
    hash: Sha256,
}
impl Write for HashingWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = self.writer.write(bytes)?;
        let written = bytes
            .get(..count)
            .ok_or_else(|| io::Error::other("invalid output byte count"))?;
        self.hash.update(written);
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

pub(super) fn observe<E, F>(path: &Path, write: F) -> impl FnOnce(&mut dyn Write) -> Result<(), E>
where
    F: FnOnce(&mut dyn Write) -> Result<(), E>,
{
    move |writer| {
        let active = destinations::current();
        let Some(digests) = active.as_ref().and_then(|registry| registry.digests.get()) else {
            return write(writer);
        };
        let mut tee = HashingWriter {
            writer,
            hash: Sha256::new(),
        };
        write(&mut tee)?;
        let digest = ContentDigest::from_bytes(tee.hash.finalize().into());
        digests
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(path.to_owned(), digest);
        Ok(())
    }
}
