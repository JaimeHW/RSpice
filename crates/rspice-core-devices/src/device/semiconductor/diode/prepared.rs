//! A diode whose current is its bottom junction's alone, prepared for a run.
//!
//! Most cards describe one: no sidewall, no recombination or tunnelling
//! current and no high-injection knee. What the card, the instance and the
//! temperature fix of its law is worked out once, and an evaluation gives to
//! the last bit what the diode itself gives.

use super::{Depletion, Diode, DiodeSidewallRole, ResolvedDiodeJunction};
use crate::Value;

#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct PreparedDiode {
    junction: ResolvedDiodeJunction,
    conductance_limit: Value,
    depletion: Option<Depletion>,
    transit_time: Value,
    overlap_capacitance: Value,
}

impl PreparedDiode {
    /// What `diode` needs at every bias, or None where more than its bottom
    /// junction conducts.
    pub fn of(diode: &Diode) -> Option<Self> {
        let bottom_alone = diode.idealized.is_none()
            && diode.sidewall_role == DiodeSidewallRole::Combined
            && !diode.sidewall_current_given
            && diode.sidewall_cj0 * diode.sidewall_perimeter == 0.0
            && diode.recombination_saturation_current == 0.0
            && !diode.tunneling.bottom_given
            && !diode.tunneling.sidewall_given
            && diode.forward_knee_current <= 0.0
            && diode.reverse_knee_current <= 0.0;
        bottom_alone.then(|| Self {
            junction: diode.resolved_bottom_junction(diode.bottom_saturation_current(), diode.n),
            conductance_limit: diode.junction_conductance_limit(),
            depletion: Depletion::new(
                diode.cj0,
                diode.vj,
                diode.bottom_grading_coefficient(),
                diode.bottom_depletion_coefficient(),
            ),
            transit_time: diode.tt,
            overlap_capacitance: diode.overlap_capacitance,
        })
    }

    /// The current and conductance of `diode`, which this was prepared of,
    /// without GMIN.
    #[inline]
    pub(super) fn current_and_conductance(&self, diode: &Diode, vd: Value) -> (Value, Value) {
        let (current, conductance) = self.junction.unlimited_current_and_conductance(vd);
        if vd > 0.0 && conductance > self.conductance_limit {
            return diode.current_and_conductance(vd);
        }
        // The currents a diode adds to its junction's are zero, and a sum
        // with zero has no negative zero.
        (current + 0.0, conductance + 0.0)
    }

    /// The stored charge and the capacitance at `vd`, where the diode carries
    /// `current` with a slope of `conductance`.
    #[inline]
    pub fn charge_and_capacitance(
        &self,
        vd: Value,
        current: Value,
        conductance: Value,
    ) -> (Value, Value) {
        let (depleted, capacitance) =
            (self.depletion.as_ref()).map_or((0.0, 0.0), |depletion| depletion.at(vd));
        let (mut charge, mut capacitance) = (depleted + 0.0, capacitance + 0.0);
        if self.transit_time > 0.0 {
            charge += self.transit_time * current;
            capacitance += self.transit_time * conductance;
        }
        if self.overlap_capacitance > 0.0 {
            charge += self.overlap_capacitance * vd;
            capacitance += self.overlap_capacitance;
        }
        (charge, capacitance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn diode(card: &[(&str, Value)]) -> Diode {
        let card: HashMap<_, _> = (card.iter())
            .map(|&(name, value)| (name.to_owned(), value))
            .collect();
        let mut diode = Diode::spice_defaults("D1".to_owned(), 1, 0).with_model_params(&card);
        diode.set_temperature(300.15, 300.15);
        diode
    }

    /// Past the conductance limit, in breakdown and on either side of the
    /// depletion charge's knee, a prepared diode gives the diode's own bits.
    #[test]
    fn a_prepared_diode_is_the_diode_to_the_last_bit() {
        let cards: [&[(&str, Value)]; 5] = [
            &[],
            &[
                ("IS", 76.9e-12),
                ("BV", 1.0e3),
                ("IBV", 5.0e-6),
                ("CJO", 26.5e-12),
                ("M", 0.333),
                ("N", 1.45),
            ],
            &[
                ("IS", 1.0e-14),
                ("BV", 5.1),
                ("IBV", 1.0e-3),
                ("CJO", 2.0e-12),
                ("TT", 4.0e-9),
            ],
            &[
                ("IS", 1.0e-9),
                ("CJO", 1.0e-12),
                ("M", 1.0),
                ("VJ", 0.4),
                ("FC", 0.3),
            ],
            &[
                ("IS", 1.0e-6),
                ("TT", 1.0e-9),
                ("BV", 3.0),
                ("IBVL", 1.0e-6),
                ("NBVL", 4.0),
            ],
        ];
        for ngspice in [false, true] {
            for card in cards {
                let mut diode = diode(card);
                diode.set_ngspice_compatibility(ngspice);
                let prepared = PreparedDiode::of(&diode).expect("a bottom junction alone");
                for step in -2000..300 {
                    let vd = 0.0051 * Value::from(step);
                    let own = diode.current_and_conductance(vd);
                    let found = prepared.current_and_conductance(&diode, vd);
                    let charge = diode.charge_and_capacitance_beside(vd, || own);
                    let stored = prepared.charge_and_capacitance(vd, own.0, own.1);
                    for (own, found) in [
                        (own.0, found.0),
                        (own.1, found.1),
                        (charge.0, stored.0),
                        (charge.1, stored.1),
                    ] {
                        assert_eq!(own.to_bits(), found.to_bits(), "{card:?} at {vd} V");
                    }
                }
            }
        }
    }

    #[test]
    fn a_diode_with_more_than_a_bottom_junction_is_not_prepared() {
        for name in ["ISR", "IKF", "JTUN"] {
            assert!(
                PreparedDiode::of(&diode(&[(name, 1.0e-3)])).is_none(),
                "{name}"
            );
        }
    }
}
