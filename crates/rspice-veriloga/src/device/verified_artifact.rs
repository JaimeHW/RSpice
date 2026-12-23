//! A canonical artifact known to be whole.

use crate::canonical_ir::{CanonicalIrArtifact, IrDiagnostic};
use std::sync::Arc;

/// A canonical artifact whose own structure and digests this process has
/// validated ([`CanonicalIrArtifact::validate`]).
///
/// [`Self::verify`] is the only way to make one, and it always validates.
/// Nothing serializes one either, so an artifact read back from a disk cache
/// or a browser's storage is validated after it is read, whatever the file
/// says of itself: a digest in a file shows that its bytes are the ones
/// written, not that what was written was whole.
///
/// The artifact is shared and never written through, so it stays what was
/// validated. A device built from one compares it with the model only, and a
/// design's further instances do not hash the same HIR and MIR again.
#[derive(Debug, Clone)]
pub struct VerifiedArtifact(Arc<CanonicalIrArtifact>);

impl VerifiedArtifact {
    /// Validate `artifact`, or say what is wrong with it.
    pub fn verify(artifact: CanonicalIrArtifact) -> Result<Self, Vec<IrDiagnostic>> {
        artifact.validate()?;
        Ok(Self(Arc::new(artifact)))
    }

    /// The shared artifact.
    pub fn shared(&self) -> &Arc<CanonicalIrArtifact> {
        &self.0
    }
}

impl std::ops::Deref for VerifiedArtifact {
    type Target = CanonicalIrArtifact;

    fn deref(&self) -> &CanonicalIrArtifact {
        &self.0
    }
}
