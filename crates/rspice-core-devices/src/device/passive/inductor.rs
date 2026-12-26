//! Inductor device model

use crate::device::traits::{DynamicDevice, MatrixStamper};
use crate::{NodeId, Value};

/// The branch row is v − R·i = −R·i_prev − v_prev. Validate both
/// coefficients before a checked stamp can partially write the matrix.
pub(super) fn trapezoidal_rhs(
    name: &str,
    dt: Value,
    resistance: Value,
    current: Value,
    voltage: Value,
) -> Result<Value, String> {
    if !dt.is_finite() || dt <= 0.0 {
        return Err(format!(
            "Inductor '{name}' needs a finite positive time step"
        ));
    }
    let rhs = -resistance * current - voltage;
    if !resistance.is_finite() || !rhs.is_finite() {
        return Err(format!(
            "Inductor '{name}' has a non-finite transient companion"
        ));
    }
    Ok(rhs)
}

/// Inductor with companion model for transient analysis
#[derive(Debug, Clone)]
pub struct Inductor {
    pub name: String,
    pub node_pos: NodeId,
    pub node_neg: NodeId,
    pub inductance: Value,
    /// Current branch variable index in MNA
    pub branch_index: Option<NodeId>,
    /// Current through inductor at previous time step
    current_prev: Value,
    /// Previous voltage across inductor
    voltage_prev: Value,
}

impl Inductor {
    pub fn new(name: String, node_pos: NodeId, node_neg: NodeId, inductance: Value) -> Self {
        Self {
            name,
            node_pos,
            node_neg,
            inductance,
            branch_index: None,
            current_prev: 0.0,
            voltage_prev: 0.0,
        }
    }

    /// Set initial current
    pub fn set_initial_current(&mut self, current: Value) {
        self.current_prev = current;
        self.voltage_prev = 0.0;
    }

    /// Set the branch index for MNA
    pub fn set_branch_index(&mut self, index: NodeId) {
        self.branch_index = Some(index);
    }

    /// Get equivalent resistance for trapezoidal integration
    pub fn req(&self, dt: Value) -> Value {
        2.0 * self.inductance / dt
    }

    /// Stamp this inductor after verifying its MNA branch has been assigned.
    ///
    /// Public direct-device callers should prefer this checked API. The
    /// legacy [`DynamicDevice`] implementation logs and returns on this error
    /// because that trait cannot report failures.
    pub fn try_stamp_transient(
        &self,
        _voltages: &[Value],
        dt: Value,
        matrix: &mut impl MatrixStamper,
        _rhs: &mut [Value],
    ) -> Result<(), String> {
        let Some(branch) = self.branch_index.filter(|&index| index > 0) else {
            return Err(format!(
                "Inductor '{}' cannot be stamped before its MNA branch index is assigned",
                self.name
            ));
        };
        let req = self.req(dt);
        let veq = trapezoidal_rhs(&self.name, dt, req, self.current_prev, self.voltage_prev)?;

        // Trapezoidal companion model for inductor
        // v = req * i + veq
        // where req = 2L/dt

        // MNA stamp for inductor (treated as voltage source with series resistance)
        // Row for branch current equation: v+ - v- - req*i = veq
        matrix.stamp(branch, self.node_pos, 1.0);
        matrix.stamp(branch, self.node_neg, -1.0);
        matrix.stamp(branch, branch, -req);

        // Node equations: current contribution
        matrix.stamp(self.node_pos, branch, 1.0);
        matrix.stamp(self.node_neg, branch, -1.0);

        matrix.stamp_rhs(branch, veq);
        Ok(())
    }
}

impl DynamicDevice for Inductor {
    fn stamp_transient(
        &self,
        _voltages: &[Value],
        dt: Value,
        matrix: &mut impl MatrixStamper,
        rhs: &mut [Value],
    ) {
        if let Err(message) = self.try_stamp_transient(_voltages, dt, matrix, rhs) {
            log::error!("{message}");
        }
    }

    fn step(&mut self, voltages: &[Value], dt: Value) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let solved = self
            .branch_index
            .and_then(|branch| branch.checked_sub(1))
            .and_then(|index| voltages.get(index))
            .copied();
        if self.inductance == 0.0 {
            // A short has no voltage history. Only a branch solution
            // determines its current, even at exactly zero voltage.
            self.current_prev = solved.unwrap_or(self.current_prev);
            self.voltage_prev = 0.0;
            return;
        }
        let v_pos = if self.node_pos == 0 {
            0.0
        } else {
            voltages[self.node_pos - 1]
        };
        let v_neg = if self.node_neg == 0 {
            0.0
        } else {
            voltages[self.node_neg - 1]
        };
        let v = v_pos - v_neg;

        self.current_prev = solved.unwrap_or_else(|| {
            self.current_prev + (dt / (2.0 * self.inductance)) * (v + self.voltage_prev)
        });
        self.voltage_prev = v;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    #[derive(Default)]
    struct RecordingStamper {
        stamps: usize,
        rhs_stamps: usize,
    }

    impl MatrixStamper for RecordingStamper {
        fn stamp(&mut self, _row: NodeId, _col: NodeId, _value: Value) {
            self.stamps += 1;
        }

        fn stamp_rhs(&mut self, _index: NodeId, _value: Value) {
            self.rhs_stamps += 1;
        }
    }

    #[test]
    fn inductor_companion_preserves_current_and_voltage_history() {
        #[derive(Default)]
        struct BranchEquation {
            coefficients: [Value; 4],
            rhs: Value,
        }
        impl MatrixStamper for BranchEquation {
            fn stamp(&mut self, row: NodeId, column: NodeId, value: Value) {
                if row == 3 {
                    self.coefficients[column] += value;
                }
            }
            fn stamp_rhs(&mut self, row: NodeId, value: Value) {
                if row == 3 {
                    self.rhs += value;
                }
            }
        }
        for sign in [-1.0, 1.0] {
            let mut device = Inductor::new("L1".into(), 1, 2, 1e-3);
            device.set_branch_index(3);
            device.set_initial_current(sign);
            // Exact currents for piecewise-linear terminal voltage. The
            // zero-voltage interval must preserve the initial current.
            for (positive, negative, dt, expected) in [
                (0.0, 0.0, 1e-3, 1.0),
                (1.0, 0.5, 1e-3, 1.25),
                (-0.25, 0.25, 1e-3, 1.25),
                (0.0, 0.0, 2e-3, 0.75),
            ] {
                let positive = sign * positive;
                let negative = sign * negative;
                let mut equation = BranchEquation::default();
                device
                    .try_stamp_transient(&[positive, negative, 0.0], dt, &mut equation, &mut [])
                    .unwrap();
                let current = (equation.rhs
                    - equation.coefficients[1] * positive
                    - equation.coefficients[2] * negative)
                    / equation.coefficients[3];
                assert!((current - sign * expected).abs() < 1e-12);
                device.step(&[positive, negative, current], dt);
            }
        }
    }

    #[test]
    fn a_short_carries_the_solved_current_without_a_reactive_history() {
        let mut device = Inductor::new("Lzero".into(), 1, 0, 0.0);
        device.set_branch_index(2);
        device.step(&[0.0, -0.25], 1e-6);
        device.step(&[0.0], 2e-6);
        assert_eq!(device.current_prev, -0.25);
        let mut stamp = RecordingStamper::default();
        for dt in [0.0, -1.0, Value::NAN, Value::INFINITY] {
            assert!(
                device
                    .try_stamp_transient(&[], dt, &mut stamp, &mut [])
                    .is_err()
            );
        }
        assert_eq!(stamp.stamps, 0);
        device
            .try_stamp_transient(&[], 1e-9, &mut stamp, &mut [])
            .unwrap();
        assert_eq!(stamp.rhs_stamps, 1);
    }

    #[test]
    fn inductor_without_branch_index_reports_checked_error() {
        let inductor = Inductor::new("L1".to_string(), 1, 0, 1e-3);
        let mut matrix = RecordingStamper::default();
        let mut rhs = [];

        let message = inductor
            .try_stamp_transient(&[], 1e-6, &mut matrix, &mut rhs)
            .expect_err("missing branch index must be a checked error");

        assert!(
            message.contains("branch index is assigned"),
            "unexpected error: {message}"
        );
        assert_eq!(matrix.stamps, 0);
        assert_eq!(matrix.rhs_stamps, 0);
    }

    #[test]
    fn inductor_legacy_stamp_without_branch_index_does_not_panic() {
        let inductor = Inductor::new("L1".to_string(), 1, 0, 1e-3);
        let mut matrix = RecordingStamper::default();
        let mut rhs = [];

        let result = catch_unwind(AssertUnwindSafe(|| {
            inductor.stamp_transient(&[], 1e-6, &mut matrix, &mut rhs);
        }));

        assert!(result.is_ok(), "legacy trait wrapper should not panic");
    }
}
