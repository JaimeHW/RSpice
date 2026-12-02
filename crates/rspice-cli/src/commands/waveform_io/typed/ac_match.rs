//! Keep an AC mismatch report's contributors beside its spreads in a table.

use super::PayloadProjection;
use crate::cli::CliError;
use crate::commands::export_table::ColumnData;
use crate::commands::report_identity::encode_part;
use rspice_core::execution::{SignalUnit, result_document::AcMatchPayload};

impl PayloadProjection<'_> {
    /// The spreads are the document's own signals on the frequency axis; the
    /// contributors are the payload, so each becomes a complex contribution
    /// column and a share column on that same axis, named by its owner.
    pub(super) fn ac_match(
        &mut self,
        payload: &AcMatchPayload,
        unit: SignalUnit,
    ) -> Result<(), CliError> {
        self.constant(
            format!("acmatch:output({})", payload.output),
            SignalUnit::Dimensionless,
            1.0,
        )?;
        self.constant(
            "sigma_multiplier".into(),
            SignalUnit::Dimensionless,
            payload.sigma_multiplier,
        )?;
        for (name, value) in [
            ("retained_contributors", payload.contributors.len()),
            ("evaluated_contributors", payload.evaluated_contributors),
            (
                "applied_correlations_mismatch",
                payload.applied_correlations_mismatch,
            ),
            (
                "applied_correlations_process",
                payload.applied_correlations_process,
            ),
        ] {
            let value = super::exact_integer_sample(value as u64).ok_or_else(|| {
                super::conversion_error(
                    self.path,
                    format!(
                        "AC mismatch '{name}' cannot be represented exactly by a numeric flat table"
                    ),
                )
            })?;
            self.constant(name.into(), SignalUnit::Dimensionless, value)?;
        }
        for contributor in &payload.contributors {
            let scope = contributor.scope.tag();
            let instance = encode_part(&contributor.instance);
            let parameter = encode_part(&contributor.parameter);
            let owner = format!("{scope}:{instance}/{parameter}");
            if contributor.contributions.len() != self.points {
                return Err(super::conversion_error(
                    self.path,
                    format!(
                        "AC mismatch contributor {owner} has {} contributions for {} frequencies",
                        contributor.contributions.len(),
                        self.points
                    ),
                ));
            }
            // The payload does not declare each statistical parameter's own
            // unit; do not infer it from a device name.
            self.constant(
                format!("sigma_parameter({owner})"),
                SignalUnit::Unspecified,
                contributor.sigma_parameter,
            )?;
            let samples = contributor
                .contributions
                .iter()
                .map(|sample| Some(rspice_core::Complex64::new(sample.real, sample.imaginary)))
                .collect::<Vec<_>>();
            self.push(format!("contribution({owner})"), unit.clone(), 2, || {
                ColumnData::optional_complex(samples)
            })?;
            self.real(
                format!("share({owner})"),
                SignalUnit::Dimensionless,
                &contributor.shares,
            )?;
        }
        Ok(())
    }
}
