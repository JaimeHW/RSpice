//! What each document was last printed and last written to a file with, which
//! the project keeps for the next time.

use super::*;
use std::collections::BTreeMap;

/// The setups last used for each document. They are a convenience: one that
/// no longer holds is left out as the project is read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LastHardcopySetups(BTreeMap<HardcopyDocumentId, LastSetups>);

/// A page for a printer is laid on that printer's paper, so it is kept apart
/// from the page of a file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct LastSetups {
    #[serde(
        default,
        deserialize_with = "one_that_holds",
        skip_serializing_if = "Option::is_none"
    )]
    printed: Option<HardcopySetup>,
    #[serde(
        default,
        deserialize_with = "one_that_holds",
        skip_serializing_if = "Option::is_none"
    )]
    filed: Option<HardcopySetup>,
}

/// The setup read, or none where it no longer holds.
fn one_that_holds<'de, D>(deserializer: D) -> Result<Option<HardcopySetup>, D::Error>
where
    D: Deserializer<'de>,
{
    let stored = serde_json::Value::deserialize(deserializer)?;
    let setup = serde_json::from_value::<HardcopySetup>(stored).ok();
    Ok(setup.filter(|setup| setup.validate().is_ok()))
}

impl LastHardcopySetups {
    /// Keep `setup` as what `document` was last printed or written to a file
    /// with. The copies, the range of pages and what the document itself says
    /// of its colours belong to that one time.
    pub fn keep(&mut self, document: HardcopyDocumentId, setup: &HardcopySetup) {
        let mut setup = setup.clone();
        setup.page_range = None;
        setup.print_mapping = PrintMappingTable::default();
        if let RenderTarget::SystemPrinter { job, .. } = &mut setup.render.target {
            job.copies = 1;
            job.collate = false;
        }
        let to_file = setup.render.target == RenderTarget::ExportArtifact;
        let last = self.0.entry(document).or_default();
        if to_file {
            last.filed = Some(setup);
        } else {
            last.printed = Some(setup);
        }
    }

    /// What `document` was last printed with.
    #[must_use]
    pub fn printed(&self, document: HardcopyDocumentId) -> Option<&HardcopySetup> {
        self.0.get(&document)?.printed.as_ref()
    }

    /// What `document` was last written to a file with.
    #[must_use]
    pub fn filed(&self, document: HardcopyDocumentId) -> Option<&HardcopySetup> {
        self.0.get(&document)?.filed.as_ref()
    }
}
