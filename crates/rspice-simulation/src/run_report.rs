//! What a transient found beyond its rows, in the words a run states it: the
//! steady state its `STEADY` card stopped at, and the efficiency report's
//! summary. The CLI prints the steady-state lines in its own units; the
//! application's run log shows them, and the efficiency summary, in the
//! readings the rest of the application writes.

use rspice_core::engine::{
    EfficiencyPick, EfficiencyReport, SteadyStateClock, TransientSteadyState,
};

/// Significant digits a run log's readings are stated to.
const READING_DIGITS: usize = 4;

/// What a steady-state run found: when, after how many cycles of what clock,
/// the window it kept and whether the start-up before it was, and the state
/// that settled last with its residual. A run that found none says so, and
/// which state had not settled. The run's warning, when it has one, is the
/// engine's own line. `seconds` and `hertz` write a time and a frequency.
pub fn steady_state_lines(
    steady: &TransientSteadyState,
    seconds: impl Fn(f64) -> String,
    hertz: impl Fn(f64) -> String,
) -> Vec<String> {
    let period = match (steady.period, steady.switching_frequency()) {
        (Some(period), Some(frequency)) => format!(
            " of {}, a switching frequency of {}",
            seconds(period),
            hertz(frequency)
        ),
        _ => String::new(),
    };
    let clock = match &steady.clock {
        SteadyStateClock::Sources => "the sources' common period".to_owned(),
        SteadyStateClock::Node(node) => format!("the rising crossings of node {node}"),
    };
    let Some(detected) = steady.detected_at else {
        let mut lines = vec![format!(
            "Steady state not reached: {} cycles{period} counted by {clock}",
            steady.cycles
        )];
        if let Some((element, residual)) = &steady.last_settled {
            lines.push(format!(
                "{element} had not settled: its change over the last cycle was {residual:.3e} \
                 of its swing"
            ));
        }
        return lines;
    };
    let mut lines = vec![format!(
        "Steady state reached at {} after {} cycles{period}, counted by {clock}",
        seconds(detected),
        steady.cycles
    )];
    if let Some((start, end)) = steady.window {
        lines.push(format!(
            "Steady-state window: {} to {}{}",
            seconds(start),
            seconds(end),
            if steady.discarded_startup {
                "; the start-up before it was discarded"
            } else {
                "; the start-up before it is kept"
            }
        ));
    }
    if let Some((element, residual)) = &steady.last_settled {
        lines.push(format!(
            "{element} settled last: its change over the last cycle was {residual:.3e} of its \
             swing"
        ));
    }
    lines
}

/// A reading as the run log states it, as every other reading in the
/// application is written: four significant digits and an SI prefix,
/// `16 ms`, `54.45 µW`.
pub fn reading(value: f64, unit: &str) -> String {
    rspice_results::number_format::fmt_reading(value, unit, READING_DIGITS)
}

/// The efficiency report in sentences: the efficiency, with the power its
/// input delivers and its load absorbs; or why there is none, and how to
/// pick the input or the load the circuit does not settle on its own. The
/// full report is the CLI's.
pub fn efficiency_summary(report: &EfficiencyReport) -> String {
    let input = Side {
        role: Role::Input,
        pick: &report.input,
        power: report.input_power,
    };
    let load = Side {
        role: Role::Load,
        pick: &report.load,
        power: report.output_power,
    };
    if let Some(efficiency) = report.efficiency {
        return format!(
            "Efficiency is {}: {} and {}.",
            reading(100.0 * efficiency, "%"),
            input.stated(),
            load.stated()
        );
    }
    match (input.unpicked(), load.unpicked()) {
        (None, None) => format!(
            "Efficiency is not computed, because {}, no more than the capacitors and inductors \
             take up over the window. {}.",
            input.stated(),
            sentence(&load.stated())
        ),
        (Some(why), None) => format!(
            "Efficiency is not computed, because no input is picked. {why} To pick one, add \
             .options effinput=<source> to the design's Added lines in the Netlist workspace. \
             {}.",
            sentence(&load.stated())
        ),
        (None, Some(why)) => format!(
            "Efficiency is not computed, because no load is picked. {why} To pick one, add \
             .options effload=<device> to the design's Added lines in the Netlist workspace. \
             {}.",
            sentence(&input.stated())
        ),
        (Some(input_why), Some(load_why)) => format!(
            "Efficiency is not computed, because neither an input nor a load is picked. \
             {input_why} {load_why} To pick them, add .options effinput=<source> \
             effload=<device> to the design's Added lines in the Netlist workspace."
        ),
    }
}

/// The input or the load of an efficiency report.
#[derive(Clone, Copy)]
enum Role {
    Input,
    Load,
}

/// One side of an efficiency report: the device it took, and the power it
/// measured through it.
struct Side<'a> {
    role: Role,
    pick: &'a EfficiencyPick,
    power: Option<f64>,
}

impl Side<'_> {
    /// What the side did over the window: `the input, VDD, delivers 54.45 µW`.
    fn stated(&self) -> String {
        let (role, verb) = match self.role {
            Role::Input => ("input", "delivers"),
            Role::Load => ("load", "absorbs"),
        };
        match (self.pick, self.power) {
            (EfficiencyPick::Device(name), Some(power)) => {
                format!("the {role}, {name}, {verb} {}", reading(power, "W"))
            }
            (EfficiencyPick::Device(name), None) => format!("the {role} is {name}"),
            (EfficiencyPick::Ambiguous(_), _) => format!("no {role} is picked"),
        }
    }

    /// Why no device is the side, when the deck named none and the
    /// circuit's devices fit LTspice's rule for it in no way or in several.
    fn unpicked(&self) -> Option<String> {
        let EfficiencyPick::Ambiguous(candidates) = self.pick else {
            return None;
        };
        let (all, any) = if candidates.len() == 2 {
            ("both", "either")
        } else {
            ("all", "any of them")
        };
        let names = and_list(candidates);
        Some(match (self.role, candidates.is_empty()) {
            (Role::Input, true) => "The circuit has no voltage source that is not periodic to \
                                    take as the input."
                .to_owned(),
            (Role::Load, true) => "The circuit has no current source and no resistor named \
                                   RLOAD to take as the load."
                .to_owned(),
            (Role::Input, false) => format!(
                "{names} are {all} voltage sources that are not periodic, so {any} could be the \
                 input."
            ),
            (Role::Load, false) => {
                format!("{names} are {all} current sources, so {any} could be the load.")
            }
        })
    }
}

/// `names` as a sentence lists them: `VIN`, `VIN and VG`, `VIN, VG and VB`.
fn and_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [only] => only.clone(),
        [head @ .., last] => format!("{} and {last}", head.join(", ")),
    }
}

/// `text` with its first letter capitalized, to open a sentence.
fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// `path` as a person reads it: without the `\\?\` prefix a canonical Windows
/// path carries, wherever the path has a plain spelling. A device path keeps
/// it, since it has no other.
pub fn shown_path(path: &std::path::Path) -> String {
    let text = path.display().to_string();
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{share}");
    }
    match text.strip_prefix(r"\\?\") {
        Some(drive)
            if drive
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
                && drive.get(1..3) == Some(":\\") =>
        {
            drive.to_owned()
        }
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::{efficiency_summary, shown_path};
    use rspice_core::engine::{EfficiencyPick, EfficiencyReport, EfficiencyWindow};
    use std::path::Path;

    /// A canonical drive or share path reads as it is typed; a device path,
    /// which has no other spelling, and a plain path stay as they are.
    #[test]
    fn a_shown_path_drops_the_verbatim_prefix_where_it_has_a_plain_spelling() {
        let cases = [
            (r"\\?\C:\work\out.wav", r"C:\work\out.wav"),
            (r"\\?\UNC\server\share\out.wav", r"\\server\share\out.wav"),
            (r"\\?\Volume{1}\out.wav", r"\\?\Volume{1}\out.wav"),
            ("/home/work/out.wav", "/home/work/out.wav"),
        ];
        for (path, shown) in cases {
            assert_eq!(shown_path(Path::new(path)), shown, "{path}");
        }
    }

    fn device(name: &str) -> EfficiencyPick {
        EfficiencyPick::Device(name.to_owned())
    }

    fn candidates(names: &[&str]) -> EfficiencyPick {
        EfficiencyPick::Ambiguous(names.iter().map(|name| (*name).to_owned()).collect())
    }

    fn report(
        input: EfficiencyPick,
        load: EfficiencyPick,
        efficiency: Option<f64>,
    ) -> EfficiencyReport {
        let input_power = matches!(input, EfficiencyPick::Device(_)).then_some(54.45e-6);
        let output_power = matches!(load, EfficiencyPick::Device(_)).then_some(49.68e-6);
        EfficiencyReport {
            window: (16e-3, 20e-3),
            window_kind: EfficiencyWindow::SteadyState,
            input,
            load,
            input_power,
            output_power,
            drive_power: 0.0,
            stored_energy_change: 0.0,
            efficiency,
            devices: Vec::new(),
            checksum: 0.0,
            checksum_tolerance: 0.0,
            uncovered: Vec::new(),
        }
    }

    /// Every way a report ends reads as plain sentences in the application's
    /// readings: the efficiency with both powers; an input or a load the
    /// circuit has none of, or several of, with how to pick one and what the
    /// other side did; neither; and an input that delivered no more than
    /// the reactances took.
    #[test]
    fn the_efficiency_summary_states_each_outcome_in_sentences() {
        let pick_input = "To pick one, add .options effinput=<source> to the design's Added \
                          lines in the Netlist workspace.";
        let pick_load = "To pick one, add .options effload=<device> to the design's Added \
                         lines in the Netlist workspace.";
        let cases = [
            (
                report(device("VDD"), device("RLOAD"), Some(0.9124)),
                "Efficiency is 91.24 %: the input, VDD, delivers 54.45 µW and the load, \
                 RLOAD, absorbs 49.68 µW."
                    .to_owned(),
            ),
            (
                report(device("VDD"), candidates(&[]), None),
                format!(
                    "Efficiency is not computed, because no load is picked. The circuit has no \
                     current source and no resistor named RLOAD to take as the load. \
                     {pick_load} The input, VDD, delivers 54.45 µW."
                ),
            ),
            (
                report(device("VDD"), candidates(&["I1", "I2"]), None),
                format!(
                    "Efficiency is not computed, because no load is picked. I1 and I2 are both \
                     current sources, so either could be the load. {pick_load} The input, VDD, \
                     delivers 54.45 µW."
                ),
            ),
            (
                report(candidates(&[]), device("RLOAD"), None),
                format!(
                    "Efficiency is not computed, because no input is picked. The circuit has no \
                     voltage source that is not periodic to take as the input. {pick_input} The \
                     load, RLOAD, absorbs 49.68 µW."
                ),
            ),
            (
                report(candidates(&["VIN", "VG", "VB"]), device("RLOAD"), None),
                format!(
                    "Efficiency is not computed, because no input is picked. VIN, VG and VB are \
                     all voltage sources that are not periodic, so any of them could be the \
                     input. {pick_input} The load, RLOAD, absorbs 49.68 µW."
                ),
            ),
            (
                report(candidates(&[]), candidates(&[]), None),
                "Efficiency is not computed, because neither an input nor a load is picked. \
                 The circuit has no voltage source that is not periodic to take as the input. \
                 The circuit has no current source and no resistor named RLOAD to take as the \
                 load. To pick them, add .options effinput=<source> effload=<device> to the \
                 design's Added lines in the Netlist workspace."
                    .to_owned(),
            ),
            (
                report(device("VDD"), device("RLOAD"), None),
                "Efficiency is not computed, because the input, VDD, delivers 54.45 µW, no more \
                 than the capacitors and inductors take up over the window. The load, RLOAD, \
                 absorbs 49.68 µW."
                    .to_owned(),
            ),
        ];
        for (report, stated) in cases {
            let summary = efficiency_summary(&report);
            assert_eq!(summary, stated);
            assert!(!summary.contains("settled"), "{summary}");
        }
    }
}
