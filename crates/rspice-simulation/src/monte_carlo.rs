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
    rspice_core::library::card_defaults(spice_type, level)
        .or_else(|| {
            rspice_core::library::DEVICE_MODEL_DEFAULTS
                .iter()
                .find(|device| device.reads_type(spice_type) && device.level.is_none())
        })?
        .parameter(parameter)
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

/// What the check and the run say of a Monte Carlo whose trials cannot differ:
/// that nothing varies, or that only the parts would and the run draws no
/// mismatch. The Monte Carlo page changes either.
pub const NOTHING_VARIES: [&str; 2] = [
    "Nothing varies in this Monte Carlo, so every trial will give the same values. Add a \
     parameter on the Monte Carlo page, or give a part a tolerance.",
    "Nothing varies in this Monte Carlo, so every trial will give the same values. Choose \
     Mismatch or Both as its Variation to vary the parts by their tolerances.",
];

/// Which of [`NOTHING_VARIES`] the check says of `setup` on `netlist`, if any.
pub(crate) fn nothing_varies(
    setup: &MonteCarloSetup,
    netlist: &rspice_core::Netlist,
    limits: rspice_core::ResourceLimits,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<Option<&'static str>, rspice_core::SimulationError> {
    let parts = &netlist.options.part_tolerances;
    let parts_stand = !setup.variation.draws_mismatch() && parts.iter().any(|p| p.relative > 0.0);
    let differ = if parts_stand {
        let mut drawn = netlist.clone();
        drawn.options.part_tolerances.clear();
        varies(setup, &drawn, limits, abort)?
    } else {
        varies(setup, netlist, limits, abort)?
    };
    Ok((!differ).then_some(NOTHING_VARIES[usize::from(parts_stand)]))
}

/// Whether the trials of `setup` on `netlist` can differ: the trials draw one
/// of the setup's rows, or the circuit writes a spread that its devices use,
/// as a part's tolerance, a model file's statistics, `DEV=` on a card or
/// `agauss` in a value. The circuit is read once more only where the trials
/// draw no row.
fn varies(
    setup: &MonteCarloSetup,
    netlist: &rspice_core::Netlist,
    limits: rspice_core::ResourceLimits,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<bool, rspice_core::SimulationError> {
    let drawn = setup.parameters.iter().any(|row| {
        (setup.variation.draws_process() && row.varies_in.in_process())
            || (setup.variation.draws_mismatch() && row.varies_in.in_mismatch())
    });
    if drawn {
        return Ok(true);
    }
    let configuration = rspice_core::SimulationConfig {
        resource_limits: limits,
        ..Default::default()
    };
    let study = rspice_core::engine::MonteCarloStudyConfig::new(1, setup.seed, Vec::new());
    rspice_core::Engine::new(configuration)
        .resolved_for_netlist(netlist)
        .settle_monte_carlo_spreads(netlist, &study, abort)
        .map(|(_, writes_its_own)| writes_its_own)
}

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
