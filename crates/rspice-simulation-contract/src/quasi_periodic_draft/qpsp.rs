//! Lossless QPSP editor buffers and one validated specification boundary.
use crate::analysis_spec::{AnalysisSpec, QpspControls};
use crate::config::FrequencySweep;
use crate::drafts::FrequencySweepDraft;
use crate::drafts::parse::{parse_i32_tuple, parse_positive_usize};
use crate::field_refusal::{FieldRefusal, Refusals, first_reason};
use rspice_core::analysis::quasi_periodic::{
    QuasiPeriodicAcConfig, QuasiPeriodicLinearConfig, QuasiPeriodicLinearMethod,
};
use rspice_core::engine::QpspLattices;
use serde::{Deserialize, Serialize};

/// Which sidebands a QPSP run reports at every port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum QpspSidebandSelection {
    /// The all-zero sideband alone: scattering at the offset itself.
    #[default]
    Zero,
    /// The sidebands listed, in their order.
    Listed,
    /// Every sideband the QPSS keeps.
    All,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct QuasiPeriodicSParameterDraft {
    pub sweep: FrequencySweepDraft,
    pub explicit_offsets: String,
    /// Placed port numbers, separated by commas or spaces; empty reports every
    /// placed port.
    pub ports: String,
    pub sideband_selection: QpspSidebandSelection,
    /// One sideband per line or between semicolons, as `1, -1`.
    pub lattices: String,
    pub linear_method: QuasiPeriodicLinearMethod,
    pub krylov_restart: String,
    pub krylov_cycles: String,
    pub linear_tolerance: String,
    pub current_absolute_tolerance: String,
    pub voltage_absolute_tolerance: String,
}

impl Default for QuasiPeriodicSParameterDraft {
    fn default() -> Self {
        Self {
            sweep: FrequencySweepDraft::default(),
            explicit_offsets: String::new(),
            ports: String::new(),
            sideband_selection: QpspSidebandSelection::Zero,
            lattices: "0, 0\n1, 0\n-1, 0".into(),
            linear_method: QuasiPeriodicLinearMethod::Auto,
            krylov_restart: "32".into(),
            krylov_cycles: "20".into(),
            linear_tolerance: "1e-10".into(),
            current_absolute_tolerance: "1e-12".into(),
            voltage_absolute_tolerance: "1e-9".into(),
        }
    }
}

fn value(text: &str, field: &str) -> Result<f64, String> {
    let value =
        crate::options::parse_si_value(text).map_err(|e| format!("invalid {field}: {e}"))?;
    if !value.is_finite() {
        return Err(format!("{field} must be finite"));
    }
    Ok(value)
}

impl QuasiPeriodicSParameterDraft {
    /// The placed port numbers the run reports, in the order written.
    pub fn port_numbers(&self) -> Result<Vec<usize>, String> {
        self.ports
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|v| !v.is_empty())
            .map(|v| {
                v.parse::<usize>()
                    .ok()
                    .filter(|number| *number > 0)
                    .ok_or_else(|| format!("QPSP port {v} is not a port number"))
            })
            .collect()
    }

    /// The sidebands the run reports.
    pub fn sidebands(&self) -> Result<QpspLattices, String> {
        Ok(match self.sideband_selection {
            QpspSidebandSelection::Zero => QpspLattices::Zero,
            QpspSidebandSelection::All => QpspLattices::All,
            QpspSidebandSelection::Listed => {
                let tuples = self
                    .lattices
                    .split([';', '\n'])
                    .map(|v| v.trim().trim_start_matches('(').trim_end_matches(')'))
                    .filter(|v| !v.trim().is_empty())
                    .map(|v| parse_i32_tuple(v, "QPSP sideband"))
                    .collect::<Result<Vec<_>, _>>()?;
                if tuples.is_empty() {
                    return Err("list at least one QPSP sideband".into());
                }
                QpspLattices::Listed(tuples)
            }
        })
    }

    pub fn to_spec(&self) -> Result<AnalysisSpec, String> {
        self.read_spec().map_err(first_reason)
    }

    /// Every refusal of these settings, each at the row of the form that
    /// holds it.
    #[must_use]
    pub fn field_refusals(&self) -> Vec<FieldRefusal> {
        self.read_spec().err().unwrap_or_default()
    }

    /// What these settings hold, or every refusal of them.
    fn read_spec(&self) -> Result<AnalysisSpec, Vec<FieldRefusal>> {
        let mut refused = Refusals::default();
        let (start_freq, stop_freq, points_per_unit, sweep, explicit_offsets) =
            if self.explicit_offsets.trim().is_empty() {
                (
                    refused.read("Start", value(&self.sweep.start, "QPSP start frequency")),
                    refused.read("Stop", value(&self.sweep.stop, "QPSP stop frequency")),
                    refused.read(
                        crate::field_refusal::sweep_point_label(self.sweep.sweep),
                        parse_positive_usize(&self.sweep.points, "QPSP frequency points"),
                    ),
                    match self.sweep.sweep {
                        0 => FrequencySweep::Decade,
                        1 => FrequencySweep::Octave,
                        2 => FrequencySweep::Linear,
                        _ => {
                            refused.refuse("Spacing", "QPSP frequency sweep mode is invalid");
                            FrequencySweep::Linear
                        }
                    },
                    None,
                )
            } else {
                let offsets = refused.read(
                    "Explicit offsets (Hz, optional)",
                    self.explicit_offsets
                        .split(|c: char| c == ',' || c.is_whitespace())
                        .filter(|v| !v.is_empty())
                        .map(|v| value(v, "QPSP offset"))
                        .collect::<Result<Vec<_>, _>>(),
                );
                (0.0, 0.0, 1, FrequencySweep::Linear, Some(offsets))
            };
        let defaults = QuasiPeriodicLinearConfig::default();
        let iterative = self.linear_method != QuasiPeriodicLinearMethod::Direct;
        let controls = QpspControls {
            explicit_offsets,
            solver: QuasiPeriodicAcConfig {
                linear: QuasiPeriodicLinearConfig {
                    method: self.linear_method,
                    restart: if iterative {
                        refused.read(
                            "Krylov restart vectors",
                            parse_positive_usize(&self.krylov_restart, "QPSP Krylov restart"),
                        )
                    } else {
                        defaults.restart
                    },
                    max_cycles: if iterative {
                        refused.read(
                            "Krylov restart cycles",
                            parse_positive_usize(&self.krylov_cycles, "QPSP Krylov cycles"),
                        )
                    } else {
                        defaults.max_cycles
                    },
                    relative_tolerance: refused.read(
                        "Relative equation tolerance",
                        value(&self.linear_tolerance, "QPSP relative tolerance"),
                    ),
                },
                current_absolute_tolerance: refused.read(
                    "Absolute current tolerance (A)",
                    value(&self.current_absolute_tolerance, "QPSP current tolerance"),
                ),
                voltage_absolute_tolerance: refused.read(
                    "Absolute voltage tolerance (V)",
                    value(&self.voltage_absolute_tolerance, "QPSP voltage tolerance"),
                ),
            },
        };
        let spec = AnalysisSpec::Qpsp {
            start_freq,
            stop_freq,
            points_per_unit,
            sweep,
            ports: refused.read("Ports", self.port_numbers()),
            lattices: if self.sideband_selection == QpspSidebandSelection::Listed {
                refused.read("Sidebands, one per line", self.sidebands())
            } else {
                self.sidebands().unwrap_or(QpspLattices::Zero)
            },
            controls,
        };
        if refused.is_empty()
            && let Err(reason) = spec.validate()
        {
            refused.refuse_whole(reason);
        }
        refused.finish(spec)
    }

    /// One line for the analysis list: the ports, the sweep and the sidebands.
    pub fn summary(&self) -> String {
        let ports = if self.ports.trim().is_empty() {
            "every port".to_owned()
        } else {
            format!("ports {}", self.ports.trim())
        };
        let sweep = if self.explicit_offsets.trim().is_empty() {
            format!("{}…{}", self.sweep.start, self.sweep.stop)
        } else {
            self.explicit_offsets.trim().to_owned()
        };
        let sidebands = match self.sideband_selection {
            QpspSidebandSelection::Zero => "zero sideband".to_owned(),
            QpspSidebandSelection::All => "every sideband".to_owned(),
            QpspSidebandSelection::Listed => match self.sidebands() {
                Ok(QpspLattices::Listed(tuples)) if tuples.len() == 1 => "1 sideband".to_owned(),
                Ok(QpspLattices::Listed(tuples)) => format!("{} sidebands", tuples.len()),
                _ => "sidebands listed".to_owned(),
            },
        };
        format!("{ports} · {sweep} · {sidebands}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_sidebands_and_ports_are_read_as_written() {
        let draft = QuasiPeriodicSParameterDraft {
            ports: "2, 1".into(),
            sideband_selection: QpspSidebandSelection::Listed,
            lattices: "(0,0)\n1, -1; 0, 1".into(),
            ..QuasiPeriodicSParameterDraft::default()
        };
        let AnalysisSpec::Qpsp {
            ports, lattices, ..
        } = draft.to_spec().unwrap()
        else {
            panic!("a QPSP draft makes a QPSP specification");
        };
        assert_eq!(ports, vec![2, 1]);
        assert_eq!(
            lattices,
            QpspLattices::Listed(vec![vec![0, 0], vec![1, -1], vec![0, 1]])
        );
        assert_eq!(draft.summary(), "ports 2, 1 · 1k…10G · 3 sidebands");
    }

    #[test]
    fn a_port_that_is_not_a_number_and_an_empty_list_are_refused() {
        let draft = QuasiPeriodicSParameterDraft {
            ports: "1, P2".into(),
            ..QuasiPeriodicSParameterDraft::default()
        };
        assert_eq!(
            draft.to_spec().unwrap_err(),
            "QPSP port P2 is not a port number"
        );
        let draft = QuasiPeriodicSParameterDraft {
            sideband_selection: QpspSidebandSelection::Listed,
            lattices: " ; ".into(),
            ..QuasiPeriodicSParameterDraft::default()
        };
        assert_eq!(
            draft.to_spec().unwrap_err(),
            "list at least one QPSP sideband"
        );
    }

    #[test]
    fn the_default_draft_reports_every_port_at_the_zero_sideband() {
        let draft = QuasiPeriodicSParameterDraft::default();
        let AnalysisSpec::Qpsp {
            ports, lattices, ..
        } = draft.to_spec().unwrap()
        else {
            panic!("a QPSP draft makes a QPSP specification");
        };
        assert!(ports.is_empty());
        assert_eq!(lattices, QpspLattices::Zero);
        assert_eq!(draft.summary(), "every port · 1k…10G · zero sideband");
    }

    #[test]
    fn each_wrong_row_is_refused_at_its_row() {
        let draft = QuasiPeriodicSParameterDraft {
            ports: "1, P2".into(),
            sideband_selection: QpspSidebandSelection::Listed,
            lattices: " ; ".into(),
            linear_tolerance: "tight".into(),
            ..QuasiPeriodicSParameterDraft::default()
        };
        assert_eq!(
            draft
                .field_refusals()
                .iter()
                .map(|refusal| refusal.field)
                .collect::<Vec<_>>(),
            vec![
                Some("Relative equation tolerance"),
                Some("Ports"),
                Some("Sidebands, one per line")
            ]
        );
        assert!(
            draft
                .to_spec()
                .unwrap_err()
                .starts_with("invalid QPSP relative tolerance")
        );
    }
}
