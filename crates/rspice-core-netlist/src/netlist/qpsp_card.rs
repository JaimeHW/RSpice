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
    /// `MIXEDMODE=YES`: the reported ports paired in report order, (1,2),
    /// (3,4), …, scatter differential and common waves.
    pub mixed_mode: Option<bool>,
    /// `DONOISE=YES`: the intrinsic noise-wave correlations of the reported
    /// channels.
    pub donoise: Option<bool>,
    /// `NOISEIN=n`: the report position the noise parameters' input is at;
    /// with `MIXEDMODE=YES`, d1, c1, d2, c2, … are 1, 2, 3, 4, ….
    pub noise_input_port: Option<usize>,
    /// `NOISEOUT=n`: the noise parameters' output, counted as `NOISEIN=` is.
    pub noise_output_port: Option<usize>,
    /// `NOISEINLATTICE=(k1,k2,...)`: the input's sideband; absent is the
    /// all-zero sideband.
    pub noise_input_lattice: Option<Vec<i32>>,
    /// `NOISEOUTLATTICE=(k1,k2,...)`: the output's sideband; absent is the
    /// all-zero sideband.
    pub noise_output_lattice: Option<Vec<i32>>,
    /// `IMAGELATTICE=(k1,k2,...)`: a second desired input sideband at the
    /// input port, for the double-sideband noise figure.
    pub image_lattice: Option<Vec<i32>>,
    /// `TREF=`: the source temperature the noise figure refers to, in kelvin.
    pub reference_temperature: Option<Value>,
    /// `TUNUSED=`: the temperature of every other channel's termination, in
    /// kelvin.
    pub unused_temperature: Option<Value>,
    /// `TUNUSED=PORTS`: every other channel's termination at its own port's
    /// noise temperature, and the output port, the load, silent on every
    /// sideband.
    pub unused_at_ports: Option<bool>,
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
        for (key, value) in [("MIXEDMODE", self.mixed_mode), ("DONOISE", self.donoise)] {
            if let Some(value) = value {
                fields.push(format!("{key}={}", if value { "YES" } else { "NO" }));
            }
        }
        for (key, value) in [
            ("NOISEIN", self.noise_input_port),
            ("NOISEOUT", self.noise_output_port),
        ] {
            if let Some(value) = value {
                fields.push(format!("{key}={value}"));
            }
        }
        for (key, tuple) in [
            ("NOISEINLATTICE", &self.noise_input_lattice),
            ("NOISEOUTLATTICE", &self.noise_output_lattice),
            ("IMAGELATTICE", &self.image_lattice),
        ] {
            if let Some(tuple) = tuple {
                fields.push(format!("{key}=({})", list(tuple)));
            }
        }
        for (key, value) in [
            ("TREF", self.reference_temperature),
            ("TUNUSED", self.unused_temperature),
        ] {
            if let Some(value) = value {
                fields.push(format!("{key}={value}"));
            }
        }
        if self.unused_at_ports == Some(true) {
            fields.push("TUNUSED=PORTS".into());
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
