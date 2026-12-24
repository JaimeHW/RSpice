//! Shared linear source coefficients and finite current observation.
use super::*;
use rspice_veriloga_runtime::arithmetic::{ArithmeticError, sum_products};

/// `difference` is `a - b` with nothing rounded away.
#[inline]
fn is_exact_difference(a: Value, b: Value, difference: Value) -> bool {
    let taken = difference - a;
    (a - (difference - taken)) - (b + taken) == 0.0
}

impl Vccs {
    /// One-based MNA nodes; zero terminals are omitted by each matrix adapter.
    #[inline]
    #[doc(hidden)]
    pub fn conductance_entries(&self, index: usize) -> [(NodeId, NodeId, Value); 4] {
        let (p, n) = (self.node_pos[index], self.node_neg[index]);
        let (cp, cn) = (self.ctrl_pos[index], self.ctrl_neg[index]);
        let gm = self.transconductances[index];
        [(p, cp, gm), (p, cn, -gm), (n, cp, -gm), (n, cn, gm)]
    }

    #[doc(hidden)]
    pub fn current_at_control_voltage(
        &self,
        index: usize,
        positive: Value,
        negative: Value,
    ) -> Result<Value, ArithmeticError> {
        let gm = self.transconductances[index];
        // Nearly every control voltage is an exact difference: one side is ground, or the two
        // are close. One product is then the whole sum, and rounds as it does.
        let control = positive - negative;
        let current = gm * control;
        if current.is_normal() && is_exact_difference(positive, negative, control) {
            return Ok(current);
        }
        sum_products([(positive, gm), (negative, -gm)].into_iter())
    }

    #[doc(hidden)]
    pub fn stamp_physical_current(
        &self,
        index: usize,
        positive: Value,
        negative: Value,
        stamp: &mut impl crate::device::MatrixStamper,
    ) -> Result<(), ArithmeticError> {
        let current = self.current_at_control_voltage(index, positive, negative)?;
        stamp.stamp_rhs(self.node_pos[index], -current);
        stamp.stamp_rhs(self.node_neg[index], current);
        for (row, column, value) in self.conductance_entries(index) {
            stamp.stamp(row, column, value);
        }
        Ok(())
    }
}

impl Cccs {
    #[doc(hidden)]
    pub fn current_at_control_current(
        &self,
        index: usize,
        control: Value,
    ) -> Result<Value, ArithmeticError> {
        let gain = self.gains[index];
        let current = control * gain;
        if current.is_normal() {
            return Ok(current);
        }
        sum_products([(control, gain)].into_iter())
    }

    #[doc(hidden)]
    pub fn stamp_physical_current(
        &self,
        index: usize,
        control: Value,
        nodes: usize,
        stamp: &mut impl crate::device::MatrixStamper,
    ) -> Result<(), ArithmeticError> {
        let current = self.current_at_control_current(index, control)?;
        let column = nodes + self.ctrl_branch[index];
        for (row, sign) in [(self.node_pos[index], 1.0), (self.node_neg[index], -1.0)] {
            stamp.stamp_rhs(row, -sign * current);
            stamp.stamp(row, column, sign * self.gains[index]);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vccs_observation_preserves_a_finite_current_across_large_common_mode() {
        let mut sources = Vccs::new();
        sources.add(
            "g".into(),
            VoltageControlledNodes {
                node_pos: 1,
                node_neg: 0,
                ctrl_pos: 2,
                ctrl_neg: 3,
            },
            1e-308,
        );
        let current = sources
            .current_at_control_voltage(0, 1e308, -1e308)
            .unwrap();
        assert!((current - 2.0).abs() <= 2.0 * f64::EPSILON);
        assert_eq!(sources.current_at_control_voltage(0, 1e308, 1e308), Ok(0.0));
        assert!(
            sources
                .current_at_control_voltage(0, Value::INFINITY, 0.0)
                .is_err()
        );
    }

    /// The current is the exact sum of its two products, rounded once, whatever way it is worked
    /// out.
    #[test]
    fn vccs_current_is_the_rounded_exact_sum_whatever_its_control_voltages() {
        let mut sources = Vccs::new();
        let gains = [1e-3, -0.7, 3.3e5, 1e-300, 0.0];
        for gm in gains {
            let nodes = VoltageControlledNodes {
                node_pos: 1,
                node_neg: 0,
                ctrl_pos: 2,
                ctrl_neg: 3,
            };
            sources.add("g".into(), nodes, gm);
        }
        let voltages = [
            0.0,
            -0.0,
            0.1,
            0.3,
            0.30000000000000004,
            -0.1,
            1.0,
            1e-17,
            1e16,
            -5.5,
            1e-310,
            7e-20,
        ];
        for (index, gm) in gains.into_iter().enumerate() {
            for positive in voltages {
                for negative in voltages {
                    let current = sources
                        .current_at_control_voltage(index, positive, negative)
                        .unwrap();
                    let sum = sum_products([(positive, gm), (negative, -gm)].into_iter()).unwrap();
                    assert_eq!(
                        current.to_bits(),
                        sum.to_bits(),
                        "{gm} * ({positive} - {negative})"
                    );
                }
            }
        }
    }
}
