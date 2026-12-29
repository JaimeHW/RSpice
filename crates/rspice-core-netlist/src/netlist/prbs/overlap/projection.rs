//! Exact PRBS occupancy when many bit starts project onto one timestamp.
//! A binary64 tick has fixed width between adjacent powers of two.

use super::{Prbs, Value};

// Walk short patterns directly. Longer ones benefit from counting words.
const DIRECT_PHASES: u64 = 1 << 16;

// Normalize ages by a power of two to keep even u64::MAX simultaneous
// ramps finite without rounding the duration ratio before summation.
fn time_unit(duration: Value) -> Value {
    Value::from_bits(duration.to_bits() & (u64::MAX << 52)).max(Value::MIN_POSITIVE)
}

pub(super) fn projected_levels(
    short: Value,
    long: Value,
    rising: bool,
    dwell: [Value; 2],
    [older, recent]: [Value; 2],
) -> [Value; 2] {
    // Keep the corrections over a common denominator. Dividing the
    // three terms separately can move an exact rail crossing by a
    // fraction of an ulp and leave a nonzero slope on the clipped side.
    let s = short / time_unit(short);
    let l = long / time_unit(long);
    let gap = (long - short) / time_unit(long);
    let level = |duration: Value, sign: Value| {
        rspice_veriloga_runtime::arithmetic::sum_products_ratio(
            [
                (duration / time_unit(short), l),
                (sign * older, s),
                (sign * recent, gap),
            ]
            .into_iter(),
            [(s, l)].into_iter(),
        )
        .unwrap_or_else(|_| duration / short + sign * (older / l + (recent / s) * (gap / l)))
    };
    let sign = if rising { -1.0 } else { 1.0 };
    [level(dwell[1], sign), level(dwell[0], -sign)]
}

#[derive(Default)]
struct Moments {
    counts: [u64; 2],
    positions: [u128; 2],
}

// Sum floor((a*i+b)/m) for 0 <= i < n. Exchanging the two axes of
// the lattice reduces the denominator at every iteration.
fn floor_sum(mut n: u128, mut m: u128, mut a: u128, mut b: u128) -> u128 {
    let mut sum = 0;
    loop {
        if a >= m {
            sum += n * (n - 1) / 2 * (a / m);
            a %= m;
        }
        if b >= m {
            sum += n * (b / m);
            b %= m;
        }
        let top = a * n + b;
        if top < m {
            return sum;
        }
        n = top / m;
        b = top % m;
        std::mem::swap(&mut a, &mut m);
    }
}

/// The tick at index k is (base + (k - first) * step) / unit, rounded
/// to nearest with ties to even, minus the rounded origin.
struct Grid {
    first: u64,
    end: u64,
    span: u64,
    step: u128,
    unit: u128,
    base: u128,
    rounded: u128,
    exact: bool,
}

impl Grid {
    fn new(source: &Prbs, first: u64, end: u64, span: u64, tick: Value) -> Self {
        let q = source.timing.bit_period / tick;
        // Separate the integer significand (at most 53 bits) from the
        // power-of-two denominator. Multiplication by any bit index fits
        // in 117 bits. Only the parity of the origin affects half-tick ties.
        let unit = 1_u128 << (1075 - (q.to_bits() >> 52));
        let step = u128::from((1 << 52) | (q.to_bits() & ((1 << 52) - 1)));
        let d = source.timing.delay;
        let r = d.abs() % (2.0 * tick);
        let offset = r / tick * unit as Value;
        let exact = offset.fract() == 0.0 && (r == 0.0 || offset != 0.0);
        let delay = if d < 0.0 {
            2 * unit - (offset.ceil() as u128).max(u128::from(r != 0.0))
        } else {
            offset as u128
        };
        let raw = (i128::from(first) - i128::from(source.memo.clock_origin)) * step as i128;
        let base = (raw + delay as i128).rem_euclid(2 * unit as i128) as u128;
        let rounded = (base + unit / 2) / unit - u128::from(exact && base == unit / 2);

        Self {
            first,
            end,
            span,
            step,
            unit,
            base,
            rounded,
            exact,
        }
    }

    // Index of the last bit mapped onto this tick, before division by step.
    fn boundary(&self, i: u64) -> u128 {
        let t = self.rounded + u128::from(i);
        t * self.unit + self.unit / 2 - self.base - u128::from(!self.exact || !t.is_multiple_of(2))
    }

    // An even stride in ticks preserves tie parity. Find a nearby
    // integral stride in bits. Each copy then advances by that stride
    // until the residual drift crosses another bit boundary. With q
    // starting points and at most one extra break per point, the work
    // estimate bounds storage to twice the budget, even over long spans.
    fn runs(
        &self,
        multiple: u64,
        budget: u64,
        mut visit: impl FnMut(u64, u64, u64),
    ) -> Option<u64> {
        let distance = self.step * u128::from(multiple);
        let mut best = self.step * u128::from(budget);
        let mut selected = (self.span <= budget).then_some((self.span, 0));
        for q in (2..=self.span.min(budget)).step_by(2) {
            let minimum = u128::from(q) * self.step;
            if minimum >= best {
                break;
            }
            let width = u128::from(q) * self.unit;
            let cycles = (width + distance / 2) / distance;
            let drift = width.abs_diff(cycles * distance);
            if drift >= self.step {
                continue;
            }
            let work = drift * u128::from(self.span) + minimum;
            if work < best {
                best = work;
                selected = Some((q, cycles * u128::from(multiple)));
            }
        }
        let (q, bits) = selected?;
        let stride = u64::try_from(bits).ok()?;
        let width = u128::from(q) * self.unit;
        let drift = width.abs_diff(self.step * bits);
        for i in 0..q {
            let count = 1 + (self.span - 1 - i) / q;
            let offset = self.boundary(i) % self.step;
            let mut limit = if width >= self.step * bits {
                self.step - offset
            } else {
                offset + 1
            };
            let mut skip = 0;
            while skip < count {
                let end = if count == 1 || drift == 0 {
                    count
                } else {
                    limit.div_ceil(drift).min(u128::from(count)) as u64
                };
                let index = self.first + (self.boundary(i + skip * q) / self.step) as u64;
                visit(index, end - skip, stride);
                limit += self.step;
                skip = end;
            }
        }
        Some(stride)
    }

    // By summation by parts each moment is the final tick times the
    // number of transitions, less a prefix count at each earlier tick.
    // Sort those prefixes by phase to walk at most one pattern.
    fn prefix_moments(&self, source: &Prbs, period: u64) -> Option<Moments> {
        let (first, span) = (self.first, self.span);
        let len = self.end - first + 1;
        if period > u64::from(u32::MAX) || len.min(period) <= DIRECT_PHASES {
            return None;
        }
        let mut visits = Vec::new();
        let mut whole = 0;
        self.runs(period, DIRECT_PHASES * 2, |index, len, stride| {
            let from = index - (first - 1);
            let n = u128::from(len);
            whole += n * u128::from(from / period) + n * (n - 1) / 2 * u128::from(stride / period);
            visits.push(((from % period) as u32, len));
        })?;
        let tail = len % period;
        visits.push((tail as u32, 0));
        visits.sort_unstable();
        let origin = (first - 1) % period;
        let mut totals = [0u64; 2];
        let mut before = source.bit(origin);
        let mut prev = 0;
        let mut prefixes = [0u128; 2];
        let mut result = Moments::default();
        for (index, copies) in visits {
            let index = u64::from(index);
            if index > prev {
                let changes = source.register.dwell_counts(origin + prev, index - prev)[1];
                totals[0] += changes / 2;
                totals[1] += changes / 2;
                if !changes.is_multiple_of(2) {
                    before = !before;
                    totals[usize::from(before)] += 1;
                }
                prev = index;
            }
            if copies == 0 {
                result.counts = totals;
            }
            for i in 0..2 {
                prefixes[i] += u128::from(copies) * u128::from(totals[i]);
            }
        }
        if len >= period {
            let (_, counts) = source.cycle_counts(0, period, period)?;
            for i in 0..2 {
                result.counts[i] += len / period * counts[i];
                prefixes[i] += whole * u128::from(counts[i]);
            }
        }
        for (i, prefix) in prefixes.into_iter().enumerate() {
            result.positions[i] = u128::from(span) * u128::from(result.counts[i]) - prefix;
        }
        Some(result)
    }

    // A fallback independent of elapsed time. Sum the projected clocks
    // of each recurring transition, correcting half ticks rounded down.
    fn moments(&self, source: &Prbs, period: u64) -> Moments {
        if let Some(r) = self.prefix_moments(source, period) {
            return r;
        }
        let Self {
            first,
            end,
            step,
            unit,
            base,
            rounded,
            exact,
            ..
        } = *self;
        let start = first - 1;
        let at = source.edge_time(first);
        let visit = (end - start).min(period);
        let advance = u128::from(period) * step;
        let ties = |n, increment, limit| {
            floor_sum(n, 2 * unit, increment, limit) - floor_sum(n, 2 * unit, increment, limit - 1)
        };
        let has_ties = visit < end - start
            && exact
            && ties(u128::from(end - start), step, base + unit + unit / 2) > 0;
        let sum = |k: u64, n: u128| {
            if n == 1 {
                return u128::from(source.edge_time(k).to_bits().abs_diff(at.to_bits()));
            }
            let pos = u128::from(k - first) * step + base;
            let up = floor_sum(n, unit, advance, pos + unit / 2) - rounded * n;
            if !has_ties {
                return up;
            }
            up - ties(n, advance, pos + unit + unit / 2)
        };
        let mut groups = Moments::default();
        for (k, before, bit) in source.bit_pairs(start, start + visit) {
            if before == bit {
                continue;
            }
            let up = usize::from(bit);
            let n = 1 + (end - k) / period;
            groups.counts[up] += n;
            groups.positions[up] += sum(k, u128::from(n));
        }
        groups
    }

    // Allow more runs for very long patterns. Process at most 65,536
    // runs and four endpoints per run at once, keeping the two vectors
    // within 5 MiB even across the longest compressed windows.
    fn spaced(&self, source: &Prbs, period: u64) -> Option<u64> {
        let mut runs = Vec::new();
        let mut total = 0;
        let budget = (period / 2).clamp(DIRECT_PHASES / 2, 1 << 20);
        let interval = self.runs(1, budget, |index, len, stride| {
            runs.push((index % period, len));
            if runs.len() == DIRECT_PHASES as usize {
                total += Self::count_runs(source, period, stride, &runs);
                runs.clear();
            }
        })?;
        if !runs.is_empty() {
            total += Self::count_runs(source, period, interval, &runs);
        }
        Some(total)
    }

    // Sort endpoints by their ordinal in the orbit of regularly sampled
    // bits. Walk each orbit at most once in this batch. A full maximal
    // cycle has a known population, so count just its remainder.
    fn count_runs(source: &Prbs, period: u64, interval: u64, runs: &[(u64, u64)]) -> u64 {
        if interval.is_multiple_of(period) {
            return runs
                .iter()
                .map(|&(index, len)| if source.bit(index) { len } else { 0 })
                .sum();
        }
        // Map a register index to its ordinal in that class.
        let (mut a, mut b) = (period, interval % period);
        let (mut x, mut y) = (0_i128, 1_i128);
        while b != 0 {
            (a, b, x, y) = (b, a % b, y, x - i128::from(a / b) * y);
        }
        let cycle = period / a;
        let inverse = x.rem_euclid(i128::from(cycle)) as u64;
        let mut changes = Vec::new();
        let mut high = 0;
        for &(index, mut len) in runs {
            let start = index % a * cycle;
            let phase = (index / a * inverse) % cycle;
            if a == 1 && period == (1u64 << source.register_length()) - 1 {
                high += len / cycle * period.div_ceil(2);
                len %= cycle;
            }
            let weight = ((phase + len) / cycle) as i64;
            if weight != 0 {
                changes.extend([(start, weight), (start + cycle, -weight)]);
            }
            changes.extend([(start + phase, 1), (start + (phase + len) % cycle, -1)]);
        }
        changes.sort_unstable();
        let mut count = source.register.count_spaced(interval);
        let (mut active, mut pos) = (0i64, 0u64);
        let mut last = None;
        for (end, delta) in changes {
            if pos < end && active > 0 {
                let start = (last != Some(pos) || pos.is_multiple_of(cycle))
                    .then(|| (pos / cycle + (pos % cycle) * (interval % period)) % period);
                high += count(start, end - pos) * active as u64;
                last = Some(end);
            }
            pos = end;
            active += delta;
        }
        high
    }

    fn sampled(&self, source: &Prbs, period: u64) -> Option<u64> {
        let (first, step, unit, span) = (self.first, self.step, self.unit, self.span);
        if span == 0 {
            return Some(0);
        }

        if step >= 2 * unit
            && let Some((widths, _)) = source.cycle_counts(first, self.end, period)
        {
            let whole = step / (2 * unit) * 2;
            let fixed = u128::from(widths[1]) * whole;
            let remainder = Self {
                step: step - whole * unit,
                span: span - (u128::from(self.end - first) * whole) as u64,
                ..*self
            };
            if remainder.step == 0 {
                return Some(fixed as u64);
            }
            return Some(fixed as u64 + remainder.sampled(source, period)?);
        }
        self.spaced(source, period)
    }
}

// When a clock window straddles a power of two, finish the sum on one
// side of that boundary before changing tick size.
impl Prbs {
    pub(super) fn projected_overlap(
        &self,
        mut start: u64,
        end: u64,
        period: u64,
        time: Value,
        recent: bool,
    ) -> ([u64; 2], [Value; 2], Value) {
        let rise = self.timing.rise;
        let fall = self.timing.fall;
        let (short, long) = (rise.min(fall), rise.max(fall));
        let rising = rise > fall;
        let unit = time_unit(if recent { short } else { long });
        let mut counts = [0, 0];
        let mut dwell = [0.0, 0.0];
        let mut correction = 0.0;
        let mut prior_age = short;
        let final_time = self.edge_time(end);
        while start < end {
            let first = start + 1;
            let at = self.edge_time(first);
            let mut finish = if at.to_bits() >> 52 == final_time.to_bits() >> 52 {
                end
            } else {
                let mask = (1u64 << 52) - 1;
                let limit = if at < 0.0 {
                    at.to_bits() & !mask
                } else {
                    at.to_bits() | mask
                };
                self.latest_edge(Value::from_bits(limit), false)
                    .min(end)
                    .max(first)
            };
            let mut last = self.edge_time(finish);
            let magnitude = at.abs().min(last.abs());
            let tick = if at == last {
                0.0
            } else {
                magnitude.next_up() - magnitude
            };
            // Outside this range the entire pattern spans at most two
            // ticks, or there is only one bit in this exponent range.
            // Consume one timestamp at a time in either case.
            if at != last
                && !(2.0_f64.powi(-64)..2.0_f64.powi(52)).contains(&(self.timing.bit_period / tick))
            {
                finish = self.latest_edge(at, false).min(finish).max(first);
                last = at;
            }
            let span = at.to_bits().abs_diff(last.to_bits());
            let grid = || Grid::new(self, first, finish, span, tick);
            if long == short
                && at < 0.0
                && final_time.abs() <= at.abs()
                && span > 0
                && {
                    let g = grid();
                    g.exact && g.base % g.unit == 0 && g.step % g.unit == 0
                }
                && let Some((widths, _)) = self.cycle_counts(first, end, period)
            {
                for i in 0..2 {
                    dwell[i] += widths[i] as Value * self.timing.bit_period;
                }
                dwell[usize::from(self.bit(start))] += prior_age - (time - at).min(short);
                prior_age = (time - final_time).min(short);
                break;
            }
            let mut moments = Moments::default();
            let high = if span == 0 {
                if long != short {
                    for up in [false, true] {
                        if recent || up == rising {
                            moments.counts[usize::from(up)] = self.transitions(start, finish, up);
                        }
                    }
                }
                0
            } else if long == short
                && (finish - start).min(period) > DIRECT_PHASES
                && let Some(value) = grid().sampled(self, period)
            {
                u128::from(value)
            } else {
                moments = grid().moments(self, period);
                // Each high interval ends on a fall or at the last clock.
                moments.positions[0] + u128::from(self.bit(finish)) * u128::from(span)
                    - moments.positions[1]
            };
            if recent {
                if span != 0 {
                    dwell[0] += (u128::from(span) - high) as Value * tick;
                    dwell[1] += high as Value * tick;
                }
                dwell[usize::from(self.bit(start))] += prior_age - (time - at).min(short);
                prior_age = (time - last).min(short);
            }
            if long > short {
                for up in [false, true] {
                    if recent || up == rising {
                        counts[usize::from(up)] += moments.counts[usize::from(up)];
                    }
                }
                let n = moments.counts[usize::from(rising)];
                let pos = moments.positions[usize::from(rising)];
                correction += if recent {
                    let remaining = u128::from(n) * u128::from(span) - pos;
                    n as Value * ((time - last) / unit) + remaining as Value * (tick / unit)
                } else {
                    n as Value * ((long - (time - at)) / unit) + pos as Value * (tick / unit)
                };
            }
            start = finish;
        }
        if recent {
            dwell[usize::from(self.bit(end))] += prior_age;
        }
        (counts, dwell, correction)
    }
}
