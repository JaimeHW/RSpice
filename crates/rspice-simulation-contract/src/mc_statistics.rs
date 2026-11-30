//! Authored per-parameter statistics backed by the native statistical sampler.

use rspice_core::netlist::{
    SpectreCorrelation, SpectreDistribution, SpectreSpread, SpectreStatisticsPlan,
    SpectreVariation, SpectreVariationScope,
};
use serde::{Deserialize, Serialize};

/// A netlist parameter name: an ASCII identifier that does not begin with a digit.
pub fn is_parameter_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McScope {
    #[default]
    Process,
    Mismatch,
}
impl McScope {
    fn native(self) -> SpectreVariationScope {
        match self {
            Self::Process => SpectreVariationScope::Process,
            Self::Mismatch => SpectreVariationScope::Mismatch,
        }
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McShape {
    #[default]
    Gaussian,
    Uniform,
    Lognormal,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McParameterVariation {
    pub parameter: String,
    pub scope: McScope,
    pub distribution: McShape,
    pub spread: f64,
    pub percent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<McParameterBounds>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McParameterBounds {
    pub lower: Option<f64>,
    pub upper: Option<f64>,
    pub sigma_cutoff: Option<f64>,
    pub max_attempts: u32,
}
impl McParameterBounds {
    fn native(&self) -> Result<rspice_core::netlist::SpectreVariationBounds, String> {
        if [self.lower, self.upper, self.sigma_cutoff]
            .into_iter()
            .flatten()
            .any(|value| !value.is_finite())
            || self.lower.zip(self.upper).is_some_and(|(lo, hi)| lo > hi)
            || self.sigma_cutoff.is_some_and(|value| value <= 0.0)
        {
            return Err("Bounds must be finite and ordered; sigma cutoff must be positive".into());
        }
        Ok(rspice_core::netlist::SpectreVariationBounds {
            lower: self.lower.map(|value| value.to_string()),
            upper: self.upper.map(|value| value.to_string()),
            sigma_cutoff: self.sigma_cutoff.map(|value| value.to_string()),
            max_attempts: self.max_attempts,
        })
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McParameterCorrelation {
    pub scope: McScope,
    pub parameters: Vec<String>,
    pub coefficient: f64,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McStatisticsConfig {
    pub variations: Vec<McParameterVariation>,
    pub correlations: Vec<McParameterCorrelation>,
}
impl McStatisticsConfig {
    pub fn parser_directive(&self) -> Result<String, String> {
        if self.variations.is_empty() {
            return Err("Add at least one parameter variation".into());
        }
        let mut plan = SpectreStatisticsPlan::default();
        for (index, row) in self.variations.iter().enumerate() {
            if !is_parameter_name(&row.parameter) || !row.spread.is_finite() || row.spread < 0.0 {
                return Err(
                    "Variations require valid parameter names and finite nonnegative spreads"
                        .into(),
                );
            }
            plan.variations.push(SpectreVariation {
                bounds: row
                    .bounds
                    .as_ref()
                    .map(McParameterBounds::native)
                    .transpose()?,
                line: index + 1,
                scope: row.scope.native(),
                parameter: row.parameter.clone(),
                distribution: match row.distribution {
                    McShape::Gaussian => SpectreDistribution::Gaussian,
                    McShape::Uniform => SpectreDistribution::Uniform,
                    McShape::Lognormal => SpectreDistribution::Lognormal,
                },
                spread: match row.distribution {
                    McShape::Uniform => SpectreSpread::HalfRange(row.spread.to_string()),
                    _ => SpectreSpread::StandardDeviation(row.spread.to_string()),
                },
                percent: row.percent,
            });
        }
        for (index, row) in self.correlations.iter().enumerate() {
            if !row.coefficient.is_finite() || !(-1.0..=1.0).contains(&row.coefficient) {
                return Err("Correlation coefficients must be finite and in [-1, 1]".into());
            }
            plan.correlations.push(SpectreCorrelation {
                line: index + 1,
                scope: row.scope.native(),
                parameters: row.parameters.clone(),
                coefficient: row.coefficient.to_string(),
            });
        }
        let directive = plan
            .to_parser_directive()
            .map_err(|error| error.to_string())?;
        // Validate authored target matrices before dispatch. The sampler also
        // validates distribution-dependent attainable correlations at solve time.
        for scope in [McScope::Process, McScope::Mismatch] {
            if !self.correlations.iter().any(|row| row.scope == scope) {
                continue;
            }
            let names = self
                .variations
                .iter()
                .filter(|row| row.scope == scope)
                .map(|row| row.parameter.to_ascii_uppercase())
                .collect::<Vec<_>>();
            if names.len().saturating_mul(names.len())
                > rspice_core::ResourceLimits::default().max_result_values
            {
                return Err(
                    "Statistical correlation matrix exceeds the configuration resource limit"
                        .into(),
                );
            }
            let mut matrix = vec![vec![0.0; names.len()]; names.len()];
            for (index, row) in matrix.iter_mut().enumerate() {
                row[index] = 1.0;
            }
            let mut assigned = std::collections::BTreeMap::new();
            for row in self.correlations.iter().filter(|row| row.scope == scope) {
                let indices = row
                    .parameters
                    .iter()
                    .map(|name| {
                        names
                            .iter()
                            .position(|value| value.eq_ignore_ascii_case(name))
                            .expect("validated variation reference")
                    })
                    .collect::<Vec<_>>();
                for (offset, &left) in indices.iter().enumerate() {
                    for &right in &indices[offset + 1..] {
                        let key = (left.min(right), left.max(right));
                        if assigned
                            .insert(key, row.coefficient)
                            .is_some_and(|previous| previous != row.coefficient)
                        {
                            return Err(
                                "Conflicting correlation coefficients for one parameter pair"
                                    .into(),
                            );
                        }
                        matrix[left][right] = row.coefficient;
                        matrix[right][left] = row.coefficient;
                    }
                }
            }
            rspice_core::netlist::SpectreCorrelationMatrix::new(matrix)
                .map_err(|error| error.to_string())?;
        }
        Ok(directive)
    }
}
