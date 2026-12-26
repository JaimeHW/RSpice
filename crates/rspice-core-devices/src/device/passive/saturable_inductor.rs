//! Saturable Inductor Model
//!
//! Implements a nonlinear inductor with magnetic saturation behavior.
//! Essential for modeling:
//! - Flyback transformer cores
//! - Boost/buck inductor cores
//! - Filter inductors with DC bias
//! - Power transformer saturation
//!
//! # Model
//! Flux linkage is the product of current and a current-dependent inductance:
//! ```text
//! L(i) = Lmin + (L0 - Lmin) / (1 + |i/Isat|^n)
//! Φ(i) = i L(i)
//! ```
//!
//! # Parameters
//! | Parameter | Description | Default |
//! |-----------|-------------|---------|
//! | L0 | Unsaturated inductance | Required |
//! | LMIN | Minimum inductance (saturation) | L0/100 |
//! | ISAT | Saturation current | 1A |
//! | NSAT | Saturation exponent (knee sharpness) | 2.0 |
//! | IC | Initial current | 0.0 |

use crate::device::traits::{
    DynamicDevice, MatrixStamper, NonlinearConvergenceCriteria, NonlinearDevice,
};
use crate::{NodeId, Value};

//=============================================================================
// Saturable Inductor
//=============================================================================

/// Saturable inductor with magnetic core saturation
#[derive(Debug, Clone)]
pub struct SaturableInductor {
    /// Device instance name
    pub name: String,
    /// Positive terminal node
    pub node_pos: NodeId,
    /// Negative terminal node
    pub node_neg: NodeId,

    // Current branch variable index in MNA
    pub branch_index: Option<NodeId>,

    //=========================================================================
    // Model Parameters
    //=========================================================================
    /// Unsaturated (initial) inductance in Henries
    pub l0: Value,
    /// Minimum inductance when fully saturated (H)
    pub l_min: Value,
    /// Saturation current (A) - current at which L = L0/2
    pub i_sat: Value,
    /// Saturation exponent - controls knee sharpness (typically 1-10)
    pub n_sat: Value,

    //=========================================================================
    // State Variables
    //=========================================================================
    /// Current magnetic flux linkage (Weber-turns = V·s)
    flux: Value,
    /// Current through inductor
    current: Value,
    /// Previous voltage
    voltage_prev: Value,
    /// Current effective inductance
    l_eff: Value,
}

impl SaturableInductor {
    /// Create a new saturable inductor with given parameters
    pub fn new(name: String, node_pos: NodeId, node_neg: NodeId, l0: Value) -> Self {
        Self {
            name,
            node_pos,
            node_neg,
            branch_index: None,

            l0,
            l_min: l0 / 100.0, // Default: saturated L is 1% of unsaturated
            i_sat: 1.0,        // Default: 1A saturation current
            n_sat: 2.0,        // Default: quadratic saturation curve

            flux: 0.0,
            current: 0.0,
            voltage_prev: 0.0,
            l_eff: l0,
        }
    }

    /// Set model parameters from a parameter map
    pub fn with_params(mut self, params: &std::collections::HashMap<String, Value>) -> Self {
        if let Some(&v) = params.get("L0") {
            self.l0 = v;
            self.l_eff = v;
        }
        if let Some(&v) = params.get("L") {
            self.l0 = v;
            self.l_eff = v;
        } // Alias
        if let Some(&v) = params.get("LMIN") {
            self.l_min = v;
        }
        if let Some(&v) = params.get("ISAT") {
            self.i_sat = v;
        }
        if let Some(&v) = params.get("NSAT") {
            self.n_sat = v;
        }
        if let Some(&v) = params.get("N") {
            self.n_sat = v;
        } // Alias
        self.set_initial_current(params.get("IC").copied().unwrap_or(self.current));
        self
    }

    /// Set initial current
    pub fn set_initial_current(&mut self, current: Value) {
        self.current = current;
        self.voltage_prev = 0.0;
        self.l_eff = self.inductance_at_current(current);
        self.flux = self.l_eff * current;
    }

    /// Set branch index for MNA
    pub fn set_branch_index(&mut self, index: NodeId) {
        self.branch_index = Some(index);
    }

    /// Calculate effective inductance L(I) based on current
    ///
    /// Uses a smooth saturation curve:
    /// L(I) = L_min + (L0 - L_min) / (1 + |I/I_sat|^n)
    pub fn inductance_at_current(&self, current: Value) -> Value {
        let i_normalized = (current / self.i_sat).abs();
        let saturation_factor = 1.0 + i_normalized.powf(self.n_sat);
        self.l_min + (self.l0 - self.l_min) / saturation_factor
    }

    /// Calculate dL/dI (derivative of inductance with respect to current)
    /// Needed for accurate Newton-Raphson convergence
    pub fn dl_di(&self, current: Value) -> Value {
        let i_abs = current.abs();
        if i_abs < 1e-12 {
            return 0.0; // At zero current, derivative is zero
        }

        let i_norm = i_abs / self.i_sat;
        let i_norm_n = i_norm.powf(self.n_sat);
        let denom = 1.0 + i_norm_n;

        // d/dI [ 1/(1 + |I/Isat|^n) ] = -n * |I/Isat|^(n-1) * sign(I) / (Isat * (1 + |I/Isat|^n)^2)

        -(self.l0 - self.l_min) * self.n_sat * i_norm.powf(self.n_sat - 1.0) * current.signum()
            / (self.i_sat * denom * denom)
    }

    /// Calculate equivalent resistance for trapezoidal integration
    /// Using current effective inductance
    pub fn req(&self, dt: Value) -> Value {
        2.0 * self.l_eff / dt
    }

    /// Calculate voltage across inductor: v = L*di/dt + i*dL/dt
    /// For saturable inductor: v = d(L*i)/dt = L*di/dt + i*dL/di*di/dt = (L + i*dL/di)*di/dt
    pub fn incremental_inductance(&self, current: Value) -> Value {
        let l = self.inductance_at_current(current);
        let dl_di = self.dl_di(current);
        // Incremental inductance: L_inc = L + I * dL/dI
        l + current * dl_di
    }

    /// Get current flux
    pub fn flux(&self) -> Value {
        self.flux
    }

    /// Get current through inductor
    pub fn current(&self) -> Value {
        self.current
    }

    /// Get effective inductance
    pub fn effective_inductance(&self) -> Value {
        self.l_eff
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
        let Some(branch) = self.branch_index else {
            return Err(format!(
                "Saturable inductor '{}' cannot be stamped before its MNA branch index is assigned",
                self.name
            ));
        };

        // Use incremental inductance for better convergence
        let l_inc = self.incremental_inductance(self.current);
        let req = 2.0 * l_inc.max(self.l_min) / dt;

        // MNA stamp for inductor (treated as voltage source with series resistance)
        // Row for branch current equation: v+ - v- - req*i = veq
        matrix.stamp(branch, self.node_pos, 1.0);
        matrix.stamp(branch, self.node_neg, -1.0);
        matrix.stamp(branch, branch, -req);

        // Node equations: current contribution
        matrix.stamp(self.node_pos, branch, 1.0);
        matrix.stamp(self.node_neg, branch, -1.0);

        // Linearize Φ(i) at the trial current. The accepted flux and voltage
        // stay fixed during Newton iterations, including a retried step.
        let trial_flux = self.inductance_at_current(self.current) * self.current;
        let veq = 2.0 * (trial_flux - self.flux) / dt - req * self.current - self.voltage_prev;
        matrix.stamp_rhs(branch, veq);
        Ok(())
    }
}

impl DynamicDevice for SaturableInductor {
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

        self.flux += (dt / 2.0) * (v + self.voltage_prev);
        // A full MNA solution already contains the accepted current. For
        // node-only callers recover it from the same linearized equation.
        self.current = match self
            .branch_index
            .and_then(|b| b.checked_sub(1))
            .and_then(|i| voltages.get(i))
        {
            Some(&solved) => solved,
            None => {
                let trial_flux = self.inductance_at_current(self.current) * self.current;
                let slope = self.incremental_inductance(self.current).max(self.l_min);
                self.current + (self.flux - trial_flux) / slope
            }
        };
        self.l_eff = self.inductance_at_current(self.current);
        self.voltage_prev = v;
    }
}

impl NonlinearDevice for SaturableInductor {
    fn update(&mut self, voltages: &[Value]) {
        let branch = self.branch_index.unwrap_or(0);
        if branch > 0 && branch <= voltages.len() {
            self.current = voltages[branch - 1];
        }

        // Update effective inductance
        self.l_eff = self.inductance_at_current(self.current);
    }

    fn stamp_nonlinear(
        &self,
        _voltages: &[Value],
        _matrix: &mut impl MatrixStamper,
        _rhs: &mut [Value],
    ) {
        // The nonlinear stamp handles the current-dependent inductance
        // This is used during Newton-Raphson iteration within a timestep

        // Note: Most of the stamping is done in stamp_transient
        // This method can be used for additional nonlinear corrections if needed
    }

    fn is_converged(&self, _criteria: NonlinearConvergenceCriteria) -> bool {
        // Convergence is typically checked globally
        // But we can add inductor-specific checks if needed
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Branch {
        slope: Value,
        rhs: Value,
    }

    impl MatrixStamper for Branch {
        fn stamp(&mut self, r: NodeId, c: NodeId, x: Value) {
            if (r, c) == (2, 2) {
                self.slope += x;
            }
        }
        fn stamp_rhs(&mut self, row: NodeId, x: Value) {
            assert_eq!(row, 2);
            self.rhs += x;
        }
    }

    #[test]
    fn saturable_branch_preserves_initial_current_and_integrates_flux() {
        for l_min in [1., 0.5] {
            for initial in [1., -1.] {
                let mut l = SaturableInductor::new("L1".into(), 1, 0, 1.)
                    .with_params(&[("IC".into(), initial), ("LMIN".into(), l_min)].into());
                l.set_branch_index(2);
                let phi = |i: Value| i * (l_min + (1. - l_min) / (1. + i * i));
                let mut previous_v = 0.;
                let mut previous_flux = phi(initial);
                for (dt, target) in [(1., initial), (0.5, 0.25), (0.25, -0.5)] {
                    let v = 2. * (phi(target) - previous_flux) / dt - previous_v;
                    // An abandoned Newton candidate cannot change accepted history.
                    l.update(&[v, 3.]);
                    l.update(&[v, target]);
                    let mut row = Branch::default();
                    l.try_stamp_transient(&[], dt, &mut row, &mut []).unwrap();
                    let i = (row.rhs - v) / row.slope;
                    assert!((i - target).abs() < 1e-12);
                    l.step(&[v, i], dt);
                    assert!((l.flux() - phi(target)).abs() < 1e-12);
                    assert!((l.current() - target).abs() < 1e-12);
                    previous_flux = phi(target);
                    previous_v = v;
                }
            }
        }
    }
}
