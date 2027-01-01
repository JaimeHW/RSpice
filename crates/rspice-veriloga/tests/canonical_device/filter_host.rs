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
    frequency: impl Into<GeneratedFrequency>,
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
    let ctx = ctx.with_analog_task_recording(true);
    let mut q = ComplexMatrix::from_real_structure(&a);
    {
        let mut s = GeneratedStamper::new_with_static_cache(&mut a, &mut rhs, &v, &cache);
        let mut reactive = GeneratedReactiveStamper::new_with_local_maps_and_static_cache(
            &mut q,
            &nodes,
            &[],
            2,
            frequency,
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
        point($x, $ac, 1.0, |ctx, s, r| {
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

fn sampled_filters() {
    let be = |dt| GeneratedDdtCoefficients::backward_euler(dt).unwrap();
    let a = 1. - 0.5 * 1_f64.cos();
    let b = 0.5 * 1_f64.sin();
    let re = a / (a * a + b * b);
    let im = -b / (a * a + b * b);
    macro_rules! sampled {
        ($name:ident) => {{
            println!("testing {}", stringify!($name));
            let mut i = $name::Instance::new(&[1, 2]);
            assert_eq!(i.next_filter_event_time(0.).unwrap(), None);
            let (y, g, ..) = sample!(i, 2., 0., 0., be(0.), false);
            check(y, 2.);
            check(g, 1.);
            let trial = i.capture_rollback_state();
            sample!(i, 99., 0., 0., be(0.), false);
            i.restore_rollback_state(&trial);
            i.validate_advance_state().unwrap();
            i.apply_validated_advance_state();
            i.validate_checkpoint_ready().unwrap();
            let cp = i.capture_persistent_state();
            check(i.next_filter_event_time(0.).unwrap().unwrap(), 1.);
            let mut j = $name::Instance::new(&[1, 2]);
            j.restore_persistent_state(&cp).unwrap();
            for (t, x, want, gain) in [
                (0.5, -4., 2., 0.),
                (1., 3., 4., 1.),
                (1.5, 7., 4., 0.),
                (2., 0., 2., 1.),
            ] {
                let original = sample!(i, x, t, 0.5, be(0.5), false);
                assert_eq!(original, sample!(j, x, t, 0.5, be(0.5), false));
                check(original.0, want);
                check(original.1, gain);
                i.validate_advance_state().unwrap();
                i.apply_validated_advance_state();
                j.validate_advance_state().unwrap();
                j.apply_validated_advance_state();
            }
            let (_, _, r, s) = sample!(i, 4., 0., 0., be(0.), true);
            check(r, re);
            check(s, im);
            cp
        }};
    }
    let cp = sampled!(znd);
    sampled!(znp);
    sampled!(zzp);
    sampled!(zzd);
    // A resumed instance takes its clock resolution from the new host.
    let mut resumed = znd::Instance::new(&[1, 2]);
    resumed.set_analog_step_floor(0.25);
    resumed.restore_persistent_state(&cp).unwrap();
    let (y, g, ..) = sample!(resumed, 3., 1.125, 1.125, be(1.125), false);
    check(y, 4.);
    check(g, 1.);
    resumed.validate_advance_state().unwrap();
    resumed.apply_validated_advance_state();
    assert_eq!(resumed.next_filter_event_time(1.125).unwrap(), Some(2.));
    let mut j = znd::Instance::new(&[1, 2]);
    for n in 0..cp.event_variables.len() {
        let mut corrupt = cp.clone();
        corrupt.event_variables[n] += 1.;
        assert!(
            j.restore_persistent_state(&corrupt).is_err(),
            "accepted changed lane {n}"
        );
        corrupt.event_variables.truncate(n);
        assert!(
            j.restore_persistent_state(&corrupt).is_err(),
            "accepted prefix {n}"
        );
    }
    let mut corrupt = cp.clone();
    corrupt.event_variables.push(0.);
    assert!(j.restore_persistent_state(&corrupt).is_err());
    assert!(
        znp::Instance::new(&[1, 2])
            .restore_persistent_state(&cp)
            .is_err()
    );
    j.set_parameter("beta", 2.).unwrap();
    j.finalize_parameters().unwrap();
    assert!(j.restore_persistent_state(&cp).is_err());
    let (y, g, ..) = sample!(j, 2., 0., 0., be(0.), false);
    check(y, 4.);
    check(g, 2.);
    let mut ramp = zramp::Instance::new(&[1, 2]);
    for (t, x, y, edge) in [
        (0., 4., 0., 0.25),
        (0.25, 4., 0., 0.75),
        (0.5, 6., 2., 0.75),
        (0.75, 7., 4., 1.25),
    ] {
        let result = sample!(ramp, x, t, 0.25, be(0.25), false);
        check(result.0, y);
        check(result.1, 0.);
        ramp.validate_advance_state().unwrap();
        ramp.apply_validated_advance_state();
        check(ramp.next_filter_event_time(t).unwrap().unwrap(), edge);
    }
    let mut chain = zchain::Instance::new(&[1, 2]);
    let (_, _, r, s) = sample!(chain, 4., 0., 0., be(0.), true);
    check(r, (re + im) / 2.);
    check(s, (im - re) / 2.);
    // Explicitly stepping past an edge must not manufacture its input.
    j.validate_advance_state().unwrap();
    j.apply_validated_advance_state();
    j.set_timepoint(1.01, 1.01, be(1.01));
    j.begin_stateful_evaluation();
    point(3., false, 1.0, |ctx, s, _| {
        j.stamp(ctx, s);
        assert!(matches!(
            ctx.take_evaluation_error(),
            Some(GeneratedEvaluationError::Operator {
                operator: "zi",
                slot: 0,
                ..
            })
        ));
    });
    assert!(j.validate_advance_state().is_err());
}

fn delayed_samples() {
    let be = |dt| GeneratedDdtCoefficients::backward_euler(dt).unwrap();
    let mut timed = timed_sample::Instance::new(&[1, 2]);
    for tr in [None, Some(0.5), Some(0.)] {
        if let Some(tr) = tr {
            timed.set_parameter("tr", tr).unwrap();
            timed.finalize_parameters().unwrap();
        }
        let mut previous = 0.;
        for time in [0., 0.75, 1., 1.125, 1.25] {
            let dt = time - previous;
            let x = if time < 1. { 0. } else { 1. };
            let (y, ..) = sample!(timed, x, time, dt, be(dt), false);
            let expected = if time <= 1.125 {
                0.
            } else if tr == Some(0.5) {
                0.5
            } else {
                1.
            };
            check(y, expected);
            timed.validate_advance_state().unwrap();
            timed.apply_validated_advance_state();
            previous = time;
        }
    }
    for (enabled, positive, bias, slope) in [
        (1., 1., 1., 2.),
        (1., 0., 0., -1.),
        (0., 1., 4., 0.),
        (0., 0., 4., 0.),
    ] {
        let mut d = selected_delay::Instance::new(&[1, 2]);
        d.set_parameter("enabled", enabled).unwrap();
        d.set_parameter("positive", positive).unwrap();
        d.finalize_parameters().unwrap();
        let mut previous = 0.;
        for (time, x) in [(0., 0.), (0.75, 0.75), (1., 1.), (1.125, 1.), (1.25, 1.)] {
            let dt = time - previous;
            let (y, g, ..) = sample!(d, x, time, dt, be(dt), false);
            assert_eq!(y, if time > 1.125 { bias + slope } else { bias });
            assert_eq!(g, if time == 0. { slope } else { 0. });
            d.validate_advance_state().unwrap();
            d.apply_validated_advance_state();
            previous = time;
        }
    }
    let mut choice = sampled_choice::Instance::new(&[1, 2]);
    let mut d = sampled_delay::Instance::new(&[1, 2]);
    let mut previous = 0.;
    for (time, x, expected) in [
        (0., 0., 1.),
        (0.75, 0.75, 1.),
        (1., 1., 1.),
        (1.125, 1., 1.),
        (1.25, 1., 3.),
        (1.75, 0.25, 3.),
        (2., 0., 3.),
        (2.125, 0., 3.),
        (2.25, 0., 1.),
    ] {
        let dt = time - previous;
        let (y, g, ..) = sample!(choice, x, time, dt, be(dt), false);
        assert_eq!((y, g), (expected, 0.), "sampled choice at {time}");
        choice.validate_advance_state().unwrap();
        choice.apply_validated_advance_state();
        if time == 1. || time == 2. {
            // A rejected sample must neither enter the incoming interval
            // nor supply the outgoing value after a checkpoint.
            let (y, g, ..) = sample!(d, 9., time, dt, be(dt), false);
            assert_eq!((y, g), (expected, 0.));
        }
        let (y, g, ..) = sample!(d, x, time, dt, be(dt), false);
        assert_eq!(
            (y, g),
            (expected, if time == 0. { 2. } else { 0. }),
            "at {time}"
        );
        d.validate_advance_state().unwrap();
        d.apply_validated_advance_state();
        let saved = d.capture_persistent_state();
        d = sampled_delay::Instance::new(&[1, 2]);
        d.restore_persistent_state(&saved).unwrap();
        if time == 1. || time == 2. {
            assert_eq!(d.next_filter_event_time(time).unwrap(), Some(time + 0.125));
        }
        previous = time;
    }
}

fn transport() {
    let be = |dt| GeneratedDdtCoefficients::backward_euler(dt).unwrap();
    // At this frequency even a round trip through angular frequency
    // moves the 1/4 s delay by a quarter cycle.
    let hz = 6_755_399_441_055_746.0;
    let mut probe = fixed::Instance::new(&[1, 2]);
    probe.set_timepoint(0., 0., be(0.));
    probe.begin_stateful_evaluation();
    let (_, _, re, im) = point(1., true, GeneratedFrequency::from_hz(hz), |ctx, s, r| {
        probe.stamp(ctx, s);
        probe.stamp_reactive(ctx, r.unwrap());
    });
    assert_eq!((re, im), (-1., 0.));
    let mut d = fixed::Instance::new(&[1, 2]);
    check(sample!(d, 1., 0., 0., be(0.), false).0, 1.);
    d.validate_advance_state().unwrap();
    d.apply_validated_advance_state();
    let (y, g, ..) = sample!(d, 3., 1., 1., be(1.), false);
    check(y, 2.5);
    check(g, 0.75);
    let trial = d.capture_rollback_state();
    sample!(d, 30., 1., 1., be(1.), false);
    d.restore_rollback_state(&trial);
    assert_eq!(d.delay_sites()[0].candidate_value(), Some(3.));
    d.delay_sites()[0].declare_step(7.).unwrap();
    d.validate_advance_state().unwrap();
    d.apply_validated_advance_state();
    d.validate_checkpoint_ready().unwrap();
    let cp = d.capture_persistent_state();
    let mut r = fixed::Instance::new(&[1, 2]);
    r.restore_persistent_state(&cp).unwrap();
    for i in [&mut d, &mut r] {
        assert_eq!(i.next_filter_event_time(1.).unwrap(), Some(1.25));
        assert!(i.delay_sites()[0].event_arrives_at(1.25).unwrap());
        let (y, g, ..) = sample!(i, 7., 1.25, 0.25, be(0.25), false);
        check(y, 3.);
        check(g, 0.);
        i.validate_advance_state().unwrap();
        i.apply_validated_advance_state();
        check(sample!(i, 7., 1.5, 0.25, be(0.25), false).0, 7.);
        let (_, _, re, im) = sample!(i, 4., 0., 0., be(0.), true);
        check(re, 0.25_f64.cos());
        check(im, -0.25_f64.sin());
    }
    let mut w = moving::Instance::new(&[1, 2]);
    assert!(w.restore_persistent_state(&cp).is_err());
    sample!(w, 1., 0., 0., be(0.), false);
    w.validate_advance_state().unwrap();
    w.apply_validated_advance_state();
    // Interpolation through x and a moving tap gives
    // y = 1 + (x-1)*(1-x/8). The maximum clamps td for x > 4.
    let (y, g, ..) = sample!(w, 3., 1., 1., be(1.), false);
    check(y, 2.25);
    check(g, 0.375);
    let (y, g, ..) = sample!(w, 5., 1., 1., be(1.), false);
    check(y, 3.);
    check(g, 0.5);
    let (_, _, re, im) = sample!(w, 3., 0., 0., be(0.), true);
    check(re, 0.375_f64.cos());
    check(im, -0.375_f64.sin());
    let mut m = mixed_delay::Instance::new(&[1, 2]);
    sample!(m, 1., 0., 0., be(0.), false);
    m.validate_advance_state().unwrap();
    m.apply_validated_advance_state();
    let (y, g, ..) = sample!(m, 3., 1., 1., be(1.), false);
    check(y, 0.375);
    check(g, -0.25);
    let mut tiny = sub_ulp_delay::Instance::new(&[1, 2]);
    sample!(tiny, 0., 0., 0., be(0.), false);
    tiny.validate_advance_state().unwrap();
    tiny.apply_validated_advance_state();
    // At x=1, td=1e-20 and d(td)/dx=1. The stamp must keep
    // (1 - td) - 1 even though the value itself rounds to one.
    let (y, g, ..) = sample!(tiny, 1., 1., 1., be(1.), false);
    check(y, 1.);
    assert_eq!(g, -1e-20);
    let mut c = delay_cap::Instance::new(&[1, 2]);
    let (_, _, re, im) = sample!(c, 4., 0., 0., be(0.), true);
    check(re, 0.25_f64.sin());
    check(im, 0.25_f64.cos());
}

fn refresh_rollback() {
    let mut i = combined::Instance::new(&[1, 2]);
    let be = |dt| GeneratedDdtCoefficients::backward_euler(dt).unwrap();
    sample!(i, 0., 0., 0., be(0.), false);
    i.validate_advance_state().unwrap();
    i.apply_validated_advance_state();
    let mut reuse = i.capture_rollback_state();
    let storage = |r: &GeneratedVerilogARollbackState| {
        (
            r.values.as_ptr(),
            r.flags.as_ptr(),
            r.idtmod.as_ptr(),
            std::ptr::from_ref(r.histories.as_deref().unwrap()),
        )
    };
    let initial = storage(&reuse);
    sample!(i, 1., 0.25, 0.25, be(0.25), false);
    i.capture_rollback_state_into(&mut reuse);
    assert_eq!(storage(&reuse), initial);
    assert_eq!(reuse, i.capture_rollback_state());
    assert_eq!(reuse.idtmod.len(), 1);
    assert_eq!(i.candidate_analog_tasks().unwrap().len(), 1);
    sample!(i, -3., 0.25, 0.25, be(0.25), false);
    assert!(i.candidate_analog_tasks().unwrap().is_empty());
    assert_ne!(i.capture_rollback_state().idtmod, reuse.idtmod);
    i.restore_rollback_state(&reuse);
    assert_eq!(i.capture_rollback_state(), reuse);
    i.validate_advance_state().unwrap();
    i.apply_validated_advance_state();
    assert!(i.validate_checkpoint_ready().is_err());
    assert_eq!(i.drain_analog_tasks().count(), 1);
    assert_eq!(i.drain_analog_tasks().count(), 0);
    i.validate_checkpoint_ready().unwrap();
    i.capture_rollback_state_into(&mut reuse);
    assert_eq!(initial, storage(&reuse));
    assert_eq!(i.capture_rollback_state(), reuse);
}

fn transition_queue() {
    let be = |dt| GeneratedDdtCoefficients::backward_euler(dt).unwrap();
    let mut s = delayed_step::Instance::new(&[1, 2]);
    check(sample!(s, 0., 0., 0., be(0.), false).0, 0.);
    let (y, g, ..) = sample!(s, 1., 0.5, 0.5, be(0.5), false);
    check(y, 0.);
    check(g, 0.);
    let trial = s.capture_rollback_state();
    sample!(s, -3., 0.5, 0.5, be(0.5), false);
    s.restore_rollback_state(&trial);
    s.validate_advance_state().unwrap();
    s.apply_validated_advance_state();
    assert_eq!(s.next_filter_event_time(0.5).unwrap(), Some(0.75));

    // Capture a ramp in flight plus a distinct second queued target.
    for t in [0.625, 0.75] {
        let (y, g, ..) = sample!(s, 2., t, 0.125, be(0.125), false);
        check(y, 0.);
        check(g, 0.);
        s.validate_advance_state().unwrap();
        s.apply_validated_advance_state();
    }
    let cp = s.capture_persistent_state();
    let mut r = delayed_step::Instance::new(&[1, 2]);
    r.restore_persistent_state(&cp).unwrap();
    for i in [&mut s, &mut r] {
        assert_eq!(i.next_filter_event_time(0.75).unwrap(), Some(0.875));
        let (_, _, re, im) = sample!(i, 2., 0.75, 0., be(0.), true);
        check(re, 1.);
        check(im, 0.);
        for (t, expected) in [(0.8125, 0.0625), (0.875, 0.125), (0.9375, 0.25)] {
            let (y, g, ..) = sample!(i, 2., t, 0.0625, be(0.0625), false);
            check(y, expected);
            check(g, 0.);
            i.validate_advance_state().unwrap();
            i.apply_validated_advance_state();
        }
    }

    let mut dated = delayed_step::Instance::new(&[1, 2]);
    // Rebuilding the event policy requires source specialization.
    assert!(dated.set_parameter("tt", 1.).is_err());
    sample!(dated, 0., 0., 0., be(0.), false);
    dated.set_transition_input_step_origin(Some(0.)).unwrap();
    let (y, g, ..) = sample!(dated, 2., 0.5, 0.5, be(0.5), false);
    check(y, 0.5);
    check(g, 0.25);
    assert_eq!(dated.transition_corner_refinement_time(), Some(0.25));
    let (y, g, ..) = sample!(dated, 2., 0.25, 0.25, be(0.25), false);
    check(y, 0.);
    check(g, 0.);
    assert_eq!(dated.transition_corner_refinement_time(), None);
    dated.validate_advance_state().unwrap();
    dated.apply_validated_advance_state();
    dated.set_transition_input_step_origin(Some(0.25)).unwrap();
    // The rise reaches 0.5 when the fall starts at 0.5. Only the
    // following 0.125 seconds of the fall depend on the new input.
    let (y, g, ..) = sample!(dated, -1., 0.625, 0.375, be(0.375), false);
    check(y, -0.25);
    check(g, 0.25);

    // Explicit zero uses the effective default, including for the omitted fall.
    let mut defaulted = default_step::Instance::new(&[1, 2]);
    sample!(defaulted, 0., 0., 0., be(0.), false);
    let (y, g, ..) = sample!(defaulted, -2., 1., 1., be(1.), false);
    check(y, 0.);
    check(g, 0.);
    defaulted.validate_advance_state().unwrap();
    defaulted.apply_validated_advance_state();
    assert_eq!(
        defaulted.next_filter_event_time(1.).unwrap(),
        Some(1. + 1e-9)
    );

    let mut direct = instant_step::Instance::new(&[1, 2]);
    sample!(direct, 0., 0., 0., be(0.), false);
    let (y, g, ..) = sample!(direct, -2., 1., 1., be(1.), false);
    check(y, -2.);
    check(g, 1.);
    let mut reactive = dynamic_step::Instance::new(&[1, 2]);
    let (_, _, re, im) = sample!(reactive, 1., 0., 0., be(0.), true);
    check(re, 0.);
    check(im, 1.);
    let mut gradient = gradient_step::Instance::new(&[1, 2]);
    sample!(gradient, 0., 0., 0., be(0.), false);
    gradient.set_transition_input_step_origin(Some(0.)).unwrap();
    let (y, g, ..) = sample!(gradient, 2., 0.5, 0.5, be(0.5), false);
    check(y, 0.5 + 0.25);
    check(g, 0.25);
    let mut bad = live_step::Instance::new(&[1, 2]);
    bad.set_timepoint(0., 0., be(0.));
    bad.begin_stateful_evaluation();
    point(-1., false, 1.0, |ctx, stamper, _| {
        bad.stamp(ctx, stamper);
        assert!(matches!(
            ctx.take_evaluation_error(),
            Some(GeneratedEvaluationError::Operator {
                operator: "transition",
                slot: 0,
                ..
            })
        ));
    });
}

fn slew_limit() {
    let be = |dt| GeneratedDdtCoefficients::backward_euler(dt).unwrap();
    let mut s = limited::Instance::new(&[1, 2]);
    check(sample!(s, 0., 0., 0., be(0.), false).0, 0.);
    let (y, g, ..) = sample!(s, 4., 0.5, 0.5, be(0.5), false);
    check(y, 1.);
    check(g, 0.);
    let trial = s.capture_rollback_state();
    sample!(s, -8., 0.5, 0.5, be(0.5), false);
    s.restore_rollback_state(&trial);
    s.validate_advance_state().unwrap();
    s.apply_validated_advance_state();
    assert_eq!(s.next_filter_event_time(0.5).unwrap(), Some(2.));
    let cp = s.capture_persistent_state();
    let mut r = limited::Instance::new(&[1, 2]);
    r.restore_persistent_state(&cp).unwrap();
    for i in [&mut s, &mut r] {
        let (_, _, re, im) = sample!(i, 4., 0.5, 0., be(0.), true);
        check(re, 0.);
        check(im, 0.);
        let (y, g, ..) = sample!(i, -4., 1., 0.5, be(0.5), false);
        check(y, 0.5);
        check(g, 0.);
        let (y, g, ..) = sample!(i, 1.25, 1., 0.5, be(0.5), false);
        check(y, 1.25);
        check(g, 1.);
    }
    let mut dynamic = rate::Instance::new(&[1, 2]);
    sample!(dynamic, 0., 0., 0., be(0.), false);
    let (y, g, ..) = sample!(dynamic, 4., 0.5, 0.5, be(0.5), false);
    check(y, 1.);
    check(g, 0.125);
    let (y, g, ..) = sample!(dynamic, -2., 0.5, 0.5, be(0.5), false);
    check(y, -0.25);
    check(g, -0.125);
    // 1 + .25*x is negative at -8. Reject a live invalid rate, even if the
    // finite current of the last successful trial is still available.
    dynamic.begin_stateful_evaluation();
    point(-8., false, 1.0, |ctx, stamper, _| {
        dynamic.stamp(ctx, stamper);
        assert!(matches!(
            ctx.take_evaluation_error(),
            Some(GeneratedEvaluationError::Operator {
                operator: "slew",
                slot: 0,
                ..
            })
        ));
    });
    let (y, g, ..) = sample!(dynamic, 4., 0.5, 0.5, be(0.5), false);
    check(y, 1.);
    check(g, 0.125);
    // A 32-tick ramp at t=1 must still stamp the rate-limited branch.
    let mut short = limited::Instance::new(&[1, 2]);
    let tick = f64::EPSILON;
    sample!(short, 0., 1., 0., be(0.), false);
    short.validate_advance_state().unwrap();
    short.apply_validated_advance_state();
    let dt = 4. * tick;
    let (y, g, ..) = sample!(short, 64. * tick, 1. + dt, dt, be(dt), false);
    assert_eq!((y, g), (2. * dt, 0.));
    short.validate_advance_state().unwrap();
    short.apply_validated_advance_state();
    assert_eq!(
        short.next_filter_event_time(1. + dt).unwrap(),
        Some(1. + 32. * tick)
    );

    let mut fresh = limited::Instance::new(&[1, 2]);
    let (_, _, re, im) = sample!(fresh, 4., 0., 0., be(0.), true);
    check(re, 1.);
    check(im, 0.);
}

fn held_derivative_scales() {
    for x in [-0.25_f64, 0., 0.125, 0.5] {
        for w in [0.0_f64, 0.125, 1., 3.5, 31.1] {
            macro_rules! response {
                ($name:ident) => {{
                    let mut i = $name::Instance::new(&[1, 2]);
                    i.set_timepoint(
                        0.,
                        0.,
                        GeneratedDdtCoefficients::backward_euler(0.).unwrap(),
                    );
                    i.begin_stateful_evaluation();
                    point(x, true, w, |ctx, s, reactive| {
                        i.stamp(ctx, s);
                        i.stamp_reactive(ctx, reactive.unwrap());
                    })
                }};
            }
            // The tangent is H(s) = 2/(1 + 0.2s) + s. Its conditioning
            // scale is held, while both copies of H contribute to the AC gain.
            let t = (2. * x).tanh();
            let second = -2. * t * (1. - t * t);
            let a = 2. / (1. + (0.2 * w).powi(2));
            let b = w - 0.2 * w * a;
            let (_, _, re, im) = response!(tanh_filter);
            check(re, (a * a - b * b) * second);
            check(im, 2. * a * b * second);
            // A second ddx leaves tanh'''(4x) * (4 + s)^3.
            let t = (4. * x).tanh();
            let third = 2. * (1. - t * t) * (3. * t * t - 1.);
            let (_, _, re, im) = response!(tanh_nested);
            check(re, (64. - 12. * w * w) * third);
            check(im, (48. - w * w) * w * third);
            // H(0) vanishes, but both readbacks still contribute to
            // f'''(1) * s^3. Scaling a zero DC numerator must preserve H(s).
            let (_, _, re, im) = response!(sqrt_dynamic);
            check(re, 0.);
            check(im, -0.375 * w.powi(3));
            let (_, _, re, im) = response!(atan_dynamic);
            check(re, 0.);
            check(im, -0.5 * w.powi(3));
            // At x=0 the integral sees a zero slope even though its input
            // is bias-dependent. The same generated instance type must
            // retain the full 2x/s transfer at nonzero bias.
            if w > 0. || x == 0. {
                let (_, _, re, im) = response!(undriven_integral);
                check(re, 0.);
                check(im, if w > 0. { -2. * x / w } else { 0. });
                let (_, _, re, im) = response!(undriven_nested);
                check(re, 2. * x);
                check(im, 0.);
            }
            if w > 0. {
                let (_, _, re, im) = response!(sqrt_subnormal);
                check(re / 2.5e199, w * w);
                check(im / -5e-211, w);
            }
        }
    }
}

fn compare_runtime() {
    let be = |dt| GeneratedDdtCoefficients::backward_euler(dt).unwrap();
    macro_rules! compare {
        ($name:ident) => {{
            println!("comparing {}", stringify!($name));
            let mut i = $name::Instance::new(&[1, 2]);
            for &(t, dt, x, value, gain, commit) in $name::WALK {
                let (y, g, ..) = sample!(i, x, t, dt, be(dt), false);
                assert_eq!((y, g), (value, gain), "trial at {t}");
                if commit {
                    i.validate_advance_state().unwrap();
                    i.apply_validated_advance_state();
                }
            }
            let mut ac = $name::Instance::new(&[1, 2]);
            let (_, _, re, im) = sample!(ac, 1., 0., 0., be(0.), true);
            assert_eq!((re, im), $name::AC);
        }};
    }
    compare!(asym);
    compare!(pair);
    compare!(fixed);
    compare!(sampled_delay);
    compare!(selected_delay);
    compare!(ramp_delay);
    compare!(continuous_mix);
    compare!(limited);
    compare!(delayed_step);
    compare!(nested_widths);
    compare!(indexed_steps);
    compare!(guarded_sample);
    compare!(znd);
    compare!(zchain);
    compare!(selected_taps);
    compare!(selected_laplace);
    compare!(derived_laplace);
}

fn integration_bounds() {
    let be = |dt| GeneratedDdtCoefficients::backward_euler(dt).unwrap();
    macro_rules! verify {
        ($name:ident,$operator:expr,$error:expr) => {{
            let mut i = $name::Instance::new(&[1, 2]);
            i.set_parameter("limit", 0.5).unwrap();
            assert!(i.set_parameter("limit", 0.).is_err());
            for t in [0., 1.] {
                sample!(i, t, t, t, be(t), false);
                i.validate_advance_state().unwrap();
                i.apply_validated_advance_state();
            }
            let accepted = i.capture_persistent_state();
            let mut malformed = accepted.clone();
            let n = malformed.event_variables.len();
            malformed.event_variables[n - 3] = -1.;
            assert!(i.restore_persistent_state(&malformed).is_err());
            assert_eq!(i.capture_persistent_state(), accepted);
            sample!(i, 400., 3., 2., be(2.), false);
            let bad = i.integration_truncation_limit().unwrap();
            assert!(bad.estimate.error > 100.);
            assert_eq!(i.capture_persistent_state(), accepted);
            sample!(i, 2., 2., 1., be(1.), false);
            let trial = i.capture_rollback_state();
            sample!(i, -5., 2., 1., be(1.), false);
            i.restore_rollback_state(&trial);
            let verify = |bound: IntegrationBound| {
                assert_eq!((bound.operator, bound.slot), ($operator, 0));
                check(bound.tolerance, 0.25);
                check(bound.estimate.error, $error);
                check(bound.estimate.limit, 0.9 * 0.25 / $error);
            };
            verify(i.integration_truncation_limit().unwrap());
            let mut restored = $name::Instance::new(&[1, 2]);
            restored.set_parameter("limit", 0.5).unwrap();
            restored.restore_persistent_state(&accepted).unwrap();
            sample!(restored, 2., 2., 1., be(1.), false);
            verify(restored.integration_truncation_limit().unwrap());
            i.apply_validated_advance_state();
            restored.apply_validated_advance_state();
            assert_eq!(
                i.capture_persistent_state(),
                restored.capture_persistent_state()
            );
        }};
    }
    verify!(controlled_rate, "ddt", 1.);
    verify!(controlled_area, "idt", 0.5);
    verify!(controlled_phase, "idtmod", 0.5);
    verify!(controlled_reset, "idt", 0.5);

    let mut i = controlled_reset::Instance::new(&[1, 2]);
    for (t, x) in [(0., 0.), (1., 1.), (2., -1.), (3., 5.), (4., 6.)] {
        let dt = if t == 0. { 0. } else { 1. };
        sample!(i, x, t, dt, be(dt), false);
        assert_eq!(
            i.integration_truncation_limit().is_some(),
            t == 4.,
            "reset at {t}"
        );
        i.apply_validated_advance_state();
    }
}

fn main() {
    integration_bounds();
    held_derivative_scales();
    compare_runtime();
    transition_queue();
    slew_limit();
    refresh_rollback();
    transport();
    delayed_samples();
    sampled_filters();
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
