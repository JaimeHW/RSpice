//! Facts about a model library that more than one surface reports.
//!
//! Every fact here used to be derived twice, once by a Models & PDKs page and
//! once by the inspector beside it, and the pairs disagreed: a fixed-geometry
//! bin (`l_min == l_max`) read valid on the page and invalid in the
//! inspector. A fact with two derivations has no owner, so each lives here
//! now and the surfaces read it.
//!
//! Geometry selection and overlap belong exclusively to the simulator. The
//! catalog asks the simulator's public axis primitive about reversed metadata;
//! the Bins workspace consumes the simulator's complete inspection receipt.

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
    /// Whether the library names an external root a pin could be taken from.
    ///
    /// The root is *where* a closure would be pinned from; whether one has
    /// been taken is [`has_retained_closure`](Self::has_retained_closure). A
    /// pane offering to pin asks this one, because the offer means nothing
    /// without a root to read.
    #[must_use]
    pub fn has_external_root(&self) -> bool {
        self.root_path.is_some()
    }

    /// Whether the library holds the retained closure a run is reproduced from.
    #[must_use]
    pub fn has_retained_closure(&self) -> bool {
        !self.source_closure.is_empty()
    }

    /// Whether the library names an external root it has taken no pin from.
    ///
    /// This is one finding a catalog row, a detail pane, and the include-graph
    /// diagnostics all report about the same library, and the conjunction is
    /// why it lives here: spelled out at each site, "has a root" and "has no
    /// closure" are two conditions a later edit can drift apart, and a library
    /// that reads unpinned in one pane and fine in the next is worse than
    /// either answer alone. An unpinned external binding is never runnable, so
    /// every reader of this is asking the same question — whether the library
    /// can execute at all.
    #[must_use]
    pub fn is_unpinned_root(&self) -> bool {
        self.has_external_root() && !self.has_retained_closure()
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
