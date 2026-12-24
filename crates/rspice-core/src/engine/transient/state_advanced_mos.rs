//! Advanced MOS and SOI transient charge-history helpers.

use super::*;
use crate::device::mosfet::b3soi::common::SoiCompanionCurrents;
use crate::device::mosfet::bsim4v8::eval::Bsim4v8Charge;

/// One BSIM4 device's charge states at an iterate and the currents that
/// integrate them, in [`Bsim4TransientHistory::states`] order: gate,
/// mid-gate, bulk, drain, the source and drain junctions, then `qcheq` and
/// `qcdump` of the non-quasi-static branch.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::engine) struct Bsim4ChargeState {
    pub charges: [Value; 8],
    pub currents: [Value; 8],
}

/// The integration step a BSIM4 companion stamp is written for: the companion
/// coefficients for the terminal charges, the separate ones for the
/// non-quasi-static branch, and the step size.
#[derive(Clone, Copy)]
pub(in crate::engine) struct Bsim4CompanionStep<'a> {
    pub coeff: &'a CompanionCoefficients,
    pub trnqs_coeff: &'a CompanionCoefficients,
    pub dt: Value,
}

impl Engine {
    #[inline]
    pub(super) fn initialize_b3soi_history(
        circuit: &crate::circuit::CircuitData,
        solution: &[Value],
    ) -> B3SoiTransientHistory {
        let n = circuit.b3soi.len();
        let mut h = B3SoiTransientHistory {
            qg_prev: Vec::with_capacity(n),
            qg_prev_prev: Vec::with_capacity(n),
            qg_prev_prev_prev: Vec::with_capacity(n),
            cqg_prev: Vec::with_capacity(n),
            qb_prev: Vec::with_capacity(n),
            qb_prev_prev: Vec::with_capacity(n),
            qb_prev_prev_prev: Vec::with_capacity(n),
            cqb_prev: Vec::with_capacity(n),
            qd_prev: Vec::with_capacity(n),
            qd_prev_prev: Vec::with_capacity(n),
            qd_prev_prev_prev: Vec::with_capacity(n),
            cqd_prev: Vec::with_capacity(n),
            qe_prev: Vec::with_capacity(n),
            qe_prev_prev: Vec::with_capacity(n),
            qe_prev_prev_prev: Vec::with_capacity(n),
            cqe_prev: Vec::with_capacity(n),
            qth_prev: Vec::with_capacity(n),
            qth_prev_prev: Vec::with_capacity(n),
            qth_prev_prev_prev: Vec::with_capacity(n),
            cqth_prev: Vec::with_capacity(n),
            accepted_dt_prev: 0.0,
            accepted_dt_prev_prev: 0.0,
        };
        let mut seed = |qg: Value, qb: Value, qd: Value, qe: Value, qth: Value| {
            h.qg_prev.push(qg);
            h.qg_prev_prev.push(qg);
            h.qg_prev_prev_prev.push(qg);
            h.cqg_prev.push(0.0);
            h.qb_prev.push(qb);
            h.qb_prev_prev.push(qb);
            h.qb_prev_prev_prev.push(qb);
            h.cqb_prev.push(0.0);
            h.qd_prev.push(qd);
            h.qd_prev_prev.push(qd);
            h.qd_prev_prev_prev.push(qd);
            h.cqd_prev.push(0.0);
            h.qe_prev.push(qe);
            h.qe_prev_prev.push(qe);
            h.qe_prev_prev_prev.push(qe);
            h.cqe_prev.push(0.0);
            h.qth_prev.push(qth);
            h.qth_prev_prev.push(qth);
            h.qth_prev_prev_prev.push(qth);
            h.cqth_prev.push(0.0);
        };
        // The history is indexed DD devices first, then FD, then PD; the
        // stamp/commit/truncation walks use the same concatenated order.
        // `DEBUG=-1` devices keep an (all-zero) slot so the indexing stays
        // aligned, but contribute no charges.
        for dev in &circuit.b3soi.devices {
            if dev.charges_suppressed() {
                seed(0.0, 0.0, 0.0, 0.0, 0.0);
                continue;
            }
            let c = dev.charge_at(solution);
            seed(c.qg, c.qb, c.qd, c.qe, c.qth);
        }
        for dev in &circuit.b3soi_fd.devices {
            if dev.charges_suppressed() {
                seed(0.0, 0.0, 0.0, 0.0, 0.0);
                continue;
            }
            let c = dev.charge_at(solution);
            seed(c.qg, c.qb, c.qd, c.qe, c.qth);
        }
        for dev in &circuit.b3soi_pd.devices {
            if dev.charges_suppressed() {
                seed(0.0, 0.0, 0.0, 0.0, 0.0);
                continue;
            }
            let c = dev.charge_at(solution);
            seed(c.qg, c.qb, c.qd, c.qe, c.qth);
        }
        h
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn b3soi_reseed_history_slot(
        history: &mut B3SoiTransientHistory,
        idx: usize,
        qg: Value,
        qb: Value,
        qd: Value,
        qe: Value,
        qth: Value,
    ) {
        history.qg_prev[idx] = qg;
        history.qg_prev_prev[idx] = qg;
        history.qg_prev_prev_prev[idx] = qg;
        history.cqg_prev[idx] = 0.0;
        history.qb_prev[idx] = qb;
        history.qb_prev_prev[idx] = qb;
        history.qb_prev_prev_prev[idx] = qb;
        history.cqb_prev[idx] = 0.0;
        history.qd_prev[idx] = qd;
        history.qd_prev_prev[idx] = qd;
        history.qd_prev_prev_prev[idx] = qd;
        history.cqd_prev[idx] = 0.0;
        history.qe_prev[idx] = qe;
        history.qe_prev_prev[idx] = qe;
        history.qe_prev_prev_prev[idx] = qe;
        history.cqe_prev[idx] = 0.0;
        history.qth_prev[idx] = qth;
        history.qth_prev_prev[idx] = qth;
        history.qth_prev_prev_prev[idx] = qth;
        history.cqth_prev[idx] = 0.0;
    }

    #[inline]
    pub(super) fn reseed_b3soi_first_transient_history(
        circuit: &crate::circuit::CircuitData,
        solution: &[Value],
        history: &mut B3SoiTransientHistory,
    ) {
        if !circuit.has_b3soi_devices() {
            return;
        }

        let expected_len = circuit.b3soi.devices.len()
            + circuit.b3soi_fd.devices.len()
            + circuit.b3soi_pd.devices.len();
        debug_assert_eq!(history.qg_prev.len(), expected_len);

        // Xyce's B3SOI loader resets the current charge state on
        // `initTranFlag_ && newtonIter == 0`, so the first transient solve
        // leaves the operating point without a synthetic DC-to-transient
        // charge derivative. Reseed only the charge/current slots; the
        // accepted timestep history remains owned by the transient controller.
        let mut idx = 0;
        for dev in &circuit.b3soi.devices {
            let (qg, qb, qd, qe, qth) = if dev.charges_suppressed() {
                (0.0, 0.0, 0.0, 0.0, 0.0)
            } else {
                let c = dev.charge_at(solution);
                (c.qg, c.qb, c.qd, c.qe, c.qth)
            };
            Self::b3soi_reseed_history_slot(history, idx, qg, qb, qd, qe, qth);
            idx += 1;
        }
        for dev in &circuit.b3soi_fd.devices {
            let (qg, qb, qd, qe, qth) = if dev.charges_suppressed() {
                (0.0, 0.0, 0.0, 0.0, 0.0)
            } else {
                let c = dev.charge_at(solution);
                (c.qg, c.qb, c.qd, c.qe, c.qth)
            };
            Self::b3soi_reseed_history_slot(history, idx, qg, qb, qd, qe, qth);
            idx += 1;
        }
        for dev in &circuit.b3soi_pd.devices {
            let (qg, qb, qd, qe, qth) = if dev.charges_suppressed() {
                (0.0, 0.0, 0.0, 0.0, 0.0)
            } else {
                let c = dev.charge_at(solution);
                (c.qg, c.qb, c.qd, c.qe, c.qth)
            };
            Self::b3soi_reseed_history_slot(history, idx, qg, qb, qd, qe, qth);
            idx += 1;
        }
    }

    /// Integrate one SOI device's node charges with the engine
    /// coefficient and its per-charge history slot, yielding the equivalent
    /// charge currents `(cqg, cqb, cqd, cqe, cqth)`.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn b3soi_companion_currents(
        coeff: &CompanionCoefficients,
        dt: Value,
        history: &B3SoiTransientHistory,
        idx: usize,
        qg: Value,
        qb: Value,
        qd: Value,
        qe: Value,
        qth: Value,
    ) -> (Value, Value, Value, Value, Value) {
        let cq = |q: Value, q_prev: Value, q_prev_prev: Value, cq_prev: Value| {
            Self::jfet_companion_ccap(
                coeff,
                dt,
                q,
                BranchChargeHistory {
                    q_prev,
                    q_prev_prev,
                    cq_prev,
                },
            )
        };
        (
            cq(
                qg,
                history.qg_prev[idx],
                history.qg_prev_prev[idx],
                history.cqg_prev[idx],
            ),
            cq(
                qb,
                history.qb_prev[idx],
                history.qb_prev_prev[idx],
                history.cqb_prev[idx],
            ),
            cq(
                qd,
                history.qd_prev[idx],
                history.qd_prev_prev[idx],
                history.cqd_prev[idx],
            ),
            cq(
                qe,
                history.qe_prev[idx],
                history.qe_prev_prev[idx],
                history.cqe_prev[idx],
            ),
            cq(
                qth,
                history.qth_prev[idx],
                history.qth_prev_prev[idx],
                history.cqth_prev[idx],
            ),
        )
    }

    /// Commit one SOI device's accepted charges and integrated currents into
    /// its history slot.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn b3soi_commit_history_slot(
        history: &mut B3SoiTransientHistory,
        idx: usize,
        qg: Value,
        qb: Value,
        qd: Value,
        qe: Value,
        qth: Value,
        cqg: Value,
        cqb: Value,
        cqd: Value,
        cqe: Value,
        cqth: Value,
    ) {
        history.qg_prev_prev_prev[idx] = history.qg_prev_prev[idx];
        history.qg_prev_prev[idx] = history.qg_prev[idx];
        history.qg_prev[idx] = qg;
        history.cqg_prev[idx] = cqg;
        history.qb_prev_prev_prev[idx] = history.qb_prev_prev[idx];
        history.qb_prev_prev[idx] = history.qb_prev[idx];
        history.qb_prev[idx] = qb;
        history.cqb_prev[idx] = cqb;
        history.qd_prev_prev_prev[idx] = history.qd_prev_prev[idx];
        history.qd_prev_prev[idx] = history.qd_prev[idx];
        history.qd_prev[idx] = qd;
        history.cqd_prev[idx] = cqd;
        history.qe_prev_prev_prev[idx] = history.qe_prev_prev[idx];
        history.qe_prev_prev[idx] = history.qe_prev[idx];
        history.qe_prev[idx] = qe;
        history.cqe_prev[idx] = cqe;
        history.qth_prev_prev_prev[idx] = history.qth_prev_prev[idx];
        history.qth_prev_prev[idx] = history.qth_prev[idx];
        history.qth_prev[idx] = qth;
        history.cqth_prev[idx] = cqth;
    }

    /// Stamp the B3SOI transient charge companion for every SOI instance.
    ///
    /// Integrates each coupled node charge with the engine's
    /// integration coefficient `ag0` and the per-charge history, then stamps the
    /// coupled `gc**·ag0` capacitance matrix plus the `ceqq*` equivalent charge
    /// currents (B3SOI charge load). Active DD/FD/PD self-heating also stamps
    /// the thermal `qth` companion onto the temperature node.
    #[inline]
    pub(super) fn stamp_b3soi_transient_companions(
        circuit: &crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
        coeff: &CompanionCoefficients,
        dt: Value,
        history: &B3SoiTransientHistory,
    ) {
        if !circuit.has_b3soi_devices() {
            return;
        }
        // ag0 = the bare integration gain (companion geq for unit capacitance).
        let ag0 = Self::jfet_companion_geq(coeff, 1.0, dt);
        if ag0 <= 0.0 {
            return;
        }
        let mut stamper = StaticMatrixChargeStamper { matrix, rhs };
        let mut idx = 0;
        for dev in &circuit.b3soi.devices {
            if dev.charges_suppressed() {
                idx += 1;
                continue;
            }
            let charge = dev.charge_at(voltages);
            let (cqg, cqb, cqd, cqe, cqth) = Self::b3soi_companion_currents(
                coeff, dt, history, idx, charge.qg, charge.qb, charge.qd, charge.qe, charge.qth,
            );
            dev.stamp_charge_companion(
                &charge,
                ag0,
                SoiCompanionCurrents {
                    cqg,
                    cqb,
                    cqd,
                    cqe,
                    cqth,
                },
                voltages,
                &mut stamper,
            );
            idx += 1;
        }
        for dev in &circuit.b3soi_fd.devices {
            if dev.charges_suppressed() {
                idx += 1;
                continue;
            }
            let charge = dev.charge_at(voltages);
            let (cqg, cqb, cqd, cqe, cqth) = Self::b3soi_companion_currents(
                coeff, dt, history, idx, charge.qg, charge.qb, charge.qd, charge.qe, charge.qth,
            );
            dev.stamp_charge_companion(
                &charge,
                ag0,
                SoiCompanionCurrents {
                    cqg,
                    cqb,
                    cqd,
                    cqe,
                    cqth,
                },
                voltages,
                &mut stamper,
            );
            idx += 1;
        }
        for dev in &circuit.b3soi_pd.devices {
            if dev.charges_suppressed() {
                idx += 1;
                continue;
            }
            let charge = dev.charge_at(voltages);
            let (cqg, cqb, cqd, cqe, cqth) = Self::b3soi_companion_currents(
                coeff, dt, history, idx, charge.qg, charge.qb, charge.qd, charge.qe, charge.qth,
            );
            dev.stamp_charge_companion(
                &charge,
                ag0,
                SoiCompanionCurrents {
                    cqg,
                    cqb,
                    cqd,
                    cqe,
                    cqth,
                },
                voltages,
                &mut stamper,
            );
            idx += 1;
        }
    }

    /// Commit the SOI (DD/FD/PD) charge history after an accepted timestep.
    #[inline]
    pub(super) fn update_b3soi_history(
        circuit: &mut crate::circuit::CircuitData,
        voltages: &[Value],
        coeff: &CompanionCoefficients,
        dt: Value,
        history: &mut B3SoiTransientHistory,
    ) {
        if !circuit.has_b3soi_devices() {
            return;
        }
        let mut idx = 0;
        for dev in &mut circuit.b3soi.devices {
            dev.commit_accepted_transient_state();
            if dev.charges_suppressed() {
                idx += 1;
                continue;
            }
            let charge = dev.charge_at(voltages);
            let (cqg, cqb, cqd, cqe, cqth) = Self::b3soi_companion_currents(
                coeff, dt, history, idx, charge.qg, charge.qb, charge.qd, charge.qe, charge.qth,
            );
            Self::b3soi_commit_history_slot(
                history, idx, charge.qg, charge.qb, charge.qd, charge.qe, charge.qth, cqg, cqb,
                cqd, cqe, cqth,
            );
            idx += 1;
        }
        for dev in &circuit.b3soi_fd.devices {
            if dev.charges_suppressed() {
                idx += 1;
                continue;
            }
            let charge = dev.charge_at(voltages);
            let (cqg, cqb, cqd, cqe, cqth) = Self::b3soi_companion_currents(
                coeff, dt, history, idx, charge.qg, charge.qb, charge.qd, charge.qe, charge.qth,
            );
            Self::b3soi_commit_history_slot(
                history, idx, charge.qg, charge.qb, charge.qd, charge.qe, charge.qth, cqg, cqb,
                cqd, cqe, cqth,
            );
            idx += 1;
        }
        for dev in &circuit.b3soi_pd.devices {
            if dev.charges_suppressed() {
                idx += 1;
                continue;
            }
            let charge = dev.charge_at(voltages);
            let (cqg, cqb, cqd, cqe, cqth) = Self::b3soi_companion_currents(
                coeff, dt, history, idx, charge.qg, charge.qb, charge.qd, charge.qe, charge.qth,
            );
            Self::b3soi_commit_history_slot(
                history, idx, charge.qg, charge.qb, charge.qd, charge.qe, charge.qth, cqg, cqb,
                cqd, cqe, cqth,
            );
            idx += 1;
        }
        history.accepted_dt_prev_prev = history.accepted_dt_prev;
        history.accepted_dt_prev = dt;
    }

    #[inline]
    pub(in crate::engine) fn initialize_bsim3_history(
        circuit: &crate::circuit::CircuitData,
        solution: &[Value],
    ) -> Bsim3TransientHistory {
        let n = circuit.bsim3v3.len();
        let mut h = Bsim3TransientHistory {
            qg_prev: Vec::with_capacity(n),
            qg_prev_prev: Vec::with_capacity(n),
            qg_prev_prev_prev: Vec::with_capacity(n),
            cqg_prev: Vec::with_capacity(n),
            qb_prev: Vec::with_capacity(n),
            qb_prev_prev: Vec::with_capacity(n),
            qb_prev_prev_prev: Vec::with_capacity(n),
            cqb_prev: Vec::with_capacity(n),
            qd_prev: Vec::with_capacity(n),
            qd_prev_prev: Vec::with_capacity(n),
            qd_prev_prev_prev: Vec::with_capacity(n),
            cqd_prev: Vec::with_capacity(n),
            qcheq_prev: Vec::with_capacity(n),
            qcheq_prev_prev: Vec::with_capacity(n),
            qcheq_prev_prev_prev: Vec::with_capacity(n),
            cqcheq_prev: Vec::with_capacity(n),
            qcdump_prev: Vec::with_capacity(n),
            qcdump_prev_prev: Vec::with_capacity(n),
            qcdump_prev_prev_prev: Vec::with_capacity(n),
            cqcdump_prev: Vec::with_capacity(n),
            accepted_dt_prev: 0.0,
            accepted_dt_prev_prev: 0.0,
        };
        // Flat seed at the accepted point with zeroed charge currents, the
        // MODEINITTRAN state copy of b3ld.c:2818-2829. States stay
        // per-device (ngspice applies `m` only at stamp time; CKTterr sees
        // the unscaled CKTstate charges).
        for dev in &circuit.bsim3v3.devices {
            let (c, _mode) = dev.charge_at(solution);
            for (q, slots) in [
                (
                    c.qg_state(),
                    [
                        &mut h.qg_prev,
                        &mut h.qg_prev_prev,
                        &mut h.qg_prev_prev_prev,
                    ],
                ),
                (
                    c.qb_state(),
                    [
                        &mut h.qb_prev,
                        &mut h.qb_prev_prev,
                        &mut h.qb_prev_prev_prev,
                    ],
                ),
                (
                    c.qd_state(),
                    [
                        &mut h.qd_prev,
                        &mut h.qd_prev_prev,
                        &mut h.qd_prev_prev_prev,
                    ],
                ),
            ] {
                for slot in slots {
                    slot.push(q);
                }
            }
            h.cqg_prev.push(0.0);
            h.cqb_prev.push(0.0);
            h.cqd_prev.push(0.0);
            let qcheq = if dev.uses_trnqs() { c.qcheq } else { 0.0 };
            for slot in [
                &mut h.qcheq_prev,
                &mut h.qcheq_prev_prev,
                &mut h.qcheq_prev_prev_prev,
            ] {
                slot.push(qcheq);
            }
            let qcdump = if dev.uses_trnqs() {
                dev.trnqs_qcdump_state(solution)
            } else {
                0.0
            };
            for slot in [
                &mut h.qcdump_prev,
                &mut h.qcdump_prev_prev,
                &mut h.qcdump_prev_prev_prev,
            ] {
                slot.push(qcdump);
            }
            h.cqcheq_prev.push(0.0);
            h.cqcdump_prev.push(0.0);
        }
        h
    }

    /// Integrate one BSIM3 device's three composite node charges with the
    /// engine coefficient and its history slot, yielding the equivalent
    /// charge currents `(cqg, cqb, cqd)` (ngspice `NIintegrate` on
    /// `BSIM3qg`/`BSIM3qb`/`BSIM3qd`).
    #[inline]
    fn bsim3_companion_currents(
        coeff: &CompanionCoefficients,
        dt: Value,
        history: &Bsim3TransientHistory,
        idx: usize,
        qg: Value,
        qb: Value,
        qd: Value,
    ) -> (Value, Value, Value) {
        let cq = |q: Value, q_prev: Value, q_prev_prev: Value, cq_prev: Value| {
            Self::jfet_companion_ccap(
                coeff,
                dt,
                q,
                BranchChargeHistory {
                    q_prev,
                    q_prev_prev,
                    cq_prev,
                },
            )
        };
        (
            cq(
                qg,
                history.qg_prev[idx],
                history.qg_prev_prev[idx],
                history.cqg_prev[idx],
            ),
            cq(
                qb,
                history.qb_prev[idx],
                history.qb_prev_prev[idx],
                history.cqb_prev[idx],
            ),
            cq(
                qd,
                history.qd_prev[idx],
                history.qd_prev_prev[idx],
                history.cqd_prev[idx],
            ),
        )
    }

    #[inline]
    fn bsim3_trnqs_companion_currents(
        coeff: &CompanionCoefficients,
        dt: Value,
        history: &Bsim3TransientHistory,
        idx: usize,
        qcheq: Value,
        qcdump: Value,
    ) -> (Value, Value) {
        let cq = |q: Value, q_prev: Value, q_prev_prev: Value, cq_prev: Value| {
            Self::jfet_companion_ccap(
                coeff,
                dt,
                q,
                BranchChargeHistory {
                    q_prev,
                    q_prev_prev,
                    cq_prev,
                },
            )
        };
        (
            cq(
                qcheq,
                history.qcheq_prev[idx],
                history.qcheq_prev_prev[idx],
                history.cqcheq_prev[idx],
            ),
            cq(
                qcdump,
                history.qcdump_prev[idx],
                history.qcdump_prev_prev[idx],
                history.cqcdump_prev[idx],
            ),
        )
    }

    /// Reconstruct accepted native BSIM3 charge state at a solved periodic
    /// origin, including both NQS storage lanes and analytic charge rates.
    pub(in crate::engine) fn initialize_periodic_bsim3_history(
        circuit: &mut crate::circuit::CircuitData,
        solutions: [&[Value]; 3],
        node_rates: &[Value],
        history_step: Value,
    ) -> Result<Bsim3TransientHistory, String> {
        if solutions.iter().any(|solution| {
            solution.len() != circuit.matrix_size()
                || solution.iter().any(|value| !value.is_finite())
        }) || node_rates.len() != circuit.num_nodes()
            || node_rates.iter().any(|rate| !rate.is_finite())
            || !history_step.is_finite()
            || history_step <= 0.0
        {
            return Err("periodic BSIM3 history has invalid sample dimensions or rates".into());
        }
        let mut history = Bsim3TransientHistory::default();
        for device in &mut circuit.bsim3v3.devices {
            let (older, _) = device.periodic_history_sample(solutions[0], node_rates)?;
            let (previous, _) = device.periodic_history_sample(solutions[1], node_rates)?;
            let (current, rates) = device.periodic_history_sample(solutions[2], node_rates)?;
            for (column, (_, values)) in history.columns_mut().into_iter().enumerate() {
                let state = column / 4;
                values.push(match column % 4 {
                    0 => current[state],
                    1 => previous[state],
                    2 => older[state],
                    _ => rates[state],
                });
            }
            device.seed_accepted_periodic_bias(solutions[2]);
        }
        history.accepted_dt_prev = history_step;
        history.accepted_dt_prev_prev = history_step;
        history.validate(circuit.bsim3v3.len())?;
        Ok(history)
    }

    /// Reconstruct accepted native BSIM4 charge state at a solved periodic
    /// origin, including both NQS storage lanes and analytic charge rates.
    pub(in crate::engine) fn initialize_periodic_bsim4_history(
        circuit: &mut crate::circuit::CircuitData,
        solutions: [&[Value]; 3],
        node_rates: &[Value],
        history_step: Value,
    ) -> Result<Bsim4TransientHistory, String> {
        if solutions.iter().any(|solution| {
            solution.len() != circuit.matrix_size()
                || solution.iter().any(|value| !value.is_finite())
        }) || node_rates.len() != circuit.num_nodes()
            || node_rates.iter().any(|rate| !rate.is_finite())
            || !history_step.is_finite()
            || history_step <= 0.0
        {
            return Err("periodic BSIM4 history has invalid sample dimensions or rates".into());
        }
        let mut history = Bsim4TransientHistory::default();
        for device in &mut circuit.bsim4v8.devices {
            let (older, _) = device.periodic_history_sample(solutions[0], node_rates)?;
            let (previous, _) = device.periodic_history_sample(solutions[1], node_rates)?;
            let (current, rates) = device.periodic_history_sample(solutions[2], node_rates)?;
            for (column, (_, values)) in history.columns_mut().into_iter().enumerate() {
                let state = column / 4;
                values.push(match column % 4 {
                    0 => current[state],
                    1 => previous[state],
                    2 => older[state],
                    _ => rates[state],
                });
            }
            history.linearized_at.push(Vec::new());
            device.seed_accepted_periodic_bias(solutions[2]);
        }
        history.accepted_dt_prev = history_step;
        history.accepted_dt_prev_prev = history_step;
        history.validate(circuit.bsim4v8.len())?;
        Ok(history)
    }

    /// Stamp the BSIM3 transient charge companion for every instance: the
    /// mode-assembled `gc**·ag0` capacitance matrix plus the `ceqq*`
    /// equivalent charge currents. `NQSMOD=1` also stamps the hidden
    /// charge-deficit row from b3ld.c.
    #[inline]
    pub(in crate::engine) fn stamp_bsim3_transient_companions(
        stamp: TransientCompanionStamp<'_, '_>,
        history: &Bsim3TransientHistory,
        physical_probe: bool,
    ) {
        let TransientCompanionStamp {
            circuit,
            matrix,
            rhs,
            voltages,
            coeff,
            dt,
        } = stamp;
        if !circuit.has_bsim3v3_devices() {
            return;
        }
        // ag0 = the bare integration gain (companion geq for unit capacitance).
        let ag0 = Self::jfet_companion_geq(coeff, 1.0, dt);
        if ag0 <= 0.0 {
            return;
        }
        let mut stamper = StaticMatrixChargeStamper { matrix, rhs };
        for (idx, dev) in circuit.bsim3v3.devices.iter().enumerate() {
            let (charge, mode) = dev.charge_at_with_probe(voltages, physical_probe);
            let (qg, qb, qd) = if dev.uses_trnqs() {
                dev.trnqs_state_charges(&charge)
            } else {
                (charge.qg_state(), charge.qb_state(), charge.qd_state())
            };
            let (cqg, cqb, cqd) =
                Self::bsim3_companion_currents(coeff, dt, history, idx, qg, qb, qd);
            // The history carries per-device charges; the device stamp
            // applies the parallel multiplier itself (b3ld.c: m * ceqq*).
            if dev.uses_trnqs() {
                let qcdump = dev.trnqs_qcdump_state(voltages);
                let (cqcheq, cqcdump) = Self::bsim3_trnqs_companion_currents(
                    coeff,
                    dt,
                    history,
                    idx,
                    charge.qcheq,
                    qcdump,
                );
                dev.stamp_trnqs_charge_companion_with_probe(
                    &charge,
                    mode,
                    ag0,
                    cqg,
                    cqb,
                    cqd,
                    cqcheq,
                    cqcdump,
                    voltages,
                    &mut stamper,
                    physical_probe,
                );
            } else {
                dev.stamp_charge_companion_with_probe(
                    &charge,
                    mode,
                    ag0,
                    cqg,
                    cqb,
                    cqd,
                    voltages,
                    &mut stamper,
                    physical_probe,
                );
            }
        }
    }

    /// Commit the BSIM3 charge history after an accepted timestep.
    #[inline]
    pub(in crate::engine) fn update_bsim3_history(
        circuit: &crate::circuit::CircuitData,
        voltages: &[Value],
        coeff: &CompanionCoefficients,
        dt: Value,
        history: &mut Bsim3TransientHistory,
    ) {
        if !circuit.has_bsim3v3_devices() {
            return;
        }
        for (idx, dev) in circuit.bsim3v3.devices.iter().enumerate() {
            let (charge, _mode) = dev.charge_at(voltages);
            let (qg, qb, qd) = if dev.uses_trnqs() {
                dev.trnqs_state_charges(&charge)
            } else {
                (charge.qg_state(), charge.qb_state(), charge.qd_state())
            };
            let (cqg, cqb, cqd) =
                Self::bsim3_companion_currents(coeff, dt, history, idx, qg, qb, qd);
            history.qg_prev_prev_prev[idx] = history.qg_prev_prev[idx];
            history.qg_prev_prev[idx] = history.qg_prev[idx];
            history.qg_prev[idx] = qg;
            history.cqg_prev[idx] = cqg;
            history.qb_prev_prev_prev[idx] = history.qb_prev_prev[idx];
            history.qb_prev_prev[idx] = history.qb_prev[idx];
            history.qb_prev[idx] = qb;
            history.cqb_prev[idx] = cqb;
            history.qd_prev_prev_prev[idx] = history.qd_prev_prev[idx];
            history.qd_prev_prev[idx] = history.qd_prev[idx];
            history.qd_prev[idx] = qd;
            history.cqd_prev[idx] = cqd;
            let qcheq = if dev.uses_trnqs() { charge.qcheq } else { 0.0 };
            let qcdump = if dev.uses_trnqs() {
                dev.trnqs_qcdump_state(voltages)
            } else {
                0.0
            };
            let (cqcheq, cqcdump) =
                Self::bsim3_trnqs_companion_currents(coeff, dt, history, idx, qcheq, qcdump);
            history.qcheq_prev_prev_prev[idx] = history.qcheq_prev_prev[idx];
            history.qcheq_prev_prev[idx] = history.qcheq_prev[idx];
            history.qcheq_prev[idx] = qcheq;
            history.cqcheq_prev[idx] = cqcheq;
            history.qcdump_prev_prev_prev[idx] = history.qcdump_prev_prev[idx];
            history.qcdump_prev_prev[idx] = history.qcdump_prev[idx];
            history.qcdump_prev[idx] = qcdump;
            history.cqcdump_prev[idx] = cqcdump;
        }
        history.accepted_dt_prev_prev = history.accepted_dt_prev;
        history.accepted_dt_prev = dt;
    }

    #[inline]
    pub(in crate::engine) fn initialize_bsim4_history(
        circuit: &crate::circuit::CircuitData,
        solution: &[Value],
    ) -> Bsim4TransientHistory {
        let n = circuit.bsim4v8.len();
        let mut h = Bsim4TransientHistory {
            qg_prev: Vec::with_capacity(n),
            qg_prev_prev: Vec::with_capacity(n),
            qg_prev_prev_prev: Vec::with_capacity(n),
            cqg_prev: Vec::with_capacity(n),
            qgmid_prev: Vec::with_capacity(n),
            qgmid_prev_prev: Vec::with_capacity(n),
            qgmid_prev_prev_prev: Vec::with_capacity(n),
            cqgmid_prev: Vec::with_capacity(n),
            qb_prev: Vec::with_capacity(n),
            qb_prev_prev: Vec::with_capacity(n),
            qb_prev_prev_prev: Vec::with_capacity(n),
            cqb_prev: Vec::with_capacity(n),
            qd_prev: Vec::with_capacity(n),
            qd_prev_prev: Vec::with_capacity(n),
            qd_prev_prev_prev: Vec::with_capacity(n),
            cqd_prev: Vec::with_capacity(n),
            qbs_prev: Vec::with_capacity(n),
            qbs_prev_prev: Vec::with_capacity(n),
            qbs_prev_prev_prev: Vec::with_capacity(n),
            cqbs_prev: Vec::with_capacity(n),
            qbd_prev: Vec::with_capacity(n),
            qbd_prev_prev: Vec::with_capacity(n),
            qbd_prev_prev_prev: Vec::with_capacity(n),
            cqbd_prev: Vec::with_capacity(n),
            qcheq_prev: Vec::with_capacity(n),
            qcheq_prev_prev: Vec::with_capacity(n),
            qcheq_prev_prev_prev: Vec::with_capacity(n),
            cqcheq_prev: Vec::with_capacity(n),
            qcdump_prev: Vec::with_capacity(n),
            qcdump_prev_prev: Vec::with_capacity(n),
            qcdump_prev_prev_prev: Vec::with_capacity(n),
            cqcdump_prev: Vec::with_capacity(n),
            accepted_dt_prev: 0.0,
            accepted_dt_prev_prev: 0.0,
            newton_curvature: 0.0,
            linearized_at: vec![Vec::new(); n],
        };
        // Flat seed at the accepted point with zeroed charge currents, the
        // MODEINITTRAN state copy of b4ld.c:4611-4628. States stay
        // per-device (ngspice applies `m` only at stamp time; CKTterr sees
        // the unscaled CKTstate charges).
        for dev in &circuit.bsim4v8.devices {
            let (c, _mode) = dev.charge_at(solution);
            let rbody = dev.rbody_enabled();
            let (qg, qgmid, qb, qd, qbs, qbd) = if dev.uses_trnqs() {
                dev.trnqs_state_charges(&c, solution)
            } else {
                (
                    c.qg_state(),
                    c.qgmid_state(),
                    c.qb_state_for_rbody(rbody),
                    c.qd_state(),
                    c.qbs,
                    c.qbd,
                )
            };
            for (q, slots) in [
                (
                    qg,
                    [
                        &mut h.qg_prev,
                        &mut h.qg_prev_prev,
                        &mut h.qg_prev_prev_prev,
                    ],
                ),
                (
                    qb,
                    [
                        &mut h.qb_prev,
                        &mut h.qb_prev_prev,
                        &mut h.qb_prev_prev_prev,
                    ],
                ),
                (
                    qd,
                    [
                        &mut h.qd_prev,
                        &mut h.qd_prev_prev,
                        &mut h.qd_prev_prev_prev,
                    ],
                ),
            ] {
                for slot in slots {
                    slot.push(q);
                }
            }
            for slot in [
                &mut h.qgmid_prev,
                &mut h.qgmid_prev_prev,
                &mut h.qgmid_prev_prev_prev,
            ] {
                slot.push(qgmid);
            }
            for (q, slots) in [
                (
                    qbs,
                    [
                        &mut h.qbs_prev,
                        &mut h.qbs_prev_prev,
                        &mut h.qbs_prev_prev_prev,
                    ],
                ),
                (
                    qbd,
                    [
                        &mut h.qbd_prev,
                        &mut h.qbd_prev_prev,
                        &mut h.qbd_prev_prev_prev,
                    ],
                ),
            ] {
                for slot in slots {
                    slot.push(q);
                }
            }
            h.cqg_prev.push(0.0);
            h.cqgmid_prev.push(0.0);
            h.cqb_prev.push(0.0);
            h.cqd_prev.push(0.0);
            h.cqbs_prev.push(0.0);
            h.cqbd_prev.push(0.0);
            for slot in [
                &mut h.qcheq_prev,
                &mut h.qcheq_prev_prev,
                &mut h.qcheq_prev_prev_prev,
            ] {
                slot.push(c.qchqs);
            }
            let qcdump = if dev.uses_trnqs() {
                dev.trnqs_qcdump_state(solution)
            } else {
                0.0
            };
            for slot in [
                &mut h.qcdump_prev,
                &mut h.qcdump_prev_prev,
                &mut h.qcdump_prev_prev_prev,
            ] {
                slot.push(qcdump);
            }
            h.cqcheq_prev.push(0.0);
            h.cqcdump_prev.push(0.0);
        }
        h
    }

    /// Integrate one BSIM4 device's charge states with the
    /// engine coefficient and its history slot, yielding the equivalent
    /// charge currents (ngspice `NIintegrate` on `BSIM4qg`/`BSIM4qb`/
    /// `BSIM4qd`, plus `qbs`/`qbd` when `rbodyMod > 0`; b4ld.c:4630-4649).
    fn integrate_bsim4_charges(
        dev: &crate::device::Bsim4v8Device,
        idx: usize,
        charge: &Bsim4v8Charge,
        voltages: &[Value],
        step: Bsim4CompanionStep<'_>,
        history: &Bsim4TransientHistory,
        physical_probe: bool,
    ) -> Bsim4ChargeState {
        let trnqs = dev.uses_trnqs();
        let coeff = if trnqs { step.trnqs_coeff } else { step.coeff };
        let (qg, qgmid, qb, qd, qbs, qbd) = if trnqs {
            dev.trnqs_state_charges_with_probe(charge, voltages, physical_probe)
        } else {
            (
                charge.qg_state(),
                charge.qgmid_state(),
                charge.qb_state_for_rbody(dev.rbody_enabled()),
                charge.qd_state(),
                charge.qbs,
                charge.qbd,
            )
        };
        let qcdump = if trnqs {
            dev.trnqs_qcdump_state(voltages)
        } else {
            0.0
        };
        let charges = [qg, qgmid, qb, qd, qbs, qbd, charge.qchqs, qcdump];
        let mut state = Bsim4ChargeState::default();
        let states = history.states();
        Self::integrate_bsim4_charge_states(
            &mut state,
            0..8,
            charges,
            idx,
            coeff,
            step.dt,
            &states,
        );
        state
    }

    /// Let the charges of instance `idx` that `which` names be `charges`, and
    /// integrate them over a step of `dt` from their history in `states`.
    #[inline]
    pub(super) fn integrate_bsim4_charge_states(
        state: &mut Bsim4ChargeState,
        which: impl IntoIterator<Item = usize>,
        charges: [Value; 8],
        idx: usize,
        coeff: &CompanionCoefficients,
        dt: Value,
        states: &[[&[Value]; 4]; 8],
    ) {
        for index in which {
            let [prev, prev_prev, _, current_prev] = states[index];
            state.charges[index] = charges[index];
            state.currents[index] = Self::jfet_companion_ccap(
                coeff,
                dt,
                charges[index],
                BranchChargeHistory {
                    q_prev: prev[idx],
                    q_prev_prev: prev_prev[idx],
                    cq_prev: current_prev[idx],
                },
            );
        }
    }

    /// Stamp the BSIM4 transient charge companion for every instance: the
    /// mode-assembled `gc**·ag0` capacitance matrix plus the `ceqq*`
    /// equivalent charge currents (b4ld.c charge load, trnqsMod = 0).
    #[inline]
    pub(in crate::engine) fn stamp_bsim4_transient_companions(
        circuit: &crate::circuit::CircuitData,
        matrix: &mut crate::solver::StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
        step: Bsim4CompanionStep<'_>,
        history: &Bsim4TransientHistory,
        physical_probe: bool,
    ) {
        if !circuit.has_bsim4v8_devices() {
            return;
        }
        let mut replay = circuit.bsim4_charge_replay.borrow_mut();
        replay.prepare(matrix, circuit.bsim4v8.devices.len());
        for (idx, dev) in circuit.bsim4v8.devices.iter().enumerate() {
            let mut stamper = replay.stamper(idx, &mut *matrix, &mut *rhs);
            Self::stamp_bsim4_companion(
                dev,
                idx,
                voltages,
                step,
                history,
                physical_probe,
                &mut stamper,
            );
        }
    }

    /// Stamp one BSIM4 instance's charge companion and return the charge
    /// states it was formed from. None where the step integrates no charge.
    pub(super) fn stamp_bsim4_companion(
        dev: &crate::device::Bsim4v8Device,
        idx: usize,
        voltages: &[Value],
        step: Bsim4CompanionStep<'_>,
        history: &Bsim4TransientHistory,
        physical_probe: bool,
        stamper: &mut impl crate::device::MatrixStamper,
    ) -> Option<Bsim4ChargeState> {
        let coeff = if dev.uses_trnqs() {
            step.trnqs_coeff
        } else {
            step.coeff
        };
        // ag0 = the bare integration gain (companion geq for unit capacitance).
        let ag0 = Self::jfet_companion_geq(coeff, 1.0, step.dt);
        if ag0 <= 0.0 {
            return None;
        }
        dev.read_charge_at(voltages, physical_probe, |charge, mode| {
            let state = Self::integrate_bsim4_charges(
                dev,
                idx,
                charge,
                voltages,
                step,
                history,
                physical_probe,
            );
            let [cqg, cqgmid, cqb, cqd, cqbs, cqbd, cqcheq, cqcdump] = state.currents;
            // The history carries per-device charges; the device stamp
            // applies the parallel multiplier itself (b4ld.c: mult_q * ceqq*).
            if dev.uses_trnqs() {
                dev.remove_trnqs_dc_anchor(stamper);
                dev.stamp_trnqs_charge_companion_with_probe(
                    charge,
                    mode,
                    ag0,
                    cqg,
                    cqgmid,
                    cqb,
                    cqd,
                    cqbs,
                    cqbd,
                    cqcheq,
                    cqcdump,
                    voltages,
                    stamper,
                    physical_probe,
                );
            } else {
                dev.stamp_charge_companion_with_probe(
                    charge,
                    mode,
                    ag0,
                    cqg,
                    cqgmid,
                    cqb,
                    cqd,
                    cqbs,
                    cqbd,
                    voltages,
                    stamper,
                    physical_probe,
                );
            }
            Some(state)
        })
    }

    /// Commit the BSIM4 charge history after an accepted timestep. `states`
    /// are the devices' charge states at `voltages` where the step's last
    /// load kept them.
    pub(in crate::engine) fn update_bsim4_history(
        circuit: &crate::circuit::CircuitData,
        voltages: &[Value],
        step: Bsim4CompanionStep<'_>,
        history: &mut Bsim4TransientHistory,
        states: Option<&[Bsim4ChargeState]>,
    ) {
        if !circuit.has_bsim4v8_devices() {
            return;
        }
        let evaluated: Vec<_>;
        let states = match states {
            Some(states) => states,
            None => {
                evaluated = (circuit.bsim4v8.devices.iter().enumerate())
                    .map(|(idx, dev)| {
                        let (charge, _mode) = dev.charge_at(voltages);
                        Self::integrate_bsim4_charges(
                            dev, idx, &charge, voltages, step, history, false,
                        )
                    })
                    .collect();
                &evaluated
            }
        };
        history.accept(states, step.dt);
    }
}
