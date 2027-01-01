//! What a transient its results store stopped before its stop time leaves undecided.

use rspice_core::MeasureResult;
use rspice_core::analysis::AssertionReport;
use rspice_core::netlist::measure::{
    MeasureStatement, MeasureType, TrigSpec, TriggerEvent, WhenCondition,
};
use rspice_results::cut_short::CutShort;
use rspice_results::soa_evidence::SoaRuleVerdictEvidence;

use crate::results::SimulationResult;

/// Mark the checks of `converted` that read past the last row its results store kept, when
/// the store stopped it before `stop_time`. A check that is broken already stays broken.
pub(super) fn mark_undecided(
    converted: &mut SimulationResult,
    netlist: &rspice_core::Netlist,
    stop_time: f64,
) {
    let SimulationResult::Transient {
        measurements,
        checks,
        store: Some(receipt),
        ..
    } = converted
    else {
        return;
    };
    let Some(last_time) = receipt.stopped.as_ref().and_then(|stop| stop.at) else {
        return;
    };
    if last_time >= stop_time {
        return;
    }
    for rule in &mut checks.soa {
        if rule.verdict == SoaRuleVerdictEvidence::Pass {
            rule.verdict = SoaRuleVerdictEvidence::Undecided;
        }
    }
    checks.cut_short = Some(CutShort {
        last_time,
        stop_time,
        measurements: open_measurements(&netlist.measurements, measurements, last_time),
        assertions: open_assertions(netlist, &checks.assertions, last_time),
    });
}

/// The reports of the cards whose windows do not end by `last_time`.
fn open_assertions(
    netlist: &rspice_core::Netlist,
    reports: &[AssertionReport],
    last_time: f64,
) -> Vec<usize> {
    reports
        .iter()
        .enumerate()
        .filter(|(_, report)| {
            !netlist.assertions.iter().any(|card| {
                card.name == report.name
                    && card.origin == report.origin
                    && ends_by(card.from, card.to, last_time)
            })
        })
        .map(|(index, _)| index)
        .collect()
}

/// The `.MEAS` cards that read past `last_time`, or a value of a card that does.
fn open_measurements(
    cards: &[MeasureStatement],
    results: &[MeasureResult],
    last_time: f64,
) -> Vec<String> {
    let mut open: Vec<String> = Vec::new();
    loop {
        let before = open.len();
        for result in results {
            let is_named = |name: &str| name.eq_ignore_ascii_case(&result.name);
            if open.iter().any(|name| is_named(name)) {
                continue;
            }
            let found = result.value.is_some() && result.error.is_none();
            if cards
                .iter()
                .filter(|card| is_named(&card.name))
                .any(|card| reads_past(&card.measure_type, found, last_time, &open))
            {
                open.push(result.name.clone());
            }
        }
        if open.len() == before {
            return open;
        }
    }
}

/// Whether a card reads past `last_time`. An event counted from the start that was `found`
/// stays where it is, whatever comes after.
fn reads_past(card: &MeasureType, found: bool, last_time: f64, open: &[String]) -> bool {
    let counted = |condition: &WhenCondition| condition.occurrence.number > 0;
    let settled = |event: &TrigSpec| {
        event.frac_max.is_none()
            && match &event.event {
                TriggerEvent::At(_) => true,
                TriggerEvent::When(condition) => counted(condition),
            }
    };
    match card {
        MeasureType::Delay {
            trig,
            targ,
            from,
            to,
            ..
        } => !(found && settled(trig) && settled(targ) || ends_by(*from, *to, last_time)),
        MeasureType::Find {
            at, when, from, to, ..
        }
        | MeasureType::Derivative {
            at, when, from, to, ..
        } => match (at, when) {
            (Some(at), _) => *at > last_time,
            (None, Some(condition)) => {
                !(found && counted(condition) || ends_by(*from, *to, last_time))
            }
            (None, None) => !ends_by(*from, *to, last_time),
        },
        MeasureType::When {
            condition,
            from,
            to,
            ..
        } => !(found && counted(condition) || ends_by(*from, *to, last_time)),
        MeasureType::Param { expression } => names_any(&expression.text, open),
        MeasureType::Equation {
            expression,
            from,
            to,
            ..
        } => !ends_by(*from, *to, last_time) || names_any(&expression.text, open),
        MeasureType::ErrorFunction { from, to, .. }
        | MeasureType::Min { from, to, .. }
        | MeasureType::Max { from, to, .. }
        | MeasureType::PeakToPeak { from, to, .. }
        | MeasureType::Avg { from, to, .. }
        | MeasureType::Rms { from, to, .. }
        | MeasureType::Integ { from, to, .. }
        | MeasureType::OnOff { from, to, .. }
        | MeasureType::Fourier { from, to, .. } => !ends_by(*from, *to, last_time),
        // A comparison with a file and a spectrum's figure read the whole run.
        MeasureType::FileError { .. } | MeasureType::FftMetric { .. } => true,
    }
}

/// Whether the window `from`..`to` ends by `last_time`; one without an end runs to the stop
/// time.
fn ends_by(from: Option<f64>, to: Option<f64>, last_time: f64) -> bool {
    to.is_some_and(|to| to.max(from.unwrap_or(to)) <= last_time)
}

/// Whether `expression` names one of the measurements `names`.
fn names_any(expression: &str, names: &[String]) -> bool {
    expression
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.' | '$' | '#')))
        .any(|word| names.iter().any(|name| name.eq_ignore_ascii_case(word)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A netlist's cards and the result each gave, a number unless its name says `NONE`.
    fn open_of(cards: &str) -> Vec<String> {
        let deck = format!("*\nV1 a 0 1\nR1 a 0 1k\n.tran 1u 10m\n{cards}.end\n");
        let netlist = rspice_core::Netlist::parse(&deck).expect("the deck parses");
        let results = netlist
            .measurements
            .iter()
            .map(|card| MeasureResult {
                name: card.name.clone(),
                value: (!card.name.contains("NONE")).then_some(1.0),
                raw_value: None,
                error: None,
                passed: true,
                expected: None,
                tolerance: None,
                failure_limit: None,
                failure_limit_exceeded: false,
                event_axis: None,
                units: None,
            })
            .collect::<Vec<_>>();
        open_measurements(&netlist.measurements, &results, 3.0e-3)
    }

    #[test]
    fn a_measurement_is_open_when_its_window_passes_the_last_row() {
        assert_eq!(
            open_of(
                ".meas tran whole max v(a)\n\
                 .meas tran early max v(a) from=0 to=2m\n\
                 .meas tran late max v(a) from=1m to=5m\n\
                 .meas tran first when v(a)=0.5 rise=1\n\
                 .meas tran first_none when v(a)=0.5 rise=1\n\
                 .meas tran last when v(a)=0.5 rise=last\n\
                 .meas tran there find v(a) at=1m\n\
                 .meas tran there_none find v(a) at=5m\n\
                 .meas tran twice param='2*whole'\n\
                 .meas tran half param='early/2'\n"
            ),
            ["WHOLE", "LATE", "FIRST_NONE", "LAST", "THERE_NONE", "TWICE"]
        );
    }
}
