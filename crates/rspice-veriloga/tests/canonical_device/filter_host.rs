use rspice_matrix::{ComplexMatrix, StaticMatrix};
use runtime::*;

fn check(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-12 * (1.0 + expected.abs()),
        "{actual} != {expected}"
    );
}

fn point(
    x: f64,
    ac: bool,
    stamp: impl FnOnce(
        &GeneratedEvalContext<'_>,
        &mut GeneratedStamper<'_>,
        Option<&mut GeneratedReactiveStamper<'_>>,
    ),
) -> (f64, f64, f64, f64) {
    let v = [x, 0.];
    let nodes = [1, 2];
    let mut rhs = [0.; 2];
    let mut a =
        StaticMatrix::from_triplets(2, 2, &[(0, 0, 0.), (0, 1, 0.), (1, 0, 0.), (1, 1, 0.)])
            .unwrap();
    let mut cache = GeneratedStaticStampCache::default();
    cache.link(&a, &nodes, &[], 2);
    let ctx = GeneratedEvalContext::with_analysis(
        &v,
        300.15,
        2,
        if ac {
            GeneratedAnalysisKind::Ac
        } else {
            GeneratedAnalysisKind::Tran
        },
    );
    let mut q = ComplexMatrix::from_real_structure(&a);
    {
        let mut s = GeneratedStamper::new_with_static_cache(&mut a, &mut rhs, &v, &cache);
        let mut reactive = GeneratedReactiveStamper::new_with_local_maps_and_static_cache(
            &mut q,
            &nodes,
            &[],
            2,
            1.0,
            &cache,
        );
        stamp(&ctx, &mut s, ac.then_some(&mut reactive));
    }
    assert!(
        !ctx.evaluation_failed(),
        "{:?}",
        ctx.take_evaluation_error()
    );
    let idx = a.get_index(1, 0).unwrap().offset();
    let g = a.values_mut()[idx];
    let y = x * g - rhs[1];
    (y, g, q.to_dense_real()[1][0] + g, q.to_dense_imag()[1][0])
}

macro_rules! sample {
    ($i:ident,$x:expr,$t:expr,$h:expr,$rule:expr,$ac:expr) => {{
        $i.set_timepoint($t, $h, $rule);
        $i.begin_stateful_evaluation();
        point($x, $ac, |ctx, s, r| {
            $i.stamp(ctx, s);
            if let Some(r) = r {
                $i.stamp_reactive(ctx, r);
            }
        })
    }};
}

fn origin_pole() {
    // The compiler exposes 2/s as an extra solution variable and a DAE row.
    let v = [3., 0., 4.];
    let nodes = [1, 2, 3];
    let mut rhs = [0.; 3];
    let mut i = origin::Instance::new(&nodes);
    let mut a = StaticMatrix::from_triplets(3, 3, &[(1, 2, 0.), (2, 0, 0.), (2, 2, 0.)]).unwrap();
    let mut cache = GeneratedStaticStampCache::default();
    cache.link(&a, &nodes, &[], 3);
    i.set_timepoint(
        0.,
        0.,
        GeneratedDdtCoefficients::backward_euler(0.).unwrap(),
    );
    i.begin_stateful_evaluation();
    let ctx = GeneratedEvalContext::with_analysis(&v, 300.15, 3, GeneratedAnalysisKind::Tran);
    i.stamp(
        &ctx,
        &mut GeneratedStamper::new_with_static_cache(&mut a, &mut rhs, &v, &cache),
    );
    assert!(
        !ctx.evaluation_failed(),
        "{:?}",
        ctx.take_evaluation_error()
    );
    for (row, col, target) in [(1, 2, 1.), (2, 0, -2.), (2, 2, 0.)] {
        let idx = a.get_index(row, col).unwrap().offset();
        check(a.values_mut()[idx], target);
    }
    check(rhs[1], 0.);
    check(rhs[2], 0.);
    assert!(i.laplace_truncation_limit(1., 1e-3).is_none());
}

fn main() {
    let be = |dt| GeneratedDdtCoefficients::backward_euler(dt).unwrap();
    let trap =
        GeneratedDdtCoefficients::from_companion_values(2., 2., 0., false, true, 0.5).unwrap();
    macro_rules! verify {
        ($name:ident,$dc:expr,$be:expr,$retry:expr,$trap:expr,$y2:expr,$re:expr,$im:expr) => {{
            println!("testing {}", stringify!($name));
            let mut i = $name::Instance::new(&[1, 2]);
            let (y, g, ..) = sample!(i, 1., 0., 0., be(0.), false);
            check(y, $dc);
            check(g, $dc);
            let (y, g, ..) = sample!(i, 3., 1., 1., be(1.), false);
            check(y, $dc + 2. * $be);
            check(g, $be);
            let trial = i.capture_rollback_state();
            // Reject a trial with a different input, retry immediately with
            // a shorter step, then change integration rule at fixed dt.
            sample!(i, 7., 1., 1., be(1.), false);
            for (rule, gain) in [(be(0.5), $retry), (trap, $trap)] {
                let (y, g, ..) = sample!(i, 3., 0.5, 0.5, rule, false);
                check(y, $dc + 2. * gain);
                check(g, gain);
            }
            i.set_timepoint(1., 1., be(1.));
            i.restore_rollback_state(&trial);
            i.validate_advance_state().unwrap();
            i.apply_validated_advance_state();
            i.validate_checkpoint_ready().unwrap();
            let mut j = $name::Instance::new(&[1, 2]);
            let cp = i.capture_persistent_state();
            j.restore_persistent_state(&cp).unwrap();
            let original = sample!(i, 4., 2., 1., be(1.), false);
            check(original.0, $y2);
            check(original.1, $be);
            assert_eq!(original, sample!(j, 4., 2., 1., be(1.), false));
            let (_, _, re, im) = sample!(i, 4., 0., 0., be(0.), true);
            check(re, $re);
            check(im, $im);
            cp
        }};
    }
    let cp = verify!(asym, 2., 0.5, 2. / 7., 2. / 13., 4.25, 0.2, -0.6);
    verify!(cancel, 2., 0.5, 2. / 7., 2. / 13., 4.25, 0.2, -0.6);
    verify!(pair, 1., 0.25, 1. / 9., 1. / 25., 2.25, 0., -0.5);
    verify!(feed, 5., 3.5, 3., 2.6, 17., 3.5, -1.5);
    verify!(cap, 0., 0.5, 2. / 3., 0.8, 1., 0.5, 0.5);
    // Same slot, order, coefficient counts, different transfer.
    assert!(
        feed::Instance::new(&[1, 2])
            .restore_persistent_state(&cp)
            .is_err()
    );
    let mut j = asym::Instance::new(&[1, 2]);
    let mut tol = tol::Instance::new(&[1, 2]);
    assert!(tol.restore_persistent_state(&cp).is_err());
    sample!(tol, 1., 0., 0., be(0.), false);
    sample!(tol, 3., 1., 1., be(1.), false);
    let bound = tol.laplace_truncation_limit(1., 1e-3).unwrap();
    assert!(bound > 0. && bound < 1.);
    for lane in 0..11 {
        let mut corrupt = cp.clone();
        corrupt.event_variables[lane] += 1.;
        assert!(
            j.restore_persistent_state(&corrupt).is_err(),
            "accepted lane {lane}"
        );
    }
    let mut corrupt = cp.clone();
    *corrupt.event_variables.last_mut().unwrap() = f64::NAN;
    assert!(j.restore_persistent_state(&corrupt).is_err());
    origin_pole();
}
