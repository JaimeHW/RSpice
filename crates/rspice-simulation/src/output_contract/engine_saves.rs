//! What a plan's engine keeps while it solves: the deck's save list.
//!
//! A plan that keeps every node voltage and source current at every level
//! writes no save statement, and the engine keeps everything it computes. A
//! plan that keeps less says so in the deck, as Spectre's `save` statements
//! do, so an analysis that honours a save list (the transient, the envelope,
//! an AC, a DC sweep) never stores what the plan does not keep. Every signal an output's
//! expression reads is in the list, whatever the output's own Save tick says,
//! because an output evaluated on demand reads its operands later; so is every
//! signal an analysis reading another's waveforms takes from it (Fourier, FFT).
//! An analysis that ignores the list stores everything and the plan's outputs
//! are cut from it after the solve.
//!
//! The plan's narrowing choices shape "Save all" with save statements too, as
//! Spectre's `nestlvl`, `currents` and `pwr` options do: a depth keeps the
//! signals of that many subcircuit levels (`V(*)`, `V(*.*)`), sources-only
//! currents keep the sources' (`I(v*)`), every terminal adds each device's
//! reported currents (`@*[i*]`), power adds each device's (`P(*)`), and device
//! quantities add every value a device reports (`@*[*]`). A `**` names every
//! level. "Selected only" keeps the plan's outputs and nothing else, so the
//! choices add nothing to it.
//!
//! The plan's block rules reshape the levels: a block kept at every level is
//! `x1.**`, and a skipped block leaves the blocks beside it each kept by its
//! own pattern ([`super::kept_blocks`]). Under "Selected only" the choices
//! apply to the blocks kept at every level.
//!
//! Event-driven nets are kept whole unless the plan turns digital events
//! off; then the deck's `.ESAVE` names the ones the outputs read, or none.

use rspice_results::calculator::ast::CalculatorExpr;
use rspice_results::saved_output::SavedOutputKind;
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_simulation_contract::output_policy::{
    HdlSignals, OutputSelectionMode, SavedCurrents, SavedPrecision, SimulationSavePolicy,
};
use rspice_simulation_contract::saved_output::SavedOutput;
use rspice_vocabulary::hierarchy_path::ProbeTarget;
use rspice_vocabulary::signal_name::signal_identity;

/// The deck's save list for a plan, or `None` when the engine keeps
/// everything it computes.
///
/// `blocks` are the level patterns the plan's block rules keep
/// ([`super::kept_blocks::kept_level_patterns`]), `None` when no rule
/// reaches a block. `outputs` are the plan's effective outputs as the deck
/// spells them, and `analyses` every analysis the run solves. A reader whose
/// signals cannot be read off it (an expression that does not parse, a
/// braced FFT expression) keeps everything: a narrower list could drop what
/// it reads.
#[must_use]
pub fn engine_save_list<'a>(
    policy: &SimulationSavePolicy,
    blocks: Option<&[String]>,
    outputs: &[SavedOutput],
    analyses: impl IntoIterator<Item = &'a AnalysisSpec>,
) -> Option<EngineSaveList> {
    let selected = policy.output_selection_mode == OutputSelectionMode::ExplicitOnly;
    let levels = match blocks {
        Some(patterns) => patterns.to_vec(),
        None if selected => Vec::new(),
        None => level_patterns(policy.levels),
    };
    let everything = levels.len() == 1 && levels[0] == "**";
    if !selected && everything && !policy.narrows_signals() && !reads_terminal_current(outputs) {
        return None;
    }
    let mut list = EngineSaveList::default();
    list.add_choices(policy, &levels);
    for output in outputs {
        list.add_output(output, outputs, &mut Vec::new()).ok()?;
    }
    for analysis in analyses {
        list.add_reader(analysis).ok()?;
    }
    (!list.signals.is_empty()).then_some(list)
}

/// Whether an output reads a device's terminal current (`@q1[ic]`, as a probe
/// on a pin asks for), which the engine keeps only when a save list names
/// it: with no list it keeps every node voltage and branch current, and no
/// device's reports. An output that cannot be read might read one.
fn reads_terminal_current(outputs: &[SavedOutput]) -> bool {
    let mut reads = EngineSaveList::default();
    outputs.iter().any(|output| {
        reads.add_output(output, outputs, &mut Vec::new()).is_err()
            || reads.signals.iter().any(|signal| signal.starts_with('@'))
    })
}

/// The name patterns of the levels a plan keeps: `*` for the top level, then
/// `*.*` for the one below, and so on; `**` for every level.
fn level_patterns(levels: Option<u32>) -> Vec<String> {
    match levels {
        None => vec!["**".to_owned()],
        Some(below) => (0..=below)
            .map(|depth| vec!["*"; depth as usize + 1].join("."))
            .collect(),
    }
}

/// The name patterns of the voltage and current sources a level pattern
/// keeps the nets of: `v*` and `i*` beside the nets, and under `**` at
/// every level below too.
fn source_patterns(level: &str) -> Vec<String> {
    let (inside, below) = match level.strip_suffix("**") {
        Some(prefix) => (prefix, Some(format!("{prefix}**."))),
        None => (level.strip_suffix('*').unwrap_or(level), None),
    };
    std::iter::once(inside.to_owned())
        .chain(below)
        .flat_map(|path| [format!("{path}v*"), format!("{path}i*")])
        .collect()
}

/// The deck's event save statement for a plan: `None` while it keeps every
/// event-driven net and an HDL design's ports; `.ESAVE all`, with the depth
/// chosen, while it keeps every signal inside an HDL design too; with
/// digital events off, `.ESAVE` naming the event nets the outputs read, or
/// `.ESAVE none`.
#[must_use]
pub fn engine_event_saves(
    policy: &SimulationSavePolicy,
    outputs: &[SavedOutput],
) -> Option<String> {
    if policy.digital_events {
        return match policy.hdl_signals {
            HdlSignals::Ports => None,
            HdlSignals::Every { depth: None } => Some(".ESAVE all".to_owned()),
            HdlSignals::Every { depth: Some(depth) } => Some(format!(".ESAVE all depth={depth}")),
        };
    }
    let mut nets: Vec<String> = Vec::new();
    for output in outputs {
        let Ok(expression) = rspice_results::calculator::parser::try_parse(
            &output.source_expression,
            rspice_results::spice_value::parse_spice_literal,
        ) else {
            // An output whose nets cannot be read off it might read any of
            // them.
            return None;
        };
        let mut signals = Vec::new();
        waveform_signals(&expression, &mut signals);
        for signal in signals {
            let signal = signal.trim();
            let Some(net) = signal
                .get(..2)
                .filter(|head| head.eq_ignore_ascii_case("D("))
                .and_then(|_| signal[2..].strip_suffix(')'))
                .map(|net| engine_name(net.trim()))
            else {
                continue;
            };
            if !nets.iter().any(|known| known.eq_ignore_ascii_case(&net)) {
                nets.push(net);
            }
        }
    }
    Some(if nets.is_empty() {
        ".ESAVE none".to_owned()
    } else {
        format!(".ESAVE {}", nets.join(" "))
    })
}

/// The deck's save options for a plan: `.OPTIONS SAVEPRECISION=SINGLE` when it
/// keeps its waveforms in single precision, else `None`.
#[must_use]
pub fn engine_save_options(policy: &SimulationSavePolicy) -> Option<&'static str> {
    (policy.precision == SavedPrecision::Single).then_some(".OPTIONS SAVEPRECISION=SINGLE")
}

/// Whether `deck` keeps its waveforms in single precision: the last `SAVEPRECISION` an
/// `.OPTIONS` card at its top level sets is `SINGLE`.
#[must_use]
pub fn deck_keeps_single_precision(deck: &str) -> bool {
    let mut single = false;
    let mut in_options = false;
    for line in deck.lines() {
        let line = line.trim_start();
        if line.starts_with('*') {
            continue;
        }
        if let Some(continued) = line.strip_prefix('+') {
            if in_options {
                single = precision_set_in(continued).unwrap_or(single);
            }
            continue;
        }
        in_options = line
            .get(..4)
            .is_some_and(|head| head.eq_ignore_ascii_case(".opt"));
        if in_options {
            single = precision_set_in(line).unwrap_or(single);
        }
    }
    single
}

/// Whether the text of an `.OPTIONS` card sets single precision, double, or neither: the last
/// `SAVEPRECISION` it names before an inline comment.
fn precision_set_in(text: &str) -> Option<bool> {
    const NAME: &str = "SAVEPRECISION";
    let text = text.to_ascii_uppercase();
    let code = text.split([';', '$']).next().unwrap_or_default();
    let mut set = None;
    let mut from = 0;
    while let Some(at) = code[from..].find(NAME).map(|at| from + at) {
        from = at + NAME.len();
        let named = code[..at]
            .chars()
            .next_back()
            .is_none_or(|before| !before.is_ascii_alphanumeric() && before != '_');
        let after = code[from..].trim_start();
        let value = after.strip_prefix('=').unwrap_or(after).trim_start();
        let word: String = value
            .chars()
            .take_while(|letter| letter.is_ascii_alphanumeric())
            .collect();
        match (named, word.as_str()) {
            (true, "SINGLE") => set = Some(true),
            (true, "DOUBLE") => set = Some(false),
            _ => {}
        }
    }
    set
}

/// The signals a deck's save statement names, in the order first asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EngineSaveList {
    signals: Vec<String>,
}

/// A reader whose signals cannot be read off it.
struct Unreadable;

impl EngineSaveList {
    /// The signals, as the deck spells them: `V(out)`, `V(x1.n1)`, `I(vin)`,
    /// `@m1[gm]`.
    #[must_use]
    pub fn signals(&self) -> &[String] {
        &self.signals
    }

    /// The deck's `.SAVE` statement.
    #[must_use]
    pub fn card(&self) -> String {
        format!(".SAVE {}", self.signals.join(" "))
    }

    fn push(&mut self, signal: String) {
        let identity = signal_identity(&signal);
        if !self
            .signals
            .iter()
            .any(|known| signal_identity(known) == identity)
        {
            self.signals.push(signal);
        }
    }

    /// What the plan's choices keep at `levels`, the level patterns of the
    /// nets it keeps: every node voltage and the chosen currents there, and
    /// each device's power and quantities when chosen.
    fn add_choices(&mut self, policy: &SimulationSavePolicy, levels: &[String]) {
        let everything = levels.len() == 1 && levels[0] == "**";
        if everything && policy.currents != SavedCurrents::Sources {
            // Every signal at every level, as the engine keeps with no list.
            self.push("ALL".to_owned());
        } else {
            for level in levels {
                self.push(format!("V({level})"));
            }
            if policy.currents == SavedCurrents::Selected {
                for level in levels {
                    self.push(format!("I({level})"));
                }
            }
        }
        match policy.currents {
            SavedCurrents::Selected => {}
            SavedCurrents::Sources => {
                for source in levels.iter().flat_map(|level| source_patterns(level)) {
                    self.push(format!("I({source})"));
                }
            }
            SavedCurrents::AllTerminals => {
                for level in levels {
                    if !everything {
                        self.push(format!("I({level})"));
                    }
                    self.push(format!("@{level}[i*]"));
                }
            }
        }
        if policy.power {
            for level in levels {
                self.push(format!("P({level})"));
            }
        }
        if policy.device_quantities {
            for level in levels {
                self.push(format!("@{level}[*]"));
            }
        }
    }

    /// Every signal `output` reads, and through any other output it names,
    /// every signal that one reads. `naming` holds the outputs being read
    /// above this one, so a loop of names ends.
    fn add_output(
        &mut self,
        output: &SavedOutput,
        outputs: &[SavedOutput],
        naming: &mut Vec<String>,
    ) -> Result<(), Unreadable> {
        if matches!(
            output.kind(),
            SavedOutputKind::NoiseContributor
                | SavedOutputKind::RfPortQuantity
                | SavedOutputKind::DeviceOperatingPointQuantity
        ) {
            // Read from analyses that keep their own results whole: a noise
            // summary, a network, an operating point.
            return Ok(());
        }
        // A terminal current is a name the engine reports, which the
        // calculator does not read: the list names it as the deck spells it.
        if let Some((device, quantity)) =
            rspice_results::saved_output::device_trace_probe(&output.source_expression)
        {
            self.push(format!("@{}[{quantity}]", engine_name(device)));
            return Ok(());
        }
        naming.push(output.name.to_ascii_lowercase());
        let expression = rspice_results::calculator::parser::try_parse(
            &output.source_expression,
            rspice_results::spice_value::parse_spice_literal,
        )
        .map_err(|_| Unreadable)?;
        let mut signals = Vec::new();
        waveform_signals(&expression, &mut signals);
        for signal in signals {
            let named = outputs
                .iter()
                .find(|other| other.name.eq_ignore_ascii_case(&signal));
            match named {
                Some(named) if !naming.contains(&signal.to_ascii_lowercase()) => {
                    self.add_output(named, outputs, naming)?;
                }
                // The name of an output that is being read stands for the
                // circuit's own signal when it is one, as `V(out)` does in
                // the output named after it. Any other closes a loop of
                // names, which reads nothing.
                Some(_)
                    if !signal.contains('(')
                        && !signal.eq_ignore_ascii_case(output.source_expression.trim()) => {}
                _ => {
                    if let Some(signal) = deck_signal(&signal) {
                        self.push(signal);
                    }
                }
            }
        }
        naming.pop();
        Ok(())
    }

    /// The signals `analysis` reads from another analysis's waveforms.
    fn add_reader(&mut self, analysis: &AnalysisSpec) -> Result<(), Unreadable> {
        match analysis {
            AnalysisSpec::Fourier {
                output_node,
                output_ref,
                additional_outputs,
                ..
            } => {
                let first = if output_node.contains('(') {
                    output_node.clone()
                } else if output_ref.trim().is_empty() || output_ref.trim() == "0" {
                    format!("V({output_node})")
                } else {
                    format!("V({output_node},{output_ref})")
                };
                for signal in std::iter::once(&first).chain(additional_outputs) {
                    self.push(deck_signal(signal).ok_or(Unreadable)?);
                }
                Ok(())
            }
            AnalysisSpec::Fft { request } => {
                let output = request.output.trim();
                if let Some(braced) = output.strip_prefix('{').and_then(|o| o.strip_suffix('}')) {
                    let expression = rspice_results::calculator::parser::try_parse(
                        braced,
                        rspice_results::spice_value::parse_spice_literal,
                    )
                    .map_err(|_| Unreadable)?;
                    let mut signals = Vec::new();
                    waveform_signals(&expression, &mut signals);
                    signals
                        .iter()
                        .filter_map(|signal| deck_signal(signal))
                        .for_each(|signal| self.push(signal));
                } else {
                    self.push(deck_signal(output).ok_or(Unreadable)?);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

/// Every signal an expression reads from the run it is evaluated on, as the
/// calculator spells it. A signal read from another run is that run's.
fn waveform_signals(expression: &CalculatorExpr, out: &mut Vec<String>) {
    match expression {
        CalculatorExpr::WaveformRef {
            signal,
            dataset: None,
        } => out.push(signal.clone()),
        CalculatorExpr::BinaryOp { left, right, .. } => {
            waveform_signals(left, out);
            waveform_signals(right, out);
        }
        CalculatorExpr::UnaryOp { operand, .. } => waveform_signals(operand, out),
        CalculatorExpr::FunctionCall { args, .. } => {
            for argument in args {
                waveform_signals(argument, out);
            }
        }
        CalculatorExpr::WaveformRef { .. }
        | CalculatorExpr::Number(_)
        | CalculatorExpr::Constant(_)
        | CalculatorExpr::Keyword(_) => {}
    }
}

/// `signal` as the deck's save statement names it: a voltage or current
/// with its hierarchical names in the engine's spelling, a device quantity
/// as written, a bare name as written. `None` for a digital net, which the
/// engine keeps whatever the save list says, and for ground.
fn deck_signal(signal: &str) -> Option<String> {
    let signal = signal.trim();
    let probe = |prefix: &str| {
        signal
            .get(..2)
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .and_then(|_| signal[2..].strip_suffix(')'))
    };
    if probe("D(").is_some() {
        return None;
    }
    if let Some(nodes) = probe("V(") {
        let nodes = nodes
            .split(',')
            .map(|node| engine_name(node.trim()))
            .collect::<Vec<_>>();
        if nodes.iter().all(|node| node == "0") {
            return None;
        }
        return Some(format!("V({})", nodes.join(",")));
    }
    if let Some(device) = probe("I(") {
        return Some(format!("I({})", engine_name(device.trim())));
    }
    (!signal.is_empty()).then(|| signal.to_owned())
}

/// A node or device name in the engine's hierarchical spelling: `/X1/n1` is
/// `x1.n1`, as the deck writes it; a name already so spelled stays.
fn engine_name(name: &str) -> String {
    let name = name.trim_matches('"');
    ProbeTarget::parse(name)
        .ok()
        .and_then(|target| target.engine_name().ok())
        .unwrap_or_else(|| name.to_owned())
}

#[cfg(test)]
mod tests;
