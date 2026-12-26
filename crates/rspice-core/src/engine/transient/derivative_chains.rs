//! Which `ddt`s take a third time derivative.
//!
//! A `ddt` of a runtime Verilog-A instance differentiates another one's rate
//! where its own module's expressions hold it, and where a net brings it, from
//! this instance or another. The rates join the `ddt`s to chains, and
//! [`classify`] identifies nested rates and the first third derivative of
//! each instance before the first step.
//!
//! Only what the circuit proves counts. A net holds a rate where a branch that
//! defines its voltage makes it one: a potential contribution, an E source, a
//! B source that sets a voltage. An independent voltage source brings it the
//! net at its other end. Two nets hold none, whatever is at them:
//!
//! - one that only currents set. What a rate leaves there as a current depends
//!   on the values of the elements around it.
//! - one whose own branch reads it. `V(out) <+ V(in) - tau*ddt(V(out))` is a
//!   lag, and `out` moves no faster than `in`.

use crate::circuit::CircuitData;

/// A branch that sets a voltage.
struct VoltageBranch {
    /// The nets at its ends.
    ends: [usize; 2],
    /// What the voltage is formed from.
    from: Vec<usize>,
}

/// The nets of a circuit and, after them, its `ddt`s, each with what it is
/// formed from.
struct RateGraph {
    nets: usize,
    from: Vec<Vec<usize>>,
}

#[derive(Default)]
pub(super) struct DerivativeChains {
    pub(super) nested: bool,
    /// The first third-derivative slot per instance, in circuit order.
    pub(super) third: Vec<Option<usize>>,
}

pub(super) fn classify(circuit: &CircuitData) -> DerivativeChains {
    // A pure SPICE deck needs no graph or per-net storage here.
    let mut devices = circuit.veriloga_analog_devices().peekable();
    if devices.peek().is_none() {
        return DerivativeChains::default();
    }
    let nets = circuit.num_nodes() + 1;
    let mut graph = RateGraph {
        nets,
        from: vec![Vec::new(); nets],
    };
    let mut inside = vec![false; nets];
    let mut branches = Vec::new();
    let mut slots = Vec::new();
    for device in devices {
        let first = graph.from.len();
        let own: Vec<usize> = device.ddt_operands().map(|(slot, ..)| slot).collect();
        let formed = |nodes: Vec<usize>, rates: &[u32]| {
            let rates = (rates.iter())
                .filter_map(|&rate| own.iter().position(|&slot| slot == rate as usize));
            nodes
                .into_iter()
                .chain(rates.map(|at| first + at))
                .collect()
        };
        (graph.from).extend(device.ddt_operands().map(|(_, n, r)| formed(n, r)));
        branches.extend(
            device
                .voltage_branches()
                .map(|(ends, nodes, rates)| VoltageBranch {
                    ends,
                    from: formed(nodes, &rates),
                }),
        );
        for (_, node) in device.internal_nodes() {
            inside[node] = true;
        }
        slots.push(own);
    }
    if slots.iter().all(Vec::is_empty) {
        return DerivativeChains::default();
    }
    graph.add_sources(circuit, &mut branches);
    graph.define_nets(&branches, &inside);
    graph.cut_loops();
    let depth = graph.depths();
    let mut at = nets..;
    let mut nested = false;
    let third = slots
        .into_iter()
        .map(|slots| {
            let mut first = None;
            // Visit every slot so the next device starts at its own offset.
            for (slot, index) in slots.into_iter().zip(at.by_ref()) {
                nested |= depth[index] >= 2;
                if depth[index] >= 3 && first.is_none() {
                    first = Some(slot);
                }
            }
            first
        })
        .collect();
    DerivativeChains { nested, third }
}

impl RateGraph {
    /// Add the branches of the circuit's own sources, and the `ddt`s of its B
    /// sources, which the parser has made of an inductor at a net of their own.
    fn add_sources(&mut self, circuit: &CircuitData, branches: &mut Vec<VoltageBranch>) {
        let nets = self.nets;
        let read = |unknown: usize| (unknown + 1 < nets).then_some(unknown + 1);
        let sources = &circuit.voltage_sources;
        for (&pos, &neg) in sources.node_pos.iter().zip(&sources.node_neg) {
            branches.push(VoltageBranch {
                ends: [pos, neg],
                from: Vec::new(),
            });
        }
        let gains = &circuit.vcvs;
        for index in 0..gains.len() {
            branches.push(VoltageBranch {
                ends: [gains.node_pos[index], gains.node_neg[index]],
                from: vec![gains.ctrl_pos[index], gains.ctrl_neg[index]],
            });
        }
        for source in &circuit.behavioral_sources.voltage_sources {
            branches.push(VoltageBranch {
                ends: [source.node_pos, source.node_neg],
                from: source.bound_solution_indices().filter_map(read).collect(),
            });
        }
        let inductors = &circuit.inductors;
        for (index, name) in inductors.names.iter().enumerate() {
            let operand = crate::netlist::ddt_operand_source(name).and_then(|name| {
                (circuit.behavioral_sources.current_sources.iter())
                    .find(|source| source.name == name)
            });
            if let Some(operand) = operand {
                branches.push(VoltageBranch {
                    ends: [inductors.node_pos[index], inductors.node_neg[index]],
                    from: vec![self.from.len()],
                });
                let from = operand.bound_solution_indices().filter_map(read);
                self.from.push(from.collect());
            }
        }
    }

    /// Find for each net the branch that defines it. From ground on, each
    /// branch defines the net it leads to. In a group of nets that no branch
    /// ties to ground, the voltages inside a module are those above its
    /// terminals.
    fn define_nets(&mut self, branches: &[VoltageBranch], inside: &[bool]) {
        let mut at_net = vec![Vec::new(); self.nets];
        for branch in branches {
            for end in branch.ends {
                at_net[end].push(branch);
            }
        }
        let (inner, outer): (Vec<usize>, Vec<usize>) = (0..self.nets).partition(|&n| inside[n]);
        let mut reached = vec![false; self.nets];
        for root in outer.into_iter().chain(inner) {
            let mut pending = vec![root];
            while let Some(net) = pending.pop() {
                reached[net] = true;
                for branch in &at_net[net] {
                    let other = branch.ends[usize::from(branch.ends[0] == net)];
                    if !std::mem::replace(&mut reached[other], true) {
                        self.from[other] = branch.from.iter().copied().chain([net]).collect();
                        pending.push(other);
                    }
                }
            }
        }
    }

    /// Take from each net in a loop what it is formed from.
    fn cut_loops(&mut self) {
        // What cannot be put in order from either side is in a loop, or
        // between two.
        let onto = self.onto();
        let after = held_back(&self.from, &onto);
        let before = held_back(&onto, &self.from);
        for net in 0..self.nets {
            if after[net] && before[net] {
                self.from[net].clear();
            }
        }
    }

    /// What is formed from each.
    fn onto(&self) -> Vec<Vec<usize>> {
        let mut onto = vec![Vec::new(); self.from.len()];
        for (at, from) in self.from.iter().enumerate() {
            for &source in from {
                onto[source].push(at);
            }
        }
        onto
    }

    /// The most `ddt`s in a row that end at each.
    fn depths(&self) -> Vec<usize> {
        let mut depth = vec![0; self.from.len()];
        for at in in_order(&self.from, &self.onto()) {
            let below = self.from[at].iter().map(|&from| depth[from]).max();
            depth[at] = below.unwrap_or(0) + usize::from(at >= self.nets);
        }
        depth
    }
}

/// Each after all it is formed from; a loop holds back what is in it and what
/// follows it.
fn in_order(from: &[Vec<usize>], onto: &[Vec<usize>]) -> Vec<usize> {
    let mut open: Vec<usize> = from.iter().map(Vec::len).collect();
    let mut order: Vec<usize> = (0..from.len()).filter(|&at| open[at] == 0).collect();
    let mut next = 0;
    while let Some(&at) = order.get(next) {
        next += 1;
        for &follower in &onto[at] {
            open[follower] -= 1;
            if open[follower] == 0 {
                order.push(follower);
            }
        }
    }
    order
}

/// Which ones [`in_order`] leaves out.
fn held_back(from: &[Vec<usize>], onto: &[Vec<usize>]) -> Vec<bool> {
    let mut held = vec![true; from.len()];
    for at in in_order(from, onto) {
        held[at] = false;
    }
    held
}
