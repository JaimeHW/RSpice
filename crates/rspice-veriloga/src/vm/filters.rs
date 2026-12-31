//! Stateful runtime primitives behind the time-domain analog operators.
//!
//! [`DelayBuffer`] backs `absdelay`, [`TransitionFilter`] and [`SlewFilter`]
//! back `transition` and `slew`, and [`CrossDetector`] backs `cross`, `above`,
//! `timer`, and `last_crossing`.
//!
//! All of them separate the candidate value from committed history, for the
//! reason given in [`super::context`]: Newton revisits a timepoint many times
//! and an operator that advanced its history on every evaluation would make
//! the answer depend on iteration count. Each type therefore computes from the
//! last accepted state and exposes a separate commit.

pub use rspice_veriloga_runtime::timing_filters::{
    PendingTransitionCheckpoint, SlewCheckpoint, SlewFilter, TransitionAdjustment,
    TransitionCheckpoint, TransitionFilter, TransitionSegmentCheckpoint,
};
pub use rspice_veriloga_runtime::transport_delay::{
    DelayBuffer, DelayCheckpoint, DelayConfiguration,
};

#[cfg(test)]
/// Evaluate a Verilog-A timer and return both its event level (1 or 0) and the
/// next absolute event time that the transient stepper must not skip, by the
/// rules of [`rspice_veriloga_runtime::evaluate_generated_timer_since`].
pub(crate) fn timer_event_evaluation(
    start_time: f64,
    period: f64,
    time_tol: f64,
    enable: f64,
    current_time: f64,
    timestep: f64,
    accepted_time: f64,
) -> (f64, Option<f64>) {
    let (fired, next_event) = rspice_veriloga_runtime::evaluate_generated_timer_since(
        start_time,
        period,
        time_tol,
        enable,
        current_time,
        timestep,
        accepted_time,
    );
    (if fired { 1.0 } else { 0.0 }, next_event)
}

/// A continuous enable may turn on and off entirely inside one trial.
/// Sample it at the nominal deadline even when it is currently off. Held
/// inputs use ordinary event rearming. An inactive clock faster than the
/// solver can resolve must not pace the rest of the analysis at its floor.
#[inline]
pub(crate) fn timer_site_evaluation(
    [start, period, tolerance, enable]: [f64; 4],
    site: usize,
    timers: Option<(&mut super::context::TimerFirings, u8)>,
    time: f64,
    timestep: f64,
    accepted_time: f64,
) -> Result<(f64, Option<f64>), super::VmError> {
    if !start.is_finite() || !period.is_finite() || !tolerance.is_finite() || !enable.is_finite() {
        return Err(super::VmError::InvalidNumericResult(format!(
            "timer site {site} requires finite start, period, time_tol and enable operands"
        )));
    }
    if tolerance < 0.0 {
        return Err(super::VmError::InvalidRuntimeOperation(format!(
            "timer site {site} time_tol must be nonnegative, got {tolerance}"
        )));
    }
    let observe = enable == 0.0
        && timers.as_ref().is_some_and(|(timers, _)| {
            (period <= 0.0 || period >= timers.step_floor)
                && timers
                    .live_enables
                    .as_ref()
                    .is_some_and(|sites| sites.get(site) == Some(&true))
        });
    let (occurrence, next) = rspice_veriloga_runtime::timer_occurrence(
        start,
        period,
        tolerance,
        if observe { 1.0 } else { enable },
        time,
        timestep,
        Some(accepted_time),
    );
    if enable != 0.0
        && tolerance == 0.0
        && time > accepted_time
        && start < time
        && let Some((timers, mode)) = timers
        && mode & super::context::EVENT_SAMPLE == 0
        && (occurrence.is_some() || (period > 0.0 && period < timers.step_floor))
        && timers
            .explicit_tolerances
            .as_ref()
            .is_some_and(|flags| flags.get(site) == Some(&true))
    {
        // The latest cycle can coincide with the endpoint while the first
        // one was skipped. Check only elapsed deadlines, so a final on-time
        // callback is still legal even when the next period is too short.
        let subminimum = period > 0.0 && period < timers.step_floor;
        let first = if subminimum {
            rspice_veriloga_runtime::timer_occurrence(
                start,
                period,
                0.0,
                1.0,
                accepted_time,
                0.0,
                Some(accepted_time),
            )
            .1
        } else {
            occurrence
        };
        let requested = match first {
            Some(deadline)
                if deadline > accepted_time
                    && deadline < time
                    && (deadline - accepted_time < timers.step_floor
                    // A remaining interval below the floor can also force
                    // the solver to land at the stop time.
                    || time - deadline < timers.step_floor
                    || subminimum) =>
            {
                Some(format!("{deadline:.17e} s"))
            }
            None if subminimum && start <= accepted_time => {
                // There is no distinct binary64 value for the next cycle.
                Some(format!("a tick within {period:.17e} s"))
            }
            _ => None,
        };
        if let Some(requested) = requested {
            timers.resolution_error = Some(format!(
                "timer site {site} lost time resolution: requested {requested} after {accepted_time:.17e} s; achievable {time:.17e} s (solver hard minimum {:.17e} s, zero time_tol)",
                timers.step_floor
            ).into_boxed_str());
        }
    }
    Ok((f64::from(!observe && occurrence.is_some()), next))
}

#[cfg(test)]
mod tests {
    use super::{CrossDetector, DelayBuffer, SlewFilter, TransitionFilter, timer_event_evaluation};
    use crate::timing_contract::SlewRateMagnitudes;

    const TEST_SLEW_RATES: SlewRateMagnitudes = SlewRateMagnitudes {
        rise: 0.5,
        fall: 0.5,
    };

    #[test]
    fn one_shot_timer_fires_once_and_requests_its_timepoint() {
        assert_eq!(
            timer_event_evaluation(1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0),
            (0.0, Some(1.0))
        );
        assert_eq!(
            timer_event_evaluation(1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0),
            (1.0, None)
        );
        assert_eq!(
            timer_event_evaluation(1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0),
            (1.0, None),
            "repeated Newton evaluations must see the same event"
        );
        assert_eq!(
            timer_event_evaluation(1.0, 0.0, 0.0, 1.0, 1.1, 0.1, 1.0),
            (0.0, None),
            "an accepted event must not fire again at the next step"
        );
    }

    #[test]
    fn periodic_timer_reports_each_next_breakpoint() {
        assert_eq!(
            timer_event_evaluation(1.0, 0.5, 0.0, 1.0, 1.0, 1.0, 0.0),
            (1.0, Some(1.5))
        );
        assert_eq!(
            timer_event_evaluation(1.0, 0.5, 0.0, 1.0, 1.5, 0.5, 1.0),
            (1.0, Some(2.0))
        );
    }

    #[test]
    fn disabled_and_invalid_timers_do_not_fire_or_schedule() {
        assert_eq!(
            timer_event_evaluation(1.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0),
            (0.0, None)
        );
        assert_eq!(
            timer_event_evaluation(1.0, -0.5, 0.0, 1.0, 0.0, 0.0, 0.0),
            (0.0, Some(1.0))
        );
        assert_eq!(
            timer_event_evaluation(1.0, f64::NAN, 0.0, 1.0, 0.0, 0.0, 0.0),
            (0.0, None)
        );
    }

    #[test]
    fn delay_history_is_time_bounded_and_retains_the_interpolation_predecessor() {
        let mut buffer = DelayBuffer::new(2);
        for time in 0..4096 {
            buffer
                .eval(time as f64, time as f64, 1.0, Some(2.0))
                .unwrap();
            buffer.commit().unwrap();
        }

        assert_eq!(
            buffer.checkpoint().samples,
            vec![
                (4092.0, 4092.0),
                (4093.0, 4093.0),
                (4094.0, 4094.0),
                (4095.0, 4095.0)
            ]
        );
        let interpolation = buffer
            .eval_with_coefficients(4096.0, 4096.0, 2.0, Some(2.0))
            .unwrap();
        assert_eq!(interpolation.output, 4094.0);
    }

    #[test]
    fn delay_candidate_reports_exact_input_and_delay_coefficients() {
        let mut buffer = DelayBuffer::new(2);
        buffer.eval(0.0, 0.0, 0.5, Some(10.0)).unwrap();
        buffer.commit().unwrap();
        buffer.eval(1.0, 2.0, 0.5, Some(10.0)).unwrap();
        buffer.commit().unwrap();
        let accepted_before = buffer.checkpoint();

        let evaluation = buffer
            .eval_with_coefficients(2.0, 6.0, 0.5, Some(10.0))
            .unwrap();
        assert_eq!(evaluation.output, 4.0);
        assert_eq!(evaluation.input_coefficient, 0.5);
        assert_eq!(evaluation.delay_coefficient, -4.0);
        assert_eq!(buffer.checkpoint(), accepted_before);

        let epsilon = 1.0e-6;
        let upper = buffer.eval(2.0, 6.0 + epsilon, 0.5, Some(10.0)).unwrap();
        let lower = buffer.eval(2.0, 6.0 - epsilon, 0.5, Some(10.0)).unwrap();
        let finite_difference = (upper - lower) / (2.0 * epsilon);
        assert!((finite_difference - evaluation.input_coefficient).abs() <= 1.0e-9);

        let upper = buffer.eval(2.0, 6.0, 0.5 + epsilon, Some(10.0)).unwrap();
        let lower = buffer.eval(2.0, 6.0, 0.5 - epsilon, Some(10.0)).unwrap();
        let finite_difference = (upper - lower) / (2.0 * epsilon);
        assert!((finite_difference - evaluation.delay_coefficient).abs() <= 1.0e-9);
    }

    #[test]
    fn delay_kinks_choose_the_anchored_and_right_hand_branches_deterministically() {
        let mut buffer = DelayBuffer::new(2);
        buffer.eval(0.0, 0.0, 1.0, Some(5.0)).unwrap();
        buffer.commit().unwrap();
        buffer.eval(1.0, 2.0, 1.0, Some(5.0)).unwrap();
        buffer.commit().unwrap();

        let anchor = buffer
            .eval_with_coefficients(1.0, 99.0, 1.0, Some(5.0))
            .unwrap();
        assert_eq!(anchor.output, 0.0);
        assert_eq!(anchor.input_coefficient, 0.0);
        assert_eq!(anchor.delay_coefficient, 0.0);

        let exact_sample = buffer
            .eval_with_coefficients(2.0, 6.0, 1.0, Some(5.0))
            .unwrap();
        assert_eq!(exact_sample.output, 2.0);
        assert_eq!(exact_sample.input_coefficient, 0.0);
        assert_eq!(
            exact_sample.delay_coefficient, -4.0,
            "an exact interior sample uses the causal right-hand segment"
        );

        let mut maximum = DelayBuffer::new(2);
        maximum.eval(0.0, 0.0, 1.0, Some(1.0)).unwrap();
        maximum.commit().unwrap();
        maximum.eval(1.0, 2.0, 1.0, Some(1.0)).unwrap();
        maximum.commit().unwrap();
        let maximum_kink = maximum
            .eval_with_coefficients(2.0, 6.0, 1.0, Some(1.0))
            .unwrap();
        assert_eq!(maximum_kink.output, 2.0);
        assert_eq!(
            maximum_kink.delay_coefficient, 0.0,
            "td == maxdelay uses the saturated branch"
        );
    }

    #[test]
    fn omitted_delay_and_present_maximum_freeze_only_on_acceptance() {
        let mut fixed = DelayBuffer::new(2);
        fixed.eval(0.0, 0.0, 1.0, None).unwrap();
        assert_eq!(fixed.checkpoint().configuration, None);
        fixed.begin_evaluation();
        fixed.eval(0.0, 0.0, 2.0, None).unwrap();
        fixed.commit().unwrap();
        assert_eq!(
            fixed.checkpoint().configuration,
            Some(super::DelayConfiguration::Fixed { delay: 2.0 })
        );
        fixed.eval(1.0, 1.0, 0.1, None).unwrap();
        fixed.commit().unwrap();
        let frozen = fixed.eval_with_coefficients(3.0, 3.0, 0.1, None).unwrap();
        assert_eq!(frozen.output, 1.0);
        assert_eq!(frozen.delay_coefficient, 0.0);

        let mut bounded = DelayBuffer::new(2);
        bounded.eval(0.0, 0.0, 1.0, Some(3.0)).unwrap();
        assert_eq!(bounded.checkpoint().configuration, None);
        bounded.commit().unwrap();
        bounded.eval(1.0, 1.0, 1.0, Some(99.0)).unwrap();
        bounded.commit().unwrap();
        let clamped = bounded
            .eval_with_coefficients(4.0, 4.0, 4.0, Some(99.0))
            .unwrap();
        assert_eq!(clamped.output, 1.0);
        assert_eq!(clamped.delay_coefficient, 0.0);
        assert_eq!(
            bounded.checkpoint().configuration,
            Some(super::DelayConfiguration::Bounded { max_delay: 3.0 })
        );
    }

    #[test]
    fn operating_point_freezes_omitted_delay_for_small_signal_phase() {
        let mut buffer = DelayBuffer::new(2);
        assert_eq!(buffer.eval_operating_point(0.0, 2.0, 0.25, None), Ok(2.0));
        buffer.commit().expect("accept operating-point definition");

        assert_eq!(
            buffer.small_signal_delay(0.0, 2.0, 0.75, None),
            Ok(0.25),
            "AC/noise must use the accepted fixed delay, not a later operand value"
        );
        assert_eq!(
            buffer.checkpoint().configuration,
            Some(super::DelayConfiguration::Fixed { delay: 0.25 })
        );

        assert_eq!(
            buffer.small_signal_delay(0.0, 2.0, f64::NAN, None),
            Ok(0.25),
            "a frozen fixed delay must not revalidate the discarded td operand"
        );
        assert_eq!(buffer.eval_operating_point(0.0, 2.0, -1.0, None), Ok(2.0));

        let mut bounded = DelayBuffer::new(2);
        bounded
            .eval_operating_point(0.0, 2.0, 0.25, Some(1.0))
            .unwrap();
        bounded.commit().expect("accept bounded definition");
        assert_eq!(
            bounded.small_signal_delay(0.0, 2.0, 0.5, Some(f64::NAN)),
            Ok(0.5),
            "the accepted maximum must replace later maxdelay operand values"
        );
        assert!(
            bounded
                .small_signal_delay(0.0, 2.0, f64::NAN, Some(1.0))
                .is_err(),
            "bounded td remains a live runtime operand"
        );
    }

    #[test]
    fn delay_rejects_invalid_and_nonmonotonic_state_without_mutating_history() {
        let mut buffer = DelayBuffer::new(2);
        for invalid in [
            buffer.eval(0.0, 1.0, 0.0, None),
            buffer.eval(0.0, 1.0, f64::NAN, None),
            buffer.eval(0.0, 1.0, 1.0, Some(f64::INFINITY)),
        ] {
            assert!(invalid.is_err());
        }
        buffer.eval(0.0, 0.0, 1.0, None).unwrap();
        buffer.commit().unwrap();
        buffer.eval(1.0, 1.0, 1.0, None).unwrap();
        buffer.commit().unwrap();
        let accepted = buffer.checkpoint();

        assert!(buffer.eval(0.5, 2.0, 1.0, None).is_err());
        assert_eq!(buffer.checkpoint(), accepted);
        buffer.eval(1.0, 2.0, 1.0, None).unwrap();
        assert!(buffer.commit().is_err());
        assert_eq!(buffer.checkpoint(), accepted);
        buffer.begin_evaluation();
        assert!(buffer.validate_checkpoint_ready().is_ok());
    }

    #[test]
    fn stateful_filter_candidates_do_not_mutate_committed_state() {
        let mut transition = TransitionFilter::default();
        transition
            .eval_operating_point(0.0, 0.0, 0.0, 2.0, 2.0)
            .unwrap();
        transition.promote_operating_point_candidate();
        assert_eq!(transition.eval(1.0, 1.0, 0.0, 2.0, 2.0), Ok(0.0));
        assert_eq!(transition.eval(2.0, 1.0, 0.0, 2.0, 2.0), Ok(0.0));
        assert_eq!(transition.eval(1.0, 1.0, 0.0, 2.0, 2.0), Ok(0.0));

        let mut slew = SlewFilter::default();
        slew.eval_operating_point(0.0, 0.0);
        slew.promote_operating_point_candidate();
        assert_eq!(slew.eval(1.0, 1.0, TEST_SLEW_RATES), 0.5);
        assert_eq!(slew.eval(0.0, 1.0, TEST_SLEW_RATES), 0.0);
        assert_eq!(slew.eval(1.0, 1.0, TEST_SLEW_RATES), 0.5);

        let mut cross = CrossDetector::default();
        assert_eq!(cross.eval(-1.0, 0.0, 1).unwrap(), 0.0);
        cross.commit();
        assert_eq!(cross.eval(1.0, 1.0, 1).unwrap(), 1.0);
        assert_eq!(cross.eval(1.0, 1.0, 1).unwrap(), 1.0);
    }

    #[test]
    fn cross_tolerances_control_root_landing_without_coalescing_events() {
        let mut cross = CrossDetector::default();
        assert_eq!(cross.eval_event(-1.0, 0.0, 0, 1.0, 0.0, true), Ok(0.0));
        cross.commit();
        assert_eq!(cross.eval_event(1.0, 1.0, 0, 1.0, 0.0, true), Ok(1.0));
        // Half the default window past the root, inside the requested one.
        assert_eq!(
            cross.candidate_refinement_time(),
            Some(0.5 + 16.0 * f64::EPSILON)
        );
        cross.commit();

        assert_eq!(cross.eval_event(-1.0, 1.2, 0, 1.0, 0.0, true), Ok(1.0));
        cross.commit();
        assert_eq!(cross.eval_event(1.0, 1.4, 0, 1.0, 0.0, true), Ok(1.0));
        cross.commit();
    }

    #[test]
    fn cross_refinement_requires_a_real_enabled_matching_sign_crossing() {
        let mut cross = CrossDetector::default();
        assert_eq!(cross.eval_event(-1.0, 0.0, 0, 0.01, 0.1, true), Ok(0.0));
        cross.commit();

        assert_eq!(
            cross.eval_event(-0.05, 1.0, 0, 0.01, 0.1, true),
            Ok(0.0),
            "entering the expression tolerance on the negative side is not a crossing"
        );
        assert_eq!(cross.candidate_refinement_time(), None);

        assert_eq!(cross.eval_event(1.0, 1.0, -1, 0.01, 0.1, true), Ok(0.0));
        assert_eq!(cross.candidate_refinement_time(), None);
        assert_eq!(cross.eval_event(1.0, 1.0, 1, 0.01, 0.1, false), Ok(0.0));
        assert_eq!(cross.candidate_refinement_time(), None);
        assert_eq!(cross.eval_event(1.0, 1.0, 2, 0.01, 0.1, true), Ok(0.0));
        assert_eq!(cross.candidate_refinement_time(), None);
    }

    #[test]
    fn a_landing_short_of_its_root_fires_nothing_since_its_start() {
        let mut cross = CrossDetector::default();
        assert_eq!(cross.eval_event(-1.0, 0.0, 0, 0.0, 0.0, true), Ok(0.0));
        cross.commit();
        assert!(!cross.fired_since(0.0), "initialization is not an event");

        // A candidate past the root asks for a landing and is rejected.
        assert_eq!(cross.eval_event(1.0, 2.0, 0, 0.0, 0.0, true), Ok(1.0));
        assert!(cross.candidate_refinement_time().is_some());
        cross.begin_evaluation();
        // The landing stops short of the root: accepted, and nothing fired.
        assert_eq!(cross.eval_event(-0.5, 1.0, 0, 0.0, 0.0, true), Ok(0.0));
        cross.commit();
        assert!(!cross.fired_since(0.0));

        // A candidate on the threshold has not crossed it (VAMS-LRM 2.4
        // 5.10.3.1: the event occurs after the crossing).
        assert_eq!(cross.eval_event(0.0, 1.5, 0, 0.0, 0.0, true), Ok(0.0));
        assert_eq!(cross.candidate_refinement_time(), None);
        cross.commit();
        assert!(!cross.fired_since(1.0));

        // The root is located at that point; the next candidate past it is
        // pulled back to within the default window of it, where it fires.
        assert_eq!(cross.eval_event(0.5, 1.75, 0, 0.0, 0.0, true), Ok(1.0));
        let landing = cross
            .candidate_refinement_time()
            .expect("a candidate a whole step past a located root is refined");
        assert!(
            landing > 1.5 && landing - 1.5 <= 64.0 * f64::EPSILON * 1.75,
            "{landing:e}"
        );
        cross.begin_evaluation();
        assert_eq!(
            cross.eval_event(1.0e-15, landing, 0, 0.0, 0.0, true),
            Ok(1.0)
        );
        assert_eq!(cross.candidate_refinement_time(), None);
        cross.commit();
        assert!(cross.fired_since(1.5));
        assert!(!cross.fired_since(1.75));
    }

    #[test]
    fn cross_requires_both_root_tolerances_and_validates_them() {
        let mut cross = CrossDetector::default();
        assert_eq!(cross.eval_event(-1.0, 0.0, 1, 0.6, 0.5, true), Ok(0.0));
        cross.commit();

        assert_eq!(cross.eval_event(0.25, 1.0, 1, 0.6, 0.5, true), Ok(1.0));
        assert!(
            cross.candidate_refinement_time().is_some(),
            "a secant near the end is not a verified sign bracket"
        );
        cross.begin_evaluation();
        assert_eq!(cross.eval_event(-0.5, 0.5, 1, 0.6, 0.5, true), Ok(0.0));
        cross.commit();
        assert_eq!(cross.eval_event(0.25, 1.0, 1, 0.6, 0.5, true), Ok(1.0));
        assert_eq!(
            cross.candidate_refinement_time(),
            None,
            "both requested tolerances are satisfied"
        );
        assert_eq!(cross.eval_event(0.25, 1.0, 1, 0.1, 0.5, true), Ok(1.0));
        assert!(
            cross.candidate_refinement_time().is_some(),
            "expression convergence alone cannot waive time_tol"
        );
        assert_eq!(cross.eval_event(1.0, 1.0, 1, 0.6, 0.5, true), Ok(1.0));
        assert!(
            cross.candidate_refinement_time().is_some(),
            "time convergence alone cannot waive expr_tol"
        );

        assert!(cross.eval_event(1.0, 1.0, 1, -1.0, 0.0, true).is_err());
        assert!(cross.eval_event(1.0, 1.0, 1, 0.0, f64::NAN, true).is_err());
    }

    #[test]
    fn live_crossing_controls_refine_without_arming_a_disabled_candidate() {
        for (live_direction, live_enable) in [(false, false), (false, true), (true, false)] {
            let mut detector = CrossDetector::default();
            detector.configure_live_controls(live_direction, live_enable);
            detector.reset_analysis();
            assert_eq!(detector.eval_event(-1.0, 0.0, 1, 1e-3, 1e-3, true), Ok(0.0));
            detector.commit();
            let direction = if live_direction { -1 } else { 1 };
            assert_eq!(
                detector.eval_event(1.0, 1.0, direction, 1e-3, 1e-3, live_direction),
                Ok(0.0)
            );
            assert_eq!(
                detector.candidate_refinement_time().is_some(),
                live_direction || live_enable
            );
            detector.begin_evaluation();
            assert_eq!(
                detector.eval_event(1e-12, 0.5 + 1e-12, 1, 1e-3, 1e-3, true),
                Ok(1.0)
            );
        }
    }

    #[test]
    fn above_initial_positive_event_ignores_root_tolerance_deadband() {
        let mut above = CrossDetector::default();
        assert_eq!(above.eval_above(1.0e-9, 0.0, 0.0, 1.0, true), Ok(1.0));
        assert_eq!(above.candidate_refinement_time(), None);
    }

    #[test]
    fn above_detects_same_time_dc_sweep_crossings_without_refinement() {
        let mut above = CrossDetector::default();
        assert_eq!(above.eval_above_static(-1.0, 0.0, 0.0, 0.0, true), Ok(0.0));
        above.commit();

        assert_eq!(above.eval_above_static(1.0, 0.0, 0.0, 0.0, true), Ok(1.0));
        assert_eq!(above.candidate_refinement_time(), None);
        assert_eq!(
            above.eval_above_static(1.0, 0.0, 0.0, 0.0, true),
            Ok(1.0),
            "repeated Newton evaluation must replay from accepted DC history"
        );
        above.commit();
        assert_eq!(above.eval_above_static(2.0, 0.0, 0.0, 0.0, true), Ok(0.0));
    }

    #[test]
    fn verification_leaves_the_solver_room_for_the_original_landing() {
        let mut detector = CrossDetector::default();
        let floor = 1e-12;
        detector.set_analog_step_floor(floor);
        detector.reset_analysis();
        detector.eval(-1.0, 0.0, 1).unwrap();
        detector.commit();
        let end = 1.0 + 32.0 * f64::EPSILON;
        assert_eq!(detector.eval(end - 1.0, end, 1), Ok(1.0));
        let probe = detector.candidate_refinement_time().unwrap();
        assert!(probe < 1.0 && end - probe >= floor && end - probe <= 4.0 * floor);
        detector.begin_evaluation();
        assert_eq!(detector.eval(probe - 1.0, probe, 1), Ok(0.0));
        detector.commit();
        assert_eq!(detector.eval(end - 1.0, end, 1), Ok(1.0));
        assert_eq!(detector.candidate_refinement_time(), None);
    }

    #[test]
    fn cross_interpolation_is_overflow_safe() {
        let mut extreme = CrossDetector::default();
        extreme.eval(-f64::MAX, 0.0, 1).unwrap();
        extreme.commit();
        assert_eq!(extreme.eval(f64::MAX, 1.0, 1), Ok(1.0));
        assert_eq!(
            extreme.candidate_refinement_time(),
            Some(0.5 + 16.0 * f64::EPSILON)
        );
    }

    /// A crossing whose root estimate lands in the last float interval before
    /// the candidate, or in an interval with no float inside, is located: it
    /// fires at the end, the first instant past the root time can write.
    ///
    /// The first case is the corpus PLL's VCO, `@(cross(ph - 0.5, 0))` with
    /// `ph` near 0.5. The solver lands on the crossing, the expression reads
    /// one ulp of 0.5 there, and the root estimate is the last float before
    /// the candidate, which used to refuse the run as unrefinable.
    #[test]
    fn a_crossing_in_the_last_float_interval_is_located_at_the_candidate() {
        let start = 6.202_420_706_862_774e-9;
        let end = 6.204_860_122_698_261e-9;
        let mut detector = CrossDetector::default();
        detector.eval(-3.931_437_199_186_094e-4, start, 0).unwrap();
        detector.commit();
        let ulp_of_half = 0.5 * f64::EPSILON;
        assert_eq!(detector.eval(ulp_of_half, end, 0), Ok(1.0));
        let probe = detector.candidate_refinement_time().unwrap();
        let near =
            ulp_of_half - (end - probe) / (end - start) * (ulp_of_half + 3.931_437_199_186_094e-4);
        assert!(start < probe && probe < end && near < 0.0);
        detector.begin_evaluation();
        assert_eq!(detector.eval(near, probe, 0), Ok(0.0));
        detector.commit();
        assert_eq!(detector.eval(ulp_of_half, end, 0), Ok(1.0));
        assert_eq!(detector.candidate_refinement_time(), None);
        let last = f64::from_bits(end.to_bits() - 1);
        let crossing = detector.candidate.last_crossing_time;
        assert!((last..=end).contains(&crossing), "{crossing:e}");

        // So is a jump between adjacent floats, whatever its height.
        let mut adjacent = CrossDetector::default();
        adjacent.eval(-1.0, 1.0, 1).unwrap();
        adjacent.commit();
        let next_time = f64::from_bits(1.0_f64.to_bits() + 1);
        assert_eq!(adjacent.eval(1.0, next_time, 1), Ok(1.0));
        assert_eq!(adjacent.candidate_refinement_time(), None);
    }
}

use rspice_veriloga_runtime::{GeneratedCrossState as CrossState, validate_generated_cross_state};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CrossCheckpoint {
    pub value: f64,
    pub time: f64,
    pub side: i8,
    pub last_event_time: f64,
    pub last_crossing_time: f64,
    pub initialized: bool,
}

impl CrossCheckpoint {
    fn state(self) -> CrossState {
        CrossState {
            value: self.value,
            time: self.time,
            side: self.side,
            last_event_time: self.last_event_time,
            last_crossing_time: self.last_crossing_time,
            initialized: self.initialized,
        }
    }
}

/// Cross detector for threshold crossing events.
#[derive(Debug, Clone, Default)]
pub struct CrossDetector {
    committed: CrossState,
    candidate: CrossState,
    candidate_valid: bool,
    /// Immutable facts about this operator's input dependencies.
    live_direction: bool,
    live_enable: bool,
    /// Decision of the numerical evaluation, including the site's enable.
    candidate_fired: bool,
    /// Set only on the image replaying the events of the solved point.
    sampling: bool,
    /// Absolute time at which the transient solver should retry the current
    /// interval. This is speculative solver guidance, never accepted history.
    /// Every interior target is strictly positive. Keep zero as "none"
    /// so the solver's clock fits without growing every detector.
    candidate_refinement_time: f64,
    step_floor: f64,
}

impl CrossDetector {
    pub(crate) fn set_analog_step_floor(&mut self, floor: f64) {
        self.step_floor = floor;
    }

    pub(crate) fn configure_live_controls(&mut self, direction: bool, enable: bool) {
        self.live_direction = direction;
        self.live_enable = enable;
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Check for zero crossing, returns 1.0 if crossed, 0.0 otherwise.
    /// direction: +1 = rising only, -1 = falling only, 0 = both.
    pub fn eval(&mut self, value: f64, time: f64, direction: i32) -> Result<f64, String> {
        self.eval_event(value, time, direction, 0.0, 0.0, true)
    }

    /// Validate a static observation without firing or proposing a detector
    /// state. The event body has already produced the retained model candidate.
    pub(crate) fn observe_event(
        value: f64,
        time: f64,
        time_tol: f64,
        expr_tol: f64,
    ) -> Result<f64, String> {
        Self::validate_value_and_time(value, time)?;
        Self::validate_tolerance("time_tol", time_tol)?;
        Self::validate_tolerance("expr_tol", expr_tol)?;
        Ok(0.0)
    }

    /// Evaluate `cross(expr, direction, time_tol, expr_tol, enable)`.
    pub fn eval_event(
        &mut self,
        value: f64,
        time: f64,
        direction: i32,
        time_tol: f64,
        expr_tol: f64,
        enabled: bool,
    ) -> Result<f64, String> {
        self.eval_impl(
            value, time, direction, time_tol, expr_tol, enabled, false, false,
        )
    }

    /// Evaluate `above(expr, time_tol, expr_tol, enable)`.
    ///
    /// Unlike `cross`, `above` also fires during the initial operating-point
    /// evaluation when the expression starts on the positive side.
    pub fn eval_above(
        &mut self,
        value: f64,
        time: f64,
        time_tol: f64,
        expr_tol: f64,
        enabled: bool,
    ) -> Result<f64, String> {
        self.eval_impl(value, time, 1, time_tol, expr_tol, enabled, true, false)
    }

    /// Evaluate `above` at accepted DC/IC sweep points. These analyses keep
    /// simulation time fixed, so an upward crossing must compare consecutive
    /// accepted values without requesting transient root refinement.
    pub fn eval_above_static(
        &mut self,
        value: f64,
        time: f64,
        time_tol: f64,
        expr_tol: f64,
        enabled: bool,
    ) -> Result<f64, String> {
        self.eval_impl(value, time, 1, time_tol, expr_tol, enabled, true, true)
    }

    /// Return the linearly interpolated time of the most recent crossing.
    /// Returns -1.0 until a crossing matching `direction` has occurred.
    pub fn eval_last_crossing(
        &mut self,
        value: f64,
        time: f64,
        direction: i32,
    ) -> Result<f64, String> {
        if self.sampling {
            Self::validate_value_and_time(value, time)?;
            return Ok(if self.candidate_valid {
                self.candidate.last_crossing_time
            } else {
                self.committed.last_crossing_time
            });
        }
        let candidate = rspice_veriloga_runtime::evaluate_generated_last_crossing(
            self.committed,
            value,
            time,
            f64::from(direction),
        )
        .map_err(|error| error.to_string())?;
        self.candidate = candidate;
        // Repeated zeros keep the accepted interpolation endpoint. There is
        // no new sample to validate or commit while the plateau continues.
        self.candidate_valid = candidate != self.committed;
        self.candidate_refinement_time = 0.0;
        Ok(candidate.last_crossing_time)
    }

    fn eval_impl(
        &mut self,
        value: f64,
        time: f64,
        direction: i32,
        time_tol: f64,
        expr_tol: f64,
        enabled: bool,
        initial_above: bool,
        allow_same_time_crossing: bool,
    ) -> Result<f64, String> {
        Self::validate_value_and_time(value, time)?;
        Self::validate_tolerance("time_tol", time_tol)?;
        Self::validate_tolerance("expr_tol", expr_tol)?;
        if self.sampling {
            return Ok(f64::from(self.candidate_fired));
        }
        self.candidate_fired = false;
        self.candidate_refinement_time = 0.0;

        if !self.committed.initialized {
            let side = Self::side(value, 0.0);
            let mut candidate = CrossState {
                value,
                time,
                side,
                initialized: true,
                ..CrossState::default()
            };
            let fired = initial_above && enabled && value > 0.0;
            self.candidate_fired = fired;
            if fired {
                candidate.last_event_time = time;
                candidate.last_crossing_time = time;
            }
            self.candidate = candidate;
            self.candidate_valid = true;
            return Ok(if fired { 1.0 } else { 0.0 });
        }

        let same_time_static = allow_same_time_crossing && time == self.committed.time;
        if time < self.committed.time || (time == self.committed.time && !same_time_static) {
            self.candidate = self.committed;
            self.candidate_valid = true;
            return Ok(0.0);
        }

        // A tolerance is a landing criterion, not permission to manufacture a
        // crossing between two values on the same side of zero; and a
        // candidate on the threshold has not crossed it
        // (`rspice_veriloga_runtime::decide_crossing`).
        // A time-dependent control can close before this trial's end,
        // even when it was open at the physical crossing. Locate the root
        // first, then use direction and enable from that incoming solve.
        // Held controls still suppress all irrelevant refinement.
        let accepted = rspice_veriloga_runtime::CrossingAccepted {
            side: self.committed.side,
            value: self.committed.value,
            time: self.committed.time,
        };
        let rule = rspice_veriloga_runtime::CrossingRule {
            direction: if self.live_direction { 0 } else { direction },
            time_tol,
            expr_tol,
            enabled: enabled || self.live_enable,
            same_time_static,
        };
        let mut decision = rspice_veriloga_runtime::decide_crossing_at_resolution(
            accepted,
            value,
            time,
            rule,
            self.step_floor,
        );
        if (self.live_direction || self.live_enable)
            && decision.fired
            && decision.refinement_time.is_none()
            && time_tol > 0.0
            && !same_time_static
        {
            // A flat tail can put the secant at the far endpoint even
            // inside an explicit time window. Verify the physical root
            // at clock precision before sampling a live control.
            decision.refinement_time = rspice_veriloga_runtime::decide_crossing_at_resolution(
                accepted,
                value,
                time,
                rspice_veriloga_runtime::CrossingRule {
                    time_tol: 0.0,
                    expr_tol: 0.0,
                    ..rule
                },
                self.step_floor,
            )
            .refinement_time;
        }
        let crossing_direction = decision.direction;
        let crossing_time = decision.time;
        let fired =
            decision.fired && enabled && (direction == 0 || direction == crossing_direction);
        self.candidate_fired = fired;
        self.candidate_refinement_time = decision.refinement_time.unwrap_or_default();

        let stable_side = Self::side(value, 0.0);
        let side = if stable_side != 0 {
            stable_side
        } else if crossing_direction != 0 {
            crossing_direction as i8
        } else {
            self.committed.side
        };
        let mut candidate = CrossState {
            value,
            time,
            side,
            ..self.committed
        };
        if fired {
            candidate.last_event_time = crossing_time;
            candidate.last_crossing_time = crossing_time;
        }
        self.candidate = candidate;
        self.candidate_valid = true;
        Ok(if fired { 1.0 } else { 0.0 })
    }

    fn validate_value_and_time(value: f64, time: f64) -> Result<(), String> {
        if !value.is_finite() {
            return Err(format!("cross expression must be finite, got {value}"));
        }
        if !time.is_finite() || time < 0.0 {
            return Err(format!(
                "cross evaluation time must be finite and non-negative, got {time}"
            ));
        }
        Ok(())
    }

    fn validate_tolerance(name: &str, tolerance: f64) -> Result<(), String> {
        if !tolerance.is_finite() || tolerance < 0.0 {
            return Err(format!(
                "cross {name} must be finite and non-negative, got {tolerance}"
            ));
        }
        Ok(())
    }

    fn side(value: f64, tolerance: f64) -> i8 {
        if value > tolerance {
            1
        } else if value < -tolerance {
            -1
        } else {
            0
        }
    }

    pub fn commit(&mut self) {
        if self.candidate_valid {
            self.committed = self.candidate;
        }
        self.begin_evaluation();
    }

    /// Absolute interior root estimate produced by the latest evaluation.
    pub(crate) fn candidate_refinement_time(&self) -> Option<f64> {
        (self.candidate_refinement_time > 0.0).then_some(self.candidate_refinement_time)
    }

    /// Whether the accepted history holds an event this detector fired at or
    /// after `time`.
    ///
    /// The event is dated at its crossing estimate, which never precedes the
    /// interval it was found in. So asked with that interval's start, this
    /// says whether the interval fired the detector. A crossing estimated at
    /// the start exactly also answers yes, which only ever overstates.
    pub(crate) fn fired_since(&self, time: f64) -> bool {
        self.committed.last_event_time >= time
    }

    /// Discard a candidate produced by an earlier complete device pass.
    pub(crate) fn begin_evaluation(&mut self) {
        self.candidate_valid = false;
        self.candidate_fired = false;
        self.sampling = false;
        self.candidate_refinement_time = 0.0;
    }

    /// A deferred assignment can change the expression of a later detector.
    /// The crossing and its interpolation belong to the incoming interval.
    /// The next solve observes any change left by the event bodies.
    pub(crate) fn sample_landing(&mut self) {
        self.sampling = true;
    }

    /// Validate the candidate that would be committed, without mutation.
    pub(crate) fn validate_commit(&self, accepted_time: f64) -> Result<(), String> {
        if !self.candidate_valid {
            return Ok(());
        }
        validate_generated_cross_state(self.candidate)?;
        if self.candidate.initialized && self.candidate.time != accepted_time {
            return Err(format!(
                "cross candidate time {} does not equal accepted time {accepted_time}",
                self.candidate.time
            ));
        }
        Ok(())
    }

    /// Clear crossing, event, and interpolation history for a new analysis.
    pub(crate) fn reset_analysis(&mut self) {
        *self = Self {
            live_enable: self.live_enable,
            live_direction: self.live_direction,
            step_floor: self.step_floor,
            ..Self::default()
        };
    }

    pub(crate) fn checkpoint(&self) -> CrossCheckpoint {
        CrossCheckpoint {
            value: self.committed.value,
            time: self.committed.time,
            side: self.committed.side,
            last_event_time: self.committed.last_event_time,
            last_crossing_time: self.committed.last_crossing_time,
            initialized: self.committed.initialized,
        }
    }

    pub(crate) fn validate_checkpoint_ready(&self) -> Result<(), String> {
        if self.candidate_valid {
            return Err("cross detector has an in-flight Newton candidate".into());
        }
        Ok(())
    }

    pub(crate) fn validate_checkpoint(checkpoint: &CrossCheckpoint) -> Result<(), String> {
        validate_generated_cross_state(checkpoint.state())
    }

    pub(crate) fn restore_checkpoint(&mut self, checkpoint: &CrossCheckpoint) {
        self.committed = checkpoint.state();
        self.candidate = self.committed;
        self.begin_evaluation();
    }
}
