//! The multi-tone sine source: one offset, one delay and one damping shared by
//! several sinusoids, each with its own amplitude, frequency and phase.
//!
//! A deck writes it as a `SIN` followed by one `TONE` per added sinusoid:
//!
//! ```text
//! V1 in 0 SIN(VO VA FREQ [TD [THETA [PHASE]]]) TONE(VA2 FREQ2 [PHASE2]) ...
//! ```
//!
//! For `t >= TD` the source is
//! `VO + exp(-THETA (t - TD)) * sum_k VA_k sin(2 pi FREQ_k (t - TD) + PHASE_k)`,
//! and before `TD` it holds its value at `TD`, as a single-tone `SIN` does.
//! Phases are written in degrees and held in radians.

use crate::Value;

/// One sinusoid of a [`MultiTone`] source.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SineTone {
    /// Peak amplitude, in volts or amperes.
    pub amplitude: Value,
    /// Frequency in hertz: finite and positive.
    pub frequency: Value,
    /// Phase at the end of the delay, in radians.
    pub phase: Value,
}

/// A sine source of two or more tones sharing one offset, delay and damping.
///
/// A source of one tone is a `SIN`; this type always carries at least two.
#[derive(Debug, Clone, PartialEq)]
pub struct MultiTone {
    /// Offset every tone rides on.
    pub offset: Value,
    /// Delay before the tones start; until then the source holds its value
    /// at the delay.
    pub delay: Value,
    /// Damping factor of the envelope every tone shares, in 1/s.
    pub damping: Value,
    /// The tones in authored order: the `SIN`'s own first, then each `TONE`.
    tones: Vec<SineTone>,
}

impl MultiTone {
    /// A source of `tones`, refused with the reason when a value cannot be
    /// played: fewer than two tones, a value that is not finite, or a tone
    /// frequency that is not positive.
    pub fn new(
        offset: Value,
        delay: Value,
        damping: Value,
        tones: Vec<SineTone>,
    ) -> Result<Self, String> {
        if tones.len() < 2 {
            return Err("a multi-tone sine needs at least two tones".to_owned());
        }
        for (name, value) in [("offset", offset), ("delay", delay), ("damping", damping)] {
            if !value.is_finite() {
                return Err(format!("the sine's {name} must be finite, not {value}"));
            }
        }
        for (index, tone) in tones.iter().enumerate() {
            let number = index + 1;
            if !tone.amplitude.is_finite() || !tone.phase.is_finite() {
                return Err(format!(
                    "tone {number}'s amplitude and phase must be finite"
                ));
            }
            if !tone.frequency.is_finite() || tone.frequency <= 0.0 {
                return Err(format!(
                    "tone {number}'s frequency must be positive, not {}",
                    tone.frequency
                ));
            }
        }
        Ok(Self {
            offset,
            delay,
            damping,
            tones,
        })
    }

    /// The tones in authored order.
    #[must_use]
    pub fn tones(&self) -> &[SineTone] {
        &self.tones
    }

    /// The tones, to change their values in place; their number is fixed.
    pub fn tones_mut(&mut self) -> &mut [SineTone] {
        &mut self.tones
    }

    /// The tones that move the source: those with a non-zero amplitude.
    pub fn sounding_tones(&self) -> impl Iterator<Item = &SineTone> {
        self.tones.iter().filter(|tone| tone.amplitude != 0.0)
    }

    /// The highest frequency of a tone that moves the source.
    #[must_use]
    pub fn highest_frequency(&self) -> Option<Value> {
        self.sounding_tones()
            .map(|tone| tone.frequency)
            .reduce(Value::max)
    }

    /// The value at the end of the delay, which the source also holds before
    /// it and which the operating point reads: the offset plus each tone's
    /// `VA sin(PHASE)`.
    #[must_use]
    pub fn initial_value(&self) -> Value {
        self.offset
            + self
                .tones
                .iter()
                .map(|tone| tone.amplitude * tone.phase.sin())
                .sum::<Value>()
    }

    /// The source's value at `time`.
    #[must_use]
    pub fn value_at(&self, time: Value) -> Value {
        let elapsed = time - self.delay;
        if elapsed < 0.0 {
            return self.initial_value();
        }
        let sum: Value = self
            .tones
            .iter()
            .map(|tone| {
                tone.amplitude
                    * (2.0 * std::f64::consts::PI * tone.frequency * elapsed + tone.phase).sin()
            })
            .sum();
        self.offset + (-self.damping * elapsed).exp() * sum
    }

    /// The source's slope at `time`. At the delay itself the slope from the
    /// left is the held value's, zero; `from_left` asks for that one.
    #[must_use]
    pub fn slope_at(&self, time: Value, from_left: bool) -> Value {
        let elapsed = time - self.delay;
        if elapsed < 0.0 || (elapsed == 0.0 && from_left) {
            return 0.0;
        }
        let sum: Value = self
            .tones
            .iter()
            .map(|tone| {
                let omega = 2.0 * std::f64::consts::PI * tone.frequency;
                let angle = omega * elapsed + tone.phase;
                tone.amplitude * (omega * angle.cos() - self.damping * angle.sin())
            })
            .sum();
        (-self.damping * elapsed).exp() * sum
    }

    /// Multiply every level by `factor`: the offset and each amplitude.
    pub fn scale_levels(&mut self, factor: Value) {
        self.offset *= factor;
        for tone in &mut self.tones {
            tone.amplitude *= factor;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(amplitude: Value, frequency: Value, degrees: Value) -> SineTone {
        SineTone {
            amplitude,
            frequency,
            phase: degrees.to_radians(),
        }
    }

    #[test]
    fn the_waveform_is_the_offset_plus_the_sum_of_the_tones() {
        let source = MultiTone::new(
            0.5,
            1e-6,
            2e3,
            vec![tone(1.0, 1e6, 30.0), tone(0.25, 1.01e6, -45.0)],
        )
        .unwrap();
        for &time in &[1e-6, 1.3e-6, 2.7e-6, 9.9e-6] {
            let elapsed: Value = time - 1e-6;
            let closed = 0.5
                + (-2e3 * elapsed).exp()
                    * ((std::f64::consts::TAU * 1e6 * elapsed + 30f64.to_radians()).sin()
                        + 0.25
                            * (std::f64::consts::TAU * 1.01e6 * elapsed - 45f64.to_radians())
                                .sin());
            assert!((source.value_at(time) - closed).abs() <= 1e-12);
        }
    }

    #[test]
    fn before_the_delay_the_source_holds_its_value_at_the_delay() {
        let source = MultiTone::new(
            0.5,
            1e-6,
            0.0,
            vec![tone(1.0, 1e6, 90.0), tone(2.0, 3e6, 30.0)],
        )
        .unwrap();
        let held = 0.5 + 1.0 + 2.0 * 0.5;
        assert!((source.initial_value() - held).abs() < 1e-15);
        assert!((source.value_at(0.0) - held).abs() < 1e-15);
        assert!((source.value_at(1e-6) - held).abs() < 1e-12);
        assert_eq!(source.slope_at(0.5e-6, false), 0.0);
        assert_eq!(source.slope_at(1e-6, true), 0.0);
        assert!(source.slope_at(1e-6, false) != 0.0);
    }

    #[test]
    fn a_tone_that_cannot_be_played_is_refused_with_its_number() {
        let refusal = MultiTone::new(
            0.0,
            0.0,
            0.0,
            vec![tone(1.0, 1e6, 0.0), tone(1.0, 0.0, 0.0)],
        )
        .unwrap_err();
        assert_eq!(refusal, "tone 2's frequency must be positive, not 0");
        assert!(MultiTone::new(0.0, 0.0, 0.0, vec![tone(1.0, 1e6, 0.0)]).is_err());
    }
}
