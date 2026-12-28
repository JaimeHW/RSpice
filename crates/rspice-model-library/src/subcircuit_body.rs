//! What a subcircuit's body says of it: the subcircuits it calls, and, when
//! it is one MOSFET, which of its pins are the drain, the gate, the source
//! and the bulk.
//!
//! A vendor writes a power MOSFET as a subcircuit around one MOSFET: the
//! package's resistances and inductances in series with the three leads, a
//! body diode, and helper subcircuits for the capacitances. Its pins are
//! often numbered (`FDMS86101 2 1 3`) with nothing saying which is which,
//! so the roles are read from where the MOSFET's own drain, gate and source
//! reach the pins through those series parts. A process kit writes each
//! transistor as a subcircuit around one MOSFET too, its bulk on a pin of
//! its own: an ordinary four-terminal MOSFET.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use rspice_design_model::port::PinRole;
use serde::{Deserialize, Serialize};

/// A subcircuit whose body is one MOSFET with its drain, gate and source on
/// three of the subcircuit's pins: a power MOSFET a vendor writes as a
/// subcircuit, or, where its bulk has a pin of its own, a kit's
/// four-terminal transistor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubcircuitMosfet {
    /// Each pin's role, in the subcircuit's own order: the drain, the gate
    /// and the source once each, the bulk where it has a pin of its own, any
    /// other pin bidirectional.
    pub roles: Vec<PinRole>,
    /// Whether the MOSFET is a P-channel one, as its card says.
    pub p_channel: bool,
}

impl SubcircuitMosfet {
    /// Whether it is a power MOSFET, its bulk tied inside: no pin is its
    /// bulk.
    #[must_use]
    pub fn is_power(&self) -> bool {
        !self.roles.contains(&PinRole::Bulk)
    }
}

/// The cards of a subcircuit's body, each split into its words, without the
/// `.subckt` line, the `.ends` line and any comment after a card: one after
/// a `;`, or after a `$` standing alone, as ngspice reads `$`; a `$` that
/// begins a word is a PSpice global node's name, `$G_DPWR`. The cards of a
/// subcircuit defined inside the body come with it only where `inner`.
fn cards(content: &str, inner: bool) -> Vec<Vec<&str>> {
    let mut lines = content.lines();
    // The first line is the `.subckt` line the parser keeps with the body.
    lines.next();
    let mut depth = 0_usize;
    lines
        .map(|line| {
            let line = line.split(';').next().unwrap_or_default();
            let comment = line.match_indices(" $").find(|(at, _)| {
                line[at + 2..]
                    .chars()
                    .next()
                    .is_none_or(char::is_whitespace)
            });
            let line = match comment {
                Some((at, _)) => &line[..at],
                None => line,
            };
            line.split_whitespace().collect::<Vec<_>>()
        })
        .filter(|words| {
            let Some(first) = words.first() else {
                return false;
            };
            if first.eq_ignore_ascii_case(".ends") {
                depth = depth.saturating_sub(1);
                return false;
            }
            let own = depth == 0;
            if first.eq_ignore_ascii_case(".subckt") {
                depth += 1;
                return false;
            }
            own || inner
        })
        .collect()
}

/// The letter that says what a card places, lower case.
fn letter(words: &[&str]) -> Option<char> {
    words
        .first()
        .and_then(|word| word.chars().next())
        .map(|letter| letter.to_ascii_lowercase())
}

/// The subcircuits a body calls, by name, each once, in the order it first
/// calls them.
pub(crate) fn calls(content: &str) -> Vec<String> {
    let mut called: Vec<String> = Vec::new();
    for words in cards(content, true) {
        if letter(&words) != Some('x') {
            continue;
        }
        if let Some(name) = called_name(&words)
            && !called.iter().any(|known| known.eq_ignore_ascii_case(name))
        {
            called.push(name.to_owned());
        }
    }
    called
}

/// The subcircuit an `X` card calls: the last word before its parameters,
/// which start at `PARAMS:` or at the first word holding `=`.
fn called_name<'a>(words: &[&'a str]) -> Option<&'a str> {
    let mut end = words.len();
    for (at, word) in words.iter().enumerate().skip(1) {
        let lower = word.to_ascii_lowercase();
        if lower.starts_with("params:") {
            end = at;
            break;
        }
        if *word == "=" {
            // `w = 1u`: the parameter's name stands before it.
            end = at.saturating_sub(1);
            break;
        }
        if word.contains('=') {
            end = at;
            break;
        }
    }
    // An `X` card names at least one node before its subcircuit.
    (end >= 3).then(|| words[end - 1])
}

/// What a body's own `.model` cards are, by name in upper case: the type
/// word, and whether the card states a P channel by a flag.
fn own_cards(cards: &[Vec<&str>]) -> BTreeMap<String, bool> {
    let mut own = BTreeMap::new();
    for words in cards {
        if !words
            .first()
            .is_some_and(|first| first.eq_ignore_ascii_case(".model"))
        {
            continue;
        }
        let (Some(name), Some(kind)) = (words.get(1), words.get(2)) else {
            continue;
        };
        let kind = kind.split('(').next().unwrap_or_default();
        let flags = words[2..].join(" ").to_ascii_lowercase();
        if let Some(p) = mos_channel(kind, &flags) {
            own.insert(name.to_ascii_uppercase(), p);
        }
    }
    own
}

/// Whether a MOSFET card of type `kind` is a P-channel one; `None` when the
/// type is not a MOSFET's. A vertical power MOSFET's card states a P
/// channel by a flag, `pchan`, among `flags`.
pub(crate) fn mos_channel(kind: &str, flags: &str) -> Option<bool> {
    match kind.to_ascii_uppercase().as_str() {
        "NMOS" | "NVDMOS" | "VDMOSN" => Some(false),
        "PMOS" | "PVDMOS" | "VDMOSP" => Some(true),
        "VDMOS" => Some(
            flags
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|word| matches!(word, "pchan" | "pchannel" | "pmos")),
        ),
        _ => None,
    }
}

/// The MOSFET `content`, the body of a subcircuit with `ports`, is: one `M`
/// card and no other transistor, whose drain, gate and source each reach
/// one pin of their own through the resistors, inductors and zero-volt
/// sources in series with them. Where its bulk reaches a pin none of them
/// does, that pin is its bulk and it is an ordinary four-terminal MOSFET;
/// otherwise its bulk is tied inside and it is a power MOSFET. `outer` says
/// of a card the body does not define whether it is a P-channel MOSFET's.
pub(crate) fn lone_mosfet(
    content: &str,
    ports: &[String],
    outer: impl Fn(&str) -> Option<bool>,
) -> Option<SubcircuitMosfet> {
    if ports.len() < 3 {
        return None;
    }
    let cards = cards(content, false);
    let mut transistors = cards
        .iter()
        .filter(|words| matches!(letter(words), Some('m' | 'q' | 'j' | 'z')));
    let mosfet = transistors.next()?;
    if transistors.next().is_some() || letter(mosfet) != Some('m') || mosfet.len() < 5 {
        return None;
    }
    let own = own_cards(&cards);
    let channel = |name: &str| {
        own.get(&name.to_ascii_uppercase())
            .copied()
            .or_else(|| outer(name))
    };
    // Four nodes and the card, or a vertical MOSFET's three and the card.
    let p_channel = [5, 4]
        .into_iter()
        .filter_map(|at| mosfet.get(at))
        .find_map(|name| channel(name))
        .unwrap_or_else(|| {
            let card = mosfet
                .get(5)
                .filter(|word| !word.contains('='))
                .unwrap_or(&mosfet[4]);
            let lower = card.to_ascii_lowercase();
            ["pmos", "pfet", "pch"]
                .iter()
                .any(|word| lower.contains(word))
        });
    let series = series_graph(&cards);
    let port_of = |node: &str| nearest_port(&series, ports, node);
    let (drain, gate, source) = (
        port_of(mosfet[1])?,
        port_of(mosfet[2])?,
        port_of(mosfet[3])?,
    );
    if drain == gate || gate == source || drain == source {
        return None;
    }
    let mut roles = vec![PinRole::Bidirectional; ports.len()];
    roles[drain] = PinRole::Drain;
    roles[gate] = PinRole::Gate;
    roles[source] = PinRole::Source;
    // Four nodes: the fourth is the bulk, where a card, not a parameter,
    // follows it.
    let bulk = mosfet
        .get(5)
        .is_some_and(|word| !word.contains('='))
        .then(|| port_of(mosfet[4]))
        .flatten()
        .filter(|bulk| ![drain, gate, source].contains(bulk));
    if let Some(bulk) = bulk {
        roles[bulk] = PinRole::Bulk;
    }
    Some(SubcircuitMosfet { roles, p_channel })
}

/// The nodes each node of a body reaches through one resistor, inductor or
/// zero-volt source, by node name in upper case.
fn series_graph(cards: &[Vec<&str>]) -> BTreeMap<String, BTreeSet<String>> {
    let mut graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for words in cards {
        let joins = match letter(words) {
            Some('r' | 'l') => words.len() >= 3,
            Some('v') => words.len() >= 3 && zero_volts(&words[3..]),
            _ => false,
        };
        if !joins {
            continue;
        }
        let (from, to) = (words[1].to_ascii_uppercase(), words[2].to_ascii_uppercase());
        graph.entry(from.clone()).or_default().insert(to.clone());
        graph.entry(to).or_default().insert(from);
    }
    graph
}

/// Whether a voltage source's value words set it to zero volts: a current
/// sense in series with a lead.
fn zero_volts(value: &[&str]) -> bool {
    let words = value
        .iter()
        .filter(|word| !word.eq_ignore_ascii_case("dc"))
        .collect::<Vec<_>>();
    match words.as_slice() {
        [] => true,
        [only] => {
            let number = only.trim_end_matches(['v', 'V']);
            number.parse::<f64>().is_ok_and(|value| value == 0.0)
        }
        _ => false,
    }
}

/// The one pin `node` reaches first through `series`, by its place among
/// `ports`: `None` when it reaches none, or two at the same remove.
fn nearest_port(
    series: &BTreeMap<String, BTreeSet<String>>,
    ports: &[String],
    node: &str,
) -> Option<usize> {
    let port_at = |name: &str| {
        ports
            .iter()
            .position(|port| port.eq_ignore_ascii_case(name))
    };
    let start = node.to_ascii_uppercase();
    let mut seen = BTreeSet::from([start.clone()]);
    let mut ring = VecDeque::from([start]);
    while !ring.is_empty() {
        let mut found = BTreeSet::new();
        for _ in 0..ring.len() {
            let Some(at) = ring.pop_front() else {
                break;
            };
            if let Some(port) = port_at(&at) {
                found.insert(port);
                // A pin ends the walk along this way.
                continue;
            }
            for next in series.get(&at).into_iter().flatten() {
                if seen.insert(next.clone()) {
                    ring.push_back(next.clone());
                }
            }
        }
        match found.len() {
            0 => {}
            1 => return found.into_iter().next(),
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ports(names: &str) -> Vec<String> {
        names.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn a_body_calls_the_subcircuits_its_x_cards_name() {
        let body = ".SUBCKT OPA IN+ IN- VCC VEE OUT\n\
                    X_U5 ESDN ESDP VCC VEE ESD_IN\n\
                    X_U1 ESDP N24 VNSE PARAMS: FLW=10 GLF=0.0565\n\
                    xcgd 5 10 1 3 cgd\n\
                    x2 a b sub w = 1u\n\
                    x3 a b sub l=2u\n\
                    R1 1 2 1k\n\
                    .ENDS OPA";
        assert_eq!(calls(body), ["ESD_IN", "VNSE", "cgd", "sub"]);
    }

    /// FDMS86101's leads, numbered `2 1 3` and saying nothing of which is
    /// which: the MOSFET's drain reaches pin 2 through a resistor and an
    /// inductor, its gate pin 1, its source pin 3.
    const FDMS: &str = ".SUBCKT FDMS86101 2 1 3\n\
        Dbody 7 5 DbodyMOD\n\
        Lgate 1 9 2.191e-9\n\
        Ldrain 2 5 0.004e-9\n\
        Lsource 3 7 0.292e-9\n\
        RLgate 1 9 21.91\n\
        Rgate 9 6 1\n\
        C_C1 6 101 192e-12\n\
        R_R1 101 7 0.43\n\
        It 7 17 1\n\
        Ebreak 11 7 17 7 109.3\n\
        Rbreak 17 7 RbreakMOD 1\n\
        Rsource 7a 7 0.668e-3\n\
        Rdrain 5 16 RdrainMOD 4e-3\n\
        M_BSIM3 16 6 7a 7a Bsim3 W=5.05 L=4.9e-6 NRS=0 NRD=0\n\
        .MODEL Bsim3 NMOS (LEVEL=7 VERSION=3.1)\n\
        .ENDS FDMS86101";

    #[test]
    fn a_power_mosfets_pins_take_their_roles_from_its_mosfet() {
        let mosfet = lone_mosfet(FDMS, &ports("2 1 3"), |_| None).expect("a power MOSFET");
        assert_eq!(
            mosfet.roles,
            [PinRole::Drain, PinRole::Gate, PinRole::Source]
        );
        assert!(!mosfet.p_channel);
        // CSD18540Q5B: pins 1 2 3, the card named NMOS in the body, and the
        // capacitances in helper subcircuits.
        let csd = ".SUBCKT CSD18540Q5B 1 2 3\n\
            M1 10 11 12 12 NMOS W={pwidthP} L=0.5u\n\
            xcgd 5 10 1 3 cgd\n\
            cgs 5 8 1.50e-9\n\
            DBD 3 1 DBD 1\n\
            LGG 2 5 2.1e-9\n\
            RGG 5 11 2.75\n\
            RSB 12 9 RTEMP 0.23166e-3\n\
            R 9 8 RTEMP 0.23166e-3\n\
            RSP 8 6 {0.50e-4+1.3e-3*0}\n\
            L 6 3 0.47e-9\n\
            RSL 6 3 0.5\n\
            RDD 7 10 RTEMP 1.10e-3\n\
            RDP 4 7 {0.5e-4+0.5e-6}\n\
            LDD 1 4 0.05e-9\n\
            .MODEL NMOS NMOS (LEVEL=7)\n\
            .MODEL PMOSd PMOS (LEVEL=1)\n\
            .ENDS CSD18540Q5B";
        let csd = lone_mosfet(csd, &ports("1 2 3"), |_| None).expect("a power MOSFET");
        assert_eq!(csd.roles, [PinRole::Drain, PinRole::Gate, PinRole::Source]);
        assert!(!csd.p_channel);
    }

    #[test]
    fn a_p_channel_card_makes_a_p_channel_part() {
        let vdmos = ".subckt SI2301 D G S\n\
                     M1 D G S SI2301_VD\n\
                     .model SI2301_VD VDMOS(pchan Rd=50m Vto=-1)\n\
                     .ends";
        let part = lone_mosfet(vdmos, &ports("D G S"), |_| None).expect("a power MOSFET");
        assert!(part.p_channel);
        assert_eq!(part.roles, [PinRole::Drain, PinRole::Gate, PinRole::Source]);
        // A card the file defines outside the body.
        let outside = ".subckt Q 1 2 3\nM1 1 2 3 3 pcard\n.ends";
        let part = lone_mosfet(outside, &ports("1 2 3"), |card| {
            card.eq_ignore_ascii_case("pcard").then_some(true)
        });
        assert!(part.expect("a power MOSFET").p_channel);
    }

    #[test]
    fn a_body_with_another_transistor_or_a_shared_lead_is_no_power_mosfet() {
        let igbt = ".subckt IGBT C G E\nM1 1 G E E nmos\nQ1 C 1 E pnp\n.ends";
        assert_eq!(lone_mosfet(igbt, &ports("C G E"), |_| None), None);
        let two = ".subckt DUAL D1 G1 S1 D2 G2 S2\nM1 D1 G1 S1 S1 n\nM2 D2 G2 S2 S2 n\n.ends";
        assert_eq!(
            lone_mosfet(two, &ports("D1 G1 S1 D2 G2 S2"), |_| None),
            None
        );
        // A gate and a source on one pin.
        let tied = ".subckt T 1 2 3\nM1 1 2 4 4 n\nR1 4 2 1\n.ends";
        assert_eq!(lone_mosfet(tied, &ports("1 2 3"), |_| None), None);
        // A lead that reaches no pin.
        let open = ".subckt O 1 2 3\nM1 1 2 9 9 n\nC1 9 3 1p\n.ends";
        assert_eq!(lone_mosfet(open, &ports("1 2 3"), |_| None), None);
    }

    /// A kit's transistor, its bulk on a pin of its own, is an ordinary
    /// four-terminal MOSFET, whatever order its pins are in; one whose bulk
    /// is tied to its source inside is a power MOSFET.
    #[test]
    fn a_bulk_on_a_pin_of_its_own_makes_a_four_terminal_mosfet() {
        let kit = ".subckt sky130_fd_pr__nfet_01v8 d g s b mult=1\n\
                   msky130_fd_pr__nfet_01v8 d g s b nfet_core l=0.15 w=1\n\
                   .model nfet_core nmos level=1\n\
                   .ends";
        let part = lone_mosfet(kit, &ports("d g s b"), |_| None).expect("a MOSFET");
        assert_eq!(
            part.roles,
            [
                PinRole::Drain,
                PinRole::Gate,
                PinRole::Source,
                PinRole::Bulk
            ]
        );
        assert!(!part.is_power());
        assert!(!part.p_channel);
        let pfet = ".subckt pfet_01v8 S B D G\nm0 D G S B pfet_core\n\
                    .model pfet_core pmos level=1\n.ends";
        let part = lone_mosfet(pfet, &ports("S B D G"), |_| None).expect("a MOSFET");
        assert_eq!(
            part.roles,
            [
                PinRole::Source,
                PinRole::Bulk,
                PinRole::Drain,
                PinRole::Gate
            ]
        );
        assert!(part.p_channel);
        let tied = ".subckt Q D G S\nM1 D G S S ncard\n.model ncard nmos\n.ends";
        let part = lone_mosfet(tied, &ports("D G S"), |_| None).expect("a MOSFET");
        assert!(part.is_power());
        // A pin the bulk reaches with the source is the source's.
        let shared = ".subckt Q D G S X\nM1 D G 7 7 ncard\nR1 7 S 1m\n.ends";
        let part = lone_mosfet(shared, &ports("D G S X"), |_| None).expect("a MOSFET");
        assert!(part.is_power());
    }

    /// A malformed card is read past, never a reason to stop: a voltage
    /// source with one node joins nothing.
    #[test]
    fn a_source_with_one_node_joins_nothing() {
        let body = ".subckt Q D G S\nV1 a\nM1 D G S S ncard\n.ends";
        let part = lone_mosfet(body, &ports("D G S"), |_| None).expect("a MOSFET");
        assert!(part.is_power());
    }

    /// A `$` standing alone starts a comment; one that begins a word is a
    /// PSpice global node, and the card goes on past it.
    #[test]
    fn a_global_node_is_no_comment() {
        let body = ".subckt Q A B\n\
                    X1 A B $G_DPWR $G_DGND SUB\n\
                    X2 A B HALF $ the other half\n\
                    .ends";
        assert_eq!(calls(body), ["SUB", "HALF"]);
    }
}
