//! Which nets a written name joins, and which name a net carries.
//!
//! An interface pin, a supply, a bus bit, a net label and a ground symbol all
//! write a name onto a net, and a name written on two nets makes them one.
//! Nothing is named while names still arrive: the joins are recorded, and once
//! every name is in, each net takes the first of its names by right. So the
//! order the names were drawn in decides neither what is connected nor whose
//! name stands, except between two local labels, where the older one does.

use super::net_name_key;
use crate::fast_hash::FastMap;
use crate::schematic::ground_names::is_ground_reference;

/// A name's right to the net it stands on, the strongest first.
///
/// Ground is node 0 whatever else is written there. A pin is the cell's
/// contract, so its name has to be a node of the cell. A global is one node in
/// every cell that names it. A bus bit and a local label are known only inside
/// the drawing, where every name of a net leads to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Right {
    Ground,
    Pin,
    Global,
    Bit,
    Label,
}

/// What wrote a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Writer {
    GroundSymbol,
    Pin,
    /// A declared bus, which carries the bit whether or not anything takes it.
    Bus,
    Tap,
    Label,
    /// A supply or a label whose name the design's hierarchy calls global.
    Global,
}

/// One name, and the net every place it is written on belongs to.
#[derive(Debug, Clone)]
pub(super) struct WrittenName {
    pub(super) net: usize,
    pub(super) key: String,
    /// The name as the netlist writes it.
    pub(super) spelling: String,
    pub(super) right: Right,
    /// Which of two names of equal right stands: the lower. A label's id,
    /// where a label wrote it.
    pub(super) order: u64,
    /// The interface pin that wrote it, by its place in the drawing.
    pub(super) pin: Option<usize>,
    pub(super) by_tap: bool,
}

/// The names written so far, and the nets they have joined.
#[derive(Debug, Default)]
pub(super) struct NetNames {
    /// By net id: a net joined to this one, towards the lowest id of them all.
    joined: Vec<usize>,
    names: Vec<WrittenName>,
    by_key: FastMap<String, usize>,
    /// The spelling a declared bit has in the drawing, folded, to the one it
    /// has in the netlist.
    bits: FastMap<String, String>,
}

impl NetNames {
    /// Make room for every net up to and including `last`.
    pub(super) fn add_nets(&mut self, last: usize) {
        self.joined.extend(self.joined.len()..=last);
    }

    /// Know a declared bus bit by the spelling the drawing gives it.
    pub(super) fn declare_bit(&mut self, authored: &str, netlist: &str) {
        self.bits
            .entry(net_name_key(authored))
            .or_insert_with(|| netlist.to_owned());
    }

    /// Write `name` onto `net`, joining it to every net that carries the name
    /// already. `order` decides between names of equal right.
    pub(super) fn write(&mut self, net: usize, name: &str, writer: Writer, order: u64) {
        let bit = self.bits.get(&net_name_key(name));
        let (key, right) = if is_ground_reference(name) {
            ("0".to_owned(), Right::Ground)
        } else {
            let right = match writer {
                Writer::Pin => Right::Pin,
                Writer::Global => Right::Global,
                Writer::Bus | Writer::Tap => Right::Bit,
                _ if bit.is_some() => Right::Bit,
                Writer::GroundSymbol | Writer::Label => Right::Label,
            };
            (net_name_key(bit.map_or(name, String::as_str)), right)
        };
        // A pin is written as the cell's port list spells it, and any other
        // mention of a bit as the netlist spells the bit.
        let spelling = match right {
            Right::Ground => "0",
            Right::Pin => name,
            _ => bit.map_or(name, String::as_str),
        }
        .to_owned();
        let index = match self.by_key.get(&key) {
            Some(&index) => {
                let other = self.names[index].net;
                self.join(other, net);
                let known = &mut self.names[index];
                if (right, order) < (known.right, known.order) {
                    known.right = right;
                    known.order = order;
                    known.spelling = spelling;
                }
                index
            }
            None => {
                self.by_key.insert(key.clone(), self.names.len());
                self.names.push(WrittenName {
                    net,
                    key,
                    spelling,
                    right,
                    order,
                    pin: None,
                    by_tap: false,
                });
                self.names.len() - 1
            }
        };
        let known = &mut self.names[index];
        if writer == Writer::Pin {
            known.pin = known.pin.or(usize::try_from(order).ok());
        }
        known.by_tap |= writer == Writer::Tap;
    }

    /// Point every name at the net the joins left it on.
    pub(super) fn settle(&mut self) {
        for index in 0..self.names.len() {
            self.names[index].net = self.net(self.names[index].net);
        }
    }

    /// The net `net` is part of once every join so far is made.
    pub(super) fn net(&mut self, mut net: usize) -> usize {
        while self.joined[net] != net {
            self.joined[net] = self.joined[self.joined[net]];
            net = self.joined[net];
        }
        net
    }

    /// The net `name` is written on, when it is written on any.
    pub(super) fn net_of(&self, name: &str) -> Option<usize> {
        self.by_key
            .get(&net_name_key(name))
            .map(|&index| self.names[index].net)
    }

    /// Every name, those of one net together and in the order of their right.
    pub(super) fn into_nets(mut self) -> (Vec<WrittenName>, FastMap<String, String>) {
        self.names
            .sort_by_key(|name| (name.net, name.right, name.order));
        (self.names, self.bits)
    }

    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.net(a), self.net(b));
        self.joined[a.max(b)] = a.min(b);
    }
}
