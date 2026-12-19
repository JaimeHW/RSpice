//! The shared current finding, kept on its finding when a source editor
//! revalidates.
//!
//! A store record keeps its identity across a re-check, because the identity
//! is structural, and the store re-anchors the rare one that is re-minted as
//! it republishes. The netlist and code editors are different on both
//! counts: they mint an identity from the buffer revision and the byte range,
//! so every revalidation re-mints every finding, and they replace their
//! collections without the store seeing it happen. So the store remembers
//! what the current finding is about while it still resolves, and when it
//! stops resolving, stands on the finding that is about the same thing.

use std::sync::Arc;

use super::FindingKey;
use crate::state::code_diagnostics::SourceDiagnosticCollection;
use crate::state::netlist_diagnostics::NetlistDiagnosticCollection;
use crate::workbench::app_state::model::Model;

/// The source editors' findings, as the store reads them where the editors
/// keep them: each open netlist document's, and each Verilog-A module's.
///
/// Taken from the source feature's state by whoever holds it, since the model
/// does not reach up into a feature for them.
pub struct SourceCollections<'a> {
    /// Each open netlist document's findings: the file in front first, then
    /// each deck behind it, by the deck's place among the open decks.
    pub netlist: Vec<NetlistCollection<'a>>,
    /// What stands for each Verilog-A module: its compile's findings, or
    /// the check's made while its text is written.
    pub veriloga: &'a [VerilogACollection],
}

/// The findings of one open netlist document.
#[derive(Debug, Clone, Copy)]
pub struct NetlistCollection<'a> {
    pub findings: &'a Arc<NetlistDiagnosticCollection>,
    /// The revision of the document's text, which moves on every edit.
    pub revision: u64,
    /// The revision the document's text was last validated at, if it was.
    pub validated: Option<u64>,
    /// Whether what the document reads still reads as it did then: a deck
    /// behind the tab in front is not checked again until it returns, so an
    /// include another deck edited since stales its findings.
    pub current: bool,
}

/// The findings that stand for one Verilog-A module.
#[derive(Debug, Clone)]
pub struct VerilogACollection {
    /// The source that holds the module.
    pub bundle: crate::state::ProjectSourceId,
    pub findings: Arc<SourceDiagnosticCollection>,
    /// Whether they are of the text the source holds now.
    pub current: bool,
}

/// One source editor's collection of findings: the netlist editor's, or one
/// Verilog-A module's by its place in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SourceSegment {
    Netlist(usize),
    VerilogA(usize),
}

impl SourceSegment {
    fn all(sources: &SourceCollections<'_>) -> impl Iterator<Item = Self> {
        (0..sources.netlist.len())
            .map(Self::Netlist)
            .chain((0..sources.veriloga.len()).map(Self::VerilogA))
    }
}

/// Where the current finding was last seen among the source editors'
/// findings, and what it is about.
///
/// The position makes "is it still there" one lookup a frame rather than a
/// walk of a collection that can hold a million findings; the key is what
/// finds it again once it is not.
#[derive(Debug, Clone)]
pub(super) struct SourceAnchor {
    segment: SourceSegment,
    index: usize,
    key: FindingKey,
}

/// Enough about the source collections to tell that one has changed: which
/// allocation each is, and each netlist document's revision, which moves on
/// every edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SourceFingerprint {
    /// Each netlist collection's allocation and revision, then each
    /// module's allocation, folded.
    collections: u64,
}

/// One source editor's findings, as the reconciliation reads them.
enum Records<'a> {
    Netlist(&'a NetlistDiagnosticCollection),
    Code(&'a SourceDiagnosticCollection),
}

impl Records<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Netlist(collection) => collection.len(),
            Self::Code(collection) => collection.len(),
        }
    }

    fn id(&self, index: usize) -> Option<uuid::Uuid> {
        match self {
            Self::Netlist(collection) => collection
                .get(index)
                .map(|diagnostic| diagnostic.canonical.diagnostic_id),
            Self::Code(collection) => collection
                .as_slice()
                .get(index)
                .map(|diagnostic| diagnostic.canonical.diagnostic_id),
        }
    }

    /// What the finding at `index` is about: who reported it, the rule, the
    /// document, and what it says. A source finding names no object, and its
    /// position is exactly what an edit moves, so its wording is the nearest
    /// thing it has to one.
    fn key(&self, index: usize) -> Option<FindingKey> {
        match self {
            Self::Netlist(collection) => collection.get(index).map(|diagnostic| {
                FindingKey::new(
                    Arc::clone(&diagnostic.canonical.source),
                    Arc::clone(&diagnostic.canonical.code),
                    Arc::clone(&diagnostic.canonical.document_id),
                    diagnostic.message.as_str(),
                )
            }),
            Self::Code(collection) => collection.as_slice().get(index).map(|diagnostic| {
                FindingKey::new(
                    Arc::clone(&diagnostic.canonical.source),
                    Arc::clone(&diagnostic.canonical.code),
                    Arc::clone(&diagnostic.canonical.document_id),
                    Arc::clone(&diagnostic.message),
                )
            }),
        }
    }

    /// Whether the finding at `index` is about what `key` names, without
    /// building a key to compare.
    fn matches(&self, index: usize, key: &FindingKey) -> bool {
        match self {
            Self::Netlist(collection) => collection.get(index).is_some_and(|diagnostic| {
                diagnostic.canonical.source == key.producer
                    && diagnostic.canonical.code == key.code
                    && diagnostic.canonical.document_id == key.document
                    && *diagnostic.message == *key.object
            }),
            Self::Code(collection) => collection.as_slice().get(index).is_some_and(|diagnostic| {
                diagnostic.canonical.source == key.producer
                    && diagnostic.canonical.code == key.code
                    && diagnostic.canonical.document_id == key.document
                    && diagnostic.message == key.object
            }),
        }
    }
}

fn records<'a>(sources: &SourceCollections<'a>, segment: SourceSegment) -> Option<Records<'a>> {
    match segment {
        SourceSegment::Netlist(index) => sources
            .netlist
            .get(index)
            .map(|document| Records::Netlist(document.findings.as_ref())),
        SourceSegment::VerilogA(index) => sources
            .veriloga
            .get(index)
            .map(|module| Records::Code(module.findings.as_ref())),
    }
}

fn fingerprint(sources: &SourceCollections<'_>) -> SourceFingerprint {
    // Folded the way FNV folds bytes: the identity of the allocations, not
    // their contents, so a frame pays one multiply a collection.
    let fold = |hash: u64, address: usize| (hash ^ address as u64).wrapping_mul(0x0100_0000_01b3);
    let netlist = sources
        .netlist
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |hash, document| {
            fold(
                fold(hash, Arc::as_ptr(document.findings) as usize),
                document.revision as usize,
            )
        });
    let collections = sources.veriloga.iter().fold(netlist, |hash, module| {
        fold(hash, Arc::as_ptr(&module.findings) as usize)
    });
    SourceFingerprint { collections }
}

impl Model {
    /// Keep the shared current finding on its finding after a source editor
    /// revalidated.
    ///
    /// Asked once a frame. While the current finding still resolves this is
    /// one lookup; once it does not, the source collections are searched for
    /// it, then for the finding about the same thing, and a search that finds
    /// neither is not repeated until a collection changes.
    pub fn reconcile_current_finding(&mut self, sources: &SourceCollections<'_>) {
        let Some(current) = self.diagnostics.current else {
            return;
        };
        // A store record is re-anchored by the store as it republishes.
        if self.diagnostics.owners.contains_key(&current) {
            return;
        }
        if let Some(anchor) = self.diagnostics.source_anchor.as_ref()
            && records(sources, anchor.segment).and_then(|records| records.id(anchor.index))
                == Some(current)
        {
            return;
        }
        let fingerprint = fingerprint(sources);
        if self.diagnostics.unresolved == Some((current, fingerprint)) {
            return;
        }

        let found = find(sources, |records, index| records.id(index) == Some(current));
        if let Some((segment, index)) = found {
            self.diagnostics.source_anchor = records(sources, segment)
                .and_then(|records| records.key(index))
                .map(|key| SourceAnchor {
                    segment,
                    index,
                    key,
                });
            self.diagnostics.unresolved = None;
            return;
        }

        let reanchored = self.diagnostics.source_anchor.as_ref().and_then(|anchor| {
            find(sources, |records, index| {
                records.matches(index, &anchor.key)
            })
            .and_then(|(segment, index)| {
                let id = records(sources, segment)?.id(index)?;
                Some((segment, index, id, anchor.key.clone()))
            })
        });
        match reanchored {
            Some((segment, index, id, key)) => {
                self.diagnostics.current = Some(id);
                self.diagnostics.source_anchor = Some(SourceAnchor {
                    segment,
                    index,
                    key,
                });
                self.diagnostics.unresolved = None;
            }
            None => self.diagnostics.unresolved = Some((current, fingerprint)),
        }
    }
}

/// The first source finding `wanted` accepts, by collection and position.
fn find(
    sources: &SourceCollections<'_>,
    wanted: impl Fn(&Records<'_>, usize) -> bool,
) -> Option<(SourceSegment, usize)> {
    SourceSegment::all(sources).find_map(|segment| {
        let records = records(sources, segment)?;
        (0..records.len())
            .find(|&index| wanted(&records, index))
            .map(|index| (segment, index))
    })
}
