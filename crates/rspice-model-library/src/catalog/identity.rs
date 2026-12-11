//! Stable source and execution identities for the portable model catalog.

use crate::ModelLibrary;
use rspice_vocabulary::product::ContentDigest;
use sha2::{Digest as _, Sha256};

#[cfg(any(test, feature = "catalog-test-observation"))]
thread_local! {
    /// How many model libraries have been serialized whole on this thread.
    ///
    /// Canonicalizing a library routes it through `serde_json::Value`, which
    /// allocates a node per model, a node per parameter of every model, and —
    /// retained source bytes being a `Vec<u8>` — a node per byte of every
    /// pinned source file, so one pass over a production catalogue is the whole
    /// corpus several times over. The result is only ever *compared*, so the
    /// cost leaves no trace in what a frame paints; counting is the only way to
    /// state it as a test.
    pub static CATALOG_LIBRARY_SERIALIZATIONS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// The canonical SHA-256 identity of one library's accepted source.
///
/// A content-pinned library answers from its root pin. Serializing the whole
/// library is the fallback for one that was never pinned, and it is as
/// expensive as it sounds. The existing scale gate requires zero whole-library
/// serializations per frame.
pub fn model_library_source_digest(library: &ModelLibrary) -> ContentDigest {
    if let Some(digest) = library.pinned_root_digest() {
        return digest;
    }
    #[cfg(any(test, feature = "catalog-test-observation"))]
    CATALOG_LIBRARY_SERIALIZATIONS.with(|count| count.set(count.get() + 1));
    let bytes = serde_json::to_value(library)
        .and_then(|canonical| serde_json::to_vec(&canonical))
        .unwrap_or_else(|error| format!("serialization-error:{error}").into_bytes());
    ContentDigest::from_bytes(Sha256::digest(bytes).into())
}
