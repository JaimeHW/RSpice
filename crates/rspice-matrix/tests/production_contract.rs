use num_complex::Complex64;
use rspice_matrix::{
    CircuitLuRobustness, ComplexMatrix, KluSolver, RealSolverBackend, SolverOptions, StaticMatrix,
    Value,
};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value >> 12;
        value ^= value << 25;
        value ^= value >> 27;
        self.0 = value;
        value.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn unit(&mut self) -> Value {
        (self.next() >> 11) as Value / (1_u64 << 53) as Value
    }

    fn signed(&mut self) -> Value {
        2.0 * self.unit() - 1.0
    }

    fn index(&mut self, count: usize) -> usize {
        (self.unit() * count as Value) as usize
    }
}

fn options(real_backend: RealSolverBackend) -> SolverOptions {
    SolverOptions {
        real_backend,
        ..SolverOptions::default()
    }
}

fn componentwise_backward_error(dense: &[Vec<Value>], rhs: &[Value], solution: &[Value]) -> Value {
    dense
        .iter()
        .zip(rhs)
        .map(|(row, &b)| {
            let ax = row
                .iter()
                .zip(solution)
                .map(|(&a, &x)| a * x)
                .sum::<Value>();
            let denominator = b.abs()
                + row
                    .iter()
                    .zip(solution)
                    .map(|(&a, &x)| a.abs() * x.abs())
                    .sum::<Value>();
            (b - ax).abs() / denominator.max(Value::MIN_POSITIVE)
        })
        .fold(0.0, Value::max)
}

#[test]
fn real_backends_agree_on_random_scaled_sparse_systems() {
    let mut rng = Rng(0x9d7f_4a7c_15e3_8821);

    for trial in 0..120 {
        let n = 2 + rng.next() as usize % 28;
        let row_scale: Vec<Value> = (0..n)
            .map(|_| 10.0_f64.powi((rng.next() % 17) as i32 - 8))
            .collect();
        let col_scale: Vec<Value> = (0..n)
            .map(|_| 10.0_f64.powi((rng.next() % 17) as i32 - 8))
            .collect();

        let mut base = vec![vec![0.0; n]; n];
        for (row, values) in base.iter_mut().enumerate() {
            values[row] = 4.0 + rng.unit();
        }
        // The coupled row is drawn at random per column, so there is no row
        // to iterate over here.
        #[allow(clippy::needless_range_loop)]
        for col in 0..n {
            for _ in 0..3 {
                let row = rng.next() as usize % n;
                if row != col {
                    base[row][col] += 0.15 * rng.signed();
                }
            }
        }

        let mut dense = vec![vec![0.0; n]; n];
        let mut triplets = Vec::new();
        for col in 0..n {
            for row in 0..n {
                if base[row][col] != 0.0 {
                    let value = row_scale[row] * base[row][col] * col_scale[col];
                    dense[row][col] = value;
                    triplets.push((row, col, value));
                }
            }
        }

        let expected: Vec<Value> = (0..n).map(|col| rng.signed() / col_scale[col]).collect();
        let rhs: Vec<Value> = dense
            .iter()
            .map(|row| row.iter().zip(&expected).map(|(&a, &x)| a * x).sum())
            .collect();

        let mut klu = StaticMatrix::from_triplets_with_options(
            n,
            n,
            &triplets,
            options(RealSolverBackend::Klu),
        )
        .unwrap();
        let mut faer = StaticMatrix::from_triplets_with_options(
            n,
            n,
            &triplets,
            options(RealSolverBackend::Faer),
        )
        .unwrap();

        let klu_solution = klu
            .solve(&rhs)
            .unwrap_or_else(|error| panic!("KLU policy failed trial {trial}: {error}"));
        let faer_solution = faer
            .solve(&rhs)
            .unwrap_or_else(|error| panic!("faer policy failed trial {trial}: {error}"));

        let tolerance = 64.0 * Value::EPSILON * (n as Value + 1.0);
        assert!(
            componentwise_backward_error(&dense, &rhs, &klu_solution) <= tolerance,
            "KLU policy returned an unstable result on trial {trial}"
        );
        assert!(
            componentwise_backward_error(&dense, &rhs, &faer_solution) <= tolerance,
            "faer policy returned an unstable result on trial {trial}"
        );
        for ((&actual, &reference), &wanted) in
            klu_solution.iter().zip(&faer_solution).zip(&expected)
        {
            let scale = actual.abs().max(reference.abs()).max(wanted.abs()).max(1.0);
            assert!(
                (actual - reference).abs() <= 2.0e-9 * scale,
                "backend disagreement on trial {trial}: {actual} vs {reference}"
            );
        }
    }
}

fn dense_complex_solve(
    mut matrix: Vec<Vec<Complex64>>,
    mut rhs: Vec<Complex64>,
) -> Option<Vec<Complex64>> {
    let n = rhs.len();
    for col in 0..n {
        let pivot = (col..n).max_by(|&left, &right| {
            matrix[left][col]
                .norm_sqr()
                .total_cmp(&matrix[right][col].norm_sqr())
        })?;
        if matrix[pivot][col] == Complex64::new(0.0, 0.0) {
            return None;
        }
        matrix.swap(col, pivot);
        rhs.swap(col, pivot);
        let pivot_value = matrix[col][col];
        let pivot_rhs = rhs[col];
        for (row, rhs_entry) in rhs.iter_mut().enumerate().take(n).skip(col + 1) {
            // `row > col`, so the pivot row stays in `above` and the row being
            // eliminated is the head of `below`.
            let (above, below) = matrix.split_at_mut(row);
            let pivot_row = &above[col];
            let target_row = &mut below[0];
            let factor = target_row[col] / pivot_value;
            for (target, &pivot_entry) in target_row[col..n].iter_mut().zip(&pivot_row[col..n]) {
                *target -= factor * pivot_entry;
            }
            *rhs_entry -= factor * pivot_rhs;
        }
    }
    for col in (0..n).rev() {
        rhs[col] /= matrix[col][col];
        let solved = rhs[col];
        for row in 0..col {
            rhs[row] -= matrix[row][col] * solved;
        }
    }
    Some(rhs)
}

#[test]
fn complex_sparse_solve_matches_an_independent_dense_reference() {
    let mut rng = Rng(0x42f0_e1eb_a9ea_3693);
    for trial in 0..80 {
        let n = 2 + rng.next() as usize % 10;
        let mut dense = vec![vec![Complex64::new(0.0, 0.0); n]; n];
        for (row, entries) in dense.iter_mut().enumerate() {
            entries[row] = Complex64::new(5.0 + rng.unit(), 0.25 * rng.signed());
        }
        // The coupled row is drawn at random per column, so there is no row
        // to iterate over here.
        #[allow(clippy::needless_range_loop)]
        for col in 0..n {
            for _ in 0..2 {
                let row = rng.next() as usize % n;
                if row != col {
                    dense[row][col] += Complex64::new(0.2 * rng.signed(), 0.2 * rng.signed());
                }
            }
        }

        let structure: Vec<(usize, usize, Value)> = (0..n)
            .flat_map(|col| {
                let dense = &dense;
                (0..n).filter_map(move |row| {
                    (dense[row][col] != Complex64::new(0.0, 0.0)).then_some((row, col, 0.0))
                })
            })
            .collect();
        let real = StaticMatrix::from_triplets(n, n, &structure).unwrap();
        let mut sparse = ComplexMatrix::from_real_structure(&real);
        for col in 0..n {
            for (row, entries) in dense.iter().enumerate() {
                let value = entries[col];
                if value != Complex64::new(0.0, 0.0) {
                    let index = real.get_index(row, col).unwrap();
                    sparse.stamp_direct_real(index, value.re);
                    sparse.stamp_direct_imag(index, value.im);
                }
            }
        }

        let rhs: Vec<Complex64> = (0..n)
            .map(|_| Complex64::new(rng.signed(), rng.signed()))
            .collect();
        let expected = dense_complex_solve(dense, rhs.clone()).unwrap();
        let actual = sparse
            .solve(&rhs)
            .unwrap_or_else(|error| panic!("complex sparse solve failed trial {trial}: {error}"));
        for (&actual, &expected) in actual.iter().zip(&expected) {
            let scale = actual.norm().max(expected.norm()).max(1.0);
            assert!(
                (actual - expected).norm() <= 2.0e-10 * scale,
                "complex disagreement on trial {trial}: {actual} vs {expected}"
            );
        }
    }
}

#[test]
fn arbitrary_public_klu_inputs_never_panic() {
    let mut rng = Rng(0xda94_2042_e4dd_58b5);
    for _ in 0..5_000 {
        let n = rng.next() as usize % 24;
        let pointer_len = rng.next() as usize % 30;
        let row_len = rng.next() as usize % 80;
        let col_ptr: Vec<usize> = (0..pointer_len).map(|_| rng.next() as usize % 90).collect();
        let rows: Vec<usize> = (0..row_len).map(|_| rng.next() as usize % 30).collect();
        let value_len = rng.next() as usize % 90;
        let values: Vec<Value> = (0..value_len)
            .map(|index| {
                if index % 31 == 0 {
                    Value::NAN
                } else {
                    rng.signed()
                }
            })
            .collect();
        let rhs: Vec<Value> = (0..(rng.next() as usize % 30))
            .map(|_| rng.signed())
            .collect();

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut klu = KluSolver::new();
            let _ = klu.analyze(n, &col_ptr, &rows);
            let _ = klu.factor(&values);
            let _ = klu.refactor(&values);
            let _ = klu.solve(&rhs, &mut Vec::new());
        }));
        assert!(result.is_ok(), "public KLU API panicked on arbitrary input");
    }
}

#[test]
fn klu_matching_and_refactor_survive_random_row_permutations() {
    let mut rng = Rng(0x7f4a_7c15_9e37_79b9);
    for trial in 0..100 {
        let n = 3 + rng.next() as usize % 23;
        let mut row_permutation: Vec<usize> = (0..n).collect();
        for index in (1..n).rev() {
            let other = rng.next() as usize % (index + 1);
            row_permutation.swap(index, other);
        }

        let mut columns = vec![Vec::<(usize, Value)>::new(); n];
        for col in 0..n {
            columns[col].push((row_permutation[col], 4.0 + rng.unit()));
            let next = (col + 1) % n;
            columns[col].push((row_permutation[next], 0.1 * rng.signed()));
            let previous = (col + n - 1) % n;
            columns[col].push((row_permutation[previous], 0.1 * rng.signed()));
            columns[col].sort_by_key(|(row, _)| *row);
        }

        let mut col_ptr = Vec::with_capacity(n + 1);
        let mut rows = Vec::with_capacity(3 * n);
        let mut values = Vec::with_capacity(3 * n);
        col_ptr.push(0);
        for column in columns {
            for (row, value) in column {
                rows.push(row);
                values.push(value);
            }
            col_ptr.push(rows.len());
        }
        let expected: Vec<Value> = (0..n).map(|_| rng.signed()).collect();
        let mut rhs = vec![0.0; n];
        for col in 0..n {
            for entry in col_ptr[col]..col_ptr[col + 1] {
                rhs[rows[entry]] += values[entry] * expected[col];
            }
        }

        let mut klu = KluSolver::new();
        klu.analyze(n, &col_ptr, &rows)
            .unwrap_or_else(|error| panic!("analysis failed trial {trial}: {error}"));
        klu.factor(&values)
            .unwrap_or_else(|error| panic!("factor failed trial {trial}: {error}"));
        let mut actual = Vec::new();
        klu.solve(&rhs, &mut actual)
            .unwrap_or_else(|error| panic!("solve failed trial {trial}: {error}"));
        for (&actual, &expected) in actual.iter().zip(&expected) {
            assert!(
                (actual - expected).abs() <= 2.0e-9 * expected.abs().max(1.0),
                "factor solution mismatch trial {trial}: {actual} vs {expected}"
            );
        }

        let mut expected_after_refactor = expected.clone();
        for col in 0..n {
            let scale = 0.75 + 0.5 * rng.unit();
            expected_after_refactor[col] /= scale;
            for value in &mut values[col_ptr[col]..col_ptr[col + 1]] {
                *value *= scale;
            }
        }
        if klu.refactor(&values).is_err() {
            klu.factor(&values).unwrap();
        }
        klu.solve(&rhs, &mut actual).unwrap();
        for (&actual, &expected) in actual.iter().zip(&expected_after_refactor) {
            assert!(
                (actual - expected).abs() <= 2.0e-8 * expected.abs().max(1.0),
                "refactor solution mismatch trial {trial}: {actual} vs {expected}"
            );
        }
    }
}

/// Two links of `link` siemens tie nodes II, C and N together. 1 kohm feeds
/// them from 1 V and 2.2 kohm loads them, so all three stand at 0.6875 V
/// however large the links are.
fn stamp_linked_divider(matrix: &mut StaticMatrix, link: Value) -> [Value; 3] {
    const II: usize = 0;
    const C: usize = 1;
    const N: usize = 2;
    matrix.clear_values();
    for (p, n, g) in [(II, C, link), (C, N, 1.0 / 432.9e3), (N, II, link)] {
        matrix.add(p, p, g);
        matrix.add(n, n, g);
        matrix.add(p, n, -g);
        matrix.add(n, p, -g);
    }
    matrix.add(II, II, 1e-3);
    matrix.add(C, C, 1.0 / 2.2e3);
    [1e-3, 0.0, 0.0]
}

/// How far off 0.6875 V a solution of the divider may be before a node
/// voltage tolerance of 1e-3 + 1 uV notices.
fn misses_the_divider(solution: &[Value]) -> bool {
    solution
        .iter()
        .any(|voltage| (voltage - 0.6875).abs() > 1e-3 * 0.6875 + 1e-6)
}

fn linked_divider_matrix() -> StaticMatrix {
    let pattern: Vec<_> = (0..3)
        .flat_map(|row| (0..3).map(move |column| (row, column, 0.0)))
        .collect();
    StaticMatrix::from_triplets_with_options(3, 3, &pattern, SolverOptions::default()).unwrap()
}

/// From about 1e13 S the links' rounding is as large as the resistors, and
/// the refined solve stops at any voltage between the rails. Past 1e18 S it
/// is so much larger that the solve stops at picovolts and moves by no more.
/// No residual shows either, so the solve must own up to it.
#[test]
fn a_solve_that_its_refinement_leaves_wrong_is_reported_unsettled() {
    let mut wrong = 0;
    for exponent in 9..=30 {
        for mantissa in [1.0, 1.37, 2.9, 6.1] {
            let link = mantissa * 10f64.powi(exponent);
            let mut matrix = linked_divider_matrix();
            let rhs = stamp_linked_divider(&mut matrix, link);
            let mut solution = Vec::new();
            if matrix.solve_newton_into(&rhs, &mut solution).is_err()
                || !misses_the_divider(&solution)
            {
                continue;
            }
            wrong += 1;
            let unsettled = matrix
                .unsettled_correction()
                .unwrap_or_else(|| panic!("{link:e} S: {solution:?} passes for settled"));
            assert!(
                unsettled
                    .iter()
                    .zip(&solution)
                    .any(|(moving, voltage)| *moving > 1e-3 * voltage.abs() + 1e-6),
                "{link:e} S: {solution:?} moves by {unsettled:?} only"
            );
        }
    }
    assert!(wrong > 0, "no link left the solve wrong");
}

/// 1 V feeds the links through 3.3 ohm and 7.1 ohm loads them. An elimination
/// that returns its answer unrefined divides by what rounding left of the
/// pivot. So does faer where Circuit LU finds that pivot zero: it certified
/// -0.62 V for 0.6827 V. Each must own up to it.
#[test]
fn every_elimination_reports_its_wrong_answers_unsettled() {
    let faithful = SolverOptions {
        circuit_lu_robustness: CircuitLuRobustness::BackendFaithful,
        ..SolverOptions::default()
    };
    wrong_answers_are_reported("Circuit LU", options(RealSolverBackend::Klu), false);
    wrong_answers_are_reported("unrefined Circuit LU", faithful, false);
    wrong_answers_are_reported("faer", options(RealSolverBackend::Faer), false);
    wrong_answers_are_reported("dense", options(RealSolverBackend::Klu), true);
}

fn wrong_answers_are_reported(name: &str, options: SolverOptions, dense: bool) {
    let mut pattern: Vec<_> = (0..5).map(|node| (node, node, 0.0)).collect();
    for (row, column) in [(0, 1), (1, 2), (2, 3), (3, 1), (0, 4)] {
        pattern.extend([(row, column, 0.0), (column, row, 0.0)]);
    }
    let answer = 7.1 / (3.3 + 7.1);
    let mut unreported = Vec::new();
    let mut wrong = 0;
    for step in 0..2000 {
        let link = 1e15 * 1.02f64.powi(step % 500);
        let other = link * (1.0 + Value::from(step / 5) * Value::EPSILON);
        let mut matrix = StaticMatrix::from_triplets_with_options(5, 5, &pattern, options).unwrap();
        // Node 0 is the source, node 1 the supply side of both links.
        for (p, n, g) in [
            (0, 1, 1.0 / 3.3),
            (1, 2, other),
            (2, 3, 1.0 / 432.9e3),
            (3, 1, link),
        ] {
            matrix.add(p, p, g);
            matrix.add(n, n, g);
            matrix.add(p, n, -g);
            matrix.add(n, p, -g);
        }
        matrix.add(2, 2, 1.0 / 7.1);
        matrix.add(0, 4, 1.0);
        matrix.add(4, 0, 1.0);
        let mut solution = Vec::new();
        let tolerance = 1e-3 * answer + 1e-6;
        let rhs = [0.0, 0.0, 0.0, 0.0, 1.0];
        let solved = if dense {
            matrix.solve_dense(&rhs).map(|dense| solution = dense)
        } else {
            matrix.solve_newton_into(&rhs, &mut solution)
        };
        if solved.is_err()
            || solution[1..4]
                .iter()
                .all(|voltage| (voltage - answer).abs() <= tolerance)
        {
            continue;
        }
        wrong += 1;
        if !matrix.unsettled_correction().is_some_and(|unsettled| {
            unsettled[1..4]
                .iter()
                .zip(&solution[1..4])
                .any(|(moving, voltage)| *moving > 1e-3 * voltage.abs() + 1e-6)
        }) {
            unreported.push((link, other, solution));
        }
    }
    assert!(wrong > 0, "{name}: no link left the solve wrong");
    assert!(
        unreported.is_empty(),
        "{name}: {} of {wrong} wrong answers pass for settled, the first {:?}",
        unreported.len(),
        unreported[0]
    );
}

/// The sums of links of 1000 S keep the resistors' digits, so the matrix stops
/// keeping remainders. The first solve after the links have grown goes by sums
/// that lost those digits, and settles there, percents off. It says so, and
/// the next assembly is solved from the remainders.
#[test]
fn an_answer_refined_from_rounded_sums_says_so_once() {
    let mut matrix = linked_divider_matrix();
    let mut solution = Vec::new();
    let rhs = stamp_linked_divider(&mut matrix, 1e3);
    matrix.solve_newton_into(&rhs, &mut solution).unwrap();
    assert!(!misses_the_divider(&solution) && !matrix.refined_from_rounded_sums());
    let mut wrong = 0;
    for mantissa in 1..=9 {
        let mut matrix = linked_divider_matrix();
        stamp_linked_divider(&mut matrix, 1e3);
        matrix.solve_newton_into(&rhs, &mut solution).unwrap();
        for first in [true, false] {
            stamp_linked_divider(&mut matrix, Value::from(mantissa) * 1e11);
            matrix.solve_newton_into(&rhs, &mut solution).unwrap();
            assert_eq!(matrix.refined_from_rounded_sums(), first);
            assert!(matrix.unsettled_correction().is_none_or(|moving| {
                moving.iter().all(|moving| *moving <= 1e-3 * 0.6875 + 1e-6)
            }));
            assert!(first || !misses_the_divider(&solution), "{solution:?}");
            wrong += usize::from(misses_the_divider(&solution));
        }
    }
    assert!(wrong > 0, "the rounded sums always gave the answer");
}

/// Equal conductances tie node 0 to +1 V and node 1 to -1 V and both to node
/// 2, so node 2 is at 0 V. One side is stamped in two parts, which leaves
/// rounding there. Its first correction is as large as what it reads, and
/// only the next one shows that the answer has settled.
#[test]
fn a_node_that_reads_only_rounding_is_settled() {
    let pattern: Vec<_> = (0..9).map(|at| (at / 3, at % 3, 0.0)).collect();
    for dense in [false, true] {
        let mut rounded = 0;
        for step in 1..200 {
            let mut matrix = StaticMatrix::from_triplets_with_options(
                3,
                3,
                &pattern,
                options(RealSolverBackend::Faer),
            )
            .unwrap();
            let (feed, tie) = (Value::from(step) / 7.0, 0.3 + Value::from(step) / 11.0);
            for (node, tie) in [(0, tie), (1, 0.3 * tie), (1, 0.7 * tie)] {
                matrix.add(node, node, tie);
                matrix.add(2, 2, tie);
                matrix.add(node, 2, -tie);
                matrix.add(2, node, -tie);
            }
            matrix.add(0, 0, feed);
            matrix.add(1, 1, feed);
            let rhs = [feed, -feed, 0.0];
            let mut solution = Vec::new();
            if dense {
                solution = matrix.solve_dense(&rhs).unwrap();
            } else {
                matrix.solve_newton_into(&rhs, &mut solution).unwrap();
            }
            assert!(solution[2].abs() <= 1e-15, "{solution:?}");
            rounded += usize::from(solution[2] != 0.0);
            if let Some(unsettled) = matrix.unsettled_correction() {
                assert!(
                    unsettled.iter().all(|moving| *moving <= 1e-15),
                    "{solution:?} moves by {unsettled:?}"
                );
            }
        }
        assert!(rounded > 0, "node 2 always read exactly zero");
    }
}

#[test]
fn extended_solves_answer_from_the_exact_sums_or_not_at_all() {
    let mut matrix = linked_divider_matrix();
    matrix.extend_unsettled_solves();
    let mut solution = Vec::new();
    for exponent in 9..=23 {
        for mantissa in [1.0, 1.37, 2.9, 6.1] {
            let link = mantissa * 10f64.powi(exponent);
            let rhs = stamp_linked_divider(&mut matrix, link);
            matrix.solve_newton_into(&rhs, &mut solution).unwrap();
            assert!(!misses_the_divider(&solution), "{link:e} S: {solution:?}");
            assert!(matrix.unsettled_correction().is_none_or(|moving| {
                moving.iter().all(|moving| *moving <= 1e-3 * 0.6875 + 1e-6)
            }));
        }
    }
    // The sums of a pair of doubles lose the resistors here too.
    let rhs = stamp_linked_divider(&mut matrix, 1.37e37);
    assert!(
        matrix.solve_newton_into(&rhs, &mut solution).is_err()
            || matrix.unsettled_correction().is_some(),
        "{solution:?}"
    );
    // Values written past the stamps have no exact sums to answer from.
    let rhs = stamp_linked_divider(&mut matrix, 1.37e20);
    matrix.values_mut();
    assert!(
        matrix.solve_newton_into(&rhs, &mut solution).is_err()
            || matrix.unsettled_correction().is_some(),
        "{solution:?}"
    );
}

/// 1 V feeds three nodes through 1 ohm. Ties of up to 1e27 S hold them together
/// and each leaks to ground, so what the ties make of the last digit of an
/// answer is a million times what the source supplies.
#[test]
fn extended_solves_keep_tied_nodes_at_their_supply() {
    let mut pattern: Vec<_> = (0..4)
        .flat_map(|row| (0..4).map(move |column| (row, column, 0.0)))
        .collect();
    pattern.extend([(0, 4, 0.0), (4, 0, 0.0)]);
    let mut matrix =
        StaticMatrix::from_triplets_with_options(5, 5, &pattern, SolverOptions::default()).unwrap();
    matrix.extend_unsettled_solves();
    for tie in [2.09e22, 1e23, 3e24, 1e26, 6.17554408530661e26] {
        for leak in [0.0, 1e-15, 1e-12] {
            matrix.clear_values();
            for (a, b, conductance) in [(0, 1, 1.0), (1, 2, tie), (1, 3, tie), (2, 3, 2.31e-6)] {
                matrix.add(a, a, conductance);
                matrix.add(b, b, conductance);
                matrix.add(a, b, -conductance);
                matrix.add(b, a, -conductance);
            }
            for node in 0..4 {
                matrix.add(node, node, leak);
            }
            matrix.add(0, 4, 1.0);
            matrix.add(4, 0, 1.0);
            let answer = matrix
                .solve_extended(&[0.0, 0.0, 0.0, 0.0, 1.0])
                .unwrap_or_else(|error| panic!("{tie:e} S over {leak:e} S: {error}"));
            // The leaks of the three nodes draw their current through 1 ohm.
            // Beside a tie, the sum of a node keeps 1 S and its leak to the
            // last digit of 1 S.
            let drop = 3.0 * leak / (1.0 + 3.0 * leak);
            for voltage in &answer[1..4] {
                assert!(
                    (voltage - (1.0 - drop)).abs() <= 2.0 * Value::EPSILON,
                    "{tie:e} S over {leak:e} S: {answer:?}"
                );
            }
            assert!(
                (answer[4] + leak + drop).abs() <= 2.0 * Value::EPSILON,
                "{tie:e} S over {leak:e} S: {answer:?}"
            );
        }
    }
}

/// Nodes that nothing ties to the rest stay singular in extended precision.
#[test]
fn extended_solves_leave_a_floating_cluster_singular() {
    let mut matrix = linked_divider_matrix();
    matrix.extend_unsettled_solves();
    matrix.clear_values();
    for (p, n, g) in [(0, 1, 1e3), (1, 2, 1.0 / 3.0), (2, 0, 1.0 / 7.0)] {
        matrix.add(p, p, g);
        matrix.add(n, n, g);
        matrix.add(p, n, -g);
        matrix.add(n, p, -g);
    }
    let mut solution = Vec::new();
    assert!(
        matrix
            .solve_newton_into(&[1e-3, 0.0, 0.0], &mut solution)
            .is_err()
            || matrix.unsettled_correction().is_some(),
        "{solution:?}"
    );
}

/// A string of links of 2^43 S and resistors of 2^-30 S to ground, two nodes a
/// link, with 2^-30 A driven into its far end. Each resistor drops 1 V and
/// each link 2^-73 V, so both nodes of link `k` round to `links - k` volts.
/// Without its `foot` nothing ties the string to ground.
fn stamp_string_of_links(links: usize, foot: bool) -> (StaticMatrix, Vec<Value>) {
    let (link, resistor) = (2_f64.powi(43), 2_f64.powi(-30));
    let nodes = 2 * links;
    let elements: Vec<_> = (1..nodes)
        .map(|node| (node - 1, node, if node % 2 == 1 { link } else { resistor }))
        .collect();
    let pattern: Vec<_> = (0..nodes)
        .map(|node| (node, node, 0.0))
        .chain(
            elements
                .iter()
                .flat_map(|&(p, n, _)| [(p, n, 0.0), (n, p, 0.0)]),
        )
        .collect();
    let mut matrix = StaticMatrix::from_triplets(nodes, nodes, &pattern).unwrap();
    matrix.extend_unsettled_solves();
    matrix.clear_values();
    for (p, n, g) in elements {
        matrix.add(p, p, g);
        matrix.add(n, n, g);
        matrix.add(p, n, -g);
        matrix.add(n, p, -g);
    }
    if foot {
        matrix.add(nodes - 1, nodes - 1, resistor);
    }
    let mut rhs = vec![0.0; nodes];
    rhs[0] = resistor;
    (matrix, rhs)
}

#[test]
fn extended_solves_settle_a_long_string_of_links_from_either_side() {
    let links = 100;
    let expected: Vec<Value> = (0..2 * links)
        .map(|node| (links - node / 2) as Value)
        .collect();
    let (mut matrix, rhs) = stamp_string_of_links(links, true);
    let mut solution = Vec::new();
    matrix.solve_newton_into(&rhs, &mut solution).unwrap();
    assert_eq!(solution, expected);
    matrix.solve_into(&rhs, &mut solution).unwrap();
    assert_eq!(solution, expected);
    // The string is its own transpose.
    matrix.solve_transpose_into(&rhs, &mut solution).unwrap();
    assert_eq!(solution, expected);

    let doubled = |values: &[Value]| -> Vec<Value> {
        (values.iter().copied())
            .chain(values.iter().map(|value| 2.0 * value))
            .collect()
    };
    let (rhs, expected) = (doubled(&rhs), doubled(&expected));
    matrix.solve_many_into(&rhs, 2, &mut solution).unwrap();
    assert_eq!(solution, expected);
    matrix
        .solve_many_transpose_into(&rhs, 2, &mut solution)
        .unwrap();
    assert_eq!(solution, expected);
}

#[test]
fn extended_solves_leave_a_long_string_without_a_foot_singular() {
    let (mut matrix, rhs) = stamp_string_of_links(100, false);
    assert!(matrix.solve_extended(&rhs).is_err());
    let mut solution = Vec::new();
    assert!(
        matrix.solve_newton_into(&rhs, &mut solution).is_err()
            || matrix.unsettled_correction().is_some(),
        "{solution:?}"
    );
    assert!(matrix.solve_many_into(&rhs, 1, &mut solution).is_err());
}

/// Ten entries a row over 240 binary orders, which no scaling of rows and
/// columns evens out: pivots in one double leave each of these systems, or its
/// transpose, without a right digit. The right-hand side is three times one
/// column, or one row, so the solution is exact.
#[test]
fn complex_solves_settle_systems_that_no_scaling_evens_out() {
    let n = 80;
    for seed in [13, 50, 63, 93] {
        let mut rng = Rng(seed);
        let mut entries = std::collections::BTreeMap::new();
        for row in 0..n {
            for entry in 0..10 {
                let column = if entry == 0 { row } else { rng.index(n) };
                let turn = [Complex64::ONE, Complex64::I][rng.index(2)];
                let size = 2_f64.powi(rng.index(240) as i32 - 120);
                entries.insert((row, column), turn * size);
            }
        }
        let pattern: Vec<_> = (entries.keys())
            .map(|&(row, column)| (row, column, 0.0))
            .collect();
        let structure = StaticMatrix::from_triplets(n, n, &pattern).unwrap();
        let mut matrix = ComplexMatrix::from_real_structure(&structure);
        let picked = rng.index(n);
        let (mut rhs, mut transpose_rhs) = (vec![Complex64::ZERO; n], vec![Complex64::ZERO; n]);
        for ((row, column), value) in entries {
            matrix.add(row, column, value);
            if column == picked {
                rhs[row] = 3.0 * value;
            }
            if row == picked {
                transpose_rhs[column] = 3.0 * value;
            }
        }
        let is_right = |solution: &[Complex64]| {
            (solution.iter().enumerate()).all(|(unknown, value)| {
                let expected = if unknown == picked { 3.0 } else { 0.0 };
                (value - expected).norm() <= 1e-9
            })
        };
        let mut solution = Vec::new();
        matrix.solve_into(&rhs, &mut solution).unwrap();
        assert!(is_right(&solution), "{seed}: {solution:?}");
        matrix
            .solve_transpose_into(&transpose_rhs, &mut solution)
            .unwrap();
        assert!(is_right(&solution), "{seed} transposed: {solution:?}");
    }
}

#[test]
fn a_milliohm_cluster_keeps_the_leg_conductance_its_diagonal_sum_rounds_away() {
    // Node y links to dp and dn through 1 mOhm; 1 TOhm legs tie dp to the
    // 11.5 mV source node dd and dn to ground. The legs alone set the
    // cluster's common mode, so every cluster node sits at exactly half the
    // source. Summing a leg's 1e-12 S into its node's 1000 S diagonal rounds
    // it to 1000 + 9 ulp: the stored system's own exact solution is 2.3% low.
    const Y: usize = 0;
    const DP: usize = 1;
    const DN: usize = 2;
    const DD: usize = 3;
    const SOURCE: usize = 4;
    let link = 1.0 / 1e-3;
    let leg = 1.0 / 1e12;
    let vdd = 0.0115;
    let pattern = [
        (Y, Y),
        (Y, DP),
        (Y, DN),
        (DP, Y),
        (DP, DP),
        (DP, DD),
        (DN, Y),
        (DN, DN),
        (DD, DP),
        (DD, DD),
        (DD, SOURCE),
        (SOURCE, DD),
    ]
    .map(|(row, col)| (row, col, 0.0));
    let conductance = |matrix: &mut StaticMatrix, p: usize, n: Option<usize>, g: Value| {
        matrix.add(p, p, g);
        if let Some(n) = n {
            matrix.add(n, n, g);
            matrix.add(p, n, -g);
            matrix.add(n, p, -g);
        }
    };
    let mut rhs = [0.0; 5];
    rhs[SOURCE] = vdd;
    // The backend-faithful profile returns Xyce's own backend answer and is
    // left out: it does not refine.
    let profiles = [
        ("default", SolverOptions::default()),
        ("circuit LU", options(RealSolverBackend::Klu)),
    ];
    for (profile, solver_options) in profiles {
        for newton in [false, true] {
            let mut matrix =
                StaticMatrix::from_triplets_with_options(5, 5, &pattern, solver_options).unwrap();
            matrix.clear_values();
            conductance(&mut matrix, Y, Some(DP), link);
            conductance(&mut matrix, Y, Some(DN), link);
            conductance(&mut matrix, DP, Some(DD), leg);
            conductance(&mut matrix, DN, None, leg);
            matrix.add(DD, SOURCE, 1.0);
            matrix.add(SOURCE, DD, 1.0);
            let mut solution = Vec::new();
            if newton {
                matrix.solve_newton_into(&rhs, &mut solution).unwrap();
            } else {
                matrix.solve_into(&rhs, &mut solution).unwrap();
            }
            for node in [Y, DP, DN] {
                assert!(
                    (solution[node] - 0.5 * vdd).abs() <= 1e-12 * vdd,
                    "{profile} (newton: {newton}): node {node} at {:.12e} V, expected {:.12e} V",
                    solution[node],
                    0.5 * vdd
                );
            }
            let source_current = -0.5 * vdd * leg;
            assert!(
                (solution[SOURCE] - source_current).abs() <= 1e-9 * source_current.abs(),
                "{profile} (newton: {newton}): source current {:.12e} A, expected {:.12e} A",
                solution[SOURCE],
                source_current
            );

            // A transient step captures an assembly and restores it before
            // it stamps its own terms: the restored stamps keep the legs.
            let (values, remainders) = matrix.values_and_remainders_mut();
            let values = values.to_vec();
            let remainders = remainders
                .unwrap_or_else(|| panic!("{profile} (newton: {newton}): no remainders kept"))
                .to_vec();
            matrix.clear_values();
            let (stamped, stamped_remainders) = matrix.values_and_remainders_mut();
            stamped.copy_from_slice(&values);
            stamped_remainders
                .expect("a cleared matrix keeps tracking remainders")
                .copy_from_slice(&remainders);
            let mut restored = Vec::new();
            if newton {
                matrix.solve_newton_into(&rhs, &mut restored).unwrap();
            } else {
                matrix.solve_into(&rhs, &mut restored).unwrap();
            }
            for node in [Y, DP, DN] {
                assert!(
                    (restored[node] - 0.5 * vdd).abs() <= 1e-12 * vdd,
                    "{profile} (newton: {newton}): restored node {node} at {:.12e} V, \
                     expected {:.12e} V",
                    restored[node],
                    0.5 * vdd
                );
            }

            // A Newton correction from an iterate 3% low lands on the same
            // answer: its residual reads the remainders too.
            let iterate: Vec<Value> = solution.iter().map(|value| 0.97 * value).collect();
            let mut correction = Vec::new();
            matrix
                .correction_rhs_into(&rhs, &iterate, &mut correction)
                .unwrap();
            let mut step = Vec::new();
            if newton {
                matrix.solve_newton_into(&correction, &mut step).unwrap();
            } else {
                matrix.solve_into(&correction, &mut step).unwrap();
            }
            for node in [Y, DP, DN] {
                let corrected = iterate[node] + step[node];
                assert!(
                    (corrected - 0.5 * vdd).abs() <= 1e-12 * vdd,
                    "{profile} (newton: {newton}): corrected node {node} at {corrected:.12e} V, \
                     expected {:.12e} V",
                    0.5 * vdd
                );
            }
        }
    }
}

/// A transient resumed from a checkpoint builds a fresh matrix, and a fresh
/// matrix keeps its stamps' remainders through its first assembly. Restoring
/// the captured solver state hands it the captured matrix's tracking, so both
/// form a Newton correction's right-hand side to the same bits: a system whose
/// first solve ended the tracking reads no remainders after the restore, and
/// the milliohm cluster, whose pivots latched it, goes on reading them.
#[test]
fn a_restored_matrix_forms_the_captured_matrix_corrections_bit_for_bit() {
    // Two nodes tied by 0.1 S, each 1 S to ground: every diagonal sum rounds,
    // and nothing cancels.
    let rounded = (
        "rounded diagonals",
        2,
        vec![
            (0, 0, 1.0),
            (0, 0, 0.1),
            (1, 1, 1.0),
            (1, 1, 0.1),
            (0, 1, -0.1),
            (1, 0, -0.1),
        ],
        vec![1.0, 0.5],
        false,
    );
    // The milliohm cluster: y links dp and dn through 1 mOhm, 1 TOhm legs tie
    // dp to the 11.5 mV source node dd and dn to ground.
    let (link, leg) = (1.0e3, 1.0e-12);
    let mut cluster_stamps = Vec::new();
    for (p, n, g) in [
        (0, Some(1), link),
        (0, Some(2), link),
        (1, Some(3), leg),
        (2, None, leg),
    ] {
        cluster_stamps.push((p, p, g));
        if let Some(n) = n {
            cluster_stamps.extend([(n, n, g), (p, n, -g), (n, p, -g)]);
        }
    }
    cluster_stamps.extend([(3, 4, 1.0), (4, 3, 1.0)]);
    let cluster = (
        "milliohm cluster",
        5,
        cluster_stamps,
        vec![0.0, 0.0, 0.0, 0.0, 0.0115],
        true,
    );
    let profiles = [
        ("default", SolverOptions::default()),
        ("circuit LU", options(RealSolverBackend::Klu)),
    ];
    for (name, n, stamps, rhs, latches) in [rounded, cluster] {
        let pattern: Vec<_> = stamps
            .iter()
            .map(|&(row, col, _)| (row, col, 0.0))
            .collect();
        let stamp = |matrix: &mut StaticMatrix| {
            matrix.clear_values();
            for &(row, col, value) in &stamps {
                matrix.add(row, col, value);
            }
        };
        let fresh = |solver_options| {
            StaticMatrix::from_triplets_with_options(n, n, &pattern, solver_options).unwrap()
        };
        let correction = |matrix: &mut StaticMatrix, iterate: &[Value]| {
            stamp(matrix);
            let mut out = Vec::new();
            matrix.correction_rhs_into(&rhs, iterate, &mut out).unwrap();
            out.iter().map(|value| value.to_bits()).collect::<Vec<_>>()
        };
        for (profile, solver_options) in profiles {
            let mut captured = fresh(solver_options);
            stamp(&mut captured);
            let mut solution = Vec::new();
            captured.solve_newton_into(&rhs, &mut solution).unwrap();
            let checkpoint = captured.capture_solver_checkpoint().unwrap();
            let mut restored = fresh(solver_options);
            restored.restore_solver_checkpoint(&checkpoint).unwrap();
            assert_eq!(
                restored.values_and_remainders_mut().1.is_some(),
                latches,
                "{name}, {profile}: the restored matrix keeps remainders as the captured one does"
            );
            let iterate: Vec<Value> = solution.iter().map(|value| 0.97 * value).collect();
            let expected = correction(&mut captured, &iterate);
            assert_eq!(
                correction(&mut restored, &iterate),
                expected,
                "{name}, {profile}: correction bits after the restore"
            );
            if !latches {
                // A fresh matrix that skipped the restore would still be in
                // its first assembly and read the remainders.
                assert_ne!(
                    correction(&mut fresh(solver_options), &iterate),
                    expected,
                    "{name}, {profile}: a first assembly reads the remainders"
                );
            }
        }
    }
}
