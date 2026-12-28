//! The numbers a drawing's unnamed nets are called by.
//!
//! A net nobody named is called `net` and a number. Outputs, limits and kept
//! results name it that way, so a number counted afresh from where the nets
//! stand would lead them to another net as soon as a part is added. The
//! number a net was first given is therefore kept with the pins and wires on
//! it, and no other net is ever given it.

use serde::{Deserialize, Serialize};

/// Every number the drawing has given to a net it still has.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomaticNets {
    /// In the order the numbers were given.
    nets: Vec<NumberedNet>,
    /// The highest number ever given, to a net that is still there or not.
    given: usize,
}

/// One number, with what stands on the net it was given to.
///
/// Where two numbered nets were joined, both numbers lead to the one net, and
/// each keeps its own pins and wires: cut apart again, each net is called
/// what it was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NumberedNet {
    pub number: usize,
    /// Each pin by its part's id and its own name.
    pub pins: Vec<(u64, String)>,
    pub wires: Vec<u64>,
}

impl AutomaticNets {
    pub fn new(nets: Vec<NumberedNet>, given: usize) -> Self {
        let highest = nets.iter().map(|net| net.number).max().unwrap_or(0);
        Self {
            nets,
            given: given.max(highest),
        }
    }

    pub fn nets(&self) -> &[NumberedNet] {
        &self.nets
    }

    pub const fn given(&self) -> usize {
        self.given
    }

    pub const fn is_empty(&self) -> bool {
        self.given == 0
    }

    /// Take the numbers `other` holds, those of another state of the drawing.
    /// What either has given is not given again: something may name it.
    pub fn change_to(&mut self, other: &Self) {
        self.nets.clone_from(&other.nets);
        self.given = self.given.max(other.given);
    }
}
