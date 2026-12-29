use super::*;

const NS: Value = 1e-9;

fn timing(delay: Value, bit_period: Value, rise: Value, fall: Value) -> PrbsTiming {
    PrbsTiming {
        delay,
        bit_period,
        rise,
        fall,
    }
}

fn source(taps: &[u32], seed: u64, jitter: Jitter) -> Prbs {
    Prbs::new(
        [0.0, 1.0],
        timing(0.0, NS, 0.1 * NS, 0.1 * NS),
        taps,
        seed,
        jitter,
    )
    .expect("a valid source")
}

fn text(bits: &[bool]) -> String {
    bits.iter()
        .map(|&bit| if bit { '1' } else { '0' })
        .collect()
}

/// A second register, written as the textbook generator of the polynomial
/// `x^n + x^k + 1` (the PRBS7 program of Wikipedia's "Pseudorandom binary
/// sequence" article, generalised): the state shifts left, its newest bit is
/// the XOR of the bits `n` and `k` back, and from an all-ones state the
/// sequence is `n` ones followed by the bits shifted in.
fn textbook(n: u32, k: u32, count: usize) -> Vec<bool> {
    let mask = (1u64 << n) - 1;
    let mut state = mask;
    let mut bits = vec![true; n as usize];
    while bits.len() < count {
        let new = ((state >> (n - 1)) ^ (state >> (k - 1))) & 1;
        state = ((state << 1) | new) & mask;
        bits.push(new == 1);
    }
    bits.truncate(count);
    bits
}

/// The HSPICE User Guide's own example: `LFSR (0 1 0 1n 1n 10meg 3 [2, 5])`,
/// "output is 1100011111001101". The taps are sorted, the seed's least
/// significant bit leaves first, and stage 1 takes the XOR of the taps.
#[test]
fn the_hspice_guides_example_sequence() {
    let prbs = source(&[2, 5], 3, Jitter::default());
    assert_eq!(text(&prbs.first_bits(16)), "1100011111001101");
    assert_eq!(prbs.taps(), vec![5, 2]);
    assert_eq!(prbs.register_length(), 5);
}

/// The standard sequences match the textbook generator of their ITU-T O.150
/// polynomial for 200 bits, read in order and read at random.
#[test]
fn standard_sequences_match_their_polynomials() {
    for (n, k) in [(7, 6), (9, 5), (15, 14), (23, 18), (31, 28)] {
        let taps = standard_taps(n).expect("standard taps");
        assert_eq!(taps, [n, k], "PRBS{n} taps");
        let prbs = source(taps, (1u64 << n) - 1, Jitter::default());
        let expected = textbook(n, k, 200);
        assert_eq!(prbs.first_bits(200), expected, "PRBS{n} in order");
        for index in [199u64, 0, 150, 63, 64, 65, 3, 128, 127, 31] {
            assert_eq!(
                prbs.bit(index),
                expected[index as usize],
                "PRBS{n} bit {index} read at random"
            );
        }
    }
}

/// PRBS7, PRBS9 and PRBS15 repeat after 2^n - 1 bits, counted, and each
/// period has the run structure every maximal-length sequence has: 2^(n-1)
/// ones, one run of n ones, and no run of zeros longer than n - 1.
#[test]
fn maximal_sequences_repeat_after_every_non_zero_state() {
    for n in [7u32, 9, 15] {
        let taps = standard_taps(n).expect("standard taps");
        let prbs = source(taps, (1u64 << n) - 1, Jitter::default());
        let states = (1usize << n) - 1;
        let bits = prbs.first_bits(2 * states + n as usize);
        let window = |start: usize| &bits[start..start + n as usize];
        let repeat = (1..=states + 1)
            .find(|&start| window(start) == window(0))
            .expect("the sequence repeats");
        assert_eq!(repeat, states, "PRBS{n} period");
        assert_eq!(prbs.sequence_period(), states as u64);

        let period = &bits[..states];
        assert_eq!(period.iter().filter(|&&bit| bit).count(), 1 << (n - 1));
        let longest = |value: bool| {
            period
                .split(|&bit| bit != value)
                .map(<[bool]>::len)
                .max()
                .unwrap_or(0)
        };
        assert_eq!(longest(true), n as usize, "PRBS{n} longest run of ones");
        assert!(longest(false) < n as usize, "PRBS{n} longest run of zeros");
    }
}

#[test]
fn the_waveform_holds_bit_zero_then_ramps_at_each_change() {
    // Bits 1 1 0 0 0 1 1 1 1 1 0 ...; levels 2 and 4; rise 0.2 ns, fall 0.4 ns.
    let delay = 3.0 * NS;
    let prbs = Prbs::new(
        [2.0, 4.0],
        timing(delay, NS, 0.2 * NS, 0.4 * NS),
        &[5, 2],
        3,
        Jitter::default(),
    )
    .expect("a valid source");
    let value = |time: Value| prbs.value_and_slope(time, false).0;
    let slope = |time: Value| prbs.value_and_slope(time, false).1;
    // Bit 0 is a one, held from time zero through the delay and its own bit.
    for time in [0.0, delay, delay + 1.5 * NS] {
        assert_eq!(value(time), 4.0, "at {time}");
        assert_eq!(slope(time), 0.0);
    }
    // Edge 2 (bit 1 to bit 2, a one to a zero) falls over 0.4 ns.
    let edge = delay + 2.0 * NS;
    assert_eq!(prbs.edge_time(2), edge);
    assert_eq!(prbs.value_and_slope(edge, true), (4.0, 0.0));
    assert_eq!(prbs.value_and_slope(edge, false), (4.0, -2.0 / (0.4 * NS)));
    assert!((value(edge + 0.1 * NS) - 3.5).abs() < 1e-12);
    let end = edge + 0.4 * NS;
    assert!((prbs.value_and_slope(end, true).1 + 2.0 / (0.4 * NS)).abs() < 1.0);
    assert_eq!(prbs.value_and_slope(end + 1e-15, false), (2.0, 0.0));
    // Edge 5 (zero to one) rises over 0.2 ns.
    let edge = delay + 5.0 * NS;
    assert!((value(edge + 0.05 * NS) - 2.5).abs() < 1e-12);
    assert!((slope(edge + 0.05 * NS) - 2.0 / (0.2 * NS)).abs() < 1.0);
    assert_eq!(value(edge + 0.5 * NS), 4.0);
    // A repeated bit is no edge: bits 2 to 4 are all zero.
    assert_eq!(value(delay + 3.0 * NS), 2.0);
    assert_eq!(slope(delay + 3.0 * NS), 0.0);
}

#[test]
fn prbs_ramps_reach_their_levels_on_the_scheduled_clocks() {
    let fall = 0.74 * Value::EPSILON;
    let prbs = Prbs::new(
        [0.1, 1.2],
        timing(0.0, 0.25, 0.1, fall),
        &[2, 5],
        3,
        Jitter::default(),
    )
    .unwrap();
    for (index, duration, from, to) in [(2, fall, 1.2, 0.1), (5, 0.1, 0.1, 1.2)] {
        let edge = prbs.edge_time(index);
        let end = edge + duration;
        let slope = (to - from) / duration;
        assert!(end > edge);
        assert_eq!(prbs.value_and_slope(edge, true), (from, 0.0));
        assert_eq!(prbs.value_and_slope(edge, false), (from, slope));
        assert_eq!(prbs.value_and_slope(end, true), (to, slope));
        assert_eq!(prbs.value_and_slope(end, false), (to, 0.0));
    }
    let advanced = Prbs::new(
        [0.0, 1.0],
        timing(-5.0, 1.0, 1.0, 1.0),
        &[2, 5],
        3,
        Jitter::default(),
    )
    .unwrap();
    assert_eq!(advanced.value_and_slope(1e-20, false), (1e-20, 1.0));
}

#[test]
fn prbs_wide_levels_can_have_finite_ramp_values_and_slopes() {
    for high in [1e308, -Value::MAX] {
        let prbs = Prbs::new(
            [-high, high],
            timing(0.0, 8.0, 4.0, 4.0),
            &[2, 5],
            3,
            Jitter::default(),
        )
        .unwrap();
        for (start, level) in [(16.0, high), (40.0, -high)] {
            for i in 0..=4 {
                let t = start + Value::from(i);
                let expected = (1.0 - Value::from(i) * 0.5) * level;
                assert_eq!(prbs.value_and_slope(t, i == 4), (expected, -0.5 * level));
            }
        }
    }
}

#[test]
fn clipped_prbs_ramps_hold_the_rail_until_the_last_overlap_ends() {
    for [low, high] in [[0.0, 1.0], [1.0, 0.0]] {
        // The fall from t=2 to 8 overlaps the rise from 5 to 6.5.
        // Their sum reaches the upper bit's level at 6, then exceeds it.
        let prbs = Prbs::new(
            [low, high],
            timing(0.0, 1.0, 1.5, 6.0),
            &[2, 5],
            3,
            Jitter::default(),
        )
        .unwrap();
        assert_eq!(prbs.value_and_slope(6.0, true), (high, 0.5 * (high - low)));
        assert_eq!(prbs.value_and_slope(6.0, false), (high, 0.0));
        for time in [6.5, 7.0, 8.0] {
            for left in [false, true] {
                assert_eq!(prbs.value_and_slope(time, left), (high, 0.0));
            }
        }
        // Two falling ramps later pull the sum back inside the range.
        assert_eq!(prbs.value_and_slope(20.5, true), (high, 0.0));
        assert_eq!(
            prbs.value_and_slope(20.5, false),
            (high, (low - high) / 3.0)
        );
        for corner in prbs.edges_until(64.0) {
            assert_eq!(
                prbs.value_and_slope(corner, true).0,
                prbs.value_and_slope(corner, false).0
            );
        }
    }
}

#[test]
fn long_prbs_ramps_sum_whole_periods_and_preserve_small_slopes() {
    // A 31-bit pattern with 16 ones and eight falling edges per period.
    let width = 31.0 * 2.0_f64.powi(36);
    let make = |fall, jitter| {
        Prbs::new(
            [0.0, 1.0],
            timing(-width, 1.0, width, fall),
            &[2, 5],
            3,
            jitter,
        )
        .unwrap()
    };
    let uniform = make(width, Jitter::default());
    assert_eq!(uniform.value_and_slope(0.0, false), (16.0 / 31.0, 0.0));

    // Delaying each fall by one bit's duration adds its age divided
    // by width * (width + 1). Sum the mean age at each falling phase.
    let slower = make(width + 1.0, Jitter::default());
    let mut mean_age = 0.0;
    for (i, pair) in slower.first_bits(32).windows(2).enumerate() {
        if pair == [true, false] {
            mean_age += (width + 31.0) * 0.5 - (i + 1) as Value;
        }
    }
    let expected = 16.0 / 31.0 + mean_age / (31.0 * (width + 1.0));
    let slope = 8.0 / (31.0 * (width + 1.0));
    let (value, derivative) = slower.value_and_slope(0.0, false);
    assert!((value - expected).abs() < 1e-14);
    assert!((derivative / slope - 1.0).abs() < 1e-14);
    let clipped = make(
        0.125,
        Jitter {
            random_rms: 0.05,
            ..Jitter::default()
        },
    );
    assert_eq!(clipped.value_and_slope(0.0, false), (0.0, 0.0));
}

#[test]
fn equal_prbs_ramps_covering_billions_of_bits_keep_the_partial_period() {
    for n in [31, 32] {
        let period = (1_u64 << n) - 1;
        for extra in [-1, 0, 1] {
            let width = 8.0 * period as Value + Value::from(extra);
            let prbs = Prbs::new(
                [0.0, 1.0],
                timing(-16.0 * period as Value, 1.0, width, width),
                standard_taps(n).unwrap(),
                1,
                Jitter::default(),
            )
            .unwrap();
            // Eight complete periods end at t=0. Shortening the window
            // omits the first bit, lengthening it adds the previous bit.
            let level = |k| prbs.level(prbs.bit(k));
            let (change, start) = match extra {
                -1 => (-level(0), 1),
                1 => (level(period - 1), period - 1),
                _ => (0.0, 0),
            };
            let high_time = 8.0 * (1_u64 << (n - 1)) as Value + change;
            let (v, slope) = prbs.value_and_slope(0.0, false);
            assert!((v - high_time / width).abs() <= Value::EPSILON);
            assert_eq!(slope, (level(0) - level(start)) / width);
        }
    }
}

#[test]
fn prbs_advanced_by_large_bit_counts_keeps_adjacent_clocks_distinct() {
    for period in [1.0, 1e-9] {
        let at = 1_u64 << 63;
        let make = |delay| {
            Prbs::new(
                [0.0, 1.0],
                timing(delay, period, period / 4.0, period / 8.0),
                &[2, 5],
                3,
                Jitter::default(),
            )
            .unwrap()
        };
        let advanced = make(-(at as Value) * period);
        for offset in -8_i64..=8 {
            assert_eq!(
                advanced.edge_time(at.checked_add_signed(offset).unwrap()),
                offset as Value * period
            );
        }
        let reference = make(0.0);
        for i in 0_u32..=31 {
            let clock = Value::from(i) * period;
            assert_eq!(advanced.latest_edge(clock, false), at + u64::from(i));
            assert_eq!(advanced.latest_edge(clock, true), at + u64::from(i) - 1);
            assert_eq!(
                advanced.bit(at + u64::from(i)),
                reference.bit(at % 31 + u64::from(i))
            );
        }
        let beyond = make(-2.0_f64.powi(64) * period);
        assert_eq!(beyond.edge_time(u64::MAX), -period);
        // 2^64 = 16 mod 31. This sequence falls from bit 15 to bit 16.
        assert!(reference.bit(15) && !reference.bit(16));
        assert_eq!(beyond.value_and_slope(0.0, true), (1.0, 0.0));
        assert_eq!(beyond.value_and_slope(0.0, false), (1.0, -8.0 / period));
    }
}

#[test]
fn prbs_late_edge_times_round_once_and_remain_ordered() {
    let source = |period, delay| {
        Prbs::new(
            [0.0, 1.0],
            timing(delay, period, 0.25, 0.125),
            &[2, 5],
            3,
            Jitter::default(),
        )
        .unwrap()
    };
    let prbs = source(0.9, 0.0);
    let index = 1_u64 << 55;
    // The power-of-two shift is exact. Project the remaining small
    // integer with a single FMA, independently of the large index cast.
    let base = index as Value * 0.9;
    for offset in 0..64 {
        assert_eq!(
            prbs.edge_time(index + offset),
            0.9_f64.mul_add(offset as Value, base)
        );
    }
    let at = base + 20.0;
    assert_eq!(prbs.latest_edge(at, true), index + 19);
    assert_eq!(prbs.latest_edge(at, false), index + 24);
    // A small delay decides opposite sides of a midpoint on an 8 s grid.
    let index = 1_u64 << 56;
    let base = index as Value * 0.5;
    assert_eq!(source(0.5, 0.25).edge_time(index + 8), base + 8.0);
    assert_eq!(source(0.5, -0.25).edge_time(index + 8), base);
}

#[test]
fn prbs_beyond_the_counter_preserves_fractional_clock_phase() {
    let period = 1e-20;
    let source = Prbs::new(
        [0.0, 1.0],
        timing(-1.0, period, period / 4.0, period / 8.0),
        &[2, 5],
        3,
        Jitter::default(),
    )
    .unwrap();
    // In binary64 one second contains 100000000000000005484 whole
    // bit periods, or 22 bits modulo 31, plus a fractional bit.
    let remainder = 1.0 % period;
    let mut expected = Vec::new();
    for i in 1_u32..=31 {
        let index = 22 + u64::from(i);
        let before = source.bit(index - 1);
        let now = source.bit(index);
        if before != now {
            let at = period.mul_add(Value::from(i), -remainder);
            let duration = if now { period / 4.0 } else { period / 8.0 };
            let slope = (source.level(now) - source.level(before)) / duration;
            expected.extend([at, at + duration]);
            assert_eq!(
                source.value_and_slope(at, false),
                (source.level(before), slope)
            );
            assert_eq!(
                source.value_and_slope(at + duration, true),
                (source.level(now), slope)
            );
        }
    }
    let mut clocks = source.edges_between(0.0, 31.0 * period).collect::<Vec<_>>();
    clocks.sort_by(Value::total_cmp);
    assert_eq!(clocks, expected);
}

#[test]
fn prbs_collapsed_corners_do_not_visit_every_logical_bit() {
    let at = 2.0_f64.powi(140);
    let make = |delay, rise, fall| {
        Prbs::new(
            [0.0, 1.0],
            timing(delay, 1.0, rise, fall),
            &[2, 5],
            3,
            Jitter::default(),
        )
        .unwrap()
    };
    // Every representable bit index lands on the same start and end clock.
    let collapsed = make(at, 0.25, 0.125);
    let clocks = collapsed.edges_between(at, at).take(4).collect::<Vec<_>>();
    assert!(!clocks.is_empty() && clocks.len() <= 3);
    assert!(clocks.iter().all(|&clock| clock == at));
    assert_eq!(
        collapsed.value_and_slope(at, false),
        (collapsed.level(collapsed.bit(u64::MAX)), 0.0)
    );
    // A collapsed end window can also have distinct, much earlier starts.
    let stretched = make(0.0, at, at);
    let clocks = stretched.edges_between(at, at).take(4).collect::<Vec<_>>();
    assert!(!clocks.is_empty() && clocks.len() <= 2);
    assert!(clocks.iter().all(|&clock| clock == at));
    let final_level = stretched.level(stretched.bit(u64::MAX));
    assert_eq!(
        stretched.value_and_slope(at, true),
        (final_level, (final_level - 1.0) / at)
    );
    assert_eq!(stretched.value_and_slope(at, false), (final_level, 0.0));

    // The rotating two-bit register changes at every edge. Its complete
    // interval contains u64::MAX transitions, one more rise than fall.
    let alternating = Prbs::new(
        [0.0, 1.0],
        timing(0.0, 1.0, at, at),
        &[2],
        2,
        Jitter::default(),
    )
    .unwrap();
    assert_eq!(alternating.value_and_slope(at, true), (1.0, 1.0 / at));
    assert_eq!(alternating.value_and_slope(at, false), (1.0, 0.0));
}

#[test]
fn prbs_coincident_starts_hold_the_entering_level_until_the_ramps_advance() {
    let delay = 2.0_f64.powi(64);
    let tick = delay.next_up() - delay;
    let width = 8.0 * tick;
    let prbs = Prbs::new(
        [0.0, 1.0],
        timing(delay, 1.0, width, width),
        &[2, 5],
        3,
        Jitter::default(),
    )
    .unwrap();
    // The first group contains 2048 edges and ends in the low state.
    assert_eq!(prbs.value_and_slope(delay, false), (1.0, -1.0 / width));
    assert_eq!(
        prbs.value_and_slope(delay.next_up(), true),
        (0.875, -1.0 / width)
    );
    let delay = 2.0_f64.powi(56);
    let mixed = Prbs::new(
        [0.0, 1.0],
        timing(delay, 1.0, 32.0, 0.125),
        &[2, 5],
        3,
        Jitter::default(),
    )
    .unwrap();
    // Only the fall is instantaneous on this clock.
    assert_eq!(
        mixed.value_and_slope(delay.next_up(), true),
        (0.5, 1.0 / 32.0)
    );
    assert_eq!(mixed.value_and_slope(delay.next_up(), false), (0.0, 0.0));
}

#[test]
fn wide_prbs_ramps_count_the_bits_that_occupy_the_projected_clocks() {
    let delay = 2.0_f64.powi(56);
    let tick = delay.next_up() - delay;
    let width = tick * 257.0;
    let prbs = Prbs::new(
        [0.0, 1.0],
        timing(delay, tick / 31.0, width, width),
        &[2, 5],
        3,
        Jitter::default(),
    )
    .unwrap();
    // Every tick ends on bit 15 of a 31-bit pattern. That bit is high,
    // even though only 16 of the 31 logical bits are high.
    for left in [true, false] {
        assert_eq!(prbs.value_and_slope(delay + width, left), (1.0, 0.0));
    }

    // A slowly drifting phase in a longer pattern and a clock range
    // crossing the power of two at which the tick doubles. Compare with
    // a direct walk using independently rounded bit starts.
    for (origin, period, duration) in [
        (delay, tick / 1.23, 65_537.0 * tick),
        (delay - 150.0 * tick, tick / 31.25, 300.0 * tick),
    ] {
        let prbs = Prbs::new(
            [0.0, 1.0],
            timing(origin, period, duration, duration),
            standard_taps(17).unwrap(),
            3,
            Jitter::default(),
        )
        .unwrap();
        let finish = origin + duration;
        let mut last = origin;
        let mut high = 0.0;
        let bits = prbs.first_bits(((duration + tick) / period).ceil() as usize + 1);
        for (index, bit) in bits.into_iter().enumerate() {
            let next = period.mul_add((index + 1) as Value, origin).min(finish);
            if bit {
                high += next - last;
            }
            last = next;
        }
        for left in [true, false] {
            assert!((prbs.value_and_slope(finish, left).0 - high / duration).abs() < 1e-14);
        }
    }
}

#[test]
fn projected_prbs_clocks_keep_the_correction_for_unequal_ramps() {
    let delay = 2.0_f64.powi(56);
    let tick = delay.next_up() - delay;
    let fall = 257.0 * tick;
    let rise = fall.next_up();
    let prbs = Prbs::new(
        [0.0, 1.0],
        timing(delay, tick / Value::from(u32::MAX), rise, fall),
        standard_taps(32).unwrap(),
        3,
        Jitter::default(),
    )
    .unwrap();
    // Each occupied tick ends high and includes one complete sequence.
    // The 2^30 rising edges per sequence take slightly longer to finish.
    let difference = (rise - fall) / rise * 2.0_f64.powi(30);
    let (level, slope) = prbs.value_and_slope(delay + fall, false);
    assert!((level - (1.0 - 128.0 * difference)).abs() < 1e-14);
    assert!((slope + 257.0 * difference / fall).abs() < 1e-20);
}

#[test]
fn grouped_prbs_ramps_keep_only_the_interior_slope_at_an_exact_rail() {
    for exponent in [-950, 56, 1023] {
        let delay = 1.375 * 2.0_f64.powi(exponent);
        let tick = delay.next_up() - delay;
        let upper = Prbs::new(
            [0.0, 1.0],
            timing(delay, tick / 4.0, 6.125 * tick, 7.0 * tick),
            &[2, 5],
            3,
            Jitter::default(),
        )
        .unwrap();
        // The active ramps reach 1 + 14 / 6.125 - 16 / 7 = 1.
        let time = delay + 107.0 * tick;
        assert_eq!(upper.value_and_slope(time, true), (1.0, 0.0));
        let (level, slope) = upper.value_and_slope(time, false);
        assert_eq!(level, 1.0);
        assert!((slope * tick - (6.0 / 6.125 - 1.0)).abs() < 1e-14);

        let lower = Prbs::new(
            [0.0, 1.0],
            timing(delay, tick / 15.5, 7.5 * tick, 7.0 * tick),
            &[1, 3, 5, 6],
            3,
            Jitter::default(),
        )
        .unwrap();
        // The opposite crossing reaches 60 / 7.5 - 56 / 7 = 0.
        let time = delay + 7.0 * tick;
        assert_eq!(lower.value_and_slope(time, false), (0.0, 0.0));
        let (level, slope) = lower.value_and_slope(time, true);
        assert_eq!(level, 0.0);
        assert!((slope * tick - (16.0 / 7.5 - 17.0 / 7.0)).abs() < 1e-14);
    }
}

#[test]
fn short_overlap_does_not_search_a_large_register_for_its_period() {
    let prbs = Prbs::new(
        [0.0, 1.0],
        timing(-300.0, 1.0, 257.0, 257.0),
        &[32],
        1,
        Jitter::default(),
    )
    .unwrap();
    let (value, _) = prbs.value_and_slope(0.0, false);
    assert_eq!(value, 8.0 / 257.0);
    assert!(prbs.memo.period.get().is_none());
}

#[test]
fn long_prbs_ramps_match_the_sum_of_moved_edges() {
    let jitter = Jitter {
        random_rms: 0.05,
        ..Jitter::default()
    };
    let prbs = Prbs::new(
        [0.0, 1.0],
        timing(-400.0, 1.0, 310.25, 311.0),
        &[2, 5],
        3,
        jitter,
    )
    .unwrap();
    let bits = prbs.first_bits(500);
    for t in [0.0, 1.25, prbs.edge_time(405), prbs.edge_time(111) + 311.0] {
        let mut expected = Value::from(bits[0]);
        for (i, pair) in bits.windows(2).enumerate() {
            if pair[0] != pair[1] {
                let age = t - prbs.edge_time((i + 1) as u64);
                let (sign, duration) = if pair[1] {
                    (1.0, 310.25)
                } else {
                    (-1.0, 311.0)
                };
                expected += sign * (age / duration).clamp(0.0, 1.0);
            }
        }
        let value = prbs.value_and_slope(t, false).0;
        assert!((value - expected.clamp(0.0, 1.0)).abs() < 1e-13);
        assert_eq!(value, prbs.value_and_slope(t, true).0);
    }
}

#[test]
fn the_breakpoints_are_every_ramp_start_and_end() {
    let prbs = source(&[7, 6], 0x7f, Jitter::default());
    let bits = prbs.first_bits(400);
    let mut expected = Vec::new();
    for index in 1..400usize {
        if bits[index] != bits[index - 1] {
            let edge = prbs.ideal_edge_time(index as u64);
            expected.extend([edge, edge + 0.1 * NS]);
        }
    }
    let stop = prbs.ideal_edge_time(399);
    let listed: Vec<Value> = prbs.edges_until(stop).collect();
    assert_eq!(listed, expected);
}

#[test]
fn windowed_prbs_clocks_include_earlier_ramp_ends_and_exact_limits() {
    let prbs = Prbs::new(
        [0.0, 1.0],
        timing(-150.0 * NS, NS, 23.1 * NS, 74.2 * NS),
        &[7, 6],
        0x7f,
        Jitter {
            random_rms: 0.05 * NS,
            tones: vec![JitterTone {
                amplitude: 0.12 * NS,
                frequency: 42e6,
            }],
            ..Jitter::default()
        },
    )
    .unwrap();
    let mut all = Vec::new();
    for (before, pair) in prbs.first_bits(400).windows(2).enumerate() {
        if pair[0] != pair[1] {
            let start = prbs.edge_time(before as u64 + 1);
            let duration = if pair[1] {
                prbs.timing.rise
            } else {
                prbs.timing.fall
            };
            all.extend([start, start + duration]);
        }
    }
    for &corner in all.iter().filter(|&&t| (0.0..100.0 * NS).contains(&t)) {
        for (from, stop) in [
            (corner, corner),
            (corner.next_up(), corner + 3.0 * NS),
            (0.0, corner),
        ] {
            let actual = prbs.edges_between(from, stop).collect::<Vec<_>>();
            let expected = all
                .iter()
                .copied()
                .filter(|&t| from <= t && t <= stop)
                .collect::<Vec<_>>();
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn prbs_clock_search_handles_slow_jitter_and_extreme_indices() {
    let prbs = source(
        &[7, 6],
        1,
        Jitter {
            tones: vec![JitterTone {
                amplitude: 1.0,
                frequency: 0.1,
            }],
            ..Jitter::default()
        },
    );
    let index = 2_000_000_000;
    let clock = prbs.edge_time(index);
    assert_eq!(prbs.latest_edge(clock, true), index - 1);
    assert_eq!(prbs.latest_edge(clock, false), index);
    let ideal = source(&[7, 6], 1, Jitter::default());
    assert_eq!(ideal.latest_edge(1e12, false), u64::MAX);
}

#[test]
fn random_access_in_any_order_matches_a_walk_forward() {
    let prbs = source(&[15, 14], 0x7fff, Jitter::default());
    let times: Vec<Value> = (0..4000).map(|step| step as Value * 0.37 * NS).collect();
    let forward: Vec<(Value, Value)> = times
        .iter()
        .map(|&time| prbs.value_and_slope(time, false))
        .collect();
    let fresh = prbs.clone();
    for (position, &time) in times.iter().enumerate().rev().step_by(7) {
        assert_eq!(fresh.value_and_slope(time, false), forward[position]);
    }
    let far = 1.0e6 * NS + 0.05 * NS;
    let walked = {
        let walker = prbs.clone();
        let mut last = (0.0, 0.0);
        let mut time = 0.0;
        while time < far {
            last = walker.value_and_slope(time, false);
            time += 50.0 * NS;
        }
        let _ = last;
        walker.value_and_slope(far, false)
    };
    assert_eq!(prbs.value_and_slope(far, false), walked);
}

#[test]
fn no_jitter_leaves_every_edge_on_its_ideal_time() {
    let prbs = source(&[7, 6], 0x7f, Jitter::default());
    for index in 1..2000u64 {
        assert_eq!(
            prbs.edge_time(index),
            NS.mul_add(index as Value, 0.0),
            "edge {index}"
        );
    }
}

/// Random jitter has the requested standard deviation over 10 000 edges,
/// within 3 %, with zero mean, and the same seed gives the same edges.
#[test]
fn random_jitter_has_its_rms_and_its_seed_repeats_it() {
    let rms = 0.02 * NS;
    let jitter = Jitter {
        random_rms: rms,
        random_seed: 7,
        ..Jitter::default()
    };
    let prbs = source(&[7, 6], 0x7f, jitter.clone());
    let deviations: Vec<Value> = (1..=10_000u64)
        .map(|index| prbs.edge_time(index) - prbs.ideal_edge_time(index))
        .collect();
    let count = deviations.len() as Value;
    let mean = deviations.iter().sum::<Value>() / count;
    let measured = (deviations.iter().map(|d| d * d).sum::<Value>() / count).sqrt();
    assert!(
        (measured / rms - 1.0).abs() < 0.03,
        "rms {measured:e} for {rms:e}"
    );
    assert!(mean.abs() < 4.0 * rms / count.sqrt(), "mean {mean:e}");

    let again = source(&[7, 6], 0x7f, jitter);
    for index in [1u64, 2, 500, 9_999] {
        assert_eq!(again.edge_time(index), prbs.edge_time(index));
    }
    let other = source(
        &[7, 6],
        0x7f,
        Jitter {
            random_rms: rms,
            random_seed: 8,
            ..Jitter::default()
        },
    );
    assert_ne!(other.edge_time(1), prbs.edge_time(1));
}

/// Periodic jitter moves each edge by `pjamp * cos(2 pi pjfreq t)` at its
/// ideal time, Spectre's stated formula, and tones add.
#[test]
fn periodic_jitter_is_a_function_of_the_ideal_edge_time() {
    let tones = vec![
        JitterTone {
            amplitude: 0.05 * NS,
            frequency: 13.0e6,
        },
        JitterTone {
            amplitude: 0.02 * NS,
            frequency: 170.0e6,
        },
    ];
    let jitter = Jitter {
        tones: tones.clone(),
        ..Jitter::default()
    };
    let prbs = Prbs::new(
        [0.0, 1.0],
        timing(2.5 * NS, NS, 0.1 * NS, 0.1 * NS),
        &[7, 6],
        0x7f,
        jitter,
    )
    .expect("a valid source");
    for index in 1..3000u64 {
        let ideal = prbs.ideal_edge_time(index);
        let expected: Value = tones
            .iter()
            .map(|tone| tone.amplitude * (std::f64::consts::TAU * tone.frequency * ideal).cos())
            .sum();
        let deviation = prbs.edge_time(index) - ideal;
        assert!(
            (deviation - expected).abs() < 1e-12 * NS,
            "edge {index}: {deviation:e} for {expected:e}"
        );
    }
}

/// Large random jitter is held where it keeps every edge after the one
/// before, so the waveform stays a function of time.
#[test]
fn jittered_edges_stay_in_order() {
    let prbs = source(
        &[7, 6],
        0x7f,
        Jitter {
            random_rms: 0.4 * NS,
            tones: vec![JitterTone {
                amplitude: 0.1 * NS,
                frequency: 50.0e6,
            }],
            ..Jitter::default()
        },
    );
    let mut last = Value::NEG_INFINITY;
    for index in 1..20_000u64 {
        let edge = prbs.edge_time(index);
        assert!(edge > last, "edge {index} at {edge:e} after {last:e}");
        last = edge;
    }
    for step in 0..20_000 {
        let time = step as Value * 0.13 * NS;
        let (value, _) = prbs.value_and_slope(time, false);
        assert!((0.0..=1.0).contains(&value), "{value} at {time:e}");
    }
}

#[test]
fn what_a_source_refuses() {
    let fine = timing(0.0, NS, 0.1 * NS, 0.1 * NS);
    let refusal = |levels: [Value; 2], timing: PrbsTiming, taps: &[u32], seed: u64, jitter| {
        Prbs::new(levels, timing, taps, seed, jitter).expect_err("refused")
    };
    let none = Jitter::default;
    assert!(refusal([0.0, 1.0], fine, &[], 1, none()).contains("needs its feedback taps"));
    assert!(refusal([0.0, 1.0], fine, &[33, 2], 1, none()).contains("from 2 to 32"));
    assert!(refusal([0.0, 1.0], fine, &[7, 0], 1, none()).contains("tap of 0"));
    assert!(refusal([0.0, 1.0], fine, &[7, 6, 6], 1, none()).contains("tap 6 twice"));
    assert!(refusal([0.0, 1.0], fine, &[7, 6], 128, none()).contains("all-zero 7-stage"));
    assert!(
        refusal([0.0, 1.0], timing(0.0, 0.0, NS, NS), &[7, 6], 1, none())
            .contains("bit rate must be positive")
    );
    assert!(
        refusal([0.0, 1.0], timing(0.0, NS, 0.0, NS), &[7, 6], 1, none())
            .contains("rise time of 0 s")
    );
    let fast = Jitter {
        tones: vec![JitterTone {
            amplitude: 0.6 * NS,
            frequency: 1.0e9,
        }],
        ..Jitter::default()
    };
    assert!(refusal([0.0, 1.0], fine, &[7, 6], 1, fast).contains("past the edge before it"));
    let negative = Jitter {
        random_rms: -1.0,
        ..Jitter::default()
    };
    assert!(refusal([0.0, 1.0], fine, &[7, 6], 1, negative).contains("RJRMS"));
}

#[test]
fn a_seed_loads_only_the_register_length() {
    // HSPICE's own noise example seeds a 10-stage register with 10001.
    let prbs = source(&[10, 9, 6, 3, 1], 10_001, Jitter::default());
    assert_eq!(prbs.seed(), 10_001 & 0x3ff);
}

#[test]
fn constant_and_repeating_sources_are_recognised() {
    // An odd tap count feeds an all-ones register a one for ever.
    let stuck = source(&[3, 2, 1], 0b111, Jitter::default());
    assert!(stuck.is_constant());
    assert_eq!(stuck.first_ramp(), None);
    assert_eq!(stuck.edges_until(1e9).next(), None);
    let prbs = source(&[7, 6], 0x7f, Jitter::default());
    assert!(!prbs.is_constant());
    assert_eq!(prbs.first_ramp(), Some(7.0 * NS));
    let (periods, _) = prbs.repeats().expect("no random jitter repeats");
    assert_eq!(periods, vec![127.0 * NS]);
    let random = source(
        &[7, 6],
        0x7f,
        Jitter {
            random_rms: 0.01 * NS,
            ..Jitter::default()
        },
    );
    assert_eq!(random.repeats(), None);
}
