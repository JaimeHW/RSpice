//! Incidence shared by independent and behavioral current stamping.

use crate::NodeId;

/// Shared rows receive dense scratch slots. A single source family with
/// one source per row needs no correction storage. The node arrays are public,
/// so a cached proof must match their current contents before reuse.
#[derive(Debug, Default)]
#[doc(hidden)]
pub struct CurrentRows {
    pub positive: Vec<NodeId>,
    pub negative: Vec<NodeId>,
    pub slots: Vec<[usize; 2]>,
    pub shared: Vec<usize>,
}

impl CurrentRows {
    pub fn new(positive: &[NodeId], negative: &[NodeId]) -> Self {
        Self::from_nodes(positive.to_vec(), negative.to_vec(), false)
    }

    /// When a second source family follows, any terminal can be shared.
    pub(crate) fn from_nodes(
        positive: Vec<NodeId>,
        negative: Vec<NodeId>,
        include_singletons: bool,
    ) -> Self {
        let mut first = std::collections::HashMap::new();
        let mut shared = Vec::new();
        let mut slots = Vec::new();
        for (i, (&p, &n)) in positive.iter().zip(&negative).enumerate() {
            if p == n {
                continue;
            }
            for (side, node) in [p, n].into_iter().enumerate() {
                if node == 0 {
                    continue;
                }
                let (source, terminal) = *first.entry(node).or_insert((i, side));
                if source == i && !include_singletons {
                    continue;
                }
                if slots.is_empty() {
                    slots.resize(positive.len(), [usize::MAX; 2]);
                }
                if slots[source][terminal] == usize::MAX {
                    slots[source][terminal] = shared.len();
                    shared.push(node - 1);
                }
                slots[i][side] = slots[source][terminal];
            }
        }
        Self {
            positive,
            negative,
            slots,
            shared,
        }
    }
}
