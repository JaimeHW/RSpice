//! Primary series beside the complete periodic scattering of a `.PSP` or an
//! `.HBSP`.
use super::quasi_periodic::PrimaryProjection;
use super::*;
use crate::abort_signal::AbortSignal;
use crate::engine::PspAnalysisResult;
use crate::execution::result_document::PspPayload;
use crate::execution::result_document::psp::PspNoisePoint;
use crate::{ResourceKind, ResourceLimitError, ResourceLimits};

const LOCATION: &str = "periodic S-parameter result";

impl AnalysisResultDocument {
    /// Project every reported port and sideband's scattering against the
    /// offset, the noise correlations when the card computes them, and the
    /// noise parameters when it asks for them, around the `.PSS` `parent`.
    pub fn from_psp(
        analysis: AnalysisInstanceId,
        parent: AnalysisInstanceId,
        result: &PspAnalysisResult,
        limits: &ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        periodic_scattering(analysis, parent, result, limits, abort, ResultPayload::Psp)
    }

    /// [`Self::from_psp`], around the `.HB` `parent` of an `.HBSP`.
    pub fn from_hbsp(
        analysis: AnalysisInstanceId,
        parent: AnalysisInstanceId,
        result: &PspAnalysisResult,
        limits: &ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        periodic_scattering(analysis, parent, result, limits, abort, ResultPayload::Hbsp)
    }
}

fn periodic_scattering(
    analysis: AnalysisInstanceId,
    parent: AnalysisInstanceId,
    result: &PspAnalysisResult,
    limits: &ResourceLimits,
    abort: &dyn AbortSignal,
    variant: fn(Box<PspPayload>) -> ResultPayload,
) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
    let payload = PspPayload::from_result(result);
    payload.validate(abort)?;
    let points = payload.offsets_hz.len();
    let channels = payload.channels();
    let matrices = 1 + usize::from(payload.noise_correlations.is_some());
    let parameters = if payload.noise_parameters.is_some() {
        9
    } else {
        0
    };
    let projected = points.saturating_mul(
        1usize
            .saturating_add(
                channels
                    .saturating_mul(channels)
                    .saturating_mul(2)
                    .saturating_mul(matrices),
            )
            .saturating_add(parameters),
    );
    let count = super::super::numeric_count::count(&payload).saturating_add(projected);
    ResourceLimitError::ensure(ResourceKind::ResultValues, count, limits.max_result_values)
        .map_err(ResultDocumentError::ResourceLimit)?;
    Ok(psp_projection(&payload)?.finish(analysis, variant(Box::new(payload)), Some(parent)))
}

fn complex(
    name: &str,
    unit: SignalUnit,
    values: &[Complex64],
) -> Result<ResultSignal, ResultDocumentError> {
    ResultSignal::new(
        analysis_descriptor(
            LOCATION,
            name,
            name,
            unit,
            SignalValueType::Complex,
            values.len(),
        )?,
        None,
        SeriesAvailability::Available,
        SeriesValues::Complex {
            samples: finite_complex_samples(LOCATION, name, values)?,
        },
    )
}

fn real(
    name: &str,
    unit: SignalUnit,
    samples: Vec<Option<f64>>,
) -> Result<ResultSignal, ResultDocumentError> {
    ResultSignal::new(
        analysis_descriptor(
            LOCATION,
            name,
            name,
            unit,
            SignalValueType::Real,
            samples.len(),
        )?,
        None,
        SeriesAvailability::Available,
        SeriesValues::Real { samples },
    )
}

/// One entry of every matrix: a trace's value at each offset.
fn entries(
    matrices: &[Vec<Complex64>],
    entry: usize,
) -> Result<Vec<Complex64>, ResultDocumentError> {
    matrices
        .iter()
        .map(|matrix| matrix.get(entry).copied())
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| ResultDocumentError::Malformed {
            location: LOCATION,
            detail: "a matrix holds fewer entries than its channels".into(),
        })
}

/// One noise parameter's signal: its name, its unit, and its value at an
/// offset, `None` where the card does not read it.
type NoiseParameterSeries = (&'static str, SignalUnit, fn(&PspNoisePoint) -> Option<f64>);

pub(in crate::execution::result_document) fn psp_projection(
    payload: &PspPayload,
) -> Result<PrimaryProjection, ResultDocumentError> {
    let points = payload.offsets_hz.len();
    let mut projection = PrimaryProjection::new(points).axis(ResultAxis::new(
        "offset_frequency",
        "offset_frequency",
        ResultAxisKind::OffsetFrequency,
        SignalUnit::Hertz,
        AxisValues::Real {
            values: finite_axis(LOCATION, "offset frequency", &payload.offsets_hz)?,
        },
    )?);
    let (ports, bands) = (payload.ports.len(), payload.bands());
    let pairs = (0..ports).flat_map(|output| {
        (0..bands).flat_map(move |output_band| {
            (0..ports).flat_map(move |input| {
                (0..bands).map(move |input_band| (output, output_band, input, input_band))
            })
        })
    });
    for (output, output_band, input, input_band) in pairs.clone() {
        let entry = payload.entry(output, output_band, input, input_band);
        let values = entries(&payload.scattering, entry)?;
        projection = projection.signal(complex(
            &payload.trace_name(output, output_band, input, input_band),
            SignalUnit::Dimensionless,
            &values,
        )?);
    }
    if let Some(correlations) = &payload.noise_correlations {
        for (output, output_band, input, input_band) in pairs {
            let entry = payload.entry(output, output_band, input, input_band);
            let values = entries(correlations, entry)?;
            projection = projection.signal(complex(
                &payload.noise_trace_name(output, output_band, input, input_band),
                SignalUnit::Custom("W/Hz".into()),
                &values,
            )?);
        }
    }
    if let Some(noise) = &payload.noise_parameters {
        let series: [NoiseParameterSeries; 7] = [
            ("PN_Rn", SignalUnit::Ohm, |p| Some(p.noise_resistance_ohm)),
            ("PN_F", SignalUnit::Dimensionless, |p| Some(p.noise_factor)),
            ("PN_Fmin", SignalUnit::Dimensionless, |p| {
                Some(p.minimum_noise_factor)
            }),
            ("PN_NF", SignalUnit::Custom("dB".into()), |p| {
                Some(10.0 * p.noise_factor.log10())
            }),
            ("PN_NFmin", SignalUnit::Custom("dB".into()), |p| {
                Some(10.0 * p.minimum_noise_factor.log10())
            }),
            ("PN_Fdsb", SignalUnit::Dimensionless, |p| {
                p.double_sideband_noise_factor
            }),
            ("PN_NFdsb", SignalUnit::Custom("dB".into()), |p| {
                p.double_sideband_noise_factor
                    .map(|factor| 10.0 * factor.log10())
            }),
        ];
        for (name, unit, value) in series {
            let samples = noise.points.iter().map(value).collect::<Vec<_>>();
            if samples.iter().all(Option::is_none) {
                continue;
            }
            projection = projection.signal(real(name, unit, samples)?);
        }
        let optimum = noise
            .points
            .iter()
            .map(|p| p.optimum_source_reflection)
            .collect::<Vec<_>>();
        projection = projection.signal(complex("PN_Sopt", SignalUnit::Dimensionless, &optimum)?);
    }
    Ok(projection)
}
