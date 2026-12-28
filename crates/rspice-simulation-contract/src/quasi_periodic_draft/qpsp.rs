//! Lossless QPSP editor buffers and one validated specification boundary.
use crate::analysis_spec::{AnalysisSpec, QpspControls};
use crate::config::FrequencySweep;
use crate::drafts::FrequencySweepDraft;
use crate::drafts::parse::{
    parse_i32_tuple, parse_nonnegative, parse_positive, parse_positive_usize,
};
use crate::field_refusal::{FieldRefusal, Refusals, first_reason};
use crate::periodic_network_draft::PeriodicNetworkNoiseDraft;
use rspice_core::analysis::quasi_periodic::{
    QuasiPeriodicAcConfig, QuasiPeriodicLinearConfig, QuasiPeriodicLinearMethod,
};
use rspice_core::engine::{QpspLattices, QpspNoiseReference};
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
    /// Report the mixed-mode matrix: the reported ports paired in report
    /// order, as PSP pairs its ports.
    pub mixed_mode: bool,
    /// Report the reported channels' noise-wave correlations.
    pub noise_parameters: bool,
    /// The noise parameters' channels and temperatures, in PSP's rows; each
    /// sideband is one signed integer per QPSS tone.
    pub noise: PeriodicNetworkNoiseDraft,
}

/// PSP's noise rows with a QPSP's sidebands: the all-zero sideband.
fn default_noise() -> PeriodicNetworkNoiseDraft {
    PeriodicNetworkNoiseDraft {
        input_sideband: "0, 0".into(),
        output_sideband: "0, 0".into(),
        ..PeriodicNetworkNoiseDraft::default()
    }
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
            mixed_mode: false,
            noise_parameters: false,
            noise: default_noise(),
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

    /// The two channels the noise parameters are read between, and their
    /// temperatures, when the form asks for noise parameters. An all-zero
    /// sideband is written as no sideband, so it holds for any tone count.
    pub fn noise_reference(&self) -> Result<Option<QpspNoiseReference>, String> {
        let mut refused = Refusals::default();
        let reference = self.read_noise_reference(&mut refused);
        refused.first(reference)
    }

    /// The noise reference the noise rows hold, each refusal kept in
    /// `refused` at the row it is about.
    fn read_noise_reference(&self, refused: &mut Refusals) -> Option<QpspNoiseReference> {
        if !self.noise_parameters || !self.noise.report_parameters {
            return None;
        }
        let mut rows = Refusals::default();
        let tuple = |text: &str, field: &str| {
            parse_i32_tuple(
                text.trim().trim_start_matches('(').trim_end_matches(')'),
                field,
            )
        };
        let input_port = rows.read(
            "Noise input port",
            parse_positive_usize(&self.noise.input_port, "noise input port"),
        );
        let output_port = rows.read(
            "Noise output port",
            parse_positive_usize(&self.noise.output_port, "noise output port"),
        );
        let input = rows.read(
            "Noise input sideband",
            tuple(&self.noise.input_sideband, "noise input sideband"),
        );
        let output = rows.read(
            "Noise output sideband",
            tuple(&self.noise.output_sideband, "noise output sideband"),
        );
        let reference_temperature_kelvin = rows.read(
            "Reference temperature (K)",
            parse_positive(
                &self.noise.reference_temperature,
                "noise reference temperature",
            ),
        );
        let termination_temperature_kelvin = rows.read(
            "Unused-channel temperature (K)",
            parse_nonnegative(
                &self.noise.termination_temperature,
                "unused-channel temperature",
            ),
        );
        let image = (!self.noise.image_sideband.trim().is_empty()).then(|| {
            rows.read(
                "DSB image sideband (optional)",
                tuple(&self.noise.image_sideband, "DSB image sideband"),
            )
        });
        if !rows.is_empty() {
            refused.extend(rows.into_vec());
            return None;
        }
        // A sideband with another tone count than the input's is refused at
        // its own row.
        for (label, arity) in [
            ("Noise output sideband", Some(output.len())),
            (
                "DSB image sideband (optional)",
                image.as_ref().map(Vec::len),
            ),
        ] {
            if arity.is_some_and(|arity| arity != input.len()) {
                rows.refuse(
                    label,
                    "the noise sidebands need one integer per QPSS tone, the same number in each",
                );
            }
        }
        let listed = self.port_numbers().map_or(0, |ports| ports.len());
        for (label, port) in [
            ("Noise input port", input_port),
            ("Noise output port", output_port),
        ] {
            if listed > 0 && port > listed {
                rows.refuse(
                    label,
                    format!(
                        "the {} is past the {listed} ports listed; count the listed ports from 1",
                        label.to_lowercase()
                    ),
                );
            }
        }
        let zero = |tuple: &[i32]| tuple.iter().all(|k| *k == 0);
        let same = |left: &[i32], right: &[i32]| (zero(left) && zero(right)) || left == right;
        if input_port == output_port && same(&input, &output) {
            rows.refuse(
                "Noise output port",
                "the noise input and output are the same channel; choose another output port or \
                 output sideband",
            );
        }
        if let Some(image) = &image {
            if same(image, &input) {
                rows.refuse(
                    "DSB image sideband (optional)",
                    "the DSB image sideband is the noise input's own sideband; choose another",
                );
            } else if input_port == output_port && same(image, &output) {
                rows.refuse(
                    "DSB image sideband (optional)",
                    "the DSB image sideband is the noise output's channel; choose another",
                );
            }
        }
        if !rows.is_empty() {
            refused.extend(rows.into_vec());
            return None;
        }
        let lattice = |tuple: Vec<i32>| (!zero(&tuple)).then_some(tuple);
        Some(QpspNoiseReference {
            input_port,
            output_port,
            input_lattice: lattice(input),
            output_lattice: lattice(output),
            reference_temperature_kelvin,
            termination_temperature_kelvin,
            terminations_at_ports: false,
            image_lattice: image,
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
                    refused.read(
                        "Start",
                        super::frequency(&self.sweep.start, "QPSP start frequency"),
                    ),
                    refused.read(
                        "Stop",
                        super::frequency(&self.sweep.stop, "QPSP stop frequency"),
                    ),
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
                        .map(|v| super::frequency(v, "QPSP offset"))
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
            mixed_mode: self.mixed_mode,
            noise_correlations: self.noise_parameters,
            noise_reference: None,
        };
        let ports = refused.read("Ports", self.port_numbers());
        let lattices = if self.sideband_selection == QpspSidebandSelection::Listed {
            refused.read("Sidebands, one per line", self.sidebands())
        } else {
            self.sidebands().unwrap_or(QpspLattices::Zero)
        };
        if self.mixed_mode && !refused.holds("Ports") && !ports.len().is_multiple_of(2) {
            refused.refuse(
                "Mixed-mode matrix",
                "the mixed-mode matrix pairs the listed ports in order; list an even number of \
                 ports",
            );
        }
        let controls = QpspControls {
            noise_reference: self.read_noise_reference(&mut refused),
            ..controls
        };
        let spec = AnalysisSpec::Qpsp {
            start_freq,
            stop_freq,
            points_per_unit,
            sweep,
            ports,
            lattices,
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
    fn port_noise_and_mixed_mode_are_read_from_psps_rows() {
        let mut draft = QuasiPeriodicSParameterDraft {
            mixed_mode: true,
            noise_parameters: true,
            ..QuasiPeriodicSParameterDraft::default()
        };
        draft.noise.report_parameters = true;
        draft.noise.output_port = "3".into();
        draft.noise.output_sideband = "(1, -1)".into();
        draft.noise.image_sideband = "-1, 1".into();
        draft.noise.termination_temperature = "0".into();
        let AnalysisSpec::Qpsp { controls, .. } = draft.to_spec().unwrap() else {
            panic!("a QPSP draft makes a QPSP specification");
        };
        assert!(controls.mixed_mode && controls.noise_correlations);
        assert_eq!(
            controls.noise_reference,
            Some(QpspNoiseReference {
                input_port: 1,
                output_port: 3,
                input_lattice: None,
                output_lattice: Some(vec![1, -1]),
                reference_temperature_kelvin: 290.0,
                termination_temperature_kelvin: 0.0,
                terminations_at_ports: false,
                image_lattice: Some(vec![-1, 1]),
            })
        );
        // Noise correlations alone name no channels.
        draft.noise.report_parameters = false;
        let AnalysisSpec::Qpsp { controls, .. } = draft.to_spec().unwrap() else {
            panic!("a QPSP draft makes a QPSP specification");
        };
        assert!(controls.noise_correlations && controls.noise_reference.is_none());
    }

    #[test]
    fn port_noise_and_mixed_mode_refusals_say_what_to_change() {
        let refusal = |change: fn(&mut QuasiPeriodicSParameterDraft)| {
            let mut draft = QuasiPeriodicSParameterDraft {
                noise_parameters: true,
                ..QuasiPeriodicSParameterDraft::default()
            };
            draft.noise.report_parameters = true;
            change(&mut draft);
            draft.to_spec().unwrap_err()
        };
        for (change, expected) in [
            (
                (|draft| {
                    draft.mixed_mode = true;
                    draft.ports = "1, 2, 3".into();
                }) as fn(&mut QuasiPeriodicSParameterDraft),
                "the mixed-mode matrix pairs the listed ports in order; list an even number of \
                 ports",
            ),
            (
                |draft| draft.noise.output_port = "1".into(),
                "the noise input and output are the same channel; choose another output port or \
                 output sideband",
            ),
            (
                |draft| draft.noise.image_sideband = "0, 0".into(),
                "the DSB image sideband is the noise input's own sideband; choose another",
            ),
            (
                |draft| draft.ports = "1".into(),
                "the noise output port is past the 1 ports listed; count the listed ports from 1",
            ),
            (
                |draft| draft.noise.output_sideband = "1, 0, 0".into(),
                "the noise sidebands need one integer per QPSS tone, the same number in each",
            ),
            (
                |draft| draft.noise.input_sideband = "1".into(),
                "noise input sideband must contain at least two integers",
            ),
            (
                |draft| draft.noise.reference_temperature = "0".into(),
                "noise reference temperature must be greater than zero",
            ),
        ] {
            assert_eq!(refusal(change), expected);
        }
    }

    #[test]
    fn each_noise_and_mixed_mode_refusal_stands_at_its_row() {
        let at = |change: fn(&mut QuasiPeriodicSParameterDraft)| {
            let mut draft = QuasiPeriodicSParameterDraft {
                noise_parameters: true,
                ..QuasiPeriodicSParameterDraft::default()
            };
            draft.noise.report_parameters = true;
            change(&mut draft);
            draft
                .field_refusals()
                .iter()
                .map(|refusal| refusal.field)
                .collect::<Vec<_>>()
        };
        for (change, fields) in [
            (
                (|draft| {
                    draft.mixed_mode = true;
                    draft.ports = "1, 2, 3".into();
                }) as fn(&mut QuasiPeriodicSParameterDraft),
                vec![Some("Mixed-mode matrix")],
            ),
            (
                |draft| draft.noise.input_port = "first".into(),
                vec![Some("Noise input port")],
            ),
            (
                |draft| draft.noise.output_port = "1".into(),
                vec![Some("Noise output port")],
            ),
            (
                |draft| draft.ports = "1".into(),
                vec![Some("Noise output port")],
            ),
            (
                |draft| draft.noise.input_sideband = "1".into(),
                vec![Some("Noise input sideband")],
            ),
            (
                |draft| draft.noise.output_sideband = "1, 0, 0".into(),
                vec![Some("Noise output sideband")],
            ),
            (
                |draft| draft.noise.reference_temperature = "0".into(),
                vec![Some("Reference temperature (K)")],
            ),
            (
                |draft| draft.noise.termination_temperature = "-1".into(),
                vec![Some("Unused-channel temperature (K)")],
            ),
            (
                |draft| draft.noise.image_sideband = "0, 0".into(),
                vec![Some("DSB image sideband (optional)")],
            ),
            (
                |draft| {
                    draft.noise.input_sideband = "1".into();
                    draft.noise.reference_temperature = "cold".into();
                },
                vec![
                    Some("Noise input sideband"),
                    Some("Reference temperature (K)"),
                ],
            ),
        ] {
            assert_eq!(at(change), fields);
        }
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
