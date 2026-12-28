use super::*;

/// What an update leaves of a transistor.
#[derive(Clone, Copy)]
pub(in crate::device::mosfet::classic) struct Iterate<T> {
    pub(in crate::device::mosfet::classic) polarity: T,
    /// The branch voltages vgs, vds and vbs between the terminals, and those
    /// the transistor was evaluated at.
    pub(in crate::device::mosfet::classic) raw: [T; 3],
    pub(in crate::device::mosfet::classic) evaluated: [T; 3],
    /// The channel's current at the latter, and its slopes gm, gds, gmb and
    /// gss there.
    pub(in crate::device::mosfet::classic) channel: T,
    pub(in crate::device::mosfet::classic) slopes: [T; 4],
    /// The current and the conductance of each body junction.
    pub(in crate::device::mosfet::classic) body_source: (T, T),
    pub(in crate::device::mosfet::classic) body_drain: (T, T),
}

/// What the convergence test reads of the iterate before.
#[derive(Clone, Copy)]
pub(in crate::device::mosfet::classic) struct IterateBefore<T> {
    pub(in crate::device::mosfet::classic) evaluated: [T; 3],
    pub(in crate::device::mosfet::classic) channel: T,
    /// The channel's slopes: gm, the output conductance and gmb.
    pub(in crate::device::mosfet::classic) slopes: [T; 3],
    pub(in crate::device::mosfet::classic) body_source: (T, T),
    pub(in crate::device::mosfet::classic) body_drain: (T, T),
}

impl<T: Lanes> IterateBefore<T> {
    /// The channel's current that the linearization predicts at the voltages
    /// vgs, vds and vbs, of a transistor of polarity `p`.
    #[inline(always)]
    fn channel_at(&self, p: T, [vgs, vds, vbs]: [T; 3]) -> T {
        let [old_vgs, old_vds, old_vbs] = self.evaluated;
        let [gm, gout, gmb] = self.slopes;
        let [dvg, dvb] = Choice::select(
            (p * old_vds).below(T::all(0.0)),
            [
                (vgs - vds) - (old_vgs - old_vds),
                (vbs - vds) - (old_vbs - old_vds),
            ],
            [vgs - old_vgs, vbs - old_vbs],
        );
        self.channel + gm * dvg + gout * (vds - old_vds) + gmb * dvb
    }
}

/// What two values of a current or a voltage may differ by.
#[inline(always)]
fn tolerance<T: Lanes>(a: T, b: T, relative: T, absolute: T) -> T {
    relative * a.abs().max(b.abs()) + absolute
}

impl<T: Lanes> Iterate<T> {
    /// Whether the transistor was evaluated away from its voltages.
    #[inline(always)]
    pub(in crate::device::mosfet::classic) fn is_limited(&self) -> T::Mask {
        let ([vgs, vds, vbs], [eval_vgs, eval_vds, eval_vbs]) = (self.raw, self.evaluated);
        let moved = ((vgs - eval_vgs).abs())
            .max((vds - eval_vds).abs())
            .max((vbs - eval_vbs).abs());
        // The limiter takes the branch voltages apart and adds them up again
        // even where it leaves them alone, in at most four operations each on
        // sums of two of them.
        let rounding = T::all(2.0 * Value::EPSILON) * (vgs.abs() + vds.abs() + vbs.abs());
        // An infinite or undefined voltage is no iterate to have followed.
        !(moved.at_most(rounding) & rounding.is_finite())
    }

    /// The currents and slopes at the terminals' voltages.
    #[inline(always)]
    pub(in crate::device::mosfet::classic) fn currents(&self) -> ClassicMosCurrents<T> {
        let p = self.polarity;
        let zero = T::all(0.0);
        let ([vgs, vds, vbs], [eval_vgs, eval_vds, eval_vbs]) = (self.raw, self.evaluated);
        let (dvgs, dvds, dvbs) = (vgs - eval_vgs, vds - eval_vds, vbs - eval_vbs);
        let [gm, gds, gmb, gss] = self.slopes;
        let ((ibs, gbs), (ibd, gbd)) = (self.body_source, self.body_drain);
        let there = dvgs.equals(zero) & dvds.equals(zero) & dvbs.equals(zero);
        let [channel, body_source, body_drain] = choose!(T: there, [self.channel, ibs, ibd], {
            let along = choose!(
                T: (p * eval_vds).below(zero),
                gm * (dvgs - dvds) + gss * dvds + gmb * (dvbs - dvds),
                gm * dvgs + gds * dvds + gmb * dvbs,
            );
            [
                self.channel + along,
                ibs + gbs * (p * vbs - p * eval_vbs),
                ibd + gbd * (p * (vbs - vds) - p * (eval_vbs - eval_vds)),
            ]
        });
        ClassicMosCurrents {
            channel,
            body_source,
            body_drain,
            gm,
            gds,
            gmb,
            gss,
            gbs,
            gbd,
            terminal: (vgs, vds, vbs),
            evaluated: (eval_vgs, eval_vds, eval_vbs),
            limited: self.is_limited(),
        }
    }

    /// Whether the transistor was evaluated within the tolerance of its
    /// voltages, with finite slopes.
    ///
    /// A load whose limiting moved the bias evaluated the device away from
    /// the iterate, so it cannot end the solve, as in Xyce, where a limited
    /// load clears the device's origFlag. The checks of the currents miss
    /// that gap when the current does not depend on the limited voltage:
    /// with KP=0 the solve ended on fetlim's walk down from the MODEINITJCT
    /// seed, and the transient started from the charges of that bias.
    #[inline(always)]
    pub(in crate::device::mosfet::classic) fn is_at_iterate(
        &self,
        criteria: NonlinearConvergenceCriteria,
    ) -> T::Mask {
        let reltol = T::all(criteria.relative_tolerance());
        let voltage_tol = T::all(criteria.voltage_tolerance());
        let ([vgs, vds, vbs], [eval_vgs, eval_vds, eval_vbs]) = (self.raw, self.evaluated);
        let [_, _, _, gss] = self.slopes;
        self.body_source.1.is_finite()
            & self.body_drain.1.is_finite()
            & gss.is_finite()
            & (vgs - eval_vgs)
                .abs()
                .below(tolerance(vgs, eval_vgs, reltol, voltage_tol))
            & (vds - eval_vds)
                .abs()
                .below(tolerance(vds, eval_vds, reltol, voltage_tol))
            & (vbs - eval_vbs)
                .abs()
                .below(tolerance(vbs, eval_vbs, reltol, voltage_tol))
    }

    /// Whether the currents are what the linearization of the iterate
    /// `before` predicts here, and then whether, with `steps`, the step from
    /// there is itself within the tolerance, as ngspice asks.
    #[inline(always)]
    pub(in crate::device::mosfet::classic) fn is_as_predicted(
        &self,
        before: &IterateBefore<T>,
        criteria: NonlinearConvergenceCriteria,
        steps: bool,
    ) -> [T::Mask; 2] {
        let p = self.polarity;
        let reltol = T::all(criteria.relative_tolerance());
        let current_tol = T::all(criteria.current_tolerance());
        let [_, vds, vbs] = self.evaluated;
        let [_, old_vds, old_vbs] = before.evaluated;
        let predicted = before.channel_at(p, self.evaluated);
        let channel_holds = (predicted - self.channel).abs().below(tolerance(
            self.channel,
            predicted,
            reltol,
            current_tol,
        ));

        let ((ibs, gbs), (ibd, gbd)) = (before.body_source, before.body_drain);
        let body_source_delta = p * vbs - p * old_vbs;
        let body_drain_delta = p * (vbs - vds) - p * (old_vbs - old_vds);
        let bulk = self.body_source.0 + self.body_drain.0;
        let bulk_before = ibs + ibd;
        let bulk_predicted = bulk_before + gbs * body_source_delta + gbd * body_drain_delta;
        let holds = channel_holds
            & (bulk_predicted - bulk).abs().below(tolerance(
                bulk,
                bulk_predicted,
                reltol,
                current_tol,
            ));
        if !steps {
            return [holds; 2];
        }

        // The step the last load predicts, against that load's currents
        // (mos2conv.c:56-95): cdhat against cd = mode * cdrain - cbd, and
        // cbhat against cbs + cbd.
        let drain_before = p * before.channel - ibd;
        let drain_step = p * (predicted - before.channel) - gbd * body_drain_delta;
        let stands = drain_step.abs().below(tolerance(
            drain_before,
            drain_before + drain_step,
            reltol,
            current_tol,
        )) & (bulk_predicted - bulk_before).abs().at_most(tolerance(
            bulk_before,
            bulk_predicted,
            reltol,
            current_tol,
        ));
        [holds, holds & stands]
    }
}

impl Mosfet {
    /// Whether the transistor carries what its last linearization said it
    /// would, at the iterate itself: all of [`NonlinearDevice::is_converged`]
    /// but that its voltages and currents have come to rest.
    #[doc(hidden)]
    pub fn follows_linearization(&self, criteria: NonlinearConvergenceCriteria) -> bool {
        let iterate = self.iterate();
        let [holds, _] = iterate.is_as_predicted(&self.iterate_before(), criteria, false);
        holds && iterate.is_at_iterate(criteria)
    }

    /// [`NonlinearDevice::update`] with what a transient knows of the
    /// transistor beforehand. Returns the onset and saturation voltages at the
    /// evaluated bias where the update found them, for
    /// [`Self::transient_capacitance_halves_with_constants`].
    #[inline]
    #[doc(hidden)]
    pub fn update_with_classic_transient_constants(
        &mut self,
        voltages: &[Value],
        constants: &ClassicMosTransientConstants,
    ) -> Option<(Value, Value)> {
        self.update_impl(voltages, Some(constants))
    }

    /// Update to the iterate of the last update again where that would leave
    /// the linearization as it is: at the same voltages, unlimited, and under
    /// the same device law. Returns whether the iterate before that is now the
    /// same too, or None, with nothing changed, where an update has to be
    /// made.
    #[inline]
    #[doc(hidden)]
    pub fn repeat_update(&mut self, voltages: &[Value]) -> Option<bool> {
        let (vgs, vds, vbs) = self.branch_voltages(voltages);
        if same_bias([vgs, vds, vbs], [self.vgs, self.vds, self.vbs]) {
            self.repeat_iterate()
        } else {
            None
        }
    }

    /// [`Self::repeat_update`] of a transistor whose voltages have not moved.
    fn repeat_iterate(&mut self) -> Option<bool> {
        if !self.linearization_cache_valid || !self.has_branch_history {
            return None;
        }
        let last = [self.vgs, self.vds, self.vbs];
        // The limiter folds the voltages about the source or the drain, as
        // the iterate before had them, which decides how they round.
        let p = self.polarity();
        let folds_alike = (p * self.eval_vds_prev >= 0.0) == (p * self.eval_vds >= 0.0);
        if !folds_alike
            || self.is_limited()
            || self.pending_startup_bias().is_some()
            || self.holds_through_initial_fix()
            || !self.carries_finite()
        {
            return None;
        }
        let evaluated = [self.eval_vgs, self.eval_vds, self.eval_vbs];
        let same_iterate = std::mem::take(&mut self.update_open) && !same_bias(evaluated, last);
        if !same_iterate {
            self.advance_iterate_history(None);
        }
        self.junction_limited = false;
        self.update_open = !same_iterate;
        Some(!same_iterate)
    }

    /// Whether the last update evaluated the transistor away from its
    /// voltages.
    #[inline]
    pub(in crate::device::mosfet::classic) fn is_limited(&self) -> bool {
        self.iterate().is_limited()
    }

    /// What the last update left.
    #[inline(always)]
    pub(in crate::device::mosfet::classic) fn iterate(&self) -> Iterate<Value> {
        Iterate {
            polarity: self.polarity(),
            raw: [self.vgs, self.vds, self.vbs],
            evaluated: [self.eval_vgs, self.eval_vds, self.eval_vbs],
            channel: self.id,
            slopes: [self.gm, self.gds, self.gmb, self.gss],
            body_source: (self.ibs, self.gbs),
            body_drain: (self.ibd, self.gbd),
        }
    }

    /// What the update before it left.
    #[inline(always)]
    fn iterate_before(&self) -> IterateBefore<Value> {
        IterateBefore {
            evaluated: [self.eval_vgs_prev, self.eval_vds_prev, self.eval_vbs_prev],
            channel: self.id_prev,
            slopes: [self.gm_prev, self.gout_prev, self.gmb_prev],
            body_source: (self.ibs_prev, self.gbs_prev),
            body_drain: (self.ibd_prev, self.gbd_prev),
        }
    }

    /// Whether every current and slope of the last update is finite.
    #[inline]
    fn carries_finite(&self) -> bool {
        [
            self.id, self.gm, self.gds, self.gmb, self.gss, self.ibs, self.gbs, self.ibd, self.gbd,
        ]
        .iter()
        .all(|value| value.is_finite())
    }

    #[inline]
    fn update_impl(
        &mut self,
        voltages: &[Value],
        constants: Option<&ClassicMosTransientConstants>,
    ) -> Option<(Value, Value)> {
        let (vgs, vds, vbs) = self.branch_voltages(voltages);
        // One Newton iterate reaches `update` twice, after its solve and again
        // before its stamp. mos1load.c limits each load once against
        // CKTstate0, so the second pass of a limited iterate keeps the
        // history the first pass started from and limits against it again
        // (re-evaluating, as the junction GMIN may have moved in between)
        // instead of compounding DEVfetlim/DEVlimvds/DEVpnjlim on its own
        // output. A third update at the same raw voltages is the next
        // iteration, which a solve that repeats them still has to advance.
        let same_iterate =
            std::mem::take(&mut self.update_open) && self.repeats_limited_iterate(vgs, vds, vbs);
        if !same_iterate {
            self.advance_iterate_history(constants);
        }
        let onset = self.update_from_history(vgs, vds, vbs, constants);
        self.update_open = !same_iterate;
        onset
    }

    /// The iterate the last `update` limited is being updated again: the
    /// same raw branch voltages, which limiting moved.
    #[inline]
    fn repeats_limited_iterate(&self, vgs: Value, vds: Value, vbs: Value) -> bool {
        let last_raw = [self.vgs, self.vds, self.vbs];
        let last_eval = [self.eval_vgs, self.eval_vds, self.eval_vbs];
        self.has_branch_history
            && self.pending_startup_bias().is_none()
            && same_bias([vgs, vds, vbs], last_raw)
            && !same_bias(last_eval, last_raw)
    }

    /// An `OFF` instance an operating-point solve primed keeps its zero bias
    /// through MODEINITFIX, which ngspice leaves only once the circuit solved
    /// without it converges (niiter.c:344-349). That is the whole lever OFF
    /// has on which state of a latch the solve picks. In the Xyce dialect the
    /// hold lasts the solve, and Xyce's initFixFlag decides each load whether
    /// it applies (see `begin_operating_point_load`).
    #[inline]
    pub(in crate::device::mosfet::classic) fn holds_through_initial_fix(&self) -> bool {
        self.initial_off
            && self.operating_point_startup().is_some()
            && self.initial_off_seed_pending
    }

    /// Retire the startup state. A held `OFF` instance is released by the
    /// load after a convergence check found its terminals settled (see
    /// `is_converged`), and counts its loads in between. Any other startup
    /// state serves one load, as MODEINITJCT does: the engine updates one
    /// iterate more than once, so it retires when the bias moves, or after
    /// three loads at one bias (ideal sources pin every terminal). A
    /// transient load releases an operating-point startup outright.
    fn advance_startup_state(&mut self, vgs: Value, vds: Value, vbs: Value, transient: bool) {
        if self.holds_through_initial_fix() && !transient {
            if self.xyce_initial_fix {
                return;
            }
            self.initial_off_seed_evaluations = self.initial_off_seed_evaluations.wrapping_add(1);
            if self
                .operating_point_startup()
                .is_some_and(|startup| startup.hold().release_requested)
            {
                self.retire_startup_state();
            }
            return;
        }
        let moved = self.has_branch_history
            && [vgs, vds, vbs]
                .iter()
                .zip([self.vgs, self.vds, self.vbs])
                .any(|(a, b)| a.to_bits() != b.to_bits());
        if moved
            || (transient && self.operating_point_startup().is_some())
            || self.initial_off_seed_evaluations >= 2
        {
            self.retire_startup_state();
        } else {
            self.initial_off_seed_evaluations += 1;
        }
    }

    pub(in crate::device::mosfet) fn retire_startup_state(&mut self) {
        // A held `OFF` instance counted every load of its hold; the count
        // means nothing once the state is spent, and a checkpoint accepts at
        // most the two a seed serves.
        self.initial_off_seed_evaluations = 0;
        self.initial_off_seed_pending = false;
        self.set_operating_point_startup(None);
    }

    /// The convergence check of a held `OFF` instance. The circuit cannot
    /// converge on the held bias; once the terminals settle between two checks
    /// with a load in between, the next load releases the instance.
    fn initial_fix_check(&self, criteria: NonlinearConvergenceCriteria) -> bool {
        let Some(startup) = self.operating_point_startup() else {
            return false;
        };
        let bias = [self.vgs, self.vds, self.vbs];
        let loads = self.initial_off_seed_evaluations;
        let mut hold = startup.hold();
        if let Some((last, last_loads)) = hold.last_check.replace((bias, loads))
            && last_loads != loads
            && bias.iter().zip(last).all(|(a, b)| {
                (a - b).abs()
                    < criteria.relative_tolerance() * a.abs().max(b.abs())
                        + criteria.voltage_tolerance()
            })
        {
            hold.release_requested = true;
        }
        startup.set_hold(hold);
        false
    }

    /// Make the present state the previous iterate.
    #[inline]
    pub(in crate::device::mosfet::classic) fn advance_iterate_history(
        &mut self,
        constants: Option<&ClassicMosTransientConstants>,
    ) {
        self.vgs_prev = self.vgs;
        self.vds_prev = self.vds;
        self.vbs_prev = self.vbs;
        self.eval_vgs_prev = self.eval_vgs;
        self.eval_vds_prev = self.eval_vds;
        self.eval_vbs_prev = self.eval_vbs;
        self.id_prev = self.id;
        self.gm_prev = self.gm;
        self.gout_prev = if self.polarity() * self.eval_vds_prev < 0.0 {
            self.gss
        } else {
            self.gds
        };
        self.gmb_prev = self.gmb;
        if self.has_branch_history {
            self.ibs_prev = self.ibs;
            self.gbs_prev = self.gbs;
            self.ibd_prev = self.ibd;
            self.gbd_prev = self.gbd;
        } else {
            if let Some(constants) = constants {
                (self.ibs_prev, self.gbs_prev) = self
                    .body_source_junction_current_and_conductance_with_constants(
                        self.eval_vbs_prev,
                        constants,
                    );
                (self.ibd_prev, self.gbd_prev) = self
                    .body_drain_junction_current_and_conductance_with_constants(
                        self.eval_vds_prev,
                        self.eval_vbs_prev,
                        constants,
                    );
            } else {
                (self.ibs_prev, self.gbs_prev) =
                    self.body_source_junction_current_and_conductance(self.eval_vbs_prev);
                (self.ibd_prev, self.gbd_prev) = self.body_drain_junction_current_and_conductance(
                    self.eval_vds_prev,
                    self.eval_vbs_prev,
                );
            }
        }
    }

    #[inline]
    fn update_from_history(
        &mut self,
        vgs: Value,
        vds: Value,
        vbs: Value,
        constants: Option<&ClassicMosTransientConstants>,
    ) -> Option<(Value, Value)> {
        if self.pending_startup_bias().is_some() || self.holds_through_initial_fix() {
            self.advance_startup_state(vgs, vds, vbs, constants.is_some());
        }
        let (eval_vgs, eval_vds, eval_vbs, junction_limited) =
            self.limited_branch_voltages_checked(vgs, vds, vbs, constants);
        self.junction_limited = junction_limited;
        if constants.is_some()
            && self.linearization_cache_valid
            && self.has_branch_history
            && vgs.to_bits() == self.vgs.to_bits()
            && vds.to_bits() == self.vds.to_bits()
            && vbs.to_bits() == self.vbs.to_bits()
            && eval_vgs.to_bits() == self.eval_vgs.to_bits()
            && eval_vds.to_bits() == self.eval_vds.to_bits()
            && eval_vbs.to_bits() == self.eval_vbs.to_bits()
        {
            return None;
        }
        self.vgs = vgs;
        self.vds = vds;
        self.vbs = vbs;
        self.eval_vgs = eval_vgs;
        self.eval_vds = eval_vds;
        self.eval_vbs = eval_vbs;

        let mut onset = None;
        let (id, region, gm, gds, gmb, gss, id_eq) =
            if self.level == 2 && self.legacy_bsim_model.is_none() {
                let found;
                let level2 = match constants.and_then(|constants| constants.level2.as_ref()) {
                    Some(level2) => level2,
                    None => {
                        found = self.level2_constants();
                        &found
                    }
                };
                let (operating_point, evaluation) = self
                    .level2_operating_point_with_evaluation(eval_vgs, eval_vds, eval_vbs, level2);
                onset = Some((evaluation.von, evaluation.vdsat));
                self.remember_level2_bias_state(eval_vgs, eval_vds, eval_vbs, &evaluation);
                self.with_equivalent_current(eval_vgs, eval_vds, eval_vbs, operating_point)
            } else if let Some(constants) = constants {
                let operating_point;
                (operating_point, onset) = self.linearized_transient_operating_point(
                    self.eval_vgs,
                    self.eval_vds,
                    self.eval_vbs,
                    constants,
                );
                operating_point
            } else {
                self.linearized_operating_point(self.eval_vgs, self.eval_vds, self.eval_vbs)
            };
        self.id = id;
        self.region = region;
        self.gm = gm;
        self.gds = gds;
        self.gmb = gmb;
        self.gss = gss;
        self.id_eq = id_eq;
        if let Some(constants) = constants {
            (self.ibs, self.gbs) = self
                .body_source_junction_current_and_conductance_with_constants(
                    self.eval_vbs,
                    constants,
                );
            (self.ibd, self.gbd) = self.body_drain_junction_current_and_conductance_with_constants(
                self.eval_vds,
                self.eval_vbs,
                constants,
            );
        } else {
            (self.ibs, self.gbs) = self.body_source_junction_current_and_conductance(self.eval_vbs);
            (self.ibd, self.gbd) =
                self.body_drain_junction_current_and_conductance(self.eval_vds, self.eval_vbs);
        }
        self.has_branch_history = true;
        self.linearization_cache_valid = true;
        onset
    }
}

impl NonlinearDevice for Mosfet {
    fn reopen_operating_point(&mut self) {
        // mos1load.c's MODEINITJCT load at the start of each aid (cktop.c):
        // the first iterate passes unlimited from the startup bias, and an
        // `OFF` instance opens at zero bias again and holds through
        // MODEINITFIX. The thermal voltage and junction GMIN are the
        // analysis's, not the iterate's.
        self.restore_nonlinear_state(MosfetNonlinearState {
            junction_gmin: self.junction_gmin,
            vt: self.vt,
            vgs: 0.0,
            vds: 0.0,
            vbs: 0.0,
            eval_vgs: 0.0,
            eval_vds: 0.0,
            eval_vbs: 0.0,
            id: 0.0,
            gm: 0.0,
            gds: 0.0,
            gmb: 0.0,
            gss: 0.0,
            id_eq: 0.0,
            ibs: 0.0,
            gbs: 0.0,
            ibd: 0.0,
            gbd: 0.0,
            region: MosRegion::Cutoff,
            vgs_prev: 0.0,
            vds_prev: 0.0,
            vbs_prev: 0.0,
            eval_vgs_prev: 0.0,
            eval_vds_prev: 0.0,
            eval_vbs_prev: 0.0,
            id_prev: 0.0,
            gm_prev: 0.0,
            gout_prev: 0.0,
            gmb_prev: 0.0,
            ibs_prev: 0.0,
            gbs_prev: 0.0,
            ibd_prev: 0.0,
            gbd_prev: 0.0,
            has_branch_history: false,
            linearization_cache_valid: false,
            initial_off_seed_pending: true,
            initial_off_seed_evaluations: 0,
            operating_point_startup: Some(InitialFixHold::default()),
            update_open: false,
            junction_limited: false,
        });
    }

    fn update(&mut self, voltages: &[Value]) {
        self.update_impl(voltages, None);
    }

    fn stamp_nonlinear(
        &self,
        voltages: &[Value],
        matrix: &mut impl MatrixStamper,
        _rhs: &mut [Value],
    ) {
        let (vgs, vds, vbs) = self.branch_voltages(voltages);
        let (eval_vgs, eval_vds, eval_vbs) = self.limited_branch_voltages_for_eval(vgs, vds, vbs);
        let (gm, gds, gmb, gss, id_eq) =
            if self.cached_linearization_matches_eval(eval_vgs, eval_vds, eval_vbs) {
                (self.gm, self.gds, self.gmb, self.gss, self.id_eq)
            } else {
                let (_, _, gm, gds, gmb, gss, id_eq) =
                    self.linearized_operating_point(eval_vgs, eval_vds, eval_vbs);
                (gm, gds, gmb, gss, id_eq)
            };

        let (gm, gds, gmb, gss, id_eq) = Self::channel_stamp_terms(
            [
                self.node_drain,
                self.node_gate,
                self.node_source,
                self.node_bulk,
            ],
            gm,
            gds,
            gmb,
            gss,
            id_eq,
        );

        // Stamp the linearized model (Gate draws no DC current)
        // Drain node equation
        matrix.stamp(self.node_drain, self.node_drain, gds);
        matrix.stamp(self.node_drain, self.node_gate, gm);
        matrix.stamp(self.node_drain, self.node_source, -gss);
        matrix.stamp(self.node_drain, self.node_bulk, gmb);

        // Source node equation (current exits source)
        matrix.stamp(self.node_source, self.node_drain, -gds);
        matrix.stamp(self.node_source, self.node_gate, -gm);
        matrix.stamp(self.node_source, self.node_source, gss);
        matrix.stamp(self.node_source, self.node_bulk, -gmb);
        let (column, correction) = self.channel_balance(eval_vds, [gm, gds, gmb, gss]);
        if correction != 0. {
            matrix.stamp(self.node_drain, column, correction);
            matrix.stamp(self.node_source, column, -correction);
        }

        // Stamp equivalent current source
        matrix.stamp_rhs(self.node_drain, -id_eq);
        matrix.stamp_rhs(self.node_source, id_eq);

        let cache_matches = self.cached_linearization_matches_eval(eval_vgs, eval_vds, eval_vbs);
        let (bs_anode, bs_cathode, gbs, ieq_bs) =
            self.body_source_junction_linearization_cached(eval_vbs, cache_matches);
        Self::stamp_diode_linearization(matrix, bs_anode, bs_cathode, gbs, ieq_bs);

        let (bd_anode, bd_cathode, gbd, ieq_bd) =
            self.body_drain_junction_linearization_cached(eval_vds, eval_vbs, cache_matches);
        Self::stamp_diode_linearization(matrix, bd_anode, bd_cathode, gbd, ieq_bd);
    }

    fn is_converged(&self, criteria: NonlinearConvergenceCriteria) -> bool {
        if self.holds_through_initial_fix() && !self.xyce_initial_fix {
            return self.initial_fix_check(criteria);
        }
        // Every current, voltage and junction field the tests below read is
        // part of a strict `< tolerance`, which an undefined or infinite one
        // fails, except the slopes [`Iterate::is_at_iterate`] asks for and the
        // previous branch voltages: only the Xyce dialect's step test reads
        // those.
        if ![self.vgs_prev, self.vds_prev, self.vbs_prev]
            .iter()
            .all(|value| value.is_finite())
        {
            return false;
        }
        let iterate = self.iterate();
        if !iterate.is_at_iterate(criteria) {
            return false;
        }
        // Past the limited-bias rule, Xyce's MOSFET `isConverged` is
        // `!limitedFlag`: its transient Newton has no device current test,
        // only the solver's norms.
        if self.native_xyce_transient_convergence {
            return !self.junction_limited;
        }

        // ngspice's MOS1/2/3/6/9 convTest tests the drain and bulk currents
        // only (mos2conv.c:42-95); a branch-voltage step bound on top of the
        // node test never closes on a 5 mV branch whose nodes jitter by tens
        // of microvolts at 5 V. The Xyce dialect keeps its step test.
        if !self.ngspice_dialect {
            let reltol = criteria.relative_tolerance();
            let voltage_tol = criteria.voltage_tolerance();
            let vgs_diff = (self.vgs - self.vgs_prev).abs();
            let vds_diff = (self.vds - self.vds_prev).abs();
            let vbs_diff = (self.vbs - self.vbs_prev).abs();

            let vgs_tol = reltol * self.vgs.abs().max(self.vgs_prev.abs()) + voltage_tol;
            let vds_tol = reltol * self.vds.abs().max(self.vds_prev.abs()) + voltage_tol;
            let vbs_tol = reltol * self.vbs.abs().max(self.vbs_prev.abs()) + voltage_tol;

            if !(vgs_diff < vgs_tol && vds_diff < vds_tol && vbs_diff < vbs_tol) {
                return false;
            }
        }

        let [_, stands] =
            iterate.is_as_predicted(&self.iterate_before(), criteria, self.ngspice_dialect);
        stands
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_tuple_bits_eq(
        actual: (Value, Value, Value),
        expected: (Value, Value, Value),
        context: &str,
    ) {
        assert_eq!(
            [actual.0.to_bits(), actual.1.to_bits(), actual.2.to_bits()],
            [
                expected.0.to_bits(),
                expected.1.to_bits(),
                expected.2.to_bits(),
            ],
            "{context}"
        );
    }

    #[test]
    fn native_xyce_transient_convergence_skips_only_the_current_prediction_test() {
        // Xyce's MOSFET levels 1-3 report `isConverged = !limitedFlag`
        // (N_DEV_MOSFET1.h:771-774): an unlimited load converges even where
        // the SPICE current-prediction test would still refuse the iterate.
        let first = [1.2, 1.8, 0.2, -0.1];
        let moved = [1.25, 1.8, 0.2, -0.1];
        let converged = |native: bool, level: i32| {
            let mut mos = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4);
            mos.level = level;
            mos.set_native_xyce_transient_convergence(native);
            mos.update(&first);
            mos.update(&moved);
            assert!(!mos.junction_limited);
            mos.is_converged(NonlinearConvergenceCriteria::default())
        };
        assert!(!converged(false, 1), "the strict test sees the 50 mV move");
        assert!(converged(true, 1));
        // Xyce's level 6 also waits for a second Newton iterate, so it keeps
        // the strict test (N_DEV_MOSFET6.C:2645-2648).
        assert!(!converged(true, 6));
    }

    #[test]
    fn inverse_channel_output_steps_satisfy_the_current_convergence_contract() {
        for (mut mos, polarity) in [
            (Mosfet::new_nmos("n".into(), 1, 2, 3, 4), 1.0),
            (Mosfet::new_pmos("p".into(), 1, 2, 3, 4), -1.0),
        ] {
            mos.vto = -polarity;
            mos.kp = 1.0;
            mos.lambda = 1.0;
            mos.gamma = 0.0;
            mos.w = 1.0;
            mos.l = 1.0;
            mos.update(&[0.0, 0.0, 2.0 * polarity, 0.0]);
            mos.update(&[0.0, 0.0, 2.0001 * polarity, 0.0]);
            // Output current is exactly affine at fixed intrinsic overdrive,
            // so the predictor must match the physical current to
            // floating-point precision.
            let evaluated = [mos.eval_vgs, mos.eval_vds, mos.eval_vbs];
            let predicted = mos.iterate_before().channel_at(polarity, evaluated);
            assert!(
                (predicted - mos.id).abs() <= 1e-14 * mos.id.abs() + 1e-14,
                "predicted={predicted:e} id={:e}",
                mos.id
            );
        }
    }

    #[test]
    fn classic_mos_convergence_tests_the_current_step_of_its_last_load() {
        let criteria = NonlinearConvergenceCriteria::default();
        // Cut off, with drain, gate and bulk on a 5 V rail and the source
        // 5.5 mV below it: the branch voltages move together by 30 uV, five
        // times reltol * |v| + vntol, while the predicted current step stays
        // far below abstol.
        let rail_jitter = |ngspice: bool| {
            let mut mos = Mosfet::new_nmos("n".into(), 1, 2, 3, 4);
            mos.set_ngspice_dialect(ngspice);
            mos.vto = 1.0;
            mos.kp = 2.0e-5;
            mos.update(&[5.0, 5.0, 5.0 - 5.5e-3, 5.0]);
            mos.update(&[5.0, 5.0, 5.0 - 5.53e-3, 5.0]);
            mos.is_converged(criteria)
        };
        assert!(rail_jitter(true));
        // The Xyce dialect keeps its branch-voltage step test.
        assert!(!rail_jitter(false));

        // Saturated at id = 40 uA: a 2 mV gate step is inside the branch
        // tolerance and linearizes exactly to second order, but moves the
        // current by 80 nA, twice reltol * |id|.
        let mut mos = Mosfet::new_nmos("n".into(), 1, 2, 3, 4);
        mos.vto = 1.0;
        mos.kp = 2.0e-5;
        mos.update(&[5.0, 3.0, 0.0, 0.0]);
        mos.update(&[5.0, 3.002, 0.0, 0.0]);
        assert!(!mos.is_converged(criteria));
    }

    #[test]
    fn the_xyce_dialect_limits_a_classic_body_junction_with_the_original_spice_pnjlim() {
        // Drain, gate and source grounded: only the bulk moves, so only the
        // source-body junction limiter acts on the step. The gate limiters
        // agree between the dialects: Xyce's fetlim and DEVfetlim differ only
        // in vtstlo (|vold - vto| + 3 V against + 1 V), and a step longer
        // than vtstlo already lies outside the window that tests it.
        let vt = VT_REFERENCE;
        let limited_vbs = |ngspice: bool, vold: Value, vnew: Value| {
            let mut mos = Mosfet::new_nmos("m".into(), 1, 2, 3, 4).with_level(3);
            mos.set_ngspice_dialect(ngspice);
            mos.update(&[0.0, 0.0, 0.0, vold]);
            mos.update(&[0.0, 0.0, 0.0, vnew]);
            mos.eval_vbs
        };
        let assert_close = |actual: Value, expected: Value, what: &str| {
            assert!(
                (actual - expected).abs() <= 1e-14,
                "{what}: {actual} V, expected {expected} V"
            );
        };

        // Forward from 0.5 V to 1.5 V, past vcrit: Xyce's pnjlim
        // (N_DEV_DeviceSupport.C:188) steps to vold + vt ln(1 + dv/vt),
        // ngspice's DEVpnjlim to vold + vt (2 + ln(dv/vt - 2)).
        assert_close(
            limited_vbs(false, 0.5, 1.5),
            0.5 + vt * (1.0 + 1.0 / vt).ln(),
            "Xyce forward step",
        );
        assert_close(
            limited_vbs(true, 0.5, 1.5),
            0.5 + vt * (2.0 + (1.0 / vt - 2.0).ln()),
            "ngspice forward step",
        );

        // Reverse from 0 V to -5 V: Xyce's pnjlim leaves a reverse step
        // alone; ngspice's clamps it at 2 vold - 1.
        assert_eq!(limited_vbs(false, 0.0, -5.0), -5.0, "Xyce reverse step");
        assert_eq!(limited_vbs(true, 0.0, -5.0), -1.0, "ngspice reverse step");
    }

    #[test]
    fn inverse_channel_cache_preserves_the_intrinsic_output_slope() {
        for level in [1, 2, 3, 6] {
            for (mut mos, polarity) in [
                (
                    Mosfet::new_nmos("n".into(), 1, 2, 3, 4).with_level(level),
                    1.0,
                ),
                (
                    Mosfet::new_pmos("p".into(), 1, 2, 3, 4).with_level(level),
                    -1.0,
                ),
            ] {
                mos.vto = -polarity;
                mos.kp = 1e20;
                mos.kc = 1e20;
                mos.lambda = 1e-20;
                mos.lambda0 = 1e-20;
                mos.gamma = 0.0;
                mos.w = 1.0;
                mos.l = 1.0;
                let (_, _, _, forward_gds, _, _, _) =
                    mos.linearized_operating_point(0.0, 2.0 * polarity, 0.0);
                let candidate = [0.0, 0.0, 2.0 * polarity, 0.0];
                mos.update(&candidate);
                assert_eq!(mos.gss, forward_gds, "level {level}, {:?}", mos.mos_type);
                let constants = mos.classic_transient_constants();
                let mut cached = mos.clone();
                cached.update_with_classic_transient_constants(&candidate, &constants);
                mos.update(&candidate);
                assert_eq!(
                    cached.nonlinear_state_snapshot(),
                    mos.nonlinear_state_snapshot()
                );
                assert!(mos.is_converged(NonlinearConvergenceCriteria::default()));
            }
        }
    }

    #[test]
    fn classic_transient_constants_match_canonical_models_and_polarities() {
        let candidates = [
            [0.0, 0.0, 0.0, 0.0],
            [0.25, 1.4, 0.0, -0.15],
            [-0.4, 0.3, 0.1, 0.35],
            [2.8, 3.1, -0.2, 0.6],
        ];

        for level in [1, 2, 3, 4, 5, 6, 9] {
            for mut canonical in [
                Mosfet::new_nmos(format!("mn{level}"), 1, 2, 3, 4).with_level(level),
                Mosfet::new_pmos(format!("mp{level}"), 1, 2, 3, 4).with_level(level),
            ] {
                canonical.multiplicity = 3.0;
                canonical.l = 1.3e-6;
                canonical.w = 7.1e-6;
                canonical.ld = 0.08e-6;
                canonical.kp = 93.0e-6;
                canonical.gamma = 0.42;
                canonical.phi = 0.67;
                canonical.lambda = 0.025;
                canonical.cox = 1.7e-3;
                canonical.cgso = 0.23e-9;
                canonical.cgdo = 0.31e-9;
                canonical.cgbo = 0.11e-9;
                canonical.is_bulk = 1.3e-14;
                canonical.js_bulk = 2.1e-5;
                canonical.source_area = 1.2e-12;
                canonical.drain_area = 1.8e-12;

                let mut prepared = canonical.clone();
                let constants = prepared.classic_transient_constants();
                assert_tuple_bits_eq(
                    constants.overlap_capacitances(),
                    canonical.overlap_capacitances(),
                    "cached overlap capacitances must match the canonical evaluator",
                );

                for candidate in candidates {
                    canonical.update(&candidate);
                    let onset =
                        prepared.update_with_classic_transient_constants(&candidate, &constants);
                    assert_eq!(
                        prepared.nonlinear_state_snapshot(),
                        canonical.nonlinear_state_snapshot(),
                        "cached nonlinear state differs for level {level}, {:?}, candidate {candidate:?}",
                        canonical.mos_type
                    );

                    let (vgs, vds, vbs) = canonical.cached_eval_branch_voltages().unwrap();
                    for onset in [onset, None] {
                        assert_tuple_bits_eq(
                            prepared.transient_capacitance_halves_with_constants(
                                vgs, vds, vbs, &constants, onset,
                            ),
                            canonical.transient_capacitance_halves_at(vgs, vds, vbs),
                            "cached Meyer capacitances must match the canonical evaluator",
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn exact_physical_transient_update_matches_full_evaluation_and_tracks_gmin() {
        for level in [1, 2, 3, 6] {
            for mut cached in [
                Mosfet::new_nmos(format!("mn{level}"), 1, 2, 3, 4).with_level(level),
                Mosfet::new_pmos(format!("mp{level}"), 1, 2, 3, 4).with_level(level),
            ] {
                cached.is_bulk = 2.0e-14;
                cached.source_area = 1.0e-12;
                cached.drain_area = 1.5e-12;
                let constants = cached.classic_transient_constants();
                let candidate = [0.0, 0.0, 0.0, 0.0];

                cached.update_with_classic_transient_constants(&candidate, &constants);
                assert!(cached.linearization_cache_valid);

                let mut full = cached.clone();
                full.linearization_cache_valid = false;
                cached.update_with_classic_transient_constants(&candidate, &constants);
                full.update_with_classic_transient_constants(&candidate, &constants);
                assert_eq!(
                    cached.nonlinear_state_snapshot(),
                    full.nonlinear_state_snapshot(),
                    "exact cache reuse differs from full evaluation for level {level}, {:?}",
                    cached.mos_type
                );

                let old_gbs = cached.gbs;
                cached.set_junction_gmin(1.0e-6);
                assert!(!cached.linearization_cache_valid);
                cached.update_with_classic_transient_constants(&candidate, &constants);
                assert_ne!(cached.gbs.to_bits(), old_gbs.to_bits());
                assert!(cached.linearization_cache_valid);

                cached.set_junction_gmin(0.0);
                assert!(!cached.linearization_cache_valid);
                let mut full = cached.clone();
                full.linearization_cache_valid = false;
                cached.update_with_classic_transient_constants(&candidate, &constants);
                full.update_with_classic_transient_constants(&candidate, &constants);
                assert_eq!(
                    cached.nonlinear_state_snapshot(),
                    full.nonlinear_state_snapshot(),
                    "returning to the configured GMIN must not reuse an intermediate rescue cache"
                );
            }
        }
    }

    #[test]
    fn a_repeated_update_leaves_what_a_whole_one_does() {
        let iterates = [
            [0.0, 0.0, 0.0, 0.0],
            [0.25, 1.4, 0.0, -0.15],
            [-0.4, 0.3, 0.1, -0.35],
            [2.8, 3.1, -0.2, -0.6],
            [2.8 + 1e-9, 3.1, -0.2, -0.6],
            [0.1, 3.3, 0.7, 0.1],
            [-0.1, 3.3, 0.7, 0.1],
        ];
        let criteria = NonlinearConvergenceCriteria::default();
        for level in [1, 2, 3, 6, 9] {
            for mut whole in [
                Mosfet::new_nmos(format!("mn{level}"), 1, 2, 3, 4).with_level(level),
                Mosfet::new_pmos(format!("mp{level}"), 1, 2, 3, 4).with_level(level),
            ] {
                whole.is_bulk = 2.0e-14;
                whole.gamma = 0.4;
                let constants = whole.classic_transient_constants();
                let mut repeating = whole.clone();
                // Not updated at all once at rest, until the voltages move.
                let mut skipping = whole.clone();
                let mut rests = 0;
                for iterate in iterates {
                    // The limiter follows a bulk junction driven volts forward
                    // in steps of a tenth of a volt.
                    let mut at_rest = false;
                    for update in 0..60 {
                        whole.update_with_classic_transient_constants(&iterate, &constants);
                        if !at_rest {
                            at_rest = skipping.repeat_update(&iterate).unwrap_or_else(|| {
                                skipping
                                    .update_with_classic_transient_constants(&iterate, &constants);
                                false
                            });
                            assert_eq!(
                                skipping.nonlinear_state_snapshot(),
                                whole.nonlinear_state_snapshot()
                            );
                        }
                        if let Some(at_rest) = repeating.repeat_update(&iterate) {
                            assert!(update > 0, "level {level}: the voltages had moved");
                            assert!(!at_rest || repeating.is_converged(criteria));
                            rests += usize::from(at_rest);
                        } else {
                            repeating.update_with_classic_transient_constants(&iterate, &constants);
                        }
                        assert_eq!(
                            repeating.nonlinear_state_snapshot(),
                            whole.nonlinear_state_snapshot(),
                            "level {level}, {:?}, update {update} to {iterate:?}",
                            whole.mos_type
                        );
                        assert_eq!(
                            repeating.is_converged(criteria),
                            whole.is_converged(criteria)
                        );
                    }
                }
                assert!(rests >= iterates.len(), "level {level}: {rests} at rest");

                repeating.set_junction_gmin(1.0e-6);
                assert_eq!(repeating.repeat_update(&iterates[6]), None);
            }
        }
    }

    #[test]
    fn classic_mos_convergence_fails_closed_for_every_nonfinite_input() {
        type Corrupt = fn(&mut Mosfet, Value);
        let corruptions: [Corrupt; 26] = [
            |mos, value| mos.vgs = value,
            |mos, value| mos.vgs_prev = value,
            |mos, value| mos.vds = value,
            |mos, value| mos.vds_prev = value,
            |mos, value| mos.vbs = value,
            |mos, value| mos.vbs_prev = value,
            |mos, value| mos.eval_vgs = value,
            |mos, value| mos.eval_vgs_prev = value,
            |mos, value| mos.eval_vds = value,
            |mos, value| mos.eval_vds_prev = value,
            |mos, value| mos.eval_vbs = value,
            |mos, value| mos.eval_vbs_prev = value,
            |mos, value| mos.id = value,
            |mos, value| mos.id_prev = value,
            |mos, value| mos.gm_prev = value,
            |mos, value| mos.gout_prev = value,
            |mos, value| mos.gmb_prev = value,
            |mos, value| mos.gss = value,
            |mos, value| mos.ibs = value,
            |mos, value| mos.gbs = value,
            |mos, value| mos.ibd = value,
            |mos, value| mos.gbd = value,
            |mos, value| mos.ibs_prev = value,
            |mos, value| mos.gbs_prev = value,
            |mos, value| mos.ibd_prev = value,
            |mos, value| mos.gbd_prev = value,
        ];
        let candidate = [1.2, 1.8, 0.2, -0.1];
        let mut converged = Mosfet::new_nmos("m1".to_string(), 1, 2, 3, 4);
        converged.update(&candidate);
        converged.update(&candidate);
        assert!(converged.is_converged(NonlinearConvergenceCriteria::default()));

        for (index, corrupt) in corruptions.into_iter().enumerate() {
            for value in [Value::NAN, Value::INFINITY, Value::NEG_INFINITY] {
                let mut mos = converged.clone();
                corrupt(&mut mos, value);
                assert!(
                    !mos.is_converged(NonlinearConvergenceCriteria::default()),
                    "non-finite convergence field {index} must fail closed for {value:?}"
                );
            }
        }
    }

    struct NoStamp;

    impl MatrixStamper for NoStamp {
        fn stamp(&mut self, _row: NodeId, _col: NodeId, _value: Value) {}
        fn stamp_rhs(&mut self, _index: NodeId, _value: Value) {}
    }

    #[test]
    fn an_iterate_updated_twice_is_limited_once() {
        // Drain on node 1, gate on node 2, source and bulk grounded.
        let mut mos = Mosfet::new_nmos("m1".into(), 1, 2, 0, 0);
        mos.vto = 1.0;
        mos.update(&[0.0, 0.0]);

        // A 4 V gate step out of cutoff, which DEVfetlim holds at vto + 0.5.
        let iterate = [0.05, 4.0];
        let mut once = mos.clone();
        once.update(&iterate);
        let once = (once.eval_vgs, once.eval_vds, once.eval_vbs);
        assert!(once.0 < 2.0, "the step is limited: {once:?}");

        // The engine updates an iterate after its solve and again before it
        // stamps it; both passes and the stamp see one limiting.
        mos.update(&iterate);
        mos.update(&iterate);
        assert_tuple_bits_eq((mos.eval_vgs, mos.eval_vds, mos.eval_vbs), once, "updates");
        let (vgs, vds, vbs) = mos.branch_voltages(&iterate);
        assert_tuple_bits_eq(
            mos.limited_branch_voltages_for_eval(vgs, vds, vbs),
            once,
            "stamp",
        );

        // A solve that returns the same voltages after the load is the next
        // iteration, which limits again from where this one stopped.
        mos.stamp_nonlinear(&iterate, &mut NoStamp, &mut []);
        mos.update(&iterate);
        assert!(
            mos.eval_vgs > once.0,
            "the next iteration advances: {}",
            mos.eval_vgs
        );
    }
}
