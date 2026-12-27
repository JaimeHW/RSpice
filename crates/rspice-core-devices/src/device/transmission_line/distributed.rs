use super::*;

#[derive(Debug, Clone)]
pub(in crate::device::transmission_line) struct DistributedRlcKernel {
    pub(in crate::device::transmission_line) alpha: Value,
    pub(in crate::device::transmission_line) beta: Value,
    pub(in crate::device::transmission_line) attenuation: Value,
    pub(in crate::device::transmission_line) int_h1dash: Value,
    pub(in crate::device::transmission_line) int_h2: Value,
    pub(in crate::device::transmission_line) int_h3dash: Value,
    pub(in crate::device::transmission_line) max_safe_step: Value,
}

#[derive(Debug, Clone)]
pub(in crate::device::transmission_line) struct DistributedRlcCoefficients {
    pub(in crate::device::transmission_line) h1dash_first: Value,
    pub(in crate::device::transmission_line) h2_first: Value,
    pub(in crate::device::transmission_line) h3dash_first: Value,
    pub(in crate::device::transmission_line) h1dash: Vec<Value>,
    pub(in crate::device::transmission_line) h2: Vec<Value>,
    pub(in crate::device::transmission_line) h3dash: Vec<Value>,
}

/// Parameters for the finite-length RC special case of an LTRA model.
///
/// Unlike the RLC kernel, an RC line has no finite propagation delay.  Its
/// terminal equations are the direct diffusion-limit convolution described by
/// Xyce's `LTRA_MOD_RC` path (and ngspice's `LTRArcCoeffsSetup`).
#[derive(Debug, Clone, Copy)]
pub(in crate::device::transmission_line) struct DistributedRcKernel {
    pub(in crate::device::transmission_line) c_by_r: Value,
    pub(in crate::device::transmission_line) rc_len_squared: Value,
    pub(in crate::device::transmission_line) total_resistance: Value,
    pub(in crate::device::transmission_line) total_capacitance: Value,
}

#[derive(Debug, Clone)]
pub(in crate::device::transmission_line) struct DistributedRcCoefficients {
    pub(in crate::device::transmission_line) h1dash_first: Value,
    pub(in crate::device::transmission_line) h2_first: Value,
    pub(in crate::device::transmission_line) h3dash_first: Value,
    pub(in crate::device::transmission_line) h1dash: Vec<Value>,
    pub(in crate::device::transmission_line) h2: Vec<Value>,
    pub(in crate::device::transmission_line) h3dash: Vec<Value>,
}

#[inline]
pub(in crate::device::transmission_line) fn intlinfunc(
    lolimit: Value,
    hilimit: Value,
    lovalue: Value,
    hivalue: Value,
    t1: Value,
    t2: Value,
) -> Value {
    let width = t2 - t1;
    if width == 0.0 {
        return 0.0;
    }
    let slope = (hivalue - lovalue) / width;
    (hilimit - lolimit) * lovalue
        + 0.5 * slope * ((hilimit - t1) * (hilimit - t1) - (lolimit - t1) * (lolimit - t1))
}

#[inline]
pub(in crate::device::transmission_line) fn twiceintlinfunc(
    lolimit: Value,
    hilimit: Value,
    otherlolimit: Value,
    lovalue: Value,
    hivalue: Value,
    t1: Value,
    t2: Value,
) -> Value {
    let width = t2 - t1;
    if width == 0.0 {
        return 0.0;
    }
    let slope = (hivalue - lovalue) / width;

    let temp1 = hilimit - t1;
    let temp2 = lolimit - t1;
    let temp3 = otherlolimit - t1;
    let mut value = lovalue
        * ((hilimit - otherlolimit) * (hilimit - otherlolimit)
            - (lolimit - otherlolimit) * (lolimit - otherlolimit));
    value += slope
        * ((temp1 * temp1 * temp1 - temp2 * temp2 * temp2) / 3.0
            - temp3 * temp3 * (hilimit - lolimit));
    value * 0.5
}

// The asymptotic polynomials omit exp(|x|). Combine that growth with
// the kernel's exponential decay before evaluating either exponential.
const BESSEL_SPLIT: Value = 3.75;

#[inline]
fn bessel_i0_factor(x: Value) -> Value {
    let ax = x.abs();
    if ax < BESSEL_SPLIT {
        let y = x / BESSEL_SPLIT;
        let y2 = y * y;
        1.0 + y2
            * (3.5156229
                + y2 * (3.0899424
                    + y2 * (1.2067492 + y2 * (0.2659732 + y2 * (0.0360768 + y2 * 0.0045813)))))
    } else {
        let y = BESSEL_SPLIT / ax;
        (1.0 / ax.sqrt())
            * (0.39894228
                + y * (0.01328592
                    + y * (0.00225319
                        + y * (-0.00157565
                            + y * (0.00916281
                                + y * (-0.02057706
                                    + y * (0.02635537 + y * (-0.01647633 + y * 0.00392377))))))))
    }
}

#[inline]
fn bessel_i1_over_x_factor(x: Value) -> Value {
    let ax = x.abs();
    if ax < BESSEL_SPLIT {
        let y = x / BESSEL_SPLIT;
        let y2 = y * y;
        0.5 + y2
            * (0.87890594
                + y2 * (0.51498869
                    + y2 * (0.15084934 + y2 * (0.02658733 + y2 * (0.00301532 + y2 * 0.00032411)))))
    } else {
        let y = BESSEL_SPLIT / ax;
        let tail = 0.02282967 + y * (-0.02895312 + y * (0.01787654 - y * 0.00420059));
        let poly = 0.39894228
            + y * (-0.03988024
                + y * (-0.00362018 + y * (0.00163801 + y * (-0.01031555 + y * tail))));
        poly / ax.sqrt() / ax
    }
}

#[inline]
fn rlc_delayed_bessel(time: Value, delay: Value, alpha: Value, beta: Value) -> (Value, Value) {
    let root = if delay == 0.0 {
        time
    } else if time > delay {
        ((time - delay) * (time + delay)).sqrt()
    } else {
        0.0
    };
    let x = alpha.abs() * root;
    let exponent = if x < BESSEL_SPLIT {
        -beta * time
    } else {
        // Rationalize |x| - beta*t. For RLC lines alpha = beta, and
        // sqrt(t² - delay²) can round to t long before the tail vanishes.
        (alpha.abs() - beta) * time - (alpha.abs() * delay) * (delay / (time + root))
    };
    (x, exponent.exp())
}

impl DistributedRlcKernel {
    /// Convolve one linear segment with the two smooth parts of the RLGC
    /// impulse response. With q² = (s + beta)² - alpha² these are
    /// exp(-delay*q) and (s + beta - alpha)/q times that propagation factor,
    /// after removing the wavefront. At delay = 0 the latter is the local
    /// admittance kernel. Each pair weights the near and far time samples.
    pub(super) fn rlgc_weights(&self, delay: Value, lo: Value, hi: Value) -> [[Value; 2]; 2] {
        // Four-point Gauss-Legendre on [0,1]. Subdivide on the kernel's
        // time scale so a long solver step still resolves its initial decay.
        const RULE: [(Value, Value); 4] = [
            (0.06943184420297371, 0.17392742256872692),
            (0.33000947820757187, 0.32607257743127305),
            (0.6699905217924281, 0.32607257743127305),
            (0.9305681557970262, 0.17392742256872692),
        ];
        let mut weights = [[0.0; 2]; 2];
        let mut start = lo;
        while start < hi {
            let end = (start + 0.5 * (start + self.beta.recip())).min(hi);
            if end <= start {
                break;
            }
            for (u, w) in RULE {
                let t = start + u * (end - start);
                let f = (t - lo) / (hi - lo);
                let (x, decay) = rlc_delayed_bessel(t, delay, self.alpha, self.beta);
                let scale = self.alpha * (end - start) * w * decay;
                let b1 = bessel_i1_over_x_factor(x);
                let h2 = scale * (self.alpha * delay * b1);
                let h3 = scale * (self.alpha * t * b1 - bessel_i0_factor(x));
                for (pair, value) in weights.iter_mut().zip([h2, h3]) {
                    pair[0] += value * (1.0 - f);
                    pair[1] += value * f;
                }
            }
            start = end;
        }
        weights
    }
}

#[inline]
fn rlc_h1dash_twice(time: Value, beta: Value) -> Value {
    let x = beta * time;
    if x == 0.0 {
        return 0.0;
    }
    let factor = if x >= BESSEL_SPLIT {
        1.0
    } else if x <= -BESSEL_SPLIT {
        (-2.0 * x).exp()
    } else {
        (-x).exp()
    };
    (x * bessel_i1_over_x_factor(x) + bessel_i0_factor(x)) * time * factor - time
}

#[inline]
fn complementary_error_function(x: Value) -> Value {
    // Xyce and ngspice both use the standard double-precision complementary
    // error function for the RC impulse response.  libm supplies the same
    // correctly-rounded implementation on native and WASM targets.
    libm::erfc(x)
}

#[inline]
fn distributed_rc_h1dash_twice_integral(time: Value, c_by_r: Value) -> Value {
    (4.0 * c_by_r * time / std::f64::consts::PI).sqrt()
}

/// What the h2 and h3dash integrals share at one time: `erfc(sqrt(x))` and
/// `exp(-x)` with `x = RC*len^2 / 4t`. They are most of a long history's cost.
#[inline]
fn distributed_rc_diffusion(time: Value, rc_len_squared: Value) -> (Value, Value) {
    if time == 0.0 {
        return (0.0, 0.0);
    }
    let temp = rc_len_squared / (4.0 * time);
    (complementary_error_function(temp.sqrt()), (-temp).exp())
}

#[inline]
fn distributed_rc_h2_twice_integral(
    time: Value,
    rc_len_squared: Value,
    (erfc, exp): (Value, Value),
) -> Value {
    (time + 0.5 * rc_len_squared) * erfc
        - (time * rc_len_squared / std::f64::consts::PI).sqrt() * exp
}

#[inline]
fn distributed_rc_h3dash_twice_integral(
    time: Value,
    c_by_r: Value,
    rc_len_squared: Value,
    (erfc, exp): (Value, Value),
) -> Value {
    let value = 2.0 * (time / std::f64::consts::PI).sqrt() * exp - rc_len_squared.sqrt() * erfc;
    c_by_r.sqrt() * value
}

/// Build the piecewise-linear RC convolution coefficients for one candidate
/// time.  This is a direct translation of Xyce 7.10 `Model::rcCoeffsSetup_`
/// and ngspice `LTRArcCoeffsSetup`: the stored integrals are differenced over
/// each accepted-history interval, then differentiated once more to obtain
/// the coefficients used by the companion equations.
pub(in crate::device::transmission_line) fn distributed_rc_coefficients(
    c_by_r: Value,
    rc_len_squared: Value,
    current_time: Value,
    time_list: &[Value],
    reltol: Value,
) -> DistributedRcCoefficients {
    let time_index = time_list.len().saturating_sub(1);
    let mut h1dash = vec![0.0; time_index + 1];
    let mut h2 = vec![0.0; time_index + 1];
    let mut h3dash = vec![0.0; time_index + 1];

    if time_list.is_empty() {
        return DistributedRcCoefficients {
            h1dash_first: 0.0,
            h2_first: 0.0,
            h3dash_first: 0.0,
            h1dash,
            h2,
            h3dash,
        };
    }

    let delta_first = current_time - time_list[time_index];
    if !(delta_first.is_finite() && delta_first > 0.0) {
        return DistributedRcCoefficients {
            h1dash_first: 0.0,
            h2_first: 0.0,
            h3dash_first: 0.0,
            h1dash,
            h2,
            h3dash,
        };
    }

    let mut h1_hivalue = distributed_rc_h1dash_twice_integral(delta_first, c_by_r);
    let mut h1_dummy = h1_hivalue / delta_first;
    let h1dash_first = h1_dummy;
    let h1_relval = (h1_dummy * reltol).abs();

    let diffusion = distributed_rc_diffusion(delta_first, rc_len_squared);
    let mut h2_hivalue = distributed_rc_h2_twice_integral(delta_first, rc_len_squared, diffusion);
    let mut h2_dummy = h2_hivalue / delta_first;
    let h2_first = h2_dummy;
    let h2_relval = (h2_dummy * reltol).abs();

    let mut h3_hivalue =
        distributed_rc_h3dash_twice_integral(delta_first, c_by_r, rc_len_squared, diffusion);
    let mut h3_dummy = h3_hivalue / delta_first;
    let h3dash_first = h3_dummy;
    let h3_relval = (h3_dummy * reltol).abs();

    let mut do_h1 = true;
    let mut do_h2 = true;
    let mut do_h3 = true;

    for i in (1..=time_index).rev() {
        let delta = time_list[i] - time_list[i - 1];
        if !(delta.is_finite() && delta > 0.0) {
            h1dash[i] = 0.0;
            h2[i] = 0.0;
            h3dash[i] = 0.0;
            continue;
        }
        let hi = current_time - time_list[i - 1];
        if do_h1 {
            let h1_previous_hivalue = h1_hivalue;
            let h1_previous_dummy = h1_dummy;
            h1_hivalue = distributed_rc_h1dash_twice_integral(hi, c_by_r);
            h1_dummy = (h1_hivalue - h1_previous_hivalue) / delta;
            h1dash[i] = h1_dummy - h1_previous_dummy;
            if h1dash[i].abs() < h1_relval {
                do_h1 = false;
            }
        }
        if !(do_h2 || do_h3) {
            continue;
        }
        let diffusion = distributed_rc_diffusion(hi, rc_len_squared);
        if do_h2 {
            let h2_previous_hivalue = h2_hivalue;
            let h2_previous_dummy = h2_dummy;
            h2_hivalue = distributed_rc_h2_twice_integral(hi, rc_len_squared, diffusion);
            h2_dummy = (h2_hivalue - h2_previous_hivalue) / delta;
            h2[i] = h2_dummy - h2_previous_dummy;
            if h2[i].abs() < h2_relval {
                do_h2 = false;
            }
        }
        if do_h3 {
            let h3_previous_hivalue = h3_hivalue;
            let h3_previous_dummy = h3_dummy;
            h3_hivalue =
                distributed_rc_h3dash_twice_integral(hi, c_by_r, rc_len_squared, diffusion);
            h3_dummy = (h3_hivalue - h3_previous_hivalue) / delta;
            h3dash[i] = h3_dummy - h3_previous_dummy;
            if h3dash[i].abs() < h3_relval {
                do_h3 = false;
            }
        }
    }

    DistributedRcCoefficients {
        h1dash_first,
        h2_first,
        h3dash_first,
        h1dash,
        h2,
        h3dash,
    }
}

#[inline]
pub(in crate::device::transmission_line) fn distributed_rlc_h2(
    time: Value,
    delay: Value,
    alpha: Value,
    beta: Value,
) -> Value {
    if alpha == 0.0 || time < delay {
        return 0.0;
    }
    let (x, factor) = rlc_delayed_bessel(time, delay, alpha, beta);
    alpha * alpha * delay * factor * bessel_i1_over_x_factor(x)
}

#[inline]
pub(in crate::device::transmission_line) fn distributed_rlc_straight_line_check(
    points: [(Value, Value); 3],
    reltol: Value,
    abstol: Value,
) -> bool {
    let [(x1, y1), (x2, y2), (x3, y3)] = points;
    let quad_area1 = 0.5 * (y2.abs() + y1.abs()) * (x2 - x1).abs();
    let quad_area2 = 0.5 * (y3.abs() + y2.abs()) * (x3 - x2).abs();
    let quad_area3 = 0.5 * (y3.abs() + y1.abs()) * (x3 - x1).abs();
    let triangle_area = (quad_area3 - quad_area1 - quad_area2).abs();
    let area = quad_area1 + quad_area2;
    area * reltol.abs() + abstol.abs() > triangle_area
}

pub(in crate::device::transmission_line) fn distributed_rlc_max_safe_step(
    delay: Value,
    alpha: Value,
    beta: Value,
    compact_reltol: Value,
    compact_abstol: Value,
) -> Option<Value> {
    if !delay.is_finite() || delay <= 0.0 || !alpha.is_finite() || !beta.is_finite() {
        return None;
    }

    let x_small = delay;
    let y1_small = distributed_rlc_h2(x_small, delay, alpha, beta);
    let mut x_big = delay * 10.0;
    let mut x_mid = 0.5 * (x_big + x_small);

    for _ in 0..=50 {
        let y1_big = distributed_rlc_h2(x_big, delay, alpha, beta);
        let y1_mid = distributed_rlc_h2(x_mid, delay, alpha, beta);

        // Ngspice's LTRA RLC prepass applies the straight-line safe-step
        // criterion to the h2 kernel here.  The h3dash kernel still
        // participates in the convolution coefficients, but not in this
        // model-level timestep hint; constraining both changes the accepted
        // time grid and produces step-history-dependent waveform drift.
        let done_h2 = distributed_rlc_straight_line_check(
            [(x_big, y1_big), (x_mid, y1_mid), (x_small, y1_small)],
            compact_reltol,
            compact_abstol,
        );
        if done_h2 {
            break;
        }

        x_big = x_mid;
        x_mid = 0.5 * (x_big + x_small);
    }

    let max_safe_step = x_big - delay;
    if max_safe_step.is_finite() && max_safe_step > 0.0 {
        Some(max_safe_step)
    } else {
        None
    }
}

pub(in crate::device::transmission_line) fn distributed_rlc_coefficients(
    delay: Value,
    alpha: Value,
    beta: Value,
    current_time: Value,
    time_list: &[Value],
    reltol: Value,
) -> DistributedRlcCoefficients {
    let time_index = time_list.len().saturating_sub(1);
    let mut h1dash = vec![0.0; time_index + 1];
    let mut h2 = vec![0.0; time_index + 1];
    let mut h3dash = vec![0.0; time_index + 1];

    let aux_index = if delay == 0.0 {
        time_index
    } else if current_time - delay <= 0.0 {
        0
    } else {
        let mut found_index = 0_usize;
        let mut exact = false;
        for i in (0..=time_index).rev() {
            let delta = current_time - time_list[i];
            if delta == delay {
                found_index = i;
                exact = true;
                break;
            }
            if delta > delay {
                found_index = i;
                break;
            }
        }
        if exact {
            found_index.saturating_sub(1)
        } else {
            found_index
        }
    };

    let mut h2_first = 0.0;
    let mut h3dash_first = 0.0;
    let mut h2_relval = 0.0;
    let mut h3_relval = 0.0;
    let mut h2_dummy1 = 0.0;
    let mut h3_dummy1 = 0.0;
    let mut h2_lo1 = 0.0;
    let mut h2_hi1 = 0.0;
    let mut h3_lo1 = 0.0;
    let mut h3_hi1 = 0.0;
    let exp_beta_delay = (-beta * delay).exp();
    let alpha_sq_delay = alpha * alpha * delay;

    if aux_index != 0 {
        let lo1 = delay;
        let hi1 = current_time - time_list[aux_index];
        let delta1 = hi1 - lo1;
        if delta1 != 0.0 {
            h2_lo1 = distributed_rlc_h2(delay, delay, alpha, beta);
            let (x, factor) = rlc_delayed_bessel(hi1, delay, alpha, beta);
            h2_hi1 = if alpha == 0.0 || hi1 < delay {
                0.0
            } else {
                alpha_sq_delay * factor * bessel_i1_over_x_factor(x)
            };
            h2_dummy1 = twiceintlinfunc(lo1, hi1, lo1, h2_lo1, h2_hi1, lo1, hi1) / delta1;
            h2_first = h2_dummy1;
            h2_relval = (reltol * h2_dummy1).abs();

            h3_hi1 = if hi1 <= delay || beta == 0.0 {
                0.0
            } else {
                factor * bessel_i0_factor(x) - exp_beta_delay
            };
            h3_dummy1 = intlinfunc(lo1, hi1, h3_lo1, h3_hi1, lo1, hi1) / delta1;
            h3dash_first = h3_dummy1;
            h3_relval = (reltol * h3_dummy1).abs();
        }
    }

    let mut lo1 = 0.0;
    let mut hi1 = current_time - time_list[time_index];
    let mut delta1 = hi1 - lo1;
    let mut h1_lo1: Value;
    // The twice-integrated h1dash, (I1(bt) + I0(bt)) t e^(-bt) - t, vanishes
    // as beta -> 0: a lossless line has no h1dash term. ngspice's
    // `LTRArlcH1dashTwiceIntFunc` returns `time` there, a branch it never
    // reaches, because an LC card takes LTRA_MOD_LC.
    let mut h1_hi1 = rlc_h1dash_twice(hi1, beta);
    let mut h1_dummy1 = if delta1 != 0.0 { h1_hi1 / delta1 } else { 0.0 };
    let h1dash_first = h1_dummy1;
    let h1_relval = (h1_dummy1 * reltol).abs();

    let mut do_h1 = true;
    let mut do_h2 = true;
    let mut do_h3 = true;

    let mut lo2 = 0.0;
    let mut hi2 = 0.0;
    let mut h1_hi2: Value;
    let mut h2_lo2: Value;
    let mut h2_hi2: Value;
    let mut h3_hi2: Value;
    let mut h2_dummy2: Value;
    let mut h3_dummy2: Value;

    for i in (1..=time_index).rev() {
        if do_h1 || do_h2 || do_h3 {
            lo2 = lo1;
            hi2 = hi1;

            lo1 = hi2;
            hi1 = current_time - time_list[i - 1];
            delta1 = time_list[i] - time_list[i - 1];
        }

        if do_h1 {
            h1_hi2 = h1_hi1;
            let h1_dummy2 = h1_dummy1;

            h1_lo1 = h1_hi2;
            h1_hi1 = rlc_h1dash_twice(hi1, beta);
            h1_dummy1 = if delta1 != 0.0 {
                (h1_hi1 - h1_lo1) / delta1
            } else {
                0.0
            };
            h1dash[i] = h1_dummy1 - h1_dummy2;
            // A strict test, as the RC kernel's: with a zero chop tolerance
            // ngspice's and Xyce's `<=` (N_DEV_LTRA.C:2517/2551/2570) end the
            // convolution on an exactly zero coefficient, and steps far below
            // the time resolution of the kernel give exactly equal divided
            // differences. That drops every older sample from the sum.
            if h1dash[i].abs() < h1_relval {
                do_h1 = false;
            }
        }

        if i <= aux_index {
            let (x, factor) = if do_h2 || do_h3 {
                rlc_delayed_bessel(hi1, delay, alpha, beta)
            } else {
                (0.0, 0.0)
            };

            if do_h2 {
                h2_lo2 = h2_lo1;
                h2_hi2 = h2_hi1;
                h2_dummy2 = h2_dummy1;

                h2_lo1 = h2_hi2;
                h2_hi1 = if alpha == 0.0 || hi1 < delay {
                    0.0
                } else {
                    alpha_sq_delay * factor * bessel_i1_over_x_factor(x)
                };
                h2_dummy1 = if delta1 != 0.0 {
                    twiceintlinfunc(lo1, hi1, lo1, h2_lo1, h2_hi1, lo1, hi1) / delta1
                } else {
                    0.0
                };
                h2[i] = h2_dummy1 - h2_dummy2 + intlinfunc(lo2, hi2, h2_lo2, h2_hi2, lo2, hi2);
                if h2[i].abs() < h2_relval {
                    do_h2 = false;
                }
            }

            if do_h3 {
                h3_hi2 = h3_hi1;
                h3_dummy2 = h3_dummy1;

                h3_lo1 = h3_hi2;
                h3_hi1 = if hi1 <= delay || beta == 0.0 {
                    0.0
                } else {
                    factor * bessel_i0_factor(x) - exp_beta_delay
                };
                h3_dummy1 = if delta1 != 0.0 {
                    intlinfunc(lo1, hi1, h3_lo1, h3_hi1, lo1, hi1) / delta1
                } else {
                    0.0
                };
                h3dash[i] = h3_dummy1 - h3_dummy2;
                if h3dash[i].abs() < h3_relval {
                    do_h3 = false;
                }
            }
        }
    }

    DistributedRlcCoefficients {
        h1dash_first,
        h2_first,
        h3dash_first,
        h1dash,
        h2,
        h3dash,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_rlc_history_retains_the_damped_bessel_tail() {
        // At beta*t = 1000 neither exp(t) nor I_n(t) fits in f64. The
        // products below use I_n from its power series at higher precision.
        let c = distributed_rlc_coefficients(10.0, 1.0, 1.0, 1001.0, &[0.0, 1.0], 0.0);
        for (actual, expected) in [
            (1.0 + c.h1dash_first, 0.02522817071282),
            (c.h2_first, 0.09470455869867),
            (c.h3dash_first, 0.00597838779276),
            (distributed_rlc_h2(1000.0, 10.0, 1.0, 1.0), 0.00011996772479),
            // sqrt(t² - delay²) rounds to t, but the factor is exp(-1/2).
            (distributed_rlc_h2(1e20, 1e10, 1.0, 1.0), 2.41970724519e-21),
        ] {
            assert!((actual / expected - 1.0).abs() < 1e-6, "{actual:e}");
        }
        assert!(
            [c.h1dash[1], c.h2[1], c.h3dash[1]]
                .iter()
                .all(|v| v.is_finite())
        );
    }

    #[test]
    fn rlc_convolution_keeps_older_history_past_an_exactly_zero_coefficient() {
        // At beta*t below 1e-17 the twice-integrated h1dash rounds to exactly
        // zero, so the two newest intervals give equal (zero) divided
        // differences and an exactly zero coefficient. Those attosecond steps
        // are what a Xyce-dialect run takes at a diode's reverse-recovery
        // snap. The samples behind them still carry the line's own history.
        let start = 1.0e-9;
        let time_list = [
            0.0,
            0.25e-9,
            0.5e-9,
            0.75e-9,
            start,
            start + 1.0e-18,
            start + 2.0e-18,
        ];
        let coeffs =
            distributed_rlc_coefficients(1.0e-9, 0.5, 1.0, start + 3.0e-18, &time_list, 0.0);
        assert_eq!(coeffs.h1dash[6], 0.0, "the sub-resolution coefficient");
        for (index, coefficient) in coeffs.h1dash.iter().enumerate().take(5).skip(1) {
            assert!(
                coefficient.is_finite() && *coefficient != 0.0,
                "h1dash[{index}] = {coefficient:e} was dropped from the convolution"
            );
        }
    }
}

//=============================================================================
// Lossless Transmission Line
//=============================================================================
