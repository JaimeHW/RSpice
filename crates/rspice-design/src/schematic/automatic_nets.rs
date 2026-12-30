//! The numbers a drawing's unnamed nets are called by.
//!
//! A net nobody named is called `net` and a number. Outputs, limits and kept
//! results name it that way, so a number counted afresh from where the nets
//! stand would lead them to another net as soon as a part is added. The
//! number a net was first given is therefore kept with the pins and wires on
//! it, and no other net is ever given it.

use std::collections::BTreeMap;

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

    /// What leads from these numbers to `after`.
    pub fn changes_to(&self, after: &Self) -> Vec<NetChange> {
        if self.nets == after.nets {
            return Vec::new();
        }
        let mut held: BTreeMap<usize, &NumberedNet> =
            self.nets.iter().map(|net| (net.number, net)).collect();
        let mut changes: Vec<NetChange> = Vec::new();
        for net in &after.nets {
            let before = held.remove(&net.number);
            if before != Some(net) {
                changes.push(NetChange {
                    number: net.number,
                    before: before.cloned(),
                    after: Some(net.clone()),
                });
            }
        }
        changes.extend(held.into_values().map(|net| NetChange {
            number: net.number,
            before: Some(net.clone()),
            after: None,
        }));
        changes
    }

    /// Take over what somebody else did to the numbers. What they did not
    /// touch stays: a net can have got a wire from each of two people.
    pub fn take_over(&mut self, changes: &[NetChange], given: usize) {
        self.given = self.given.max(given);
        for change in changes {
            self.given = self.given.max(change.number);
            let at = self.nets.iter().position(|net| net.number == change.number);
            match (at, &change.after) {
                (None, None) => {}
                (None, Some(after)) => {
                    let at = self.nets.partition_point(|net| net.number < change.number);
                    self.nets.insert(at, after.clone());
                }
                (Some(at), after) => {
                    let net = &mut self.nets[at];
                    if change.before.as_ref() == Some(&*net) {
                        match after {
                            Some(after) => net.clone_from(after),
                            None => {
                                self.nets.remove(at);
                            }
                        }
                        continue;
                    }
                    let none = NumberedNet {
                        number: change.number,
                        pins: Vec::new(),
                        wires: Vec::new(),
                    };
                    let before = change.before.as_ref().unwrap_or(&none);
                    let after = after.as_ref().unwrap_or(&none);
                    take_over_list(&mut net.pins, &before.pins, &after.pins);
                    take_over_list(&mut net.wires, &before.wires, &after.wires);
                    if net.pins.is_empty() && net.wires.is_empty() {
                        self.nets.remove(at);
                    }
                }
            }
        }
    }
}

fn take_over_list<T: Clone + PartialEq>(held: &mut Vec<T>, before: &[T], after: &[T]) {
    held.retain(|item| !before.contains(item) || after.contains(item));
    for item in after {
        if !before.contains(item) && !held.contains(item) {
            held.push(item.clone());
        }
    }
}

/// What a step did to one number: the net it was given to before and after;
/// `None` where nothing had it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetChange {
    pub number: usize,
    pub before: Option<NumberedNet>,
    pub after: Option<NumberedNet>,
}

impl NetChange {
    /// Make `changes` and the `later` ones one list.
    pub(super) fn then(changes: &mut Vec<Self>, later: &[Self]) {
        for change in later {
            match changes.iter_mut().find(|held| held.number == change.number) {
                Some(earlier) => earlier.after.clone_from(&change.after),
                None => changes.push(change.clone()),
            }
        }
        changes.retain(|change| change.before != change.after);
    }

    /// The numbers that `changes` give to a net while another net has them in
    /// `held`, each with one that is free.
    pub(super) fn clashes(changes: &[Self], held: &AutomaticNets) -> Vec<(usize, usize)> {
        let highest = changes.iter().map(|change| change.number).max();
        let mut free = held.given.max(highest.unwrap_or(0));
        let new = changes.iter().filter(|change| change.before.is_none());
        new.filter_map(|change| {
            let after = change.after.as_ref()?;
            let other = held.nets.iter().find(|net| net.number == change.number)?;
            (!other.meets(after)).then(|| {
                free += 1;
                (change.number, free)
            })
        })
        .collect()
    }

    /// The numbers that `asked` gave to nets that have another one in `held`.
    pub(super) fn renumbered(asked: &[Self], held: &AutomaticNets) -> Vec<(usize, usize)> {
        let new = asked.iter().filter(|change| change.before.is_none());
        new.filter_map(|change| {
            let after = change.after.as_ref()?;
            let as_asked = |net: &&NumberedNet| net.number == change.number;
            if (held.nets.iter())
                .find(as_asked)
                .is_some_and(|net| net.meets(after))
            {
                return None;
            }
            let other = held.nets.iter().find(|net| net.meets(after))?;
            Some((change.number, other.number))
        })
        .collect()
    }

    /// Returns whether one of the changes is about the net.
    pub(super) fn renumber(changes: &mut [Self], from: usize, to: usize) -> bool {
        let mut found = false;
        for change in changes.iter_mut().filter(|change| change.number == from) {
            found = true;
            change.number = to;
            for net in change.before.iter_mut().chain(&mut change.after) {
                net.number = to;
            }
        }
        found
    }
}

impl NumberedNet {
    /// Whether something stands on both.
    fn meets(&self, other: &Self) -> bool {
        self.pins.iter().any(|pin| other.pins.contains(pin))
            || self.wires.iter().any(|wire| other.wires.contains(wire))
    }
}
