//! The SPICE source waveforms as expression functions of time:
//! `spice_pulse`, `spice_sin`, `spice_exp` and `spice_sffm`.

use crate::Value;

const TWO_PI: Value = std::f64::consts::TAU;

/// Which source waveform.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpiceWaveform {
    /// `spice_pulse(v1, v2, td, tr, tf, pw, per)`.
    Pulse,
    /// `spice_sin(vo, va, freq, td, theta, phase)`.
    Sin,
    /// `spice_exp(v1, v2, td1, tau1, td2, tau2)`.
    Exp,
    /// `spice_sffm(vo, va, fc, mdi, fs)`.
    Sffm,
}

impl SpiceWaveform {
    /// Whether a call with `count` arguments is evaluated; any other
    /// count reads 0.
    #[inline]
    pub fn accepts(self, count: usize) -> bool {
        match self {
            Self::Pulse => (1..=7).contains(&count),
            Self::Sin => (3..=6).contains(&count),
            Self::Exp => (2..=6).contains(&count),
            Self::Sffm => (2..=5).contains(&count),
        }
    }

    /// The waveform at `time`, or 0 for an argument count it does not
    /// accept.
    #[inline]
    pub fn value(self, time: Value, args: &[Value]) -> Value {
        if !self.accepts(args.len()) {
            return 0.0;
        }
        match self {
            Self::Pulse => spice_pulse_from_args(time, args),
            Self::Sin => spice_sin_from_args(time, args),
            Self::Exp => spice_exp_from_args(time, args),
            Self::Sffm => spice_sffm_from_args(time, args),
        }
    }
}

#[doc(hidden)]
pub fn spice_waveform_parameters<const N: usize>(args: &[Value]) -> [Value; N] {
    std::array::from_fn(|index| args.get(index).copied().unwrap_or(0.0))
}

#[doc(hidden)]
pub fn spice_exp_parameters(args: &[Value]) -> [Value; 6] {
    let mut parameters = spice_waveform_parameters(args);
    parameters[4] = args.get(4).copied().unwrap_or(parameters[2]);
    parameters
}

fn spice_pulse_from_args(time: Value, args: &[Value]) -> Value {
    let [v1, v2, delay, rise, fall, width, period] = spice_waveform_parameters(args);

    if time < delay {
        return v1;
    }

    let mut elapsed = time - delay;
    if period.is_finite() && period > 0.0 {
        elapsed = elapsed.rem_euclid(period);
    }
    if rise > 0.0 && elapsed < rise {
        return v1 + (v2 - v1) * elapsed / rise;
    }

    let high_start = rise;
    let fall_start = high_start + width;
    if elapsed < fall_start {
        return v2;
    }

    let fall_end = fall_start + fall;
    if fall > 0.0 && elapsed < fall_end {
        return v2 + (v1 - v2) * (elapsed - fall_start) / fall;
    }

    v1
}

fn spice_sin_from_args(time: Value, args: &[Value]) -> Value {
    let [offset, amplitude, frequency, delay, damping, phase] = spice_waveform_parameters(args);
    let phase = phase.to_radians();
    let elapsed = time - delay;

    if elapsed <= 0.0 {
        offset + amplitude * phase.sin()
    } else {
        offset
            + amplitude * (-damping * elapsed).exp() * (TWO_PI * frequency * elapsed + phase).sin()
    }
}

fn spice_exp_from_args(time: Value, args: &[Value]) -> Value {
    let [v1, v2, td1, tau1, td2, tau2] = spice_exp_parameters(args);

    if time <= td1 {
        v1
    } else if time <= td2 {
        v1 + (v2 - v1) * (1.0 - (-(time - td1) / tau1).exp())
    } else {
        v1 + (v2 - v1) * (1.0 - (-(time - td1) / tau1).exp())
            - (v2 - v1) * (1.0 - (-(time - td2) / tau2).exp())
    }
}

fn spice_sffm_from_args(time: Value, args: &[Value]) -> Value {
    let [
        offset,
        amplitude,
        carrier_freq,
        modulation_index,
        signal_freq,
    ] = spice_waveform_parameters(args);

    offset
        + amplitude
            * (TWO_PI * carrier_freq * time
                + modulation_index * (TWO_PI * signal_freq * time).sin())
            .sin()
}

/// Outgoing derivatives of implicit-time waveforms with fixed parameters.
/// Values and defaults come from the same helpers used by the bytecode VM.
#[doc(hidden)]
pub fn spice_waveform_value_and_time_derivative(
    waveform: SpiceWaveform,
    args: &[Value],
    time: Value,
) -> Option<(Value, Value)> {
    let (value, derivative) = match waveform {
        SpiceWaveform::Sin => {
            let [_, amplitude, frequency, delay, damping, phase] = spice_waveform_parameters(args);
            let elapsed = time - delay;
            let omega = TWO_PI * frequency;
            let phase = omega * elapsed + phase.to_radians();
            (
                spice_sin_from_args(time, args),
                if elapsed < 0.0 || amplitude == 0.0 {
                    0.0
                } else {
                    amplitude
                        * (-damping * elapsed).exp()
                        * (omega * phase.cos() - damping * phase.sin())
                },
            )
        }
        SpiceWaveform::Pulse => {
            let [v1, v2, delay, rise, fall, width, period] = spice_waveform_parameters(args);
            let mut elapsed = time - delay;
            if period.is_finite() && period > 0.0 {
                elapsed = elapsed.rem_euclid(period);
            }
            let derivative = if time < delay || v1 == v2 {
                0.0
            } else if (elapsed == 0.0 && rise <= 0.0) || (elapsed == rise + width && fall <= 0.0) {
                return None;
            } else if rise > 0.0 && elapsed < rise {
                (v2 - v1) / rise
            } else if fall > 0.0 && elapsed >= rise + width && elapsed < rise + width + fall {
                (v1 - v2) / fall
            } else {
                0.0
            };
            (spice_pulse_from_args(time, args), derivative)
        }
        SpiceWaveform::Exp => {
            let [v1, v2, td1, tau1, td2, tau2] = spice_exp_parameters(args);
            let edge = |delay: Value, tau: Value| {
                if time < delay || v1 == v2 {
                    0.0
                } else {
                    (v2 - v1) / tau * (-(time - delay) / tau).exp()
                }
            };
            (
                spice_exp_from_args(time, args),
                if time < td1 {
                    0.0
                } else {
                    edge(td1, tau1) - edge(td2, tau2)
                },
            )
        }
        SpiceWaveform::Sffm => {
            let [_, amplitude, carrier, modulation, signal] = spice_waveform_parameters(args);
            let wc = TWO_PI * carrier;
            let wm = TWO_PI * signal;
            let phase = wc * time + modulation * (wm * time).sin();
            (
                spice_sffm_from_args(time, args),
                if amplitude == 0.0 {
                    0.0
                } else {
                    amplitude * phase.cos() * (wc + modulation * wm * (wm * time).cos())
                },
            )
        }
    };
    (value.is_finite() && derivative.is_finite()).then_some((value, derivative))
}
