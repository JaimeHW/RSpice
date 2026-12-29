//! Time ordering of PWL data under the profile of the source card.
use super::SourceSimulator;
use crate::Value;

/// How a source reads a table of authored PWL times and levels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PwlDataRule {
    /// Keep inline jumps and require strictly increasing file timestamps.
    #[default]
    Native,
    /// Require strictly increasing, nonnegative inline times. Repair tables
    /// from files by skipping backwards rows and averaging equal times.
    Ltspice,
    /// Average each run that lies within the first timestamp's tolerance.
    Qspice,
}

impl PwlDataRule {
    pub(crate) fn from_profile(profile: Option<SourceSimulator>) -> Self {
        match profile {
            Some(SourceSimulator::Ltspice) => Self::Ltspice,
            Some(SourceSimulator::Qspice) => Self::Qspice,
            _ => Self::Native,
        }
    }

    /// Apply the profile to a finite file table in source order, before
    /// scaling. QSPICE reads inline points by the same rule.
    #[doc(hidden)]
    pub fn normalize_table(self, points: &mut Vec<(Value, Value)>) {
        if self == Self::Native {
            return;
        }
        if self == Self::Ltspice {
            let mut previous = 0.0;
            points.retain(|&(time, _)| {
                if time < previous {
                    return false;
                }
                previous = time;
                true
            });
        }

        let mut start = 0;
        let mut out = 0;
        while start < points.len() {
            let (time, level) = points[start];
            // QSPICE anchors the entire group at its first time, even
            // after a row that goes backwards. The relative term is signed.
            let tolerance = if self == Self::Qspice {
                1e-13 + 1e-9 * time
            } else {
                0.0
            };
            let mut end = start + 1;
            while end < points.len() {
                let dt = points[end].0 - time;
                if dt > 0.0 && dt >= tolerance {
                    break;
                }
                end += 1;
            }
            if end > start + 1 {
                // Average once per group, without overflowing the sum of
                // otherwise finite levels or biasing the last point.
                let mean = rspice_veriloga_runtime::arithmetic::sum_products_ratio(
                    points[start..end].iter().map(|&(_, value)| (value, 1.0)),
                    std::iter::once(((end - start) as Value, 1.0)),
                )
                .unwrap_or(Value::NAN);
                points[out] = (time, mean);
            } else if out != start {
                points[out] = (time, level);
            }
            out += 1;
            start = end;
        }
        points.truncate(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qspice_groups_follow_the_first_clock_in_each_run() {
        for time in [-1e-6, 0.0, 1e-12, 1e-6, 1.0, 1e6] {
            let tolerance = 1e-13 + 1e-9 * time;
            let mut edge: f64 = time + tolerance;
            if edge - time < tolerance {
                edge = edge.next_up();
            }
            let mut points = vec![
                (time, 4.0),
                (edge.next_down(), 8.0),
                (edge, 7.0),
                (edge.next_up(), 1.0),
            ];
            PwlDataRule::Qspice.normalize_table(&mut points);
            assert_eq!(points, [(time, 6.0), (edge, 4.0)]);
        }
    }

    #[test]
    fn ltspice_file_keeps_the_mean_of_rows_at_the_last_accepted_time() {
        let mut points = vec![
            (-1.0, 5.0),
            (0.0, 8.0),
            (1.0, Value::MAX),
            (0.0, 2.0),
            (1.0, Value::MAX),
            (1.0, -Value::MAX),
            (1.0_f64.next_up(), 3.0),
        ];
        PwlDataRule::Ltspice.normalize_table(&mut points);
        assert_eq!(
            points,
            [
                (0.0, 8.0),
                (1.0, Value::MAX / 3.0),
                (1.0_f64.next_up(), 3.0)
            ]
        );
    }
}
