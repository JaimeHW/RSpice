//! Every source's periodic transfer into one output: the every-source `.PXF`.
//!
//! The payload keeps the whole transfer cube with its sources, sidebands and
//! solved window. The primary series are a projection of it, and a document
//! read back is checked to carry exactly that projection.
use super::*;
use crate::analysis::hbxf::HbxfResult;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct HbxfPayload {
    pub result: HbxfResult,
}

impl HbxfPayload {
    pub(super) fn value_count(&self) -> usize {
        numeric_count::count(self)
    }

    pub(super) fn validate(&self, abort: &dyn AbortSignal) -> Result<(), ResultDocumentError> {
        check_abort(abort)?;
        self.result
            .validate()
            .map_err(|detail| ResultDocumentError::Malformed {
                location: "periodic transfer result",
                detail,
            })
    }
}

pub(super) fn validate_primary(
    document: &AnalysisResultDocument,
    abort: &dyn AbortSignal,
) -> Result<(), ResultDocumentError> {
    let ResultPayload::Hbxf(payload) = document.payload() else {
        return Ok(());
    };
    check_abort(abort)?;
    super::builders::hbxf::hbxf_projection(&payload.result)?.validate(document)
}
