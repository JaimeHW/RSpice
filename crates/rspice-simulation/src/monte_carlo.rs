//! A Monte Carlo run's trials: the lines that make a deck one trial, and
//! the rule that ends the run once its yield is known.

pub mod auto_stop;

use rspice_core::netlist::{
    SpectreDistribution, SpectreModelVariation, SpectreSampling, SpectreSpread,
    SpectreStatisticsPlan, SpectreTrial, SpectreVariation, SpectreVariationScope,
};
use rspice_simulation_contract::mc_statistics::is_parameter_name;
use rspice_simulation_contract::run_set::{
    MonteCarloSetup, SamplingMethod, StatisticalDistribution, StatisticalParameter, VariesIn,
};

/// One variation a model file's own statistics block states, as the
/// Statistical parameters table shows it: read from the file, never edited
/// here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStatistic {
    pub parameter: String,
    pub distribution: &'static str,
    /// The spread as the file writes it: a standard deviation, or the half
    /// width of a uniform range.
    pub spread: String,
    pub percent: bool,
    pub varies_in: VariesIn,
}

/// The unit of `parameter` on a `.MODEL` card of `spice_type` at `level`, as
/// the model parameter table states it. A type the table holds at one level
/// matches a card of any level; one it holds at a stated level matches only
/// a card at that level, a card stating none being at SPICE's level 1.
/// `None` when the table has no such device or parameter, or no unit for it.
#[must_use]
pub fn model_parameter_unit(
    spice_type: &str,
    level: Option<u32>,
    parameter: &str,
) -> Option<&'static str> {
    rspice_core::library::DEVICE_MODEL_DEFAULTS
        .iter()
        .filter(|device| device.spice_type.eq_ignore_ascii_case(spice_type))
        .find(|device| device.level.is_none_or(|table| table == level.unwrap_or(1)))?
        .parameters
        .iter()
        .find(|row| row.name.eq_ignore_ascii_case(parameter))
        .map(|row| row.unit)
        .filter(|unit| !unit.is_empty())
}

/// The variations the statistics blocks of the model file at `path` state,
/// one row per parameter in the order the file states them; a parameter
/// varied in both blocks is one row that varies in both. `Err` says why the
/// file cannot be read.
pub fn file_statistics(path: &std::path::Path, source: &str) -> Result<Vec<FileStatistic>, String> {
    let plan = SpectreStatisticsPlan::of_model_source(path, source)?;
    let mut rows: Vec<FileStatistic> = Vec::new();
    for variation in plan.variations {
        let process = variation.scope == SpectreVariationScope::Process;
        if let Some(row) = rows
            .iter_mut()
            .find(|row| row.parameter.eq_ignore_ascii_case(&variation.parameter))
        {
            let both = match row.varies_in {
                VariesIn::Process => !process,
                VariesIn::Mismatch => process,
                VariesIn::ProcessAndMismatch => true,
            };
            if both {
                row.varies_in = VariesIn::ProcessAndMismatch;
            }
            continue;
        }
        let spread = match &variation.spread {
            SpectreSpread::StandardDeviation(text) => text.clone(),
            SpectreSpread::HalfRange(text) => format!("\u{00b1}{text}"),
        };
        rows.push(FileStatistic {
            parameter: variation.parameter,
            distribution: match variation.distribution {
                SpectreDistribution::Gaussian => "Gaussian",
                SpectreDistribution::Uniform => "Uniform",
                SpectreDistribution::Lognormal => "Lognormal",
            },
            spread,
            percent: variation.percent,
            varies_in: if process {
                VariesIn::Process
            } else {
                VariesIn::Mismatch
            },
        });
    }
    Ok(rows)
}

/// The variable a model card's parameter follows in a trial: one per row,
/// at nominal 0, drawn as the row's spread.
fn model_variable(position: usize) -> String {
    format!("rspice_mc_{}", position + 1)
}

/// The lines that make a deck trial `trial` (numbered from 1) of `setup`,
/// spliced before its `.end`: a nominal-0 parameter for each model card
/// parameter a row varies, and one statistics line naming the rows'
/// variations, the model card parameters that follow them, and the trial.
/// A model file's own statistics blocks are drawn at the same trial, in the
/// variations the setup draws. The deck's random functions (`agauss`,
/// `gauss`, `unif`) draw where the trial draws process variation, from a seed
/// the run's seed and the trial set, and read their nominal value where it
/// does not.
pub fn trial_lines(setup: &MonteCarloSetup, trial: u64) -> Result<String, String> {
    if trial == 0 {
        return Err("Trials are numbered from 1.".to_owned());
    }
    let strata = setup.last_trial().max(trial);
    let sampling = match setup.method {
        SamplingMethod::Random => SpectreSampling::Random,
        SamplingMethod::LatinHypercube => SpectreSampling::LatinHypercube { strata },
        SamplingMethod::LowDiscrepancy => SpectreSampling::LowDiscrepancy { strata },
    };
    let mut plan = SpectreStatisticsPlan {
        trial: Some(SpectreTrial {
            seed: setup.seed,
            run: trial - 1,
            sampling,
            process: setup.variation.draws_process(),
            mismatch: setup.variation.draws_mismatch(),
            report: setup.save_parameters,
        }),
        ..SpectreStatisticsPlan::default()
    };
    let mut lines = String::new();
    for (position, row) in setup.parameters.iter().enumerate() {
        let scopes = [
            (SpectreVariationScope::Process, row.varies_in.in_process()),
            (SpectreVariationScope::Mismatch, row.varies_in.in_mismatch()),
        ];
        if !is_parameter_name(&row.parameter) {
            return Err(format!("{} is not a parameter name.", row.label()));
        }
        let (parameter, percent) = match &row.model {
            Some(model) => {
                let variable = model_variable(position);
                lines.push_str(&format!(".param {variable}=0\n"));
                plan.model_variations.push(SpectreModelVariation {
                    model: model.clone(),
                    parameter: row.parameter.clone(),
                    variable: variable.clone(),
                    relative: row.percent,
                });
                // The variable is 0 at nominal, so a percentage is carried as
                // the fraction it multiplies the card's value by.
                (variable, false)
            }
            None => (row.parameter.clone(), row.percent),
        };
        let spread = spread(row, row.model.is_some());
        for (scope, varies) in scopes {
            if !varies {
                continue;
            }
            plan.variations.push(SpectreVariation {
                line: position + 1,
                scope,
                parameter: parameter.clone(),
                distribution: match row.distribution {
                    StatisticalDistribution::Gaussian => SpectreDistribution::Gaussian,
                    StatisticalDistribution::Uniform => SpectreDistribution::Uniform,
                },
                spread: spread.clone(),
                percent,
                bounds: None,
            });
        }
    }
    if setup.variation.draws_process() {
        lines.push_str(&format!(
            ".options rspice_statistics=sample seed={}\n",
            function_seed(setup.seed, trial)
        ));
    } else {
        lines.push_str(NOMINAL_LINES);
        lines.push('\n');
    }
    let directive = plan
        .to_parser_directive()
        .map_err(|error| format!("The statistical parameters cannot run: {error}"))?;
    lines.push_str(&directive);
    Ok(lines)
}

/// The line that makes a Monte Carlo run's nominal point nominal: the deck's
/// random functions read their nominal value there.
pub const NOMINAL_LINES: &str = ".options rspice_statistics=nominal";

/// The seed a trial's random functions draw from: the run's seed and the
/// trial, mixed (SplitMix64's finalizer) so neighbouring trials draw far
/// apart, kept to 31 bits so every reader of `.options seed` takes it whole.
fn function_seed(seed: u64, trial: u64) -> u64 {
    let mut mixed = seed ^ trial.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (mixed ^ (mixed >> 31)) & 0x7fff_ffff
}

/// A row's spread as the sampler reads it: its sigma, or the half width of
/// the uniform range with that sigma. A model card's percentage becomes the
/// fraction its variable multiplies by.
fn spread(row: &StatisticalParameter, fraction: bool) -> SpectreSpread {
    let sigma = if fraction && row.percent {
        row.sigma / 100.0
    } else {
        row.sigma
    };
    match row.distribution {
        StatisticalDistribution::Gaussian => SpectreSpread::StandardDeviation(format!("{sigma:e}")),
        StatisticalDistribution::Uniform => {
            SpectreSpread::HalfRange(format!("{:e}", sigma * 3.0_f64.sqrt()))
        }
    }
}

#[cfg(test)]
mod tests;
