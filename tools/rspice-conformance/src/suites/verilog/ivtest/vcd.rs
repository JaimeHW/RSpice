//! Compare physical waveforms independently of VCD identifier allocation.

use std::collections::BTreeMap;

use rspice_core::io::{VcdDocument, VcdSignal, parse_vcd_bytes_with_end_tick};

// Preserve the boundaries between scope components. An escaped "." in a
// name must not turn one signal into a different, nested signal.
type Name<'a> = (&'a [String], &'a str);
type Signals<'a> = BTreeMap<Name<'a>, (Name<'a>, &'a VcdSignal)>;

fn signals(document: &VcdDocument) -> Result<Signals<'_>, String> {
    let mut names = BTreeMap::new();
    for signal in &document.signals {
        let paths = signal
            .variables
            .iter()
            .map(|var| (var.scope.as_slice(), var.name.as_str()));
        let canonical = paths.clone().min().ok_or("unbound identifier")?;
        for path in paths {
            if names.insert(path, (canonical, signal)).is_some() {
                return Err(format!("duplicate variable {path:?}"));
            }
        }
    }
    if names.is_empty() {
        return Err("no VCD variables".into());
    }
    Ok(names)
}

pub(super) fn compare(actual: &str, expected: &str) -> Result<(), String> {
    let parse = |side: &str, text: &str| {
        parse_vcd_bytes_with_end_tick(text.as_bytes(), Default::default())
            .map_err(|error| format!("invalid {side} VCD: {error}"))
    };
    let (a, a_end) = parse("produced", actual)?;
    let (b, b_end) = parse("gold", expected)?;
    // A tick and a time unit in femtoseconds each fit in u64, including
    // the largest VCD unit (100 s). Never round through binary64.
    let a_fs = |tick: u64| u128::from(tick) * u128::from(a.timescale.femtoseconds());
    let b_fs = |tick: u64| u128::from(tick) * u128::from(b.timescale.femtoseconds());
    if a_fs(a_end) != b_fs(b_end) {
        return Err(format!(
            "ends at {} fs, expected {} fs",
            a_fs(a_end),
            b_fs(b_end)
        ));
    }
    let a_off = a.dump_off.iter().map(|d| (a_fs(d.start), d.end.map(a_fs)));
    let b_off = b.dump_off.iter().map(|d| (b_fs(d.start), d.end.map(b_fs)));
    if !a_off.eq(b_off) {
        return Err("different dump-off intervals".into());
    }
    let actual = signals(&a)?;
    let expected = signals(&b)?;
    if actual.len() != expected.len() {
        return Err(format!(
            "{} variables, expected {}",
            actual.len(),
            expected.len()
        ));
    }
    for (path, (canonical, gold)) in expected {
        let Some(&(alias, signal)) = actual.get(&path) else {
            return Err(format!("missing variable {path:?}"));
        };
        if canonical != alias {
            return Err(format!("different aliases of {path:?}"));
        }
        if path != canonical {
            continue;
        }
        if (signal.kind, signal.width) != (gold.kind, gold.width) {
            return Err(format!(
                "{path:?} is {:?}[{}], expected {:?}[{}]",
                signal.kind, signal.width, gold.kind, gold.width
            ));
        }
        if signal.changes.len() != gold.changes.len() {
            return Err(format!(
                "{path:?} has {} changes, expected {}",
                signal.changes.len(),
                gold.changes.len()
            ));
        }
        // Different signals may be dumped in either order at one instant.
        // Successive changes on the same signal must stay in order.
        for (index, (x, y)) in signal.changes.iter().zip(&gold.changes).enumerate() {
            if x.value != y.value || a_fs(x.tick) != b_fs(y.tick) {
                return Err(format!(
                    "{path:?} differs at change {} ({} fs against {} fs)",
                    index + 1,
                    a_fs(x.tick),
                    b_fs(y.tick)
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOLD: &str = "$date yesterday $end $version oracle $end $timescale 1s $end \
        $scope module top $end $var wire 1 ! x $end $var wire 1 ! z $end \
        $var wire 2 ? y $end $upscope $end $enddefinitions $end \
        $dumpvars x! b0 ? $end #2 0! 1! b1x ? #4 z! #8";

    fn check(a: &str, b: &str, equal: bool) {
        for (left, right) in [(a, b), (b, a)] {
            let result = compare(left, right);
            assert_eq!(result.is_ok(), equal, "{result:?} on {left} vs {right}");
        }
    }

    #[test]
    fn tick_rescaling_and_aliases_preserve_all_physical_observations() {
        let ps = GOLD
            .replace("1s", "1ps")
            .replace("#2", "#2000000000000")
            .replace("#4", "#4000000000000")
            .replace("#8", "#8000000000000")
            .replace("! x $end $var wire 1 ! z", "! z $end $var wire 1 ! x")
            .replace("0! 1! b1x ?", "b1x ? 0! 1!")
            .replace('!', "#")
            .replace("yesterday", "today")
            .replace("oracle", "simulator");
        check(GOLD, &ps, true);
        check(GOLD, &ps.replace("#4000000000000", "#4000000000001"), false);
    }

    #[test]
    fn altered_timelines_signals_or_alias_groups_do_not_match() {
        for (old, new) in [
            ("1s", "1ps"),
            ("#8", "#7"),
            ("#8", ""),
            ("#2", "#3"),
            ("0! 1!", "1! 0!"),
            ("z!", "x!"),
            ("b1x", "b0x"),
            ("b1x", "b111"),
            ("wire 2", "wire 3"),
            ("module top", "module tb"),
            ("! z", "! x"),
            ("! z", "% z"),
            ("? y", "? other"),
            ("z!", "z~"),
            ("#4", "#4 $dumpoff $end"),
        ] {
            check(GOLD, &GOLD.replace(old, new), false);
        }
        let late = GOLD.replace("#8", "#9007199254740992");
        check(&late, &GOLD.replace("#8", "#9007199254740993"), false);
    }
}
