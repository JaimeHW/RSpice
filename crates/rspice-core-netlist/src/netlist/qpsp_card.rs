//! Authored quasi-periodic scattering card; numerical defaults are resolved by the engine.
use super::{FreqVariation, QpacSweep};
use crate::Value;

/// The sideband vectors a `.QPSP` card reports.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum QpspCardLattices {
    /// No `LATTICES=`: the all-zero sideband alone.
    #[default]
    Zero,
    /// `LATTICES=((k1,k2,...),...)`, in the authored order.
    Listed(Vec<Vec<i32>>),
    /// `LATTICES=ALL`: every sideband the `.QPSS` lattice keeps.
    All,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct QpspCard {
    pub sweep: QpacSweep,
    /// `PORTS=(n,...)`: declared port numbers in report order; empty reports
    /// every port the circuit declares, in number order.
    pub ports: Vec<usize>,
    pub lattices: QpspCardLattices,
    pub linear_solver: Option<String>,
    pub krylov_restart: Option<usize>,
    pub krylov_cycles: Option<usize>,
    pub linear_tolerance: Option<Value>,
    pub current_absolute_tolerance: Option<Value>,
    pub voltage_absolute_tolerance: Option<Value>,
}

impl QpspCard {
    /// Render authored fields without rounding numeric values or inserting
    /// numerical defaults. Validate public AST values at the engine boundary.
    pub fn to_spice(&self) -> String {
        let sweep = match &self.sweep {
            QpacSweep::Generated(s) => format!(
                "{} {} {} {}",
                match s.variation {
                    FreqVariation::Lin => "LIN",
                    FreqVariation::Dec => "DEC",
                    FreqVariation::Oct => "OCT",
                },
                s.points,
                s.start_freq,
                s.stop_freq
            ),
            QpacSweep::Explicit(values) => format!("LIST=({})", list(values)),
        };
        let mut fields = vec![format!(".QPSP {sweep}")];
        if !self.ports.is_empty() {
            fields.push(format!("PORTS=({})", list(&self.ports)));
        }
        match &self.lattices {
            QpspCardLattices::Zero => {}
            QpspCardLattices::Listed(tuples) => fields.push(format!(
                "LATTICES=({})",
                tuples
                    .iter()
                    .map(|tuple| format!("({})", list(tuple)))
                    .collect::<Vec<_>>()
                    .join(",")
            )),
            QpspCardLattices::All => fields.push("LATTICES=ALL".into()),
        }
        if let Some(method) = &self.linear_solver {
            fields.push(format!("SOLVER={method}"));
        }
        for (key, value) in [
            ("KRYLOVRESTART", self.krylov_restart),
            ("KRYLOVCYCLES", self.krylov_cycles),
        ] {
            if let Some(value) = value {
                fields.push(format!("{key}={value}"));
            }
        }
        for (key, value) in [
            ("LINEARTOL", self.linear_tolerance),
            ("IABSTOL", self.current_absolute_tolerance),
            ("VABSTOL", self.voltage_absolute_tolerance),
        ] {
            if let Some(value) = value {
                fields.push(format!("{key}={value}"));
            }
        }
        fields.join(" ")
    }
}

fn list<T: ToString>(values: &[T]) -> String {
    values
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",")
}
