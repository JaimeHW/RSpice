//! Where a small-signal analysis linearizes the circuit: at its own operating
//! point, or at chosen times during one of the test's transients (Spectre's
//! `actimes`).

use rspice_vocabulary::product::AnalysisInstanceId;
use serde::{Deserialize, Serialize};

/// The state an AC, noise, pole-zero or AC sensitivity analysis linearizes
/// around.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SmallSignalAt {
    /// The analysis's own operating point.
    #[default]
    OperatingPoint,
    /// The state of `transient` at each of `times`, each its own result.
    TransientTimes {
        /// The transient whose run the states are read from; `None` until
        /// one is chosen.
        transient: Option<AnalysisInstanceId>,
        /// The times as typed: SI values separated by commas, semicolons or
        /// spaces.
        times: String,
    },
}

impl SmallSignalAt {
    #[must_use]
    pub const fn is_operating_point(&self) -> bool {
        matches!(self, Self::OperatingPoint)
    }

    /// The transient and its times, when the analysis reads transient states.
    #[must_use]
    pub fn transient_times(&self) -> Option<(Option<AnalysisInstanceId>, &str)> {
        match self {
            Self::OperatingPoint => None,
            Self::TransientTimes { transient, times } => Some((*transient, times.as_str())),
        }
    }

    /// Read the transient `of` gives for the one chosen, as a copy of the
    /// analysis reads the copy of its transient; none where it gives none.
    pub fn follow_transient(
        &mut self,
        of: impl FnOnce(AnalysisInstanceId) -> Option<AnalysisInstanceId>,
    ) {
        if let Self::TransientTimes { transient, .. } = self {
            *transient = transient.and_then(of);
        }
    }

    /// Run at the same times of `chosen`.
    pub fn choose_transient(&mut self, chosen: AnalysisInstanceId) {
        if let Self::TransientTimes { transient, .. } = self {
            *transient = Some(chosen);
        }
    }

    /// Why the setting cannot run as written, before any transient is read.
    pub fn configuration_error(&self) -> Option<String> {
        self.refusal().map(|refusal| refusal.reason)
    }

    /// [`Self::configuration_error`] at the row of the form that holds it:
    /// At while no transient is chosen, else Times.
    #[must_use]
    pub fn refusal(&self) -> Option<crate::field_refusal::FieldRefusal> {
        use crate::field_refusal::FieldRefusal;
        let (transient, times) = self.transient_times()?;
        if transient.is_none() {
            return Some(FieldRefusal::at(
                "At",
                "choose the transient whose times it runs at",
            ));
        }
        parse_state_times(times)
            .err()
            .map(|reason| FieldRefusal::at("Times", reason))
    }
}

/// The times of a small-signal analysis read during a transient, in seconds:
/// at least one, each finite and not negative, in increasing order.
pub fn parse_state_times(text: &str) -> Result<Vec<f64>, String> {
    let mut times = Vec::new();
    for word in text
        .split(|ch: char| ch == ',' || ch == ';' || ch.is_whitespace())
        .filter(|word| !word.is_empty())
    {
        let time = crate::options::parse_si_value(word)
            .map_err(|error| format!("time {word} does not read: {error}"))?;
        if !time.is_finite() || time < 0.0 {
            return Err(format!("time {word} must not be negative"));
        }
        if let Some(previous) = times.last()
            && time <= *previous
        {
            return Err(format!(
                "times must increase; {word} does not follow the time before it"
            ));
        }
        times.push(time);
    }
    if times.is_empty() {
        return Err("give at least one time".to_owned());
    }
    Ok(times)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_in_increasing_order_and_anything_else_says_why() {
        assert_eq!(parse_state_times("1.2m, 3m").unwrap(), vec![1.2e-3, 3e-3]);
        assert_eq!(
            parse_state_times("0 5u;10u").unwrap(),
            vec![0.0, 5e-6, 1e-5]
        );
        for (text, reason) in [
            ("", "at least one"),
            ("3m, 1m", "must increase"),
            ("1m 1m", "must increase"),
            ("-1m", "negative"),
            ("soon", "does not read"),
        ] {
            let error = parse_state_times(text).expect_err(text);
            assert!(error.contains(reason), "{text}: {error}");
        }
    }

    #[test]
    fn a_transient_must_be_chosen() {
        let at = SmallSignalAt::TransientTimes {
            transient: None,
            times: "1m".to_owned(),
        };
        assert!(
            at.configuration_error()
                .unwrap()
                .contains("choose the transient")
        );
        assert_eq!(SmallSignalAt::OperatingPoint.configuration_error(), None);
    }
}
