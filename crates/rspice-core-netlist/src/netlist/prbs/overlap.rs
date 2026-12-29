//! Evaluation of PRBS ramps that span many bit times.

use super::{DIRECT_BITS, Prbs, PrbsTiming, Value};

mod projection;

impl Prbs {
    // Walk a bounded slice after one jump, including the bit preceding
    // its first edge, even when the source started far before time zero.
    pub(super) fn bit_pairs(
        &self,
        from: u64,
        end: u64,
    ) -> impl Iterator<Item = (u64, bool, bool)> + '_ {
        let mut bits = self.register.bits_starting_at(from);
        let mut before = bits.next().unwrap_or(false);
        (from..end)
            .zip(bits)
            .map(move |(index, bit)| (index + 1, std::mem::replace(&mut before, bit), bit))
    }

    // For arbitrary taps finding a period can visit and store up to
    // the square root of the register's state count. Walk a shorter
    // window directly unless the period is already known.
    fn repeat_stride(&self, span: u64) -> u64 {
        let search = 1_u64 << self.register_length().div_ceil(2);
        if span > DIRECT_BITS && (span >= search || self.memo.period.get().is_some()) {
            self.sequence_period()
        } else {
            u64::MAX
        }
    }

    // Count whole cycles and the shorter of the tail and its complement.
    // Work in phase coordinates so even a complement extending past
    // u64::MAX has a valid end.
    fn cycle_counts(&self, first: u64, end: u64, stride: u64) -> Option<([u64; 2], [u64; 2])> {
        if stride == u64::MAX {
            return None;
        }
        let len = end - first;
        let whole = len / stride;
        let tail = len % stride;
        // A maximal sequence visits every nonzero state. Half of all
        // states have the output set, half have unequal adjacent bits.
        // Other taps require the actual seed's occupancy and transitions.
        let maximal = stride == (1_u64 << self.register_length()) - 1;
        let cycle = if maximal {
            [stride.div_ceil(2); 2]
        } else if whole > 0 {
            self.register.dwell_counts(0, stride)
        } else {
            [0; 2]
        };
        let subtract = tail > stride / 2 && (maximal || whole > 0);
        let (start, count) = if subtract {
            (end % stride, stride - tail)
        } else {
            (first % stride, tail)
        };
        let partial = self.register.dwell_counts(start, count);
        // Combine the complement before adding, so an alternating source
        // with u64::MAX changes never needs to count one more than that.
        let combine = |i: usize| {
            let extra = if subtract {
                cycle[i] - partial[i]
            } else {
                partial[i]
            };
            whole * cycle[i] + extra
        };
        let highs = combine(0);
        let changes = combine(1);
        let rises = changes / 2 + u64::from(!changes.is_multiple_of(2) && !self.bit(first));
        Some(([len - highs, highs], [changes - rises, rises]))
    }

    fn transitions(&self, first: u64, end: u64, rising: bool) -> u64 {
        if first >= end {
            return 0;
        }
        let stride = self.repeat_stride(end - first);
        if let Some((_, counts)) = self.cycle_counts(first, end, stride) {
            return counts[usize::from(rising)];
        }
        self.bit_pairs(first, end)
            .filter(|&(_, before, bit)| bit != before && bit == rising)
            .count() as u64
    }

    // With equal edge durations the sum of ramps is the moving average
    // of the ideal bits over that duration. Slowing one direction adds a
    // triangular correction of one sign for each transition of that kind.
    #[cold]
    pub(super) fn many_ramps(&self, time: Value, left: bool, latest: u64) -> (Value, Value) {
        if self.is_constant() {
            return (self.level(self.bit(0)), 0.0);
        }
        let PrbsTiming {
            rise,
            fall,
            bit_period,
            ..
        } = self.timing;
        let short = rise.min(fall);
        let long = rise.max(fall);
        let rising = rise > fall;
        let incoming = latest;
        // Incoming and outgoing voltages coincide unless a complete
        // transition fits inside the rounding of this clock.
        let latest = if left && time + short != time {
            self.latest_edge(time, false)
        } else {
            latest
        };
        let first = self.latest_corner(time, false, long).min(latest);
        let split = self.latest_corner(time, false, short).min(latest);
        let fraction = (long - short) / long;
        let triangle = |k| {
            let start = self.edge_time(k);
            if time == start + long {
                0.0
            } else if time == start + short {
                (long - (time - start).min(long)) / long
            } else if k > split {
                fraction * ((time - start) / short)
            } else {
                (long - (time - start)) / long
            }
        };
        // A partial sum above one proves the level is clamped, even
        // without knowing any of the other nonnegative corrections.
        // Use extra margin for rounding, then keep accumulating if needed.
        if long > short && latest.saturating_sub(first) > 128 {
            let mid = first + (latest - first) / 2;
            let mut sum = 0.0;
            for (k, prev, bit) in self.bit_pairs(mid, latest).take(128) {
                if bit != prev && bit == rising {
                    sum += triangle(k);
                    if sum > 1.5 {
                        return (self.level(!rising), 0.0);
                    }
                }
            }
        }
        // Only ideal edges repeat on a uniform time grid. Jitter requires
        // the individual clocks of all contributing transitions.
        let period = if self.ideal {
            self.repeat_stride(latest.saturating_sub(first))
        } else {
            u64::MAX
        };
        let mut counts = [0_u64; 2];
        let mut correction = 0.0;
        let mut projected = [0.0; 2];
        // Time spent at each bit level in the most recent short window.
        let mut dwell = [0.0; 2];
        for (start, end, recent) in [(first, split, false), (split, latest, true)] {
            let len = end.saturating_sub(start);
            if len == 0 {
                continue;
            }
            let mut widths = [0_u64; 2];
            let mut prior_age = short;
            if self.ideal && time.abs().max(short) * (2.0 * Value::EPSILON) >= bit_period {
                let (changes, occupied, delta) =
                    self.projected_overlap(start, end, period, time, recent);
                if long == short {
                    // With equal durations only the endpoint bits determine
                    // the slope, even if a tick hides many transitions.
                    let before = self.bit(if left {
                        self.latest_corner(time, true, short)
                    } else {
                        start
                    });
                    let after = self.bit(incoming);
                    let rates = [u64::from(before && !after), u64::from(!before && after)];
                    return self.ramp_output(
                        [occupied[1] / short, occupied[0] / short],
                        rates,
                        left,
                    );
                }
                counts[0] += changes[0];
                counts[1] += changes[1];
                if recent {
                    dwell = occupied;
                }
                projected[usize::from(recent)] = delta;
                continue;
            }
            // With jitter we must visit the actual projected clocks. A
            // small window can still contain many logical starts.
            if time.abs().max(short) * Value::EPSILON >= bit_period
                && self
                    .edge_time(start + 1)
                    .to_bits()
                    .abs_diff(self.edge_time(end).to_bits())
                    < DIRECT_BITS
            {
                let mut before = start;
                while before < end {
                    let at = self.edge_time(before + 1);
                    let last = self.latest_edge(at, false).min(end).max(before + 1);
                    if recent {
                        let age = (time - at).min(short);
                        dwell[usize::from(self.bit(before))] += prior_age - age;
                        prior_age = age;
                    }
                    for up in [false, true] {
                        if recent || up == rising {
                            let n = self.transitions(before, last, up);
                            counts[usize::from(up)] += n;
                            if long > short && up == rising {
                                correction += n as Value * triangle(before + 1);
                            }
                        }
                    }
                    before = last;
                }
                if recent {
                    dwell[usize::from(self.bit(end))] += prior_age;
                }
                continue;
            }
            // Over complete periods the same transition repeats with
            // linearly varying weight. Its mean is the endpoint average.
            let mut visit = len.min(period);
            if long == short
                && let Some(totals) = self.cycle_counts(start, end, period)
            {
                (widths, counts) = totals;
                visit = 0;
            }
            for (k, before, now) in self.bit_pairs(start, start + visit) {
                let copies = 1 + (end - k) / period;
                widths[usize::from(before)] += copies;
                if now != before && (recent || now == rising) {
                    if recent && !self.ideal {
                        let age = (time - self.edge_time(k)).min(short);
                        dwell[usize::from(before)] += prior_age - age;
                        prior_age = age;
                    }
                    counts[usize::from(now)] += copies;
                    if long > short && now == rising {
                        let last = k + (copies - 1) * period;
                        correction += if k == last {
                            triangle(k)
                        } else {
                            0.5 * copies as Value * (triangle(k) + triangle(last))
                        };
                        if correction > 1.5 {
                            return (self.level(!rising), 0.0);
                        }
                    }
                }
            }
            if recent && !self.ideal {
                dwell[usize::from(self.bit(latest))] += prior_age;
            } else if recent {
                let initial = self.bit(start);
                widths[usize::from(initial)] -= 1;
                dwell = widths.map(|n| n as Value * bit_period);
                let first_end = self.edge_time(start + 1);
                if time != first_end + short {
                    dwell[usize::from(initial)] += (short - (time - first_end)).max(0.0);
                }
                dwell[usize::from(self.bit(latest))] += (time - self.edge_time(latest)).min(short);
            }
        }
        if split == latest {
            dwell[usize::from(self.bit(latest))] = short;
        }
        if left {
            // Both limits use the same voltage. For incoming slopes include
            // ramps ending now, and exclude those just starting.
            for (up, duration) in [(false, fall), (true, rise)] {
                let previous = self.latest_corner(time, true, duration);
                let done = if up == rising { first } else { split };
                counts[usize::from(up)] += self.transitions(previous, done, up);
                counts[usize::from(up)] -= self.transitions(incoming, latest, up);
            }
        }
        if projected != [0.0; 2] {
            let levels = projection::projected_levels(short, long, rising, dwell, projected);
            return self.ramp_output(levels, counts, left);
        }
        let signed = if rising { -correction } else { correction };
        let from_low = dwell[1] / short + signed;
        let from_high = dwell[0] / short - signed;
        self.ramp_output([from_low, from_high], counts, left)
    }
}
