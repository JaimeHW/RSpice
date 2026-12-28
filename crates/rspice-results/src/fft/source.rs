//! The signal a spectrum or an eye is made of.

use crate::calculator::retained::operand_unit;
use crate::waveform::RetainedWaveform;

/// The signal of `waveforms`, in the order the run saved them, that a
/// spectrum or an eye reads where the reader named none: the first voltage
/// `plotted`, else the first signal plotted, else the first voltage saved,
/// else the first signal.
///
/// A signal is a voltage by the unit its samples are in. A deck saves a node
/// under its bare name, which says nothing of what it is.
#[must_use]
pub fn default_signal<W: AsRef<RetainedWaveform>>(
    waveforms: &[W],
    plotted: impl Fn(&W) -> bool,
) -> Option<&W> {
    let saved = || waveforms.iter().filter(|waveform| holds_a_record(waveform));
    let voltage = |waveform: &&W| in_unit(waveform, "V");
    let mut first_plotted = None;
    saved()
        .filter(|waveform| plotted(waveform))
        .find(|waveform| {
            first_plotted.get_or_insert(*waveform);
            voltage(waveform)
        })
        .or(first_plotted)
        .or_else(|| saved().find(voltage))
        .or_else(|| saved().next())
}

/// The signal of `waveforms` known as `named`, else the one of the same node
/// or part under another spelling, `out` for `V(out)`, a voltage first unless
/// `named` says it is something else. With no such signal, or none named, it
/// is the [`default_signal`] of a run nothing is plotted of.
#[must_use]
pub fn named_signal<'a, W: AsRef<RetainedWaveform>>(
    waveforms: &'a [W],
    named: Option<&str>,
) -> Option<&'a W> {
    let saved = || waveforms.iter().filter(|waveform| holds_a_record(waveform));
    let of_that_name = named.and_then(|named| {
        let called = |waveform: &&W| waveform.as_ref().name.eq_ignore_ascii_case(named);
        saved().find(called).or_else(|| {
            let quantity = operand_unit(named, None).unwrap_or_else(|| "V".to_owned());
            saved()
                .filter(|waveform| {
                    read_of(&waveform.as_ref().name).eq_ignore_ascii_case(read_of(named))
                })
                .min_by_key(|waveform| !in_unit(waveform, &quantity))
        })
    });
    of_that_name.or_else(|| default_signal(waveforms, |_| false))
}

/// Whether there is anything to read of `waveform`. One whose record is
/// short or malformed stays, for its sheet to say what is wrong with it.
fn holds_a_record<W: AsRef<RetainedWaveform>>(waveform: &W) -> bool {
    let waveform = waveform.as_ref();
    !waveform.x.is_empty() || !waveform.y.is_empty()
}

fn in_unit<W: AsRef<RetainedWaveform>>(waveform: &W, unit: &str) -> bool {
    let waveform = waveform.as_ref();
    operand_unit(&waveform.name, Some(waveform)).as_deref() == Some(unit)
}

/// The node or the part a signal is read of: `out` of `V(out)` and of `out`.
fn read_of(name: &str) -> &str {
    let name = name.trim().trim_matches('|');
    ["v(", "i("]
        .into_iter()
        .find_map(|accessor| {
            let read = name.get(..accessor.len())?;
            let inside = name[accessor.len()..].strip_suffix(')')?;
            read.eq_ignore_ascii_case(accessor).then(|| inside.trim())
        })
        .unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(name: &str, unit: &str) -> RetainedWaveform {
        RetainedWaveform::new(name, vec![0.0, 1.0], vec![0.0, 1.0]).with_unit(unit)
    }

    /// A deck saves its nodes under their bare names, after the currents of
    /// its parts or before them.
    #[test]
    fn a_decks_node_is_a_voltage_by_its_unit() {
        let run = [saved("I(C1)", "A"), saved("IN", "V"), saved("OUT", "V")];
        let name = |found: Option<&RetainedWaveform>| found.map(|found| found.name.clone());
        let plotted = |names: &'static [&'static str]| {
            name(default_signal(&run, |waveform| {
                names.contains(&waveform.name.as_str())
            }))
        };
        assert_eq!(plotted(&["OUT"]).as_deref(), Some("OUT"));
        assert_eq!(plotted(&["I(C1)", "OUT"]).as_deref(), Some("OUT"));
        assert_eq!(plotted(&["I(C1)"]).as_deref(), Some("I(C1)"));
        assert_eq!(plotted(&[]).as_deref(), Some("IN"));

        // Named as a run of a drawing names it, it is the same node.
        assert_eq!(
            name(named_signal(&run, Some("V(out)"))).as_deref(),
            Some("OUT")
        );
        assert_eq!(
            name(named_signal(&run, Some("I(C1)"))).as_deref(),
            Some("I(C1)")
        );
        assert_eq!(
            name(named_signal(&run, Some("c1"))).as_deref(),
            Some("I(C1)")
        );
        assert_eq!(
            name(named_signal(&run, Some("gone"))).as_deref(),
            Some("IN")
        );
        assert_eq!(name(named_signal(&run, None)).as_deref(), Some("IN"));
    }

    /// The first letter of a node may take three bytes.
    #[test]
    fn a_node_named_in_chinese_is_read_like_any_other() {
        let node = "\u{8f93}\u{51fa}";
        for saved_as in [node.to_owned(), format!("V({node})")] {
            let run = [saved("I(C1)", "A"), saved(&saved_as, "V")];
            let found = [
                default_signal(&run, |_| true),
                named_signal(&run, Some(node)),
                named_signal(&run, Some(&format!("v({node})"))),
            ];
            for signal in found {
                assert_eq!(signal.map(|signal| signal.name.as_str()), Some(&*saved_as));
            }
        }
    }
}
