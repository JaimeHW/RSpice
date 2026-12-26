extern crate rspice_veriloga_runtime as runtime;
use rspice_matrix::{ComplexMatrix, StaticMatrix};
use runtime::*;

fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-12 * (1.0 + expected.abs()),
        "{actual} != {expected}"
    );
}

/// Return (current at y, its slope in x, RHS at y, reactive slope at 1 rad/s).
fn point(
    x: f64,
    stamp: impl FnOnce(
        &GeneratedEvalContext<'_>,
        &mut GeneratedStamper<'_>,
        &mut GeneratedReactiveStamper<'_>,
    ),
) -> (f64, f64, f64, f64) {
    point_in(GeneratedAnalysisKind::Ac, [x, 0.0, 300.15], stamp)
}

fn point_in(
    analysis: GeneratedAnalysisKind,
    [x, y, kelvin]: [f64; 3],
    stamp: impl FnOnce(
        &GeneratedEvalContext<'_>,
        &mut GeneratedStamper<'_>,
        &mut GeneratedReactiveStamper<'_>,
    ),
) -> (f64, f64, f64, f64) {
    let v = [x, y];
    let mut rhs = [0.; 2];
    let mut a =
        StaticMatrix::from_triplets(2, 2, &[(0, 0, 0.), (0, 1, 0.), (1, 0, 0.), (1, 1, 0.)])
            .unwrap();
    let mut cache = GeneratedStaticStampCache::default();
    cache.link(&a, &[1, 2], &[], 2);
    let ctx = GeneratedEvalContext::with_analysis(&v, kelvin, 2, analysis);
    let mut q = ComplexMatrix::from_real_structure(&a);
    stamp(
        &ctx,
        &mut GeneratedStamper::new_with_static_cache(&mut a, &mut rhs, &v, &cache),
        &mut GeneratedReactiveStamper::new_with_local_maps_and_static_cache(
            &mut q,
            &[1, 2],
            &[],
            2,
            1.0,
            &cache,
        ),
    );
    assert!(
        !ctx.evaluation_failed(),
        "{:?}",
        ctx.take_evaluation_error()
    );
    let idx = a.get_index(1, 0).unwrap().offset();
    let g = a.values_mut()[idx];
    let yy = a.get_index(1, 1).unwrap().offset();
    (
        x * g + y * a.values_mut()[yy] - rhs[1],
        g,
        rhs[1],
        q.to_dense_imag()[1][0],
    )
}

macro_rules! check_stamp {
    ($name:ident, $x:expr, $current:expr, $slope:expr) => {{
        let mut instance = $name::Instance::new(&[1, 2]);
        let (i, g, rhs, _) = point($x, |ctx, s, _| instance.stamp(ctx, s));
        close(i, $current);
        close(g, $slope);
        close(rhs, $x * $slope - $current);
    }};
}
