//! Where a small-signal analysis linearizes the circuit: at its operating
//! point, or at times during one of the test's transients, each time its own
//! result.

use egui::Ui;

use rspice_simulation_contract::small_signal_at::{SmallSignalAt, parse_state_times};

use super::{choice_width, field_advisory, field_cell, hinted_input_row};
use crate::product::AnalysisInstanceId;
use crate::ui::widgets::select;

/// One of the test's transients, as the At row offers it.
#[derive(Debug, Clone)]
pub(in crate::workbench::surfaces::simulate) struct TransientChoice {
    pub(in crate::workbench::surfaces::simulate) id: AnalysisInstanceId,
    pub(in crate::workbench::surfaces::simulate) name: String,
    /// Its stop time, where that reads.
    pub(in crate::workbench::surfaces::simulate) stop: Option<f64>,
    pub(in crate::workbench::surfaces::simulate) enabled: bool,
}

const OPERATING_POINT: &str = "Operating point";

/// The At row, and while the analysis runs at a transient's times, the
/// Times row under it. Under them reads why the run would refuse those
/// times, `refusal` first where the caller knows one.
pub(super) fn rows(
    ui: &mut Ui,
    at: &mut SmallSignalAt,
    transients: &[TransientChoice],
    refusal: Option<&str>,
) {
    let chosen = at.transient_times().map(|(transient, _)| transient);
    let during = |name: &str| format!("Times during {name}");
    let mut choices = vec![OPERATING_POINT.to_owned()];
    choices.extend(transients.iter().map(|transient| during(&transient.name)));
    let shown = match chosen {
        None => OPERATING_POINT.to_owned(),
        Some(id) => transients
            .iter()
            .find(|transient| Some(transient.id) == id)
            .map_or_else(
                || "Times during a transient".to_owned(),
                |transient| during(&transient.name),
            ),
    };
    let hover = if transients.is_empty() {
        "The operating point. Add a transient to the test to run at times during it."
    } else {
        "The operating point, or times during one of the test's transients, each time \
         its own result."
    };
    let picked = field_cell(ui, "At", Some(hover), |ui| {
        let salt = format!("analysis-field-{}-at", ui.id().value());
        let width = choice_width(ui, &choices);
        select(ui, &salt, "At", &shown, &choices, width)
    });
    if let Some(index) = picked {
        *at = match index.checked_sub(1).and_then(|index| transients.get(index)) {
            None => SmallSignalAt::OperatingPoint,
            Some(transient) => SmallSignalAt::TransientTimes {
                transient: Some(transient.id),
                times: match at {
                    SmallSignalAt::TransientTimes { times, .. } => std::mem::take(times),
                    SmallSignalAt::OperatingPoint => String::new(),
                },
            },
        };
    }
    let SmallSignalAt::TransientTimes { transient, times } = at else {
        return;
    };
    hinted_input_row(
        ui,
        "Times",
        times,
        "Times during the transient, separated by spaces or commas, each later \
         than the one before it: 1m 2.5m.",
    );
    let chosen = transients
        .iter()
        .find(|choice| Some(choice.id) == *transient);
    if let Some(reason) = refusal
        .map(str::to_owned)
        .or_else(|| times_refusal(chosen, transient.is_some(), times))
    {
        field_advisory(ui, &reason);
    }
}

/// Why the run would refuse these times, as a sentence.
fn times_refusal(chosen: Option<&TransientChoice>, named: bool, times: &str) -> Option<String> {
    let Some(transient) = chosen else {
        return Some(if named {
            "The transient it runs at is no longer in the test.".to_owned()
        } else {
            "Choose the transient whose times it runs at.".to_owned()
        });
    };
    if !transient.enabled {
        return Some(format!(
            "{} is not enabled, so the run has no states of it to read.",
            transient.name
        ));
    }
    let times = match parse_state_times(times) {
        Ok(times) => times,
        Err(error) => return Some(sentence(&error)),
    };
    let stop = transient.stop?;
    times.iter().find(|time| **time > stop).map(|past| {
        format!(
            "{} is past {}'s stop time of {}.",
            time_text(*past),
            transient.name,
            time_text(stop)
        )
    })
}

/// `clause` as a sentence: a capital first letter and a full stop.
fn sentence(clause: &str) -> String {
    let mut characters = clause.chars();
    characters.next().map_or_else(String::new, |first| {
        format!("{}{}.", first.to_uppercase(), characters.as_str())
    })
}

fn time_text(time_s: f64) -> String {
    rspice_results::number_format::fmt_si_significant(time_s, "s", 4)
}
