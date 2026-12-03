//! Authored independent-phase small-signal card; numerical defaults are resolved by the engine.
use super::{FreqVariation, PeriodicSweep};
use crate::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum QpacSweep {
    Generated(PeriodicSweep),
    Explicit(Vec<Value>),
}

impl Default for QpacSweep {
    fn default() -> Self {
        Self::Explicit(Vec::new())
    }
}

/// Inclusive per-tone bounds, `MINLATTICE=` and `MAXLATTICE=`, on the sideband
/// tuples a `.QPAC` without an output reports.
///
/// Each bound holds one coordinate per tone. A tuple is reported when every
/// coordinate lies between its two bounds and the retained lattice holds it,
/// so a bound wider than the lattice simply reports the whole lattice. A card
/// gives both bounds or neither: as on `.QPNOISE`, one bound alone is refused,
/// so a reader never guesses the missing side.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QpacLatticeBounds {
    pub minimum: Vec<i32>,
    pub maximum: Vec<i32>,
}

impl QpacLatticeBounds {
    /// Whether `tuple` lies inside the bounds in every coordinate.
    pub fn contains(&self, tuple: &[i32]) -> bool {
        tuple.len() == self.minimum.len()
            && tuple.len() == self.maximum.len()
            && tuple
                .iter()
                .zip(self.minimum.iter().zip(&self.maximum))
                .all(|(k, (low, high))| low <= k && k <= high)
    }
}

/// What a `.QPAC` run reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QpacOutput {
    /// `OUT=V(node,reference)` with `OUTLATTICE=`: the differential voltage at
    /// that one tuple, beside every node and branch at the same tuple.
    Named {
        node: String,
        reference: String,
        lattice: Vec<i32>,
    },
    /// Neither keyword: every node voltage and branch current at every
    /// retained sideband tuple, as Spectre's hbac reports them, limited to
    /// `bounds` when the card gives `MINLATTICE=` and `MAXLATTICE=`.
    EverySideband { bounds: Option<QpacLatticeBounds> },
}

impl Default for QpacOutput {
    fn default() -> Self {
        Self::EverySideband { bounds: None }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct QpacCard {
    pub sweep: QpacSweep,
    pub input_source: String,
    pub input_lattice: Vec<i32>,
    pub output: QpacOutput,
    pub magnitude: Option<Value>,
    pub phase_degrees: Option<Value>,
    pub linear_solver: Option<String>,
    pub krylov_restart: Option<usize>,
    pub krylov_cycles: Option<usize>,
    pub linear_tolerance: Option<Value>,
    pub current_absolute_tolerance: Option<Value>,
    pub voltage_absolute_tolerance: Option<Value>,
}

impl QpacCard {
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
        let mut fields = vec![match &self.output {
            QpacOutput::Named {
                node,
                reference,
                lattice,
            } => format!(
                ".QPAC {sweep} SOURCE={} OUT=V({},{}) INLATTICE=({}) OUTLATTICE=({})",
                name(&self.input_source),
                name(node),
                name(reference),
                list(&self.input_lattice),
                list(lattice)
            ),
            QpacOutput::EverySideband { bounds } => {
                let mut card = format!(
                    ".QPAC {sweep} SOURCE={} INLATTICE=({})",
                    name(&self.input_source),
                    list(&self.input_lattice)
                );
                if let Some(bounds) = bounds {
                    card.push_str(&format!(
                        " MINLATTICE=({}) MAXLATTICE=({})",
                        list(&bounds.minimum),
                        list(&bounds.maximum)
                    ));
                }
                card
            }
        }];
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
            ("MAG", self.magnitude),
            ("PHASE", self.phase_degrees),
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

/// A source or node name, quoted as the card's parser reads it back: as
/// written, since a deck name holds no `"`.
fn name(value: &str) -> String {
    format!("\"{value}\"")
}
