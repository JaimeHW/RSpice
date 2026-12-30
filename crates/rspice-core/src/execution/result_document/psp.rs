//! Periodic S-parameters: a `.PSP` around a shooting steady state, or an
//! `.HBSP` around a harmonic-balance one.
//!
//! The payload keeps every reported port at every sideband of the window,
//! the intrinsic noise waves when the card computes them, and the noise
//! parameters when it asks for them. The primary series are a projection of
//! it, and a document read back is checked to carry exactly that projection.
use super::*;
use crate::Complex64;
use crate::analysis::s_param::{PeriodicPortNoiseParameters, PeriodicPortNoiseReference};
use crate::engine::PspAnalysisResult;

const LOCATION: &str = "periodic S-parameter result";

/// One reported port: its number, its terminals and the reference the
/// scattering is referred to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PspPortRecord {
    pub number: usize,
    pub node_pos: String,
    pub node_neg: String,
    pub reference_ohm: f64,
}

/// The two-port noise parameters at one offset.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PspNoisePoint {
    /// Equivalent noise resistance, in ohms, against the input port's
    /// reference.
    pub noise_resistance_ohm: f64,
    /// Single-sideband noise factor from a matched source.
    pub noise_factor: f64,
    pub minimum_noise_factor: f64,
    /// The source reflection that gives the minimum noise factor.
    pub optimum_source_reflection: Complex64,
    /// Double-sideband noise factor, when the reference names an image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub double_sideband_noise_factor: Option<f64>,
}

/// The noise parameters a card asks for, and their value at each offset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PspNoiseRecord {
    pub reference: PeriodicPortNoiseReference,
    pub points: Vec<PspNoisePoint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PspPayload {
    /// The steady state's fundamental: sideband k is at offset + k times it.
    pub fundamental_hz: f64,
    pub sideband_min: i32,
    pub sideband_max: i32,
    /// Reported ports, in report order.
    pub ports: Vec<PspPortRecord>,
    pub offsets_hz: Vec<f64>,
    /// One row-major square matrix per offset. Channel `p * bands + b` is
    /// port `p` at sideband `sideband_min + b`, and entry
    /// `output * channels + input` is the wave leaving `output` for a unit
    /// wave entering `input`.
    pub scattering: Vec<Vec<Complex64>>,
    /// The intrinsic noise waves' correlations, in W/Hz, without the ports'
    /// own terminations, in the channel order of `scattering`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noise_correlations: Option<Vec<Vec<Complex64>>>,
    /// Beside every matrix of `noise_correlations`, one matrix for each port:
    /// what its termination adds to that matrix from the solved sidebands
    /// that are not reported, for one watt per hertz entering at each.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreported_terminations: Option<Vec<Vec<Vec<Complex64>>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noise_parameters: Option<PspNoiseRecord>,
    /// The sidebands solved to report these, and why no more. Absent on
    /// older documents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversion_solve: Option<crate::analysis::pac::ConversionSolve>,
}

impl PspPayload {
    /// The payload of an engine result.
    pub fn from_result(result: &PspAnalysisResult) -> Self {
        let bands =
            usize::try_from(i64::from(result.sideband_max) - i64::from(result.sideband_min) + 1)
                .unwrap_or(0);
        let channels = result.ports.len() * bands;
        // A matrix of another size keeps no entries, which `validate`
        // refuses.
        let row_major = |rows: &Vec<Vec<Complex64>>| {
            if rows.len() == channels && rows.iter().all(|row| row.len() == channels) {
                rows.concat()
            } else {
                Vec::new()
            }
        };
        Self {
            fundamental_hz: result.fundamental_freq,
            sideband_min: result.sideband_min,
            sideband_max: result.sideband_max,
            ports: result
                .ports
                .iter()
                .map(|port| PspPortRecord {
                    number: port.number,
                    node_pos: port.node_pos.clone(),
                    node_neg: port.node_neg.clone(),
                    reference_ohm: port.z0,
                })
                .collect(),
            offsets_hz: result.data.iter().map(|matrix| matrix.frequency).collect(),
            scattering: result
                .data
                .iter()
                .map(|matrix| {
                    if matrix.num_ports() != channels {
                        return Vec::new();
                    }
                    (1..=channels)
                        .flat_map(|row| (1..=channels).map(move |column| matrix.get(row, column)))
                        .collect()
                })
                .collect(),
            noise_correlations: result.noise.as_ref().map(|points| {
                points
                    .iter()
                    .map(|point| row_major(&point.wave_correlation))
                    .collect()
            }),
            unreported_terminations: result.noise.as_ref().map(|points| {
                points
                    .iter()
                    .map(|point| {
                        point
                            .unreported_terminations
                            .iter()
                            .map(row_major)
                            .collect()
                    })
                    .collect()
            }),
            noise_parameters: result
                .noise_parameters
                .as_ref()
                .map(|noise| PspNoiseRecord {
                    reference: noise.reference.clone(),
                    points: noise.points.iter().map(noise_point).collect(),
                }),
            conversion_solve: result.conversion_solve,
        }
    }

    /// Sidebands in the window.
    pub fn bands(&self) -> usize {
        usize::try_from(i64::from(self.sideband_max) - i64::from(self.sideband_min) + 1)
            .unwrap_or(0)
    }

    /// Wave channels per matrix: reported ports times sidebands.
    pub fn channels(&self) -> usize {
        self.ports.len() * self.bands()
    }

    /// The `[k=+1,m=-1]` a trace between two sidebands carries: nothing
    /// between the zero sidebands.
    fn sideband_suffix(&self, output_band: usize, input_band: usize) -> String {
        let sideband = |band: usize| self.sideband_min + band as i32;
        let (k, m) = (sideband(output_band), sideband(input_band));
        if k == 0 && m == 0 {
            String::new()
        } else {
            format!("[k={k:+},m={m:+}]")
        }
    }

    /// A coefficient's trace name: `S21` between the zero sidebands, and
    /// `S21[k=+1,m=-1]` for the wave leaving at sideband k for one entering
    /// at m. Ports are one-based report positions, joined by `_` past nine.
    pub fn trace_name(
        &self,
        output: usize,
        output_band: usize,
        input: usize,
        input_band: usize,
    ) -> String {
        let pair = if self.ports.len() > 9 {
            format!("{}_{}", output + 1, input + 1)
        } else {
            format!("{}{}", output + 1, input + 1)
        };
        format!("S{pair}{}", self.sideband_suffix(output_band, input_band))
    }

    /// A noise correlation's trace name, `Cw2_1` or `Cw2_1[k=+1,m=+0]`.
    pub fn noise_trace_name(
        &self,
        output: usize,
        output_band: usize,
        input: usize,
        input_band: usize,
    ) -> String {
        format!(
            "Cw{}_{}{}",
            output + 1,
            input + 1,
            self.sideband_suffix(output_band, input_band)
        )
    }

    /// The entry of a channel pair in a row-major matrix.
    pub fn entry(
        &self,
        output: usize,
        output_band: usize,
        input: usize,
        input_band: usize,
    ) -> usize {
        let bands = self.bands();
        (output * bands + output_band) * self.channels() + input * bands + input_band
    }

    pub(super) fn value_count(&self) -> usize {
        numeric_count::count(self)
    }

    pub(super) fn validate(&self, abort: &dyn AbortSignal) -> Result<(), ResultDocumentError> {
        check_abort(abort)?;
        self.check()
            .map_err(|detail| ResultDocumentError::Malformed {
                location: LOCATION,
                detail,
            })
    }

    fn check(&self) -> Result<(), String> {
        if self.sideband_max < self.sideband_min {
            return Err("the sideband window is empty".into());
        }
        if !self.fundamental_hz.is_finite() || self.fundamental_hz <= 0.0 {
            return Err("the fundamental is not a positive frequency".into());
        }
        if let Some(solve) = self.conversion_solve {
            solve.validate(self.sideband_min, self.sideband_max)?;
        }
        if self.ports.is_empty() {
            return Err("no port is reported".into());
        }
        if let Some(port) = self
            .ports
            .iter()
            .find(|port| !port.reference_ohm.is_finite() || port.reference_ohm <= 0.0)
        {
            return Err(format!(
                "port {} has no positive reference resistance",
                port.number
            ));
        }
        if self.offsets_hz.iter().any(|offset| !offset.is_finite()) {
            return Err("an offset is not finite".into());
        }
        let squares = self.channels() * self.channels();
        let shaped = |name: &str, matrices: &[Vec<Complex64>], count: usize, of: &str| {
            if matrices.len() != count {
                return Err(format!(
                    "{} {name} matrices for {count} {of}",
                    matrices.len()
                ));
            }
            if matrices.iter().any(|matrix| matrix.len() != squares) {
                return Err(format!("a {name} matrix does not hold {squares} entries"));
            }
            if matrices
                .iter()
                .flatten()
                .any(|value| !value.re.is_finite() || !value.im.is_finite())
            {
                return Err(format!("a {name} entry is not finite"));
            }
            Ok(())
        };
        let offsets = self.offsets_hz.len();
        shaped("scattering", &self.scattering, offsets, "offsets")?;
        if let Some(correlations) = &self.noise_correlations {
            shaped("noise correlation", correlations, offsets, "offsets")?;
        }
        match (&self.noise_correlations, &self.unreported_terminations) {
            (None, None) => {}
            (Some(_), Some(terminations)) if terminations.len() == offsets => {
                for matrices in terminations {
                    shaped("termination noise", matrices, self.ports.len(), "ports")?;
                }
            }
            _ => {
                return Err(
                    "the terminations' noise is not kept beside every noise correlation matrix"
                        .into(),
                );
            }
        }
        if let Some(noise) = &self.noise_parameters {
            if self.noise_correlations.is_none() {
                return Err("noise parameters are kept without the noise correlations".into());
            }
            noise.reference.validate(
                Some(self.ports.len()),
                self.sideband_min,
                self.sideband_max,
            )?;
            if noise.points.len() != self.offsets_hz.len() {
                return Err(format!(
                    "{} noise parameter points for {} offsets",
                    noise.points.len(),
                    self.offsets_hz.len()
                ));
            }
            if noise.points.iter().any(|point| {
                ![
                    point.noise_resistance_ohm,
                    point.noise_factor,
                    point.minimum_noise_factor,
                    point.optimum_source_reflection.re,
                    point.optimum_source_reflection.im,
                ]
                .iter()
                .chain(point.double_sideband_noise_factor.as_ref())
                .all(|value| value.is_finite())
            }) {
                return Err("a noise parameter is not finite".into());
            }
        }
        Ok(())
    }
}

fn noise_point(parameters: &PeriodicPortNoiseParameters) -> PspNoisePoint {
    let noise = parameters.single_sideband;
    PspNoisePoint {
        noise_resistance_ohm: noise.noise_resistance,
        noise_factor: noise.noise_factor,
        minimum_noise_factor: noise.minimum_noise_factor,
        optimum_source_reflection: noise.optimum_source_reflection,
        double_sideband_noise_factor: parameters.double_sideband_noise_factor,
    }
}

pub(super) fn validate_primary(
    document: &AnalysisResultDocument,
    abort: &dyn AbortSignal,
) -> Result<(), ResultDocumentError> {
    let (ResultPayload::Psp(payload) | ResultPayload::Hbsp(payload)) = document.payload() else {
        return Ok(());
    };
    check_abort(abort)?;
    super::builders::psp::psp_projection(payload)?.validate(document)
}
