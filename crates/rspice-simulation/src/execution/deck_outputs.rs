//! The outputs a manual deck names, which are what its run plots.

use rspice_core::netlist::{Netlist, SaveSet, SaveSignal, parse_save_probe};
use rspice_results::noise_spectrum::{RetainedNoiseReference, retained_noise_reference};

/// The outputs a manual deck names with `.SAVE`, `.PROBE`, `.PRINT` or `.PLOT`: what its run
/// plots, live and after it ends. A deck that names none plots nothing, and every signal it
/// writes waits in the data browser to be ticked. `.SAVE ALL` keeps every signal and names
/// none of them.
///
/// A frequency analysis keeps a signal as its magnitude, `|V(out)|`, and its phase,
/// `phase(V(out))`. `V(out)`, `VM(out)` and `VDB(out)` name the magnitude, and `VP(out)` the
/// phase.
///
/// A stability card is itself the request for a loop gain, so that is plotted, gain and phase,
/// whatever else the deck names.
#[derive(Debug, Clone, Default)]
pub struct DeckOutputs {
    named: SaveSet,
    /// The signals named by their magnitude, or by their phase, alone.
    magnitudes: SaveSet,
    phases: SaveSet,
}

/// The signal `output` names one part of, and whether that part is its phase: `VDB(out)`,
/// `VP(out)`, `IM(R1)`, or a function of one signal, `db(V(out))`.
fn complex_part(output: &str) -> Option<(SaveSignal, bool)> {
    let (accessor, operand) = output.trim().strip_suffix(')')?.split_once('(')?;
    let accessor = accessor.trim().to_ascii_lowercase();
    let (probe, phase) = match accessor.as_str() {
        "vm" | "vdb" => (format!("V({operand})"), false),
        "vp" => (format!("V({operand})"), true),
        "im" | "idb" => (format!("I({operand})"), false),
        "ip" => (format!("I({operand})"), true),
        "db" | "mag" | "abs" => (operand.to_owned(), false),
        "ph" | "phase" => (operand.to_owned(), true),
        _ => return None,
    };
    let signal = parse_save_probe(&probe)?;
    matches!(signal, SaveSignal::Voltage(_) | SaveSignal::Current(_)).then_some((signal, phase))
}

/// Whether `named` names `signal`; an empty set names none.
fn names(named: &SaveSet, signal: &str) -> bool {
    !named.is_empty() && named.selects(signal)
}

impl DeckOutputs {
    /// The outputs `netlist` names, as its parser folded them from its output cards.
    pub fn of(netlist: &Netlist) -> Self {
        let mut named = netlist.saves.clone();
        named
            .signals
            .retain(|signal| !matches!(signal, SaveSignal::All));
        let mut outputs = Self::default();
        for signal in &named.signals {
            if let SaveSignal::Raw(output) = signal
                && let Some((signal, phase)) = complex_part(output)
            {
                let part = if phase {
                    &mut outputs.phases
                } else {
                    &mut outputs.magnitudes
                };
                part.signals.push(signal);
            }
        }
        Self { named, ..outputs }
    }

    /// Whether the deck names no output, so its run plots nothing but a loop gain.
    pub fn is_empty(&self) -> bool {
        self.named.is_empty()
    }

    /// Whether the curve a run keeps as `name` (`V(out)`, `|V(out)|`, `phase(V(out))`) is one
    /// the deck names.
    pub fn plots(&self, name: &str) -> bool {
        if rspice_results::bode::retained::is_stb_bode_trace(name) {
            return true;
        }
        let inside = |open: &str, close: char| name.strip_prefix(open)?.strip_suffix(close);
        if let Some(signal) = inside("|", '|') {
            return names(&self.named, signal) || names(&self.magnitudes, signal);
        }
        if let Some(signal) = inside("phase(", ')') {
            return names(&self.phases, signal);
        }
        // A noise density has the names several simulators give it.
        let aliases: &[&str] = match retained_noise_reference(name) {
            Some(RetainedNoiseReference::Output) => &["onoise_spectrum", "onoise"],
            Some(RetainedNoiseReference::Input) => &["inoise_spectrum", "inoise"],
            None => &[],
        };
        names(&self.named, name) || aliases.iter().any(|alias| names(&self.named, alias))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outputs(deck: &str) -> DeckOutputs {
        DeckOutputs::of(&Netlist::parse(deck).expect("the deck parses"))
    }

    #[test]
    fn a_deck_plots_the_outputs_its_cards_name_and_nothing_else() {
        let body = "* outputs\nV1 a 0 1\nR1 a b 1k\nR2 b 0 1k\n.tran 1n 10n\n";
        for card in [
            ".probe V(b)",
            ".save v(b)",
            ".print tran V(b)",
            ".plot tran v(b)",
        ] {
            let deck = outputs(&format!("{body}{card}\n.end\n"));
            assert!(deck.plots("V(b)"), "{card} plots V(b)");
            assert!(!deck.plots("V(a)"), "{card} plots only what it names");
            assert!(!deck.plots("I(V1)"), "{card} plots only what it names");
        }
        let deck = outputs(&format!("{body}.save V(a,b)\n.end\n"));
        assert!(
            !deck.plots("|V(a)|"),
            "a difference names neither of its nodes"
        );
        let none = outputs(&format!("{body}.end\n"));
        assert!(none.is_empty());
        assert!(
            !none.plots("V(b)"),
            "a deck that names nothing plots nothing"
        );
        let all = outputs(&format!("{body}.save all\n.end\n"));
        assert!(
            !all.plots("V(b)"),
            ".save all keeps every signal and names none"
        );
    }

    /// The loop gain of a stability card is plotted without being named, and of
    /// what its analysis keeps nothing else.
    #[test]
    fn a_loop_gain_is_plotted_whatever_the_deck_names() {
        let body = "* loop\nE1 eo 0 0 ctrl 2\nVprobe eo x DC 0\nR1 x ctrl 1k\nC1 ctrl 0 1n\n\
                    .stb dec 10 1k 100k probe=vprobe\n";
        for card in ["", ".probe V(x)\n"] {
            let deck = outputs(&format!("{body}{card}.end\n"));
            assert!(
                deck.plots("Loop Gain") && deck.plots("Loop Phase"),
                "{card}"
            );
            assert!(
                !deck.plots("Re(Loop Gain)") && !deck.plots("V(ctrl)"),
                "{card}"
            );
        }
    }

    /// A frequency analysis keeps a magnitude and a phase of each signal: an
    /// output names the one it asks for, on whichever card it stands.
    #[test]
    fn an_output_names_the_part_of_a_complex_signal_it_asks_for() {
        let body = "* outputs\nV1 a 0 1 ac 1\nR1 a b 1k\nC1 b 0 1n\n.ac dec 5 1 1Meg\n";
        for (output, magnitude, phase) in [
            ("V(b)", true, false),
            ("vm(b)", true, false),
            ("vdb(b)", true, false),
            ("vp(b)", false, true),
            ("db(V(b))", true, false),
            ("ph(V(b))", false, true),
            ("vdb(b) vp(b)", true, true),
        ] {
            for card in [".probe", ".save", ".print ac", ".plot ac"] {
                let deck = outputs(&format!("{body}{card} {output}\n.end\n"));
                assert_eq!(deck.plots("|V(B)|"), magnitude, "{card} {output}");
                assert_eq!(deck.plots("phase(V(B))"), phase, "{card} {output}");
                assert!(!deck.plots("|V(A)|"), "{card} {output}");
                assert!(!deck.plots("|I(V1)|"), "{card} {output}");
            }
        }
        let current = outputs(&format!("{body}.print ac im(V1) ip(V1)\n.end\n"));
        assert!(current.plots("|I(V1)|") && current.plots("phase(I(V1))"));
        assert!(!current.plots("|V(B)|"));

        let noise = "* noise\nV1 a 0 1 ac 1\nR1 a b 1k\nR2 b 0 1k\n.noise V(b) V1 dec 5 1 1k\n";
        for output in [
            "onoise",
            "V(onoise)",
            "onoise_spectrum",
            "V(onoise_spectrum)",
        ] {
            let deck = outputs(&format!("{noise}.print noise {output}\n.end\n"));
            assert!(deck.plots("onoise"), "{output}");
            assert!(!deck.plots("inoise"), "{output}");
        }
    }
}
