//! What this catalogue says it is, to an inspection surface.
//!
//! An inspection surface needs a repaint cache key and asks on every frame,
//! so it cannot afford to serialize the catalogue; it gets
//! [`ModelLibraryManager::design_inspection_catalog_key`], which hashes only
//! what a prepared deck reads, and only when the catalogue has been reached
//! mutably since it last did. The key is content, so it expires when the
//! catalogue is replaced wholesale, the property a revision counter could
//! not have offered.

#[cfg(test)]
mod tests;

use std::cell::Cell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};

use super::*;

thread_local! {
    /// The key last worked out on this thread, after the stamp of the
    /// catalogue it names. A stamp names one content for the life of the
    /// process, so the key it was worked out from still holds.
    static LAST_KEY: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
}

impl ModelLibraryManager {
    /// Cheap identity of everything the analysis-independent design inspection
    /// reads from this catalogue.
    ///
    /// # Why this is content, and not a counter
    ///
    /// A revision counter kept with the catalogue would not be sound, and the
    /// manager's [`Self::content_stamp`] is too coarse for this key: it moves
    /// with every mutable access, presentation fields included, which is
    /// exactly what this key must ignore. The manager is replaced *wholesale*
    /// when a project is opened, when a recovery comparison is accepted, when
    /// design history restores a candidate, and when an import operation
    /// publishes a rebuilt candidate. A replacement arrives carrying
    /// whatever counter it was serialized with, which may be a value this
    /// session has already cached an answer against — and the page would then
    /// state this project's bin geometry from the previous project's cards.
    /// Hashing content has no such failure mode: a catalogue cannot present a
    /// key it did not earn, however it arrived.
    ///
    /// # What participates, and why that is all of it
    ///
    /// The guarded computation is
    /// `SimulationController::prepare_design_netlist_for_inspection`, which
    /// reads this catalogue in exactly three places:
    ///
    /// * The lookup order ([`Self::model_lookup`]) enumerates each library's
    ///   `models` and `subcircuits` *names*, with a subcircuit's section
    ///   deciding whether it is visible at all.
    /// * [`Self::seal_execution_sources_for_plan`] reads the files a test reads
    ///   and seals the closure, reading `name`, `root_path`,
    ///   `source_authority`, `source_closure`, `source_edges`,
    ///   `source_contents`, `corners`, and `selected_corner`.
    /// * Everything downstream reads the *sealed* snapshot: model cards are
    ///   materialized from the sealed bytes, never from the parsed projection,
    ///   so no field reaches the deck that sealing did not already carry.
    ///
    /// Retained bytes are named by this key rather than re-hashed into it.
    /// Sealing recomputes SHA-256 over every retained byte string and refuses
    /// the whole deck unless it equals the [`rspice_model_library::ModelSourcePin`] digest folded in
    /// here, so no deck the inspection can accept exists whose bytes are not
    /// the ones this key already names. Hashing them again would repeat the
    /// pass the guarded work performs, which is the cost this key exists to
    /// avoid; each retained path and byte length is folded in so a closure
    /// read again with other bytes still moves the key.
    ///
    /// Deliberately absent: `selected_library`, `filter_text`, and
    /// `filter_type` (browser presentation); and every authoring,
    /// qualification, correlation, provenance, and presentation field a library
    /// owns. Their absence is the point — expanding a library row in the
    /// browser used to expire the exact model-bin inspection.
    ///
    /// The definition names of a foundry's kit run to tens of thousands and a
    /// page asks every frame, so the key is worked out once per stamp.
    pub fn design_inspection_catalog_key(&self) -> u64 {
        let stamp = self.content_stamp();
        if let Some((named, key)) = LAST_KEY.get()
            && named == stamp
        {
            return key;
        }
        let key = self.inspection_key_of_content();
        LAST_KEY.set(Some((stamp, key)));
        key
    }

    fn inspection_key_of_content(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        "rspice.model-inspection-catalog/v1".hash(&mut hasher);
        for library in self.libraries_sorted() {
            library.name.hash(&mut hasher);
            library.root_path.hash(&mut hasher);
            library.source_authority.hash(&mut hasher);
            library.source_closure.hash(&mut hasher);
            library.source_edges.hash(&mut hasher);
            for content in &library.source_contents {
                content.path.hash(&mut hasher);
                content.bytes.len().hash(&mut hasher);
            }
            hash_corner_set(&library.corners, &mut hasher);
            library.declared_sections.hash(&mut hasher);
            hash_definition_namespace(library, &mut hasher);
        }
        hasher.finish()
    }
}

/// Fold a library's process corners into the design-inspection key.
///
/// [`ProcessCorner`] carries `f64` fields and so cannot derive [`Hash`], and
/// hand-listing its fields here would quietly stop covering the next one
/// somebody adds. A library declares a handful of corners rather than a corpus,
/// so routing only the corners through canonical JSON stays affordable while
/// serde's derive keeps the coverage total. The map is re-keyed into a
/// [`BTreeMap`] first: `HashMap` iteration order belongs to the instance rather
/// than to the content, and a key that moved with it would never hit.
fn hash_corner_set(corners: &HashMap<String, ProcessCorner>, hasher: &mut DefaultHasher) {
    let ordered = corners
        .iter()
        .map(|(key, corner)| (key.as_str(), corner))
        .collect::<BTreeMap<_, _>>();
    match serde_json::to_vec(&ordered) {
        Ok(bytes) => bytes.hash(hasher),
        Err(error) => error.to_string().hash(hasher),
    }
}

/// Fold the definition names the lookup order finds.
///
/// Only names and a subcircuit's section participate: that is precisely what
/// [`ModelLibraryManager::model_lookup`] reads, and the executable
/// cards themselves are materialized from the sealed source rather than from
/// these parsed values. Both maps iterate in instance order, so each entry is
/// hashed on its own and the entries are combined commutatively — the same fold
/// the symbol registry's key uses.
fn hash_definition_namespace(library: &ModelLibrary, hasher: &mut DefaultHasher) {
    let mut folded_xor = 0_u64;
    let mut folded_sum = 0_u64;
    for (key, model) in &library.models {
        let mut entry = DefaultHasher::new();
        key.hash(&mut entry);
        model.name.hash(&mut entry);
        let entry = entry.finish();
        folded_xor ^= entry;
        folded_sum = folded_sum.wrapping_add(entry.rotate_left(17));
    }
    for (key, subcircuit) in &library.subcircuits {
        let mut entry = DefaultHasher::new();
        key.hash(&mut entry);
        subcircuit.name.hash(&mut entry);
        subcircuit.section.hash(&mut entry);
        // Offset so a subcircuit can never fold to the same value as a model of
        // the same name in the same library.
        let entry = entry.finish().rotate_left(31) ^ 0x5375_6263_6B74_0001;
        folded_xor ^= entry;
        folded_sum = folded_sum.wrapping_add(entry.rotate_left(17));
    }
    library.models.len().hash(hasher);
    library.subcircuits.len().hash(hasher);
    folded_xor.hash(hasher);
    folded_sum.hash(hasher);
}
