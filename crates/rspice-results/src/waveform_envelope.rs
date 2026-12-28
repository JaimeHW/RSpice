//! How far a waveform departs from a reference that may also be moved along
//! X: every sample of either held against the nearest value the other takes
//! within the allowed skew.
//!
//! Each waveform's samples are gone through once in order, with the stretch of
//! the other the skew reaches sliding along beside them, so the time it takes
//! grows with the number of samples and no faster. Between its samples a
//! waveform is read as [`crate::waveform_walk`] reads it.

use std::borrow::Cow;
use std::collections::VecDeque;

use crate::waveform_walk::{Curve, between, short_way, value_at};

/// What two waveforms are held against each other by.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EnvelopeRule {
    /// How far along X a value of one may lie from the other's.
    pub skew: f64,
    /// The stretch of X compared, its ends among it; all of it without one.
    pub window: Option<(f64, f64)>,
    /// Whether the values are angles in degrees, where 180 and -180 are one
    /// value.
    pub degrees: bool,
}

/// How far the two are apart at one sample of either.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Departure {
    pub x: f64,
    /// The distance from the nearest value the other waveform takes within
    /// the skew.
    pub difference: f64,
    /// The distance allowed there.
    pub allowed: f64,
}

/// How two waveforms compare.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Envelope {
    /// The largest departure, the first place of it; `None` where the two
    /// share no stretch of X.
    pub largest: Option<Departure>,
    /// The departure furthest past what is allowed, when one is.
    pub outside: Option<Departure>,
    /// Whether each waveform reaches every sample of the other that is
    /// compared.
    pub covered: bool,
}

/// The end of the compared window that one waveform does not reach.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PastEnd {
    /// Whether it is the baseline that does not.
    pub baseline: bool,
    pub x: f64,
}

/// Hold `candidate` and `baseline` against each other. `allowed` gives how far
/// apart they may be where the baseline has a value. Both are finite, on axes
/// that ascend strictly.
///
/// # Errors
/// The window reaches past one of them.
pub fn envelope(
    candidate: Curve<'_>,
    baseline: Curve<'_>,
    rule: EnvelopeRule,
    allowed: impl Fn(f64) -> f64,
) -> Result<Envelope, PastEnd> {
    let mut found = Envelope {
        largest: None,
        outside: None,
        covered: true,
    };
    let mut note = |at: Departure| {
        if found
            .largest
            .is_none_or(|largest| at.difference > largest.difference)
        {
            found.largest = Some(at);
        }
        let excess = |at: &Departure| at.difference - at.allowed;
        if at.difference > at.allowed
            && found
                .outside
                .is_none_or(|outside| excess(&at) > excess(&outside))
        {
            found.outside = Some(at);
        }
    };
    let mut covered = true;
    for (own, other, own_is_baseline) in [(baseline, candidate, true), (candidate, baseline, false)]
    {
        let mut reach = Reach::new(other, rule);
        for_samples(own, rule, |x, y| match reach.around(x) {
            Some(range) => {
                let (difference, matched) = apart(y, (range.least, range.greatest), rule.degrees);
                note(Departure {
                    x,
                    difference,
                    allowed: allowed(if own_is_baseline {
                        y
                    } else {
                        matched - range.turned
                    }),
                });
            }
            None => covered = false,
        })
        .map_err(|x| PastEnd {
            baseline: own_is_baseline,
            x,
        })?;
    }
    found.covered = covered;
    Ok(found)
}

/// Give `sample` every sample of `curve` the rule compares, in order, with
/// the values at the window's ends among them; the end it has no value at is
/// the error.
fn for_samples(
    curve: Curve<'_>,
    rule: EnvelopeRule,
    mut sample: impl FnMut(f64, f64),
) -> Result<(), f64> {
    let Some((start, end)) = rule.window else {
        curve
            .x
            .iter()
            .zip(curve.y)
            .for_each(|(x, y)| sample(*x, *y));
        return Ok(());
    };
    let first = value_at(curve, start, rule.degrees).ok_or(start)?;
    let last = value_at(curve, end, rule.degrees).ok_or(end)?;
    sample(start, first);
    let from = curve.x.partition_point(|x| *x <= start);
    let to = curve.x.partition_point(|x| *x < end).max(from);
    for index in from..to {
        sample(curve.x[index], curve.y[index]);
    }
    if end > start {
        sample(end, last);
    }
    Ok(())
}

/// The values a waveform takes within the skew of one X.
struct Range {
    least: f64,
    greatest: f64,
    /// How far an angle's turns have been wound on from what the waveform
    /// holds there: whole turns, and zero for anything else.
    turned: f64,
}

/// The least and the greatest value a waveform takes within the skew of an X
/// that only moves forward.
struct Reach<'a> {
    curve: Curve<'a>,
    /// The values, an angle's without its turns: each the short way from the
    /// one before.
    y: Cow<'a, [f64]>,
    skew: f64,
    /// The first sample at or past the near end, and the first past the far
    /// one.
    near: usize,
    far: usize,
    /// The samples between them that can still be the least, or the greatest,
    /// in order along X.
    least: VecDeque<usize>,
    greatest: VecDeque<usize>,
}

impl<'a> Reach<'a> {
    fn new(curve: Curve<'a>, rule: EnvelopeRule) -> Self {
        let y = if rule.degrees {
            let mut held = None;
            Cow::Owned(
                curve
                    .y
                    .iter()
                    .map(|angle| {
                        let turned = held.map_or(*angle, |last| last + short_way(angle - last));
                        held = Some(turned);
                        turned
                    })
                    .collect(),
            )
        } else {
            Cow::Borrowed(curve.y)
        };
        Self {
            curve,
            y,
            skew: rule.skew,
            near: 0,
            far: 0,
            least: VecDeque::new(),
            greatest: VecDeque::new(),
        }
    }

    /// The values taken within the skew of `x`; `None` where the waveform
    /// does not reach there.
    fn around(&mut self, x: f64) -> Option<Range> {
        let axis = self.curve.x;
        let (first, last) = (*axis.first()?, *axis.last()?);
        let (from, to) = (x - self.skew, x + self.skew);
        if to < first || from > last {
            return None;
        }
        let (from, to) = (from.max(first), to.min(last));
        let y = &self.y;
        while let Some(at) = axis.get(self.far)
            && *at <= to
        {
            while self
                .least
                .back()
                .is_some_and(|held| y[*held] >= y[self.far])
            {
                self.least.pop_back();
            }
            while self
                .greatest
                .back()
                .is_some_and(|held| y[*held] <= y[self.far])
            {
                self.greatest.pop_back();
            }
            self.least.push_back(self.far);
            self.greatest.push_back(self.far);
            self.far += 1;
        }
        while axis[self.near] < from {
            self.near += 1;
        }
        for held in [&mut self.least, &mut self.greatest] {
            while held.front().is_some_and(|index| *index < self.near) {
                held.pop_front();
            }
        }
        let curve = Curve {
            y: &self.y,
            ..self.curve
        };
        let value = |next: usize, x: f64| match axis.get(next) {
            Some(at) if *at == x => curve.y[next],
            _ => between(curve, next, x, false),
        };
        let start = value(self.near, from);
        let end = match self.far.checked_sub(1) {
            Some(before) if axis[before] == to => curve.y[before],
            _ => value(self.far, to),
        };
        let (mut least, mut greatest) = (start.min(end), start.max(end));
        if let (Some(low), Some(high)) = (self.least.front(), self.greatest.front()) {
            least = least.min(curve.y[*low]);
            greatest = greatest.max(curve.y[*high]);
        }
        Some(Range {
            least,
            greatest,
            turned: curve.y[self.near] - self.curve.y[self.near],
        })
    }
}

/// How far `value` lies outside the values from `low` to `high` the other
/// waveform takes, and the one of them it is nearest.
fn apart(value: f64, (low, high): (f64, f64), degrees: bool) -> (f64, f64) {
    if degrees {
        let past = (value - low).rem_euclid(360.0);
        let span = high - low;
        if past <= span {
            (0.0, low + past)
        } else if past - span <= 360.0 - past {
            (past - span, high)
        } else {
            (360.0 - past, low)
        }
    } else if value < low {
        (low - value, low)
    } else if value > high {
        (value - high, high)
    } else {
        (0.0, value)
    }
}

#[cfg(test)]
mod tests;
