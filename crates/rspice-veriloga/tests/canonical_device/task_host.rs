use rspice_matrix::StaticMatrix;
use runtime::{AnalogTaskArgument::*, AnalogTaskKind::*, *};

fn trial(
    x: f64,
    record: bool,
    stamp: impl FnOnce(&GeneratedEvalContext<'_>, &mut GeneratedStamper<'_>),
) -> Result<(), GeneratedEvaluationError> {
    let v = [x];
    let mut rhs = [0.];
    let mut a = StaticMatrix::from_triplets(1, 1, &[(0, 0, 0.)]).unwrap();
    let mut cache = GeneratedStaticStampCache::default();
    cache.link(&a, &[1], &[], 1);
    let ctx = GeneratedEvalContext::with_analysis(&v, 300.15, 1, GeneratedAnalysisKind::Tran)
        .with_analog_task_recording(record);
    let mut s = GeneratedStamper::new_with_static_cache(&mut a, &mut rhs, &v, &cache);
    stamp(&ctx, &mut s);
    if let Some(error) = ctx.take_evaluation_error() {
        return Err(error);
    }
    Ok(())
}

fn control_requests() {
    let mut i = control::Instance::new(&[1]);
    i.set_timepoint(
        0.25,
        0.25,
        GeneratedDdtCoefficients::backward_euler(0.25).unwrap(),
    );
    trial(4., true, |ctx, s| i.stamp(ctx, s)).unwrap();
    assert_eq!(i.candidate_analog_tasks().unwrap().len(), 4);
    assert_eq!(
        i.dispatch_accepted_analog_tasks("x1", "dut", None).unwrap(),
        GeneratedTaskStatus::default()
    );
    trial(3., true, |ctx, s| i.stamp(ctx, s)).unwrap();
    let trial_state = i.capture_rollback_state();
    trial(0., true, |ctx, s| i.stamp(ctx, s)).unwrap();
    assert!(i.candidate_analog_tasks().unwrap().is_empty());
    i.restore_rollback_state(&trial_state);
    trial(-1., false, |ctx, s| i.stamp(ctx, s)).unwrap();
    assert_eq!(i.candidate_analog_tasks().unwrap().len(), 3);
    assert!(i.validate_checkpoint_ready().is_err());
    i.validate_advance_state().unwrap();
    i.apply_validated_advance_state();
    assert!(i.validate_checkpoint_ready().is_err());
    let mut accepted = Vec::new();
    assert_eq!(
        i.dispatch_accepted_analog_tasks("x1", "dut", None),
        Err(AnalogEffectError::MissingTaskHost)
    );
    // Another load replaces its own candidate only. The earlier delivery survives.
    trial(0., true, |ctx, s| i.stamp(ctx, s)).unwrap();
    let status = i
        .dispatch_accepted_analog_tasks(
            "x1",
            "dut",
            Some(&mut |event| {
                assert_eq!((event.instance, event.model), ("x1", "dut"));
                assert_eq!(event.call.time, 0.25);
                accepted.push(event.call);
            }),
        )
        .unwrap();
    let stop = status.termination.unwrap();
    assert_eq!(
        (stop.kind, stop.diagnostic_level, stop.time),
        (Stop, 2, 0.25)
    );
    assert_eq!(status.batch_exit_code(), 0);
    assert_eq!(
        accepted.iter().map(|c| c.kind).collect::<Vec<_>>(),
        [Display, Stop, Fatal]
    );
    assert_eq!(
        &*accepted[0].arguments,
        &[String("before %g".into()), Real(3.)]
    );
    assert_eq!(&*accepted[1].arguments, &[Integer(2)]);
    assert_eq!(
        &*accepted[2].arguments,
        &[Integer(0), String("too high %g".into()), Real(3.)]
    );
    assert_eq!(
        i.dispatch_accepted_analog_tasks("x1", "dut", None).unwrap(),
        GeneratedTaskStatus::default()
    );
    i.validate_checkpoint_ready().unwrap();
    let mut resumed = control::Instance::new(&[1]);
    resumed
        .restore_persistent_state(&i.capture_persistent_state())
        .unwrap();
    assert_eq!(
        resumed
            .dispatch_accepted_analog_tasks("x1", "dut", None)
            .unwrap(),
        GeneratedTaskStatus::default()
    );
    trial(-3., true, |ctx, s| resumed.stamp(ctx, s)).unwrap();
    resumed.validate_advance_state().unwrap();
    resumed.apply_validated_advance_state();
    let status = resumed
        .dispatch_accepted_analog_tasks(
            "x1",
            "dut",
            Some(&mut |event| assert_eq!(event.call.kind, Fatal)),
        )
        .unwrap();
    let fatal = status.termination.unwrap();
    assert_eq!(
        (fatal.kind, fatal.diagnostic_level, status.batch_exit_code()),
        (Fatal, 0, 3)
    );
}

fn main() {
    control_requests();
    files();
    let mut i = startup::Instance::new(&[1]);
    let ctx = GeneratedEvalContext::with_analysis(&[0.], 300.15, 1, GeneratedAnalysisKind::Tran);
    i.initialize_analysis(&ctx);
    i.initialize_analysis(&ctx);
    let mut fatal = 0;
    let status = i
        .dispatch_accepted_analog_tasks(
            "x2",
            "dut",
            Some(&mut |e| {
                assert_eq!(e.call.kind, Fatal);
                assert_eq!(
                    &*e.call.arguments,
                    &[Integer(1), String("bad configuration".into())]
                );
                fatal += 1;
            }),
        )
        .unwrap();
    assert_eq!(status.batch_exit_code(), 3);
    assert_eq!(fatal, 1);
    i.validate_checkpoint_ready().unwrap();
    let mut resumed = startup::Instance::new(&[1]);
    resumed
        .restore_analysis_continuation_state(&i.capture_persistent_state(), &ctx)
        .unwrap();
    resumed.initialize_analysis(&ctx);
    assert_eq!(
        resumed
            .dispatch_accepted_analog_tasks("x2", "dut", None)
            .unwrap(),
        GeneratedTaskStatus::default()
    );
}
