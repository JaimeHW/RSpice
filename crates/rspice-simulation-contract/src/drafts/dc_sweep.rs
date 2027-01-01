//! What a DC sweep's form holds, read by the spacing chosen and by what is
//! swept: each field that is wrong is refused under the label its row shows,
//! and a field the chosen spacing does not show is not read.

use super::DcSetup;
use crate::config::{
    DcAxisMode, DcOuterSweep, DcSweepConfig, DcSweepModes, sweeps_an_independent_source,
};
use crate::field_refusal::{FieldRefusal, Refusals};
use crate::spice_value::parse_spice_value_checked;

/// The rows one axis of the sweep is drawn in, by label, and what a sentence
/// calls its range.
struct AxisRows {
    source: &'static str,
    spacing: &'static str,
    values: &'static str,
    start: &'static str,
    stop: &'static str,
    step: &'static str,
    per_decade: &'static str,
    per_octave: &'static str,
    /// What the sentence of a value that does not read calls the start, the
    /// stop and the step.
    named: [&'static str; 3],
    /// Said of an axis that names nothing to step.
    unnamed: &'static str,
}

const FIRST: AxisRows = AxisRows {
    source: "Source",
    spacing: "Spacing",
    values: "Values",
    start: "Start",
    stop: "Stop",
    step: "Step",
    per_decade: "Points per decade",
    per_octave: "Points per octave",
    named: ["start", "stop", "step"],
    unnamed: NO_SWEPT_NAME,
};

const NESTED: AxisRows = AxisRows {
    source: "Source 2",
    spacing: "Spacing 2",
    values: "Values 2",
    start: "Start 2",
    stop: "Stop 2",
    step: "Step 2",
    per_decade: "Points per decade 2",
    per_octave: "Points per octave 2",
    named: ["nested start", "nested stop", "nested step"],
    unnamed: NO_NESTED_NAME,
};

/// Said of a DC sweep that names nothing to step.
pub const NO_SWEPT_NAME: &str = "needs something to sweep";

/// Said of a nested sweep that names nothing to step.
pub const NO_NESTED_NAME: &str = "needs something to step in its second sweep";

/// One axis as its rows hold it.
struct TypedAxis<'a> {
    source: &'a str,
    /// 0 = linear, 1 = ordered list, 2 = decade, 3 = octave.
    mode: usize,
    start: &'a str,
    stop: &'a str,
    step: &'a str,
    values: &'a str,
    points: &'a str,
}

impl TypedAxis<'_> {
    /// The axis the rows `rows` hold, each row that is wrong refused.
    fn read(&self, rows: &AxisRows, refused: &mut Refusals) -> DcOuterSweep {
        let source = self.source.trim().to_owned();
        if source.is_empty() {
            refused.refuse(rows.source, rows.unnamed);
        }
        let (mode, [start, stop, step]) = match self.mode {
            0 => self.read_linear(rows, refused),
            1 => self.read_list(rows, refused),
            2 | 3 => self.read_graded(rows, refused),
            _ => {
                refused.refuse(rows.spacing, "choose a spacing");
                (DcAxisMode::Linear, [0.0; 3])
            }
        };
        DcOuterSweep {
            source,
            start,
            stop,
            step,
            mode,
        }
    }

    fn read_linear(&self, rows: &AxisRows, refused: &mut Refusals) -> (DcAxisMode, [f64; 3]) {
        let [start, stop] = self.read_ends(rows, refused);
        let step = refused.value(rows.step, rows.named[2], self.step);
        if step == Some(0.0) {
            refused.refuse(rows.step, format!("{} must not be 0", rows.step));
        }
        if let (Some(start), Some(stop), Some(step)) = (start, stop, step)
            && start != stop
            && (stop - start).signum() != step.signum()
        {
            let side = if stop < start { "below" } else { "above" };
            refused.refuse(
                rows.step,
                format!(
                    "{} must be {side} 0, as {} is {side} {}",
                    rows.step, rows.stop, rows.start
                ),
            );
        }
        let range = [start, stop, step].map(Option::unwrap_or_default);
        (DcAxisMode::Linear, range)
    }

    fn read_list(&self, rows: &AxisRows, refused: &mut Refusals) -> (DcAxisMode, [f64; 3]) {
        let values = self
            .values
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .filter(|value| !value.is_empty())
            .map_while(|value| {
                parse_spice_value_checked(value)
                    .map_err(|error| refused.refuse(rows.values, format!("values: {error}")))
                    .ok()
            })
            .collect::<Vec<_>>();
        let ends = match values.as_slice() {
            [] => {
                refused.refuse(rows.values, "values: enter at least one, as in 0 1 2.");
                [0.0; 3]
            }
            [first, .., last] => [*first, *last, 0.0],
            [only] => [*only, *only, 0.0],
        };
        (DcAxisMode::List { values }, ends)
    }

    fn read_graded(&self, rows: &AxisRows, refused: &mut Refusals) -> (DcAxisMode, [f64; 3]) {
        let [start, stop] = self.read_ends(rows, refused);
        let (points, interval) = if self.mode == 2 {
            (rows.per_decade, "decades")
        } else {
            (rows.per_octave, "octaves")
        };
        if start.is_some_and(|start| start <= 0.0) {
            refused.refuse(
                rows.start,
                format!("{} must be above 0 to step by {interval}", rows.start),
            );
        } else if let (Some(start), Some(stop)) = (start, stop)
            && stop < start
        {
            refused.refuse(
                rows.stop,
                format!("{} must not be below {}", rows.stop, rows.start),
            );
        }
        let count = self.points.trim().parse::<usize>().unwrap_or_default();
        if count == 0 {
            refused.refuse(
                points,
                format!(
                    "{points} must be a whole number above 0, not '{}'",
                    self.points.trim()
                ),
            );
        }
        let mode = if self.mode == 2 {
            DcAxisMode::Decade {
                points_per_decade: count,
            }
        } else {
            DcAxisMode::Octave {
                points_per_octave: count,
            }
        };
        let [start, stop] = [start, stop].map(Option::unwrap_or_default);
        (mode, [start, stop, 0.0])
    }

    fn read_ends(&self, rows: &AxisRows, refused: &mut Refusals) -> [Option<f64>; 2] {
        [
            refused.value(rows.start, rows.named[0], self.start),
            refused.value(rows.stop, rows.named[1], self.stop),
        ]
    }
}

/// Whether two axes name one thing to step. The temperature has two names.
fn same_source(first: &str, second: &str) -> bool {
    is_temperature(first) && is_temperature(second) || first.eq_ignore_ascii_case(second)
}

fn is_temperature(name: &str) -> bool {
    name.eq_ignore_ascii_case("TEMP") || name.eq_ignore_ascii_case("TEMPER")
}

impl DcSetup {
    /// Every field of the sweep that is wrong, each at the row that shows it.
    #[must_use]
    pub fn field_refusals(&self) -> Vec<FieldRefusal> {
        let mut refused = Refusals::default();
        self.read(&mut refused);
        refused.into_vec()
    }

    pub fn to_config(&self) -> Result<DcSweepConfig, String> {
        let mut refused = Refusals::default();
        let config = self.read(&mut refused);
        let config = refused.first(config)?;
        config.validate().map_err(|errors| errors.join("; "))?;
        Ok(config)
    }

    fn read(&self, refused: &mut Refusals) -> DcSweepConfig {
        let first = TypedAxis {
            source: &self.source,
            mode: self.mode,
            start: &self.start,
            stop: &self.stop,
            step: &self.step,
            values: &self.values,
            points: &self.points,
        }
        .read(&FIRST, refused);
        let nested = self.nested.then(|| {
            TypedAxis {
                source: &self.source2,
                mode: self.mode2,
                start: &self.start2,
                stop: &self.stop2,
                step: &self.step2,
                values: &self.values2,
                points: &self.points2,
            }
            .read(&NESTED, refused)
        });
        if let Some(nested) = &nested
            && !nested.source.is_empty()
            && same_source(&first.source, &nested.source)
        {
            // A temperature has no row for its name: the one that chooses it
            // is the wrong one.
            let row = if is_temperature(&nested.source) {
                "Sweep 2"
            } else {
                NESTED.source
            };
            refused.refuse(
                row,
                format!(
                    "the nested sweep must step something other than {}",
                    first.source
                ),
            );
        }
        if self.hysteresis {
            self.read_retrace(&first, refused);
        }
        DcSweepConfig {
            source: first.source,
            start: first.start,
            stop: first.stop,
            step: first.step,
            hysteresis: self.hysteresis,
            modes: DcSweepModes {
                primary: first.mode,
            },
            outer: nested.into_iter().collect(),
        }
    }

    /// What a sweep out and back cannot do, at its switch.
    fn read_retrace(&self, first: &DcOuterSweep, refused: &mut Refusals) {
        const ROW: &str = "Bidirectional";
        let one_value = match &first.mode {
            DcAxisMode::List { values } => values.len() < 2,
            _ => first.start == first.stop,
        };
        if self.nested {
            refused.refuse(
                ROW,
                "Bidirectional is for a sweep without a nested one; switch one of the two off",
            );
        } else if !first.source.is_empty() && !sweeps_an_independent_source(&first.source) {
            refused.refuse(
                ROW,
                "Bidirectional is for a voltage or current source; sweep one or switch it off",
            );
        } else if one_value && refused.is_empty() {
            refused.refuse(ROW, "Bidirectional needs more than one value to sweep");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(setup: &DcSetup) -> Vec<(Option<&'static str>, String)> {
        setup
            .field_refusals()
            .into_iter()
            .map(|refusal| (refusal.field, refusal.reason))
            .collect()
    }

    /// Each field a spacing shows is refused at its own row, and a field it
    /// does not show is not read, on both axes alike.
    #[test]
    fn a_sweep_is_refused_by_its_spacing_at_the_row_that_is_wrong() {
        let setup = |mode: usize| DcSetup {
            source: "V1".to_owned(),
            mode,
            ..DcSetup::default()
        };
        // A step, a range and a count the chosen spacing does not show.
        let hidden = DcSetup {
            start: "low".to_owned(),
            stop: String::new(),
            step: "x".to_owned(),
            points: "0".to_owned(),
            values: "0 1 2".to_owned(),
            ..setup(1)
        };
        assert!(refused(&hidden).is_empty());
        assert!(hidden.to_config().is_ok());

        let case = |setup: DcSetup, field: &'static str, reason: &str| {
            assert_eq!(refused(&setup), [(Some(field), reason.to_owned())]);
            assert_eq!(setup.to_config().unwrap_err(), reason);
        };
        case(
            DcSetup {
                values: "0 1 x".to_owned(),
                ..setup(1)
            },
            "Values",
            "values: 'x' is not a number.",
        );
        case(
            DcSetup {
                values: " , ".to_owned(),
                ..setup(1)
            },
            "Values",
            "values: enter at least one, as in 0 1 2.",
        );
        case(
            DcSetup {
                start: "1".to_owned(),
                points: String::new(),
                ..setup(2)
            },
            "Points per decade",
            "Points per decade must be a whole number above 0, not ''",
        );
        case(
            setup(3),
            "Start",
            "Start must be above 0 to step by octaves",
        );
        case(
            DcSetup {
                start: "5".to_owned(),
                stop: "0".to_owned(),
                ..setup(0)
            },
            "Step",
            "Step must be below 0, as Stop is below Start",
        );
        case(
            DcSetup {
                source: " ".to_owned(),
                ..setup(0)
            },
            "Source",
            NO_SWEPT_NAME,
        );
        case(
            DcSetup {
                nested: true,
                source2: "V2".to_owned(),
                mode2: 3,
                start2: "4".to_owned(),
                stop2: "1".to_owned(),
                ..setup(0)
            },
            "Stop 2",
            "Stop 2 must not be below Start 2",
        );
    }

    /// The nested sweep steps something else than the first, and a sweep out
    /// and back is one source's alone.
    #[test]
    fn two_sweeps_of_one_source_and_a_retrace_of_no_source_are_refused() {
        let nested = |source: &str, source2: &str| DcSetup {
            source: source.to_owned(),
            nested: true,
            source2: source2.to_owned(),
            ..DcSetup::default()
        };
        assert!(refused(&nested("V1", "V2")).is_empty());
        assert_eq!(
            refused(&nested("V1", "v1")),
            [(
                Some("Source 2"),
                "the nested sweep must step something other than V1".to_owned()
            )]
        );
        assert_eq!(refused(&nested("TEMP", "temper"))[0].0, Some("Sweep 2"));
        for setup in [
            DcSetup {
                hysteresis: true,
                ..nested("V1", "V2")
            },
            DcSetup {
                source: "TEMP".to_owned(),
                hysteresis: true,
                ..DcSetup::default()
            },
            DcSetup {
                stop: "0".to_owned(),
                hysteresis: true,
                ..DcSetup::default()
            },
        ] {
            assert_eq!(refused(&setup)[0].0, Some("Bidirectional"));
        }
    }
}
