//! What generation and validation established about the project's deck.
//!
//! The generated deck, the inputs it was generated from, and the receipt or
//! failure of the latest validation of the visible source are facts about
//! the design.
//! The netlist editor shows them, and run readiness, export, cross-probe, the
//! document bar and the inspector read them, so they are kept apart from the
//! editor's own interaction state.
//!
//! Runtime state only: none of it is persisted. A project change resets it
//! together with the editor.

use crate::product::ContentDigest;

/// Runtime evidence that the exact visible deck passed the same preparation
/// contract used by execution. The receipt is invalid as soon as the visible
/// content digest changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetlistValidationReceipt {
    pub visible_content_digest: ContentDigest,
    pub executable_source_digest: ContentDigest,
    pub prepared_snapshot_digest: ContentDigest,
    pub project_revision: u64,
    pub task_count: usize,
    pub advisory_count: usize,
}

/// Why the Generated netlist cannot be built for the design as it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenerationRefusal {
    /// The test's design holds no parts, so there is nothing to netlist.
    NothingToNetlist {
        /// The cell the test simulates.
        cell: String,
    },
    /// The netlist cannot be built, worded as Run words it.
    Refused {
        /// The inputs it was refused for, which are not built again; `None`
        /// when the inputs themselves could not be read.
        input: Option<ContentDigest>,
        /// Each cause of it, in the order the generator met them. A refused
        /// build has at least one.
        causes: Vec<RefusedCause>,
    },
}

/// One cause the Generated netlist cannot be built for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedCause {
    /// What is wrong, in a sentence.
    pub observed: String,
    /// What the design needs before the netlist can be built, where what is
    /// wrong does not already say it.
    pub required: Option<String>,
    /// Where that is mended, when there is a place to go.
    pub remedy: Option<crate::state::PreflightRemediation>,
}

impl From<String> for RefusedCause {
    /// A cause that says all there is to say, and is mended nowhere in
    /// particular.
    fn from(observed: String) -> Self {
        Self {
            observed,
            required: None,
            remedy: None,
        }
    }
}

impl RefusedCause {
    /// What is wrong, then what the design needs, each as a sentence.
    fn sentences(&self) -> String {
        [Some(&self.observed), self.required.as_ref()]
            .into_iter()
            .flatten()
            .map(|text| text.trim_end())
            .filter(|text| !text.is_empty())
            .map(|text| {
                let stop = if text.ends_with(['.', '!', '?']) {
                    ""
                } else {
                    "."
                };
                format!("{text}{stop}")
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

impl GenerationRefusal {
    /// Each cause of a refused build: none for a design with nothing to
    /// netlist.
    #[must_use]
    pub fn causes(&self) -> &[RefusedCause] {
        match self {
            Self::NothingToNetlist { .. } => &[],
            Self::Refused { causes, .. } => causes,
        }
    }

    /// A refused build's account in sentences: for each cause, what is wrong,
    /// then what the design needs. `None` for a design with nothing to
    /// netlist, which the page words itself.
    #[must_use]
    pub fn refused_sentence(&self) -> Option<String> {
        match self {
            Self::NothingToNetlist { .. } => None,
            Self::Refused { causes, .. } => Some(
                causes
                    .iter()
                    .map(RefusedCause::sentences)
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
        }
    }
}

/// The generated deck, the generation inputs it is bound to, and the latest
/// validation of the visible source.
#[derive(Debug, Clone, Default)]
pub struct NetlistArtifacts {
    /// Canonical immutable document, including generated provenance,
    /// dependency identities, source map, outline, and validation state.
    pub generated_document: Option<crate::state::NetlistDocument>,
    /// Runtime-generated primary artifact retained independently from any
    /// project-owned source document.
    pub generated_source: String,
    /// Exact project-input digest used to produce the retained generated
    /// artifact. `None` means the current bytes have no generated authority.
    pub generated_input_digest: Option<ContentDigest>,
    /// Input digest observed this frame. A mismatch with
    /// `generated_input_digest` makes the retained artifact stale and blocks
    /// execution until generation succeeds.
    pub current_generation_input_digest: Option<ContentDigest>,
    /// Why the netlist cannot be built for the inputs observed this frame.
    pub generation_refusal: Option<GenerationRefusal>,
    /// Receipt for the latest exact visible source validation.
    pub validation: Option<NetlistValidationReceipt>,
    /// Exact validation failure retained until the bytes change or validation
    /// succeeds.
    pub validation_error: Option<String>,
}
