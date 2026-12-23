//! The whole turns a phase makes over a period.
//!
//! An `idtmod` phase repeats after a period up to whole turns. Harmonic
//! balance and shooting both solve for a phase whose turns are fixed, and
//! share here how far each phase must move for its turns to close, and what
//! to say of a phase whose turns cannot.

use crate::Value;

/// How far each phase moves for the turns of every phase to close.
///
/// `gains[i][j]` is what moving phase `j` by one does to what phase `i`
/// advances in a period, and `wanted[i]` how far that advance is from whole
/// turns, both in any one unit of the row. An advance that a whole turn of a
/// phase changes by no more than `tolerances[i]`, its row's own test, does
/// not answer that phase.
///
/// Two phases may count one motion, as the sine and the cosine of a
/// quadrature oscillator each integrating its frequency do. Their rows are
/// then multiples of each other, and in general `gains[i] = Σ c·gains[p]`
/// over rows `p` that are independent. The same combination of the phases
/// themselves, `phase[i] - Σ c·phase[p]`, has an advance that no phase
/// changes, so the start fixes it and it keeps its value: the copies move
/// together, and a phase nothing feeds back does not move at all.
pub(crate) fn phase_moves(
    gains: &[Vec<Value>],
    wanted: &[Value],
    moduli: &[Value],
    tolerances: &[Value],
) -> Vec<Value> {
    let count = gains.len();
    let held = vec![0.0; count];
    let answers =
        |row: usize, column: usize, gain: Value| gain.abs() * moduli[column] > tolerances[row];
    // What each row leaves once the independent rows found so far are taken
    // from it, and how much of each was taken.
    let mut left = gains.to_vec();
    let mut taken = vec![vec![0.0; count]; count];
    let mut independent = vec![false; count];
    loop {
        let best = (0..count)
            .filter(|&row| !independent[row])
            .flat_map(|row| (0..count).map(move |column| (row, column)))
            .filter(|&(row, column)| answers(row, column, left[row][column]))
            .max_by(|&(row, column), &(other, against)| {
                let strength = |row: usize, column: usize| {
                    left[row][column].abs() * moduli[column] / tolerances[row]
                };
                strength(row, column).total_cmp(&strength(other, against))
            });
        let Some((pivot, column)) = best else {
            break;
        };
        independent[pivot] = true;
        for row in (0..count).filter(|&row| !independent[row]) {
            let factor = left[row][column] / left[pivot][column];
            if factor == 0.0 {
                continue;
            }
            for index in 0..count {
                let change = factor * left[pivot][index];
                left[row][index] -= change;
                let change = factor * taken[pivot][index];
                taken[row][index] -= change;
            }
            taken[row][pivot] += factor;
        }
    }
    let rows: Vec<usize> = (0..count).filter(|&row| independent[row]).collect();
    let followers: Vec<usize> = (0..count).filter(|&row| !independent[row]).collect();
    let size = rows.len();
    // The independent phases move together, each taking its followers along.
    let mut system: Vec<Vec<Value>> = rows
        .iter()
        .map(|&row| {
            let mut equation: Vec<Value> = rows
                .iter()
                .map(|&column| {
                    followers
                        .iter()
                        .filter(|&&follower| taken[follower][column] != 0.0)
                        .fold(gains[row][column], |gain, &follower| {
                            gain + gains[row][follower] * taken[follower][column]
                        })
                })
                .collect();
            equation.push(wanted[row]);
            equation
        })
        .collect();
    // The row each equation came from, whose own test it is held to.
    let mut origins = rows.clone();
    for pivot in 0..size {
        let Some(best) = (pivot..size)
            .max_by(|&a, &b| system[a][pivot].abs().total_cmp(&system[b][pivot].abs()))
        else {
            break;
        };
        // What the advances answer is a difference of phases that nothing moves.
        if !answers(origins[best], rows[pivot], system[best][pivot]) {
            return held;
        }
        system.swap(pivot, best);
        origins.swap(pivot, best);
        for row in pivot + 1..size {
            let (upper, lower) = system.split_at_mut(row);
            let (source, target) = (&upper[pivot], &mut lower[0]);
            let factor = target[pivot] / source[pivot];
            for (value, &held) in target[pivot..].iter_mut().zip(&source[pivot..]) {
                *value -= factor * held;
            }
        }
    }
    let mut moves = held;
    for row in (0..size).rev() {
        let known: Value = (row + 1..size)
            .map(|column| system[row][column] * moves[rows[column]])
            .sum();
        moves[rows[row]] = (system[row][size] - known) / system[row][row];
    }
    for follower in followers {
        moves[follower] = rows
            .iter()
            .map(|&row| taken[follower][row] * moves[row])
            .sum();
    }
    moves
}

/// The refusal of a phase that makes `turns`, not a whole number, in a period
/// of `fundamental`. `subject` names it: `idtmod in 'X1'`.
pub(crate) fn refusal(subject: &str, turns: Value, fundamental: Value) -> String {
    let turns = turns.abs();
    // Enough decimals that a count a hair off a whole number does not print
    // as one.
    let count = (2..=9)
        .map(|decimals| format!("{turns:.decimals$}"))
        .find(|text| {
            text.parse::<Value>()
                .is_ok_and(|value| value.fract() != 0.0)
        })
        .map_or_else(
            || format!("{turns}"),
            |text| text.trim_end_matches('0').to_string(),
        );
    format!(
        "{subject} turns {count} times in one period of the {} fundamental, so its phase cannot \
         repeat at that fundamental. Choose a fundamental whose period holds a whole number of \
         its turns.",
        hertz(fundamental)
    )
}

/// A frequency as a message writes it: `100 kHz`.
pub(crate) fn hertz(value: Value) -> String {
    const PREFIXES: [(Value, &str); 5] =
        [(1e12, "T"), (1e9, "G"), (1e6, "M"), (1e3, "k"), (1.0, "")];
    let (scale, prefix) = PREFIXES
        .into_iter()
        .find(|(scale, _)| value.abs() >= *scale * (1.0 - 1e-12))
        .unwrap_or((1.0, ""));
    let digits = format!("{:.6}", value / scale);
    let digits = digits.trim_end_matches('0').trim_end_matches('.');
    format!("{digits} {prefix}Hz")
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOLERANCE: Value = 1e-9;

    fn moves(gains: &[&[Value]], wanted: &[Value]) -> Vec<Value> {
        let gains: Vec<Vec<Value>> = gains.iter().map(|row| row.to_vec()).collect();
        let count = gains.len();
        phase_moves(&gains, wanted, &vec![1.0; count], &vec![TOLERANCE; count])
    }

    /// A count names what is left over a whole number, and no more digits.
    #[test]
    fn a_refusal_gives_the_count_as_short_as_it_can_be() {
        for (turns, count) in [
            (10.37, "10.37"),
            (-3.4, "3.4"),
            (100.0004, "100.0004"),
            (20.0, "20"),
        ] {
            let text = refusal("idtmod in 'X1'", turns, 1.0e5);
            let expected =
                format!("idtmod in 'X1' turns {count} times in one period of the 100 kHz");
            assert!(text.starts_with(&expected), "{text}");
        }
    }

    /// Copies of one phase have one equation between them, whichever of them
    /// the circuit reads: they move together and keep their difference.
    #[test]
    fn copies_of_a_phase_move_together() {
        assert_eq!(
            moves(&[&[-3.0, -1.0], &[-3.0, -1.0]], &[2.0, 2.0]),
            [-0.5; 2]
        );
        assert_eq!(moves(&[&[-4.0, 0.0], &[-4.0, 0.0]], &[2.0, 2.0]), [-0.5; 2]);
        // The second counts twice as fast.
        let pair = moves(&[&[-2.0, 0.5], &[-4.0, 1.0]], &[2.0, 4.0]);
        assert_eq!(pair, [-2.0, -4.0]);
        // A row's rounding is not a second equation.
        let rounded = moves(&[&[-3.0, -1.0], &[-3.0 + 1e-15, -1.0]], &[2.0, 2.0 + 1e-15]);
        assert!(rounded.iter().all(|value| (value + 0.5).abs() < 1e-14));
    }

    /// A phase nothing feeds back, or whose mean answers only a difference
    /// that nothing moves, stays where it is.
    #[test]
    fn a_free_phase_is_held() {
        assert_eq!(moves(&[&[0.0]], &[1.0]), [0.0]);
        assert_eq!(
            moves(&[&[-2.0, 0.0], &[0.0, 1e-12]], &[1.0, 1.0]),
            [-0.5, 0.0]
        );
        assert_eq!(moves(&[&[2.0, -2.0], &[2.0, -2.0]], &[1.0, 1.0]), [0.0; 2]);
    }

    #[test]
    fn independent_phases_each_reach_their_rate() {
        assert_eq!(moves(&[&[0.0, 2.0], &[4.0, 0.0]], &[1.0, 1.0]), [0.25, 0.5]);
        let pair = moves(&[&[2.0, 1.0], &[1.0, 3.0]], &[3.0, 4.0]);
        assert!(pair.iter().all(|value| (value - 1.0).abs() < 1e-15));
    }
}
