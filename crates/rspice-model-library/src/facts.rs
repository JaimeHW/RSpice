//! Facts about a model library that more than one surface reports.
//!
//! A fact derived in two places has two answers: a fixed-geometry bin
//! (`l_min == l_max`) once read valid on a page and invalid in the inspector
//! beside it. Each lives here, and the surfaces read it.
//!
//! Geometry selection and overlap belong exclusively to the simulator. The
//! catalog asks the simulator's public axis primitive about reversed metadata.

use std::collections::{BTreeSet, HashMap};

use super::{DeviceModel, ModelLibrary};

/// Whether a model's declared L/W envelope is reversed.
///
/// The catalog reads a card at a time, where lifting the envelope out first
/// reads worse than asking the card.
#[must_use]
pub fn envelope_is_invalid(model: &DeviceModel) -> bool {
    rspice_core_netlist::netlist::model_bin::ModelBinAxisRange {
        min: model.l_min,
        max: model.l_max,
    }
    .is_reversed()
        || rspice_core_netlist::netlist::model_bin::ModelBinAxisRange {
            min: model.w_min,
            max: model.w_max,
        }
        .is_reversed()
}

impl ModelLibrary {
    /// Whether the library names a file it is read from, which is what
    /// reading it again or copying it into the project needs.
    #[must_use]
    pub fn has_external_root(&self) -> bool {
        self.root_path.is_some()
    }
}

impl ModelLibrary {
    /// How many models the library defines, each counted once however many
    /// of its sections define it: at top level and in every section alike,
    /// whichever section a run reads. Add model files, the Dependencies page
    /// and its inspector all say this count.
    #[must_use]
    pub fn defined_model_count(&self) -> usize {
        self.top_level_models
            .keys()
            .chain(self.section_models.values().flat_map(HashMap::keys))
            .chain(self.models.keys())
            .map(|name| name.to_ascii_lowercase())
            .collect::<BTreeSet<_>>()
            .len()
    }

    /// How many subcircuits the library defines, each counted once however
    /// many of its sections define it.
    #[must_use]
    pub fn defined_subcircuit_count(&self) -> usize {
        self.subcircuits
            .values()
            .map(|subcircuit| subcircuit.name.to_ascii_lowercase())
            .collect::<BTreeSet<_>>()
            .len()
    }

    /// Section names the retained closure actually defines, lower-cased.
    ///
    /// Derived from what parsing produced — every model and subcircuit records
    /// the section it came from — rather than by searching the retained bytes
    /// for a `.lib` line. A text search reports a section missing whenever the
    /// file spells the directive with a tab or extra spacing, and reports one
    /// present when the string appears in a comment.
    ///
    /// A section that defines nothing is not in this index. That is the
    /// intended reading: a corner cannot bind to a section with no content.
    #[must_use]
    pub fn section_index(&self) -> BTreeSet<String> {
        self.models
            .values()
            .filter_map(|model| model.section.as_deref())
            .chain(
                self.subcircuits
                    .values()
                    .filter_map(|subcircuit| subcircuit.section.as_deref()),
            )
            .map(str::to_ascii_lowercase)
            .collect()
    }

    /// Whether the retained closure defines a section, case-insensitively.
    #[must_use]
    pub fn defines_section(&self, section: &str) -> bool {
        let section = section.to_ascii_lowercase();
        self.models
            .values()
            .filter_map(|model| model.section.as_deref())
            .chain(
                self.subcircuits
                    .values()
                    .filter_map(|subcircuit| subcircuit.section.as_deref()),
            )
            .any(|candidate| candidate.eq_ignore_ascii_case(&section))
    }
}

#[cfg(test)]
mod tests;
