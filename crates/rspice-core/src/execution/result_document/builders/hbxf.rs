//! Primary series beside the complete every-source periodic transfer cube.
use super::quasi_periodic::PrimaryProjection;
use super::*;
use crate::analysis::hbxf::{HbxfResult, HbxfUnit};
use crate::execution::result_document::HbxfPayload;
use crate::{ResourceKind, ResourceLimitError, ResourceLimits};

const LOCATION: &str = "periodic transfer result";

impl AnalysisResultDocument {
    /// Project every source's transfer at every reported input sideband
    /// against the output frequency, beside each sideband's signed input
    /// frequency, while retaining the whole result.
    pub fn from_hbxf(
        analysis: AnalysisInstanceId,
        parent: AnalysisInstanceId,
        result: &HbxfResult,
        limits: &ResourceLimits,
    ) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
        result
            .validate()
            .map_err(|detail| source_error(LOCATION, detail))?;
        let points = result.output_frequencies_hz.len();
        let series = result.sources.len().saturating_mul(result.sidebands.len());
        let projected = points.saturating_mul(
            1usize
                .saturating_add(result.sidebands.len())
                .saturating_add(series.saturating_mul(2)),
        );
        let count = super::super::numeric_count::count(result).saturating_add(projected);
        ResourceLimitError::ensure(ResourceKind::ResultValues, count, limits.max_result_values)
            .map_err(ResultDocumentError::ResourceLimit)?;
        Ok(hbxf_projection(result)?.finish(
            analysis,
            ResultPayload::Hbxf(Box::new(HbxfPayload {
                result: result.clone(),
            })),
            Some(parent),
        ))
    }
}

pub(in crate::execution::result_document) fn hbxf_projection(
    result: &HbxfResult,
) -> Result<PrimaryProjection, ResultDocumentError> {
    let points = result.output_frequencies_hz.len();
    let mut projection = PrimaryProjection::new(points).axis(ResultAxis::new(
        "output_frequency",
        "Output frequency",
        ResultAxisKind::Frequency,
        SignalUnit::Hertz,
        AxisValues::Real {
            values: finite_axis(LOCATION, "output frequency", &result.output_frequencies_hz)?,
        },
    )?);
    for &sideband in &result.sidebands {
        let name = format!("input_frequency[sb={sideband:+}]");
        let values = result.input_frequencies_hz(sideband);
        projection = projection.signal(ResultSignal::new(
            analysis_descriptor(
                LOCATION,
                &name,
                &name,
                SignalUnit::Hertz,
                SignalValueType::Real,
                points,
            )?,
            None,
            SeriesAvailability::Available,
            SeriesValues::Real {
                samples: finite_samples(LOCATION, &name, &values)?,
            },
        )?);
    }
    for source in 0..result.sources.len() {
        let unit = match result.unit(source) {
            Some(HbxfUnit::Ratio) => SignalUnit::Dimensionless,
            Some(HbxfUnit::Ohm) => SignalUnit::Ohm,
            Some(HbxfUnit::Siemens) => SignalUnit::Siemens,
            None => return Err(source_error(LOCATION, format!("source {source} is absent"))),
        };
        for sideband in 0..result.sidebands.len() {
            let (Some(name), Some(values)) = (
                result.series_name(source, sideband),
                result.series(source, sideband),
            ) else {
                return Err(source_error(
                    LOCATION,
                    format!("source {source} has no transfers at sideband index {sideband}"),
                ));
            };
            projection = projection.signal(ResultSignal::new(
                analysis_descriptor(
                    LOCATION,
                    &name,
                    &name,
                    unit.clone(),
                    SignalValueType::Complex,
                    points,
                )?,
                None,
                SeriesAvailability::Available,
                SeriesValues::Complex {
                    samples: finite_complex_samples(LOCATION, &name, &values)?,
                },
            )?);
        }
    }
    Ok(projection)
}
