//! Accepted histories for generated sampled and time-domain filters.
//!
//! Models without these operators have no store. Trial snapshots contain
//! speculative work only, separate from the potentially long accepted record.
//! Persistent lanes are cold and self-describing. Their order is fixed by the
//! generated layout and exact 64-bit values never pass through a lossy cast.

use crate::transport_delay::{DelayTrial, GeneratedDelay};
use crate::zfilter::{GeneratedZi, ZiRuntimeLayout, ZiTrial};

mod slew;
mod transition;
pub use slew::GeneratedSlew;
pub use transition::GeneratedTransition;
const VERSION: f64 = 1.;

/// History taken before the corrected transition, slew and Zi timing
/// can have the right layout and still hold a premature output. Keep the
/// revision local to instances that actually own one of these filters.
const TIMING_HISTORY_VERSION: f64 = 3.;
// Earlier transition segments do not retain the slope at an interruption.
const TRANSITION_HISTORY_VERSION: f64 = 4.;

#[derive(Clone, Debug)]
pub struct GeneratedHistories {
    identity: [u32; 8],
    pub zi: Box<[GeneratedZi]>,
    pub transition: Box<[GeneratedTransition]>,
    pub slew: Box<[GeneratedSlew]>,
    pub delay: Box<[GeneratedDelay]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GeneratedHistoryTrial {
    zi: Box<[ZiTrial]>,
    transition: Box<[GeneratedTransition]>,
    slew: Box<[GeneratedSlew]>,
    delay: Box<[DelayTrial]>,
}

impl GeneratedHistories {
    pub fn new(identity: [u32; 8], zi: &[ZiRuntimeLayout]) -> Result<Self, String> {
        let zi = zi
            .iter()
            .copied()
            .map(GeneratedZi::new)
            .collect::<Result<_, _>>()?;
        Ok(Self {
            identity,
            zi,
            transition: Box::default(),
            slew: Box::default(),
            delay: Box::default(),
        })
    }

    pub fn with_delay(mut self, bounded: &[bool]) -> Self {
        self.delay = bounded
            .iter()
            .copied()
            .enumerate()
            .map(|(slot, bounded)| GeneratedDelay::new(slot, bounded))
            .collect();
        self
    }

    /// Register fixed delays whose inputs hold a discrete level between
    /// samples. The generated instance proves this from the model.
    pub fn with_sampled_delay_inputs(mut self, slots: &[usize]) -> Result<Self, String> {
        for &slot in slots {
            self.delay
                .get_mut(slot)
                .ok_or_else(|| format!("unknown sampled absdelay site {slot}"))?
                .set_sampled_input();
        }
        Ok(self)
    }

    pub fn with_slew(mut self, count: usize) -> Self {
        self.slew = (0..count).map(GeneratedSlew::new).collect();
        self
    }

    pub fn with_transition(mut self, tolerances: &[Option<f64>]) -> Result<Self, String> {
        if tolerances
            .iter()
            .flatten()
            .any(|x| !x.is_finite() || *x < 0.)
        {
            return Err("transition time tolerance must be finite and nonnegative".into());
        }
        self.transition = tolerances
            .iter()
            .copied()
            .enumerate()
            .map(|(i, t)| GeneratedTransition::new(i, t))
            .collect();
        Ok(self)
    }

    pub fn reset(&mut self) {
        for f in &mut self.transition {
            f.reset();
        }
        for f in &mut self.slew {
            f.reset();
        }
        for f in &mut self.delay {
            f.reset();
        }
        for f in &mut self.zi {
            f.reset();
        }
    }

    pub fn begin_evaluation(&mut self) {
        for f in &mut self.transition {
            f.begin_evaluation();
        }
        for f in &mut self.slew {
            f.begin_evaluation();
        }
        for f in &mut self.delay {
            f.begin_evaluation();
        }
        for f in &mut self.zi {
            f.begin_evaluation();
        }
    }

    pub fn capture_trial(&self) -> Box<GeneratedHistoryTrial> {
        Box::new(GeneratedHistoryTrial {
            transition: self.transition.clone(),
            slew: self.slew.iter().map(GeneratedSlew::capture_trial).collect(),
            delay: self
                .delay
                .iter()
                .map(GeneratedDelay::capture_trial)
                .collect(),
            zi: self.zi.iter().map(GeneratedZi::capture_trial).collect(),
        })
    }

    /// Refresh the same typed buffers after the first trial. A host can reuse
    /// this destination across models, in which case a shape change replaces
    /// the old storage before writing any new records.
    pub fn capture_trial_into(&self, dst: &mut Option<Box<GeneratedHistoryTrial>>) {
        let Some(trial) = dst.as_deref_mut().filter(|s| {
            s.zi.len() == self.zi.len()
                && s.delay.len() == self.delay.len()
                && s.slew.len() == self.slew.len()
                && s.transition.len() == self.transition.len()
        }) else {
            *dst = Some(self.capture_trial());
            return;
        };
        for (t, f) in trial.zi.iter_mut().zip(&self.zi) {
            *t = f.capture_trial();
        }
        trial.transition.clone_from_slice(&self.transition);
        for (t, f) in trial.slew.iter_mut().zip(&self.slew) {
            *t = f.capture_trial();
        }
        for (t, f) in trial.delay.iter_mut().zip(&self.delay) {
            *t = f.capture_trial();
        }
    }

    pub fn restore_trial(&mut self, trial: &GeneratedHistoryTrial) {
        self.transition.clone_from_slice(&trial.transition);
        assert_eq!(self.slew.len(), trial.slew.len());
        for (f, t) in self.slew.iter_mut().zip(&trial.slew) {
            f.restore_trial(t);
        }
        assert_eq!(self.delay.len(), trial.delay.len());
        for (f, t) in self.delay.iter_mut().zip(&trial.delay) {
            f.restore_trial(t);
        }
        assert_eq!(self.zi.len(), trial.zi.len());
        for (f, t) in self.zi.iter_mut().zip(&trial.zi) {
            f.restore_trial(t);
        }
    }

    /// Date the discrete change the host observed at the accepted edge.
    pub fn set_transition_input_step_origin(&mut self, origin: Option<f64>) -> Result<(), String> {
        if origin.is_some_and(|x| !x.is_finite() || x < 0.) {
            return Err("transition input step needs a finite nonnegative time".into());
        }
        for f in &mut self.transition {
            f.set_input_step_origin(origin);
        }
        Ok(())
    }

    /// Earliest newly discovered corner that exceeded its timing tolerance.
    pub fn transition_corner_refinement_time(&self) -> Option<f64> {
        self.transition
            .iter()
            .filter_map(GeneratedTransition::candidate_refinement_time)
            .reduce(f64::min)
    }

    pub fn promote_operating_point(&mut self) {
        for f in &mut self.transition {
            f.promote();
        }
        for f in &mut self.slew {
            f.promote();
        }
    }

    pub fn validate_commit(&self, time: f64) -> Result<(), String> {
        for f in &self.transition {
            f.validate_commit(time)?;
        }
        for f in &self.slew {
            f.validate_commit(time)?;
        }
        for f in &self.delay {
            f.validate_commit(time)?;
        }
        for f in &self.zi {
            f.validate_commit(time)?;
        }
        Ok(())
    }

    pub fn commit(&mut self, time: f64) {
        for f in &mut self.transition {
            f.commit();
        }
        for f in &mut self.slew {
            f.commit();
        }
        for f in &mut self.delay {
            f.commit();
        }
        for f in &mut self.zi {
            f.commit(time);
        }
    }

    /// The host lands on sample edges and visible transition corners.
    pub fn next_event_time(&self, time: f64) -> Result<Option<f64>, String> {
        let mut bound = f64::INFINITY;
        for f in &self.transition {
            if let Some(edge) = f.next_event_time(time) {
                bound = bound.min(edge);
            }
        }
        for f in &self.slew {
            if let Some(edge) = f.next_event_time(time) {
                bound = bound.min(edge);
            }
        }
        for f in &self.delay {
            if let Some(edge) = f.next_event_time(time)? {
                bound = bound.min(edge);
            }
        }
        for f in &self.zi {
            if let Some(edge) = f.next_event_time(time)? {
                bound = bound.min(edge);
            }
        }
        Ok(bound.is_finite().then_some(bound))
    }

    pub fn validate_checkpoint_ready(&self) -> Result<(), String> {
        for f in &self.transition {
            f.validate_checkpoint_ready()?;
        }
        for f in &self.slew {
            f.validate_checkpoint_ready()?;
        }
        for f in &self.delay {
            f.validate_checkpoint_ready()?;
        }
        for f in &self.zi {
            f.validate_checkpoint_ready()?;
        }
        Ok(())
    }

    fn version(&self) -> f64 {
        if !self.transition.is_empty() {
            TRANSITION_HISTORY_VERSION
        } else if !self.slew.is_empty() || !self.zi.is_empty() {
            TIMING_HISTORY_VERSION
        } else {
            VERSION
        }
    }

    pub fn write_accepted(&self, out: &mut Vec<f64>, params: &[f64], given: &[bool]) {
        let start = out.len();
        out.push(self.version());
        out.extend(self.identity.map(f64::from));
        out.push(params.len() as f64);
        for (&param, &explicit) in params.iter().zip(given) {
            write_u64(out, param.to_bits());
            out.push(f64::from(explicit));
        }
        out.push(self.zi.len() as f64);
        for f in &self.zi {
            f.write_accepted(out);
        }
        out.push(self.delay.len() as f64);
        for f in &self.delay {
            f.write_accepted(out);
        }
        out.push(self.slew.len() as f64);
        for f in &self.slew {
            f.write_accepted(out);
        }
        if !self.transition.is_empty() {
            out.push(self.transition.len() as f64);
            for f in &self.transition {
                f.write_accepted(out);
            }
        }
        write_u64(out, checksum(&out[start..]));
    }

    /// Reconstruct independently of the destination. A malformed tail cannot
    /// leave a prefix of the accepted histories restored.
    pub fn read_accepted(
        &self,
        lanes: &[f64],
        params: &[f64],
        given: &[bool],
    ) -> Result<Self, String> {
        let mut r = Lanes(lanes);
        r.expect(self.version(), "version")?;
        for word in self.identity {
            r.expect(f64::from(word), "definition")?;
        }
        r.expect(params.len() as f64, "parameter count")?;
        for (&param, &explicit) in params.iter().zip(given) {
            if r.u64()? != param.to_bits() || r.flag()? != explicit {
                return Err("generated filter history parameter mismatch".into());
            }
        }
        r.expect(self.zi.len() as f64, "zi site count")?;
        let zi = self
            .zi
            .iter()
            .map(|f| f.read_accepted(&mut r))
            .collect::<Result<_, _>>()?;
        r.expect(self.delay.len() as f64, "delay site count")?;
        let delay = self
            .delay
            .iter()
            .map(|f| f.read_accepted(&mut r))
            .collect::<Result<_, _>>()?;
        r.expect(self.slew.len() as f64, "slew site count")?;
        let slew = self
            .slew
            .iter()
            .map(|f| f.read_accepted(&mut r))
            .collect::<Result<_, _>>()?;
        if !self.transition.is_empty() {
            r.expect(self.transition.len() as f64, "transition site count")?;
        }
        let transition = self
            .transition
            .iter()
            .map(|f| f.read_accepted(&mut r))
            .collect::<Result<_, _>>()?;
        let used = lanes.len() - r.0.len();
        if r.u64()? != checksum(&lanes[..used]) {
            return Err("corrupt generated filter history checksum".into());
        }
        if !r.0.is_empty() {
            return Err("unexpected trailing generated filter history".into());
        }
        Ok(Self {
            identity: self.identity,
            zi,
            transition,
            slew,
            delay,
        })
    }
}

/// Stable FNV-1a over IEEE words detects accidental finite-lane edits to an
/// otherwise valid record. Each operator still validates its own invariants.
fn checksum(values: &[f64]) -> u64 {
    values
        .iter()
        .flat_map(|x| x.to_le_bytes())
        .fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        })
}

pub(crate) fn write_u64(out: &mut Vec<f64>, value: u64) {
    out.extend([f64::from((value >> 32) as u32), f64::from(value as u32)]);
}

pub(crate) struct Lanes<'a>(&'a [f64]);

impl Lanes<'_> {
    pub(crate) fn value(&mut self) -> Result<f64, String> {
        let Some((&value, rest)) = self.0.split_first() else {
            return Err("truncated generated filter history".into());
        };
        self.0 = rest;
        if value.is_finite() {
            Ok(value)
        } else {
            Err("non-finite generated filter history".into())
        }
    }
    pub(crate) fn flag(&mut self) -> Result<bool, String> {
        match self.value()? {
            0. => Ok(false),
            1. => Ok(true),
            _ => Err("invalid generated filter history flag".into()),
        }
    }
    pub(crate) fn expect(&mut self, value: f64, field: &str) -> Result<(), String> {
        if self.value()?.to_bits() != value.to_bits() {
            return Err(format!("generated filter history {field} mismatch"));
        }
        Ok(())
    }
    pub(crate) fn bounded_count(&mut self, limit: usize, stride: usize) -> Result<usize, String> {
        let count = self.word()? as usize;
        if count > limit || count > self.0.len() / stride {
            return Err(
                "generated filter history count exceeds the model or remaining payload".into(),
            );
        }
        Ok(count)
    }
    pub(crate) fn word(&mut self) -> Result<u32, String> {
        let value = self.value()?;
        let word = value as u32;
        if f64::from(word).to_bits() != value.to_bits() {
            return Err("invalid generated filter history integer lane".to_string());
        }
        Ok(word)
    }

    pub(crate) fn u64(&mut self) -> Result<u64, String> {
        Ok((u64::from(self.word()?) << 32) | u64::from(self.word()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_timing_filters_require_the_new_history_revision() {
        let empty = GeneratedHistories::new([0; 8], &[]).unwrap();
        assert_eq!(empty.clone().with_delay(&[false]).version(), 1.);
        for (history, prior) in [
            (
                GeneratedHistories::new([0; 8], &[ZiRuntimeLayout::unit_coefficients(0)]).unwrap(),
                1.,
            ),
            (empty.clone().with_slew(1), 1.),
            (empty.clone().with_transition(&[None]).unwrap(), 2.),
            (empty.with_transition(&[None]).unwrap(), 3.),
        ] {
            let mut lanes = Vec::new();
            history.write_accepted(&mut lanes, &[], &[]);
            history.read_accepted(&lanes, &[], &[]).unwrap();
            lanes[0] = prior;
            lanes.truncate(lanes.len() - 2);
            let sum = checksum(&lanes);
            write_u64(&mut lanes, sum);
            assert_eq!(
                history.read_accepted(&lanes, &[], &[]).unwrap_err(),
                "generated filter history version mismatch"
            );
        }
    }

    #[test]
    fn repeated_trial_refresh_retains_typed_storage() {
        let store = GeneratedHistories::new([0; 8], &[ZiRuntimeLayout::unit_coefficients(0)])
            .unwrap()
            .with_delay(&[false, true])
            .with_transition(&[Some(0.0), None])
            .unwrap();
        let mut image = None;
        store.capture_trial_into(&mut image);
        let addresses = |s: &GeneratedHistoryTrial| {
            (
                std::ptr::from_ref(s),
                s.zi.as_ptr(),
                s.delay.as_ptr(),
                s.transition.as_ptr(),
            )
        };
        let before = addresses(image.as_deref().unwrap());
        store.capture_trial_into(&mut image);
        assert_eq!(addresses(image.as_deref().unwrap()), before);
        assert_eq!(image.as_deref().unwrap(), &*store.capture_trial());
    }

    #[test]
    fn wide_integers_never_round_or_saturate() {
        for value in [0, 1, (1u64 << 53) + 1, u64::MAX] {
            let mut lanes = vec![];
            write_u64(&mut lanes, value);
            assert_eq!(Lanes(&lanes).u64().unwrap(), value);
        }
        for bad in [-1., 0.5, 4294967296., f64::NAN, f64::INFINITY] {
            assert!(Lanes(&[0., bad]).u64().is_err());
        }
    }
}
