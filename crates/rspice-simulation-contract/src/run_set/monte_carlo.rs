//! What a Monte Carlo run samples and how.
//!
//! A Monte Carlo run is one of the run modes chosen on Corners & sweeps. It
//! runs the test's enabled analyses at every point of the run set's space,
//! each enabled corner and swept point (the nominal point alone where the
//! run set declares none): once at the point's own conditions, when asked,
//! and then once per trial, each trial drawing every statistical parameter
//! afresh: per die for process variation, per device for mismatch. A trial
//! draws by its number, not by its point, so trial 7 draws the same values
//! at every corner and the corners compare sample for sample. The test's
//! outputs are read at every trial, and Verify judges them against the
//! specifications' limits.
//!
//! A corner may hold one trial of an earlier run ([`MonteCarloSample`]):
//! every point it makes draws exactly that trial, whatever the plan's own
//! setup draws.

use rspice_results::run_facts::{CampaignBasis, MonteCarloCampaign};
use rspice_vocabulary::product::{ContentDigest, RunId};
use serde::{Deserialize, Serialize};

/// Which variation a trial draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Variation {
    /// One draw per trial, shared by every device: die-to-die spread.
    Process,
    /// One draw per device per trial: device-to-device spread.
    Mismatch,
    #[default]
    Both,
}

impl Variation {
    pub const ALL: [Self; 3] = [Self::Process, Self::Mismatch, Self::Both];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Process => "Process",
            Self::Mismatch => "Mismatch",
            Self::Both => "Both",
        }
    }

    /// Whether a trial draws process variation.
    #[must_use]
    pub const fn draws_process(self) -> bool {
        matches!(self, Self::Process | Self::Both)
    }

    /// Whether a trial draws mismatch.
    #[must_use]
    pub const fn draws_mismatch(self) -> bool {
        matches!(self, Self::Mismatch | Self::Both)
    }
}

/// How the trials spread over each parameter's distribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SamplingMethod {
    /// Independent pseudo-random draws.
    #[default]
    Random,
    /// Each parameter's range cut into as many equally likely strata as
    /// there are trials, each stratum drawn once.
    LatinHypercube,
    /// A scrambled Halton sequence: points that fill the space evenly at
    /// every trial count.
    LowDiscrepancy,
}

impl SamplingMethod {
    pub const ALL: [Self; 3] = [Self::Random, Self::LatinHypercube, Self::LowDiscrepancy];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Random => "Random",
            Self::LatinHypercube => "Latin hypercube",
            Self::LowDiscrepancy => "Low discrepancy",
        }
    }
}

/// The shape of a parameter's spread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StatisticalDistribution {
    #[default]
    Gaussian,
    /// Flat over the range whose standard deviation is the sigma: a half
    /// width of sigma times the square root of 3.
    Uniform,
}

impl StatisticalDistribution {
    pub const ALL: [Self; 2] = [Self::Gaussian, Self::Uniform];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Gaussian => "Gaussian",
            Self::Uniform => "Uniform",
        }
    }
}

/// Which variation a parameter takes part in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VariesIn {
    #[default]
    Process,
    Mismatch,
    ProcessAndMismatch,
}

impl VariesIn {
    pub const ALL: [Self; 3] = [Self::Process, Self::Mismatch, Self::ProcessAndMismatch];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Process => "Process",
            Self::Mismatch => "Mismatch",
            Self::ProcessAndMismatch => "Process and mismatch",
        }
    }

    #[must_use]
    pub const fn in_process(self) -> bool {
        matches!(self, Self::Process | Self::ProcessAndMismatch)
    }

    #[must_use]
    pub const fn in_mismatch(self) -> bool {
        matches!(self, Self::Mismatch | Self::ProcessAndMismatch)
    }
}

/// One parameter a trial varies: a model card's parameter, or a parameter a
/// model file declares.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatisticalParameter {
    /// Stable within the run set.
    pub id: String,
    /// The parameter's name.
    pub parameter: String,
    /// The model card the parameter belongs to; `None` for a parameter the
    /// file declares on its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The model file that defines it.
    pub file: String,
    pub distribution: StatisticalDistribution,
    /// The standard deviation: in the parameter's unit, or a percentage of
    /// its nominal value where `percent` is set.
    pub sigma: f64,
    pub percent: bool,
    pub varies_in: VariesIn,
}

impl StatisticalParameter {
    /// How the table names the parameter: `vth0 (nch)` for a model card's.
    #[must_use]
    pub fn label(&self) -> String {
        match &self.model {
            Some(model) => format!("{} ({model})", self.parameter),
            None => self.parameter.clone(),
        }
    }

    /// Whether `parameter` of `model` is the one this row varies.
    #[must_use]
    pub fn names(&self, parameter: &str, model: Option<&str>) -> bool {
        self.parameter.eq_ignore_ascii_case(parameter)
            && match (&self.model, model) {
                (Some(own), Some(other)) => own.eq_ignore_ascii_case(other),
                (None, None) => true,
                _ => false,
            }
    }
}

/// What a Monte Carlo run samples and how.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonteCarloSetup {
    pub variation: Variation,
    pub method: SamplingMethod,
    /// How many trials the run draws.
    pub trials: u32,
    /// The seed every draw follows: the same seed draws the same trials.
    pub seed: u64,
    /// The number of the first trial drawn, from 1: a later start replays
    /// the trials of a longer run from there.
    pub first_trial: u32,
    /// End the run once the yield is known at `confidence_pct`.
    pub stop_when_known: bool,
    /// The two-sided confidence, in percent, the yield must be known to.
    pub confidence_pct: f64,
    /// Keep every trial's drawn parameter values with the run.
    pub save_parameters: bool,
    /// Keep the trials for a later run of the same campaign to adopt.
    #[serde(default)]
    pub retain_trials: bool,
    /// Run the nominal point before the trials and keep it as the run's
    /// reference.
    pub nominal_first: bool,
    pub parameters: Vec<StatisticalParameter>,
}

impl Default for MonteCarloSetup {
    fn default() -> Self {
        Self {
            variation: Variation::Both,
            method: SamplingMethod::Random,
            trials: 100,
            seed: 12345,
            first_trial: 1,
            stop_when_known: false,
            confidence_pct: 95.0,
            save_parameters: false,
            retain_trials: false,
            nominal_first: true,
            parameters: Vec::new(),
        }
    }
}

impl MonteCarloSetup {
    /// How the Run control names this run: "Monte Carlo, 200 trials".
    #[must_use]
    pub fn run_label(&self) -> String {
        match self.trials {
            1 => "Monte Carlo, 1 trial".to_owned(),
            trials => format!("Monte Carlo, {trials} trials"),
        }
    }

    /// The campaign this setup draws over `basis`: what a trial depends on,
    /// and nothing it does not (where the trials start, when the run stops,
    /// and how many they are, unless the method spreads its draws over them).
    #[must_use]
    pub fn campaign(&self, basis: CampaignBasis) -> MonteCarloCampaign {
        MonteCarloCampaign {
            seed: self.seed,
            method: format!("{:?}", self.method),
            variation: format!("{:?}", self.variation),
            parameters: self
                .parameters
                .iter()
                .map(|row| {
                    format!(
                        "{} {} {} {:?} {} {} {:?}",
                        row.parameter,
                        row.model.as_deref().unwrap_or("-"),
                        row.file,
                        row.distribution,
                        row.sigma,
                        if row.percent { "%" } else { "abs" },
                        row.varies_in,
                    )
                })
                .collect(),
            design_size: match self.method {
                SamplingMethod::Random => None,
                SamplingMethod::LatinHypercube | SamplingMethod::LowDiscrepancy => {
                    Some(self.last_trial())
                }
            },
            deck_digest: basis.deck,
            settings_digest: basis.settings,
            files_digest: basis.files,
        }
    }

    /// Whether a run of this setup draws the trials kept for `kept`, as far
    /// as the setup says: what they were solved over, a run compares once it
    /// has prepared its own.
    #[must_use]
    pub fn draws(&self, kept: &MonteCarloCampaign) -> bool {
        self.campaign(kept.basis()) == *kept
    }

    /// Why trials `kept` for a campaign cannot be adopted by a run of this
    /// setup: a sentence naming each part of the campaign that differs.
    /// `None` where only the deck can still differ, which a run compares
    /// once it has prepared its own.
    #[must_use]
    pub fn unlike(&self, kept: &MonteCarloCampaign) -> Option<String> {
        let parts = campaign_differences(kept, &self.campaign(kept.basis()), "plan")?;
        Some(format!(
            "These trials were drawn for another campaign, so a run of this plan cannot adopt \
             them: {parts}."
        ))
    }

    /// The parameter `id` names.
    #[must_use]
    pub fn parameter(&self, id: &str) -> Option<&StatisticalParameter> {
        self.parameters.iter().find(|row| row.id == id)
    }

    /// The trials drawn, by number from 1, in order.
    pub fn trial_numbers(&self) -> impl Iterator<Item = u64> + use<> {
        let first = u64::from(self.first_trial.max(1));
        first..first + u64::from(self.trials)
    }

    /// The number of the last trial drawn: the size of the design a Latin
    /// hypercube stratifies, so a later first trial replays the same design.
    #[must_use]
    pub fn last_trial(&self) -> u64 {
        u64::from(self.first_trial.max(1)) + u64::from(self.trials).saturating_sub(1)
    }

    /// Whether this setup is the one a new run set starts with.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// One trial of an earlier Monte Carlo run, as a corner holds it: the run it
/// came from, and everything its draws depend on, so every point the corner
/// makes draws exactly that trial however the plan's Monte Carlo setup has
/// changed since.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonteCarloSample {
    /// The run that drew it.
    pub run: RunId,
    /// The run's name when the trial was kept: "Run 3".
    pub run_name: String,
    /// The design the run drew it over, by the digest of its content, where
    /// the run kept one: a circuit that has changed since may not reproduce
    /// the trial.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design: Option<ContentDigest>,
    /// The trial, numbered from 1.
    pub trial: u64,
    pub seed: u64,
    pub variation: Variation,
    pub method: SamplingMethod,
    /// The run's first trial and its count: the design a Latin hypercube
    /// or low-discrepancy sampling spread the trials over.
    pub first_trial: u32,
    pub trials: u32,
    /// The statistical parameters the run varied.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parameters: Vec<StatisticalParameter>,
}

impl MonteCarloSample {
    /// Trial `trial` of a run of `setup`: the run `run`, named `run_name`,
    /// over the design whose digest is `design`.
    #[must_use]
    pub fn of(
        setup: &MonteCarloSetup,
        trial: u64,
        run: RunId,
        run_name: &str,
        design: Option<ContentDigest>,
    ) -> Self {
        Self {
            run,
            run_name: run_name.trim().to_owned(),
            design,
            trial,
            seed: setup.seed,
            variation: setup.variation,
            method: setup.method,
            first_trial: setup.first_trial,
            trials: setup.trials,
            parameters: setup.parameters.clone(),
        }
    }

    /// The setup whose trial `self.trial` this is: drawing that trial of it
    /// draws this sample.
    #[must_use]
    pub fn setup(&self) -> MonteCarloSetup {
        MonteCarloSetup {
            variation: self.variation,
            method: self.method,
            trials: self.trials,
            seed: self.seed,
            first_trial: self.first_trial,
            parameters: self.parameters.clone(),
            ..MonteCarloSetup::default()
        }
    }

    /// The name a corner holding it is given: "Trial 8 of Run 3".
    #[must_use]
    pub fn name(&self) -> String {
        format!("Trial {} of {}", self.trial, self.run_name)
    }

    /// Whether it is trial `trial` of the run `run`.
    #[must_use]
    pub fn is(&self, run: RunId, trial: u64) -> bool {
        self.run == run && self.trial == trial
    }

    /// The number of the last trial its run drew: what "8 of 40" counts to.
    #[must_use]
    pub fn last_trial(&self) -> u64 {
        u64::from(self.first_trial.max(1)) + u64::from(self.trials).saturating_sub(1)
    }

    /// Whether the circuit differs from the one its run drew it over, where
    /// both are known: `now` is the design's digest as it stands.
    #[must_use]
    pub fn circuit_changed(&self, now: Option<ContentDigest>) -> bool {
        self.design.zip(now).is_some_and(|(ran, now)| ran != now)
    }
}

/// A change to what a Monte Carlo run samples, as one step of Undo.
#[derive(Debug, Clone, PartialEq)]
pub enum MonteCarloEdit {
    SetVariation(Variation),
    SetMethod(SamplingMethod),
    SetTrials(u32),
    SetSeed(u64),
    SetFirstTrial(u32),
    SetStopWhenKnown(bool),
    SetConfidence(f64),
    SetSaveParameters(bool),
    SetRetainTrials(bool),
    SetNominalFirst(bool),
    /// Add `parameter` (of `model`, where it is a card's) from `file`,
    /// varied by one percent in process.
    AddParameter {
        parameter: String,
        model: Option<String>,
        file: String,
    },
    /// Point the row at another parameter.
    SetParameter {
        id: String,
        parameter: String,
        model: Option<String>,
        file: String,
    },
    SetDistribution {
        id: String,
        distribution: StatisticalDistribution,
    },
    SetSigma {
        id: String,
        sigma: f64,
        percent: bool,
    },
    SetVariesIn {
        id: String,
        varies_in: VariesIn,
    },
    RemoveParameter {
        id: String,
    },
}

impl MonteCarloEdit {
    /// Stable command name recorded in the receipt.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::SetVariation(_) => "set-monte-carlo-variation",
            Self::SetMethod(_) => "set-monte-carlo-method",
            Self::SetTrials(_) => "set-monte-carlo-trials",
            Self::SetSeed(_) => "set-monte-carlo-seed",
            Self::SetFirstTrial(_) => "set-monte-carlo-first-trial",
            Self::SetStopWhenKnown(_) => "set-monte-carlo-auto-stop",
            Self::SetConfidence(_) => "set-monte-carlo-confidence",
            Self::SetSaveParameters(_) => "set-monte-carlo-save-parameters",
            Self::SetRetainTrials(_) => "set-monte-carlo-retain-trials",
            Self::SetNominalFirst(_) => "set-monte-carlo-nominal-first",
            Self::AddParameter { .. } => "add-statistical-parameter",
            Self::SetParameter { .. } => "set-statistical-parameter",
            Self::SetDistribution { .. } => "set-statistical-distribution",
            Self::SetSigma { .. } => "set-statistical-sigma",
            Self::SetVariesIn { .. } => "set-statistical-scope",
            Self::RemoveParameter { .. } => "remove-statistical-parameter",
        }
    }

    /// The row the edit acts on, where it acts on one.
    #[must_use]
    pub fn parameter_id(&self) -> Option<&str> {
        match self {
            Self::SetParameter { id, .. }
            | Self::SetDistribution { id, .. }
            | Self::SetSigma { id, .. }
            | Self::SetVariesIn { id, .. }
            | Self::RemoveParameter { id } => Some(id),
            _ => None,
        }
    }

    /// Apply the edit to `setup`, handing a new row the identity `next_id`.
    /// Returns what refused it.
    pub(super) fn apply(
        &self,
        setup: &mut MonteCarloSetup,
        next_id: impl FnOnce() -> String,
    ) -> Result<(), String> {
        fn row<'s>(
            setup: &'s mut MonteCarloSetup,
            id: &str,
        ) -> Result<&'s mut StatisticalParameter, String> {
            setup
                .parameters
                .iter_mut()
                .find(|row| row.id == id)
                .ok_or_else(|| "The parameter is no longer in the list.".to_owned())
        }
        fn unique(
            setup: &MonteCarloSetup,
            id: Option<&str>,
            parameter: &str,
            model: Option<&str>,
        ) -> Result<(), String> {
            if parameter.trim().is_empty() {
                return Err("Pick a parameter from the model files.".to_owned());
            }
            match setup
                .parameters
                .iter()
                .find(|row| Some(row.id.as_str()) != id && row.names(parameter, model))
            {
                Some(row) => Err(format!("{} is already in the list.", row.label())),
                None => Ok(()),
            }
        }
        match self {
            Self::SetVariation(variation) => setup.variation = *variation,
            Self::SetMethod(method) => setup.method = *method,
            Self::SetTrials(0) => return Err("Trials must be at least 1.".to_owned()),
            Self::SetTrials(trials) => setup.trials = *trials,
            Self::SetSeed(seed) => setup.seed = *seed,
            Self::SetFirstTrial(0) => return Err("The first trial is 1 or later.".to_owned()),
            Self::SetFirstTrial(first) => setup.first_trial = *first,
            Self::SetStopWhenKnown(on) => setup.stop_when_known = *on,
            Self::SetConfidence(confidence) => {
                if !confidence.is_finite() || *confidence <= 0.0 || *confidence >= 100.0 {
                    return Err("Confidence must be above 0 % and below 100 %.".to_owned());
                }
                setup.confidence_pct = *confidence;
            }
            Self::SetSaveParameters(on) => setup.save_parameters = *on,
            Self::SetRetainTrials(on) => setup.retain_trials = *on,
            Self::SetNominalFirst(on) => setup.nominal_first = *on,
            Self::AddParameter {
                parameter,
                model,
                file,
            } => {
                unique(setup, None, parameter, model.as_deref())?;
                setup.parameters.push(StatisticalParameter {
                    id: next_id(),
                    parameter: parameter.trim().to_owned(),
                    model: model.clone(),
                    file: file.clone(),
                    distribution: StatisticalDistribution::Gaussian,
                    sigma: 1.0,
                    percent: true,
                    varies_in: VariesIn::Process,
                });
            }
            Self::SetParameter {
                id,
                parameter,
                model,
                file,
            } => {
                unique(setup, Some(id), parameter, model.as_deref())?;
                let row = row(setup, id)?;
                row.parameter = parameter.trim().to_owned();
                row.model = model.clone();
                row.file = file.clone();
            }
            Self::SetDistribution { id, distribution } => {
                row(setup, id)?.distribution = *distribution;
            }
            Self::SetSigma { id, sigma, percent } => {
                if !sigma.is_finite() || *sigma < 0.0 {
                    return Err("A sigma must be a number of 0 or more.".to_owned());
                }
                let row = row(setup, id)?;
                row.sigma = *sigma;
                row.percent = *percent;
            }
            Self::SetVariesIn { id, varies_in } => row(setup, id)?.varies_in = *varies_in,
            Self::RemoveParameter { id } => {
                let before = setup.parameters.len();
                setup.parameters.retain(|row| row.id != *id);
                if setup.parameters.len() == before {
                    return Err("The parameter is no longer in the list.".to_owned());
                }
            }
        }
        Ok(())
    }

    /// The command as the session's log says it.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::SetVariation(variation) => {
                format!("Monte Carlo varies {}", variation.label().to_lowercase())
            }
            Self::SetMethod(method) => format!("Monte Carlo samples by {}", method.label()),
            Self::SetTrials(trials) => format!("Monte Carlo runs {trials} trials"),
            Self::SetSeed(seed) => format!("Monte Carlo seed {seed}"),
            Self::SetFirstTrial(first) => format!("Monte Carlo starts at trial {first}"),
            Self::SetStopWhenKnown(true) => "Monte Carlo stops when the yield is known".to_owned(),
            Self::SetStopWhenKnown(false) => "Monte Carlo runs every trial".to_owned(),
            Self::SetConfidence(confidence) => format!("Monte Carlo confidence {confidence} %"),
            Self::SetSaveParameters(true) => "Monte Carlo keeps each trial's parameters".to_owned(),
            Self::SetSaveParameters(false) => "Monte Carlo keeps no trial's parameters".to_owned(),
            Self::SetRetainTrials(true) => "Monte Carlo keeps its trials for resume".to_owned(),
            Self::SetRetainTrials(false) => "Monte Carlo keeps no trials for resume".to_owned(),
            Self::SetNominalFirst(true) => "Monte Carlo runs the nominal point first".to_owned(),
            Self::SetNominalFirst(false) => "Monte Carlo runs only the trials".to_owned(),
            Self::AddParameter { .. } => "Added a statistical parameter".to_owned(),
            Self::SetParameter { .. } => "Changed a statistical parameter".to_owned(),
            Self::SetDistribution { distribution, .. } => {
                format!("A parameter varies {}", distribution.label())
            }
            Self::SetSigma { .. } => "Set a parameter's sigma".to_owned(),
            Self::SetVariesIn { varies_in, .. } => {
                format!("A parameter varies in {}", varies_in.label().to_lowercase())
            }
            Self::RemoveParameter { .. } => "Removed a statistical parameter".to_owned(),
        }
    }
}

/// Where the campaign `kept` was drawn and solved otherwise than `own`, each
/// part named, the owner of `own` as `whose` ("plan", "run"). `None` where
/// the two are one campaign.
#[must_use]
pub fn campaign_differences(
    kept: &MonteCarloCampaign,
    own: &MonteCarloCampaign,
    whose: &str,
) -> Option<String> {
    let mut parts = Vec::new();
    if kept.seed != own.seed {
        parts.push(format!(
            "their seed is {} where this {whose}'s is {}",
            kept.seed, own.seed
        ));
    }
    if kept.method != own.method {
        let label = |method: &str| {
            SamplingMethod::ALL
                .into_iter()
                .find(|known| format!("{known:?}") == method)
                .map_or_else(|| method.to_owned(), |known| known.label().to_owned())
        };
        parts.push(format!(
            "their sampling is {} where this {whose}'s is {}",
            label(&kept.method),
            label(&own.method)
        ));
    } else if let (Some(kept), Some(own)) = (kept.design_size, own.design_size)
        && kept != own
    {
        parts.push(format!(
            "their sampling spreads its draws over {kept} trials where this {whose}'s spreads \
             them over {own}"
        ));
    }
    if kept.variation != own.variation {
        let label = |variation: &str| {
            Variation::ALL
                .into_iter()
                .find(|known| format!("{known:?}") == variation)
                .map_or_else(|| variation.to_owned(), |known| known.label().to_owned())
        };
        parts.push(format!(
            "their variation is {} where this {whose}'s is {}",
            label(&kept.variation),
            label(&own.variation)
        ));
    }
    if kept.parameters != own.parameters {
        let rows = |count: usize| match count {
            1 => "1 statistical parameter".to_owned(),
            count => format!("{count} statistical parameters"),
        };
        parts.push(if kept.parameters.len() == own.parameters.len() {
            format!("their statistical parameters differ from this {whose}'s")
        } else {
            format!(
                "they vary {} where this {whose} varies {}",
                rows(kept.parameters.len()),
                own.parameters.len()
            )
        });
    }
    if kept.deck_digest != own.deck_digest {
        parts.push(format!(
            "their circuit, models or simulator options differ from this {whose}'s"
        ));
    }
    if kept.settings_digest != own.settings_digest {
        parts.push(format!(
            "the settings of their analyses differ from this {whose}'s"
        ));
    }
    if kept.files_digest != own.files_digest {
        parts.push("a data file or a Verilog-A module that they read has changed".to_owned());
    }
    let last = parts.pop()?;
    Some(if parts.is_empty() {
        last
    } else {
        format!("{} and {last}", parts.join(", "))
    })
}

#[cfg(test)]
mod tests {
    use super::super::{RunMode, RunSetAction, RunSetState, dispatch};
    use super::*;

    fn edit(state: &mut RunSetState, edit: MonteCarloEdit) -> Result<(), String> {
        let done = dispatch(state, RunSetAction::MonteCarlo(edit));
        done.refusal.map_or(Ok(()), |refusal| Err(refusal.message))
    }

    #[test]
    fn a_monte_carlo_setup_is_saved_and_each_edit_is_one_step_of_undo() {
        let mut state = RunSetState::default();
        let before = state.snapshot();
        assert!(dispatch(&mut state, RunSetAction::SetMode(RunMode::MonteCarlo)).was_adopted());
        edit(&mut state, MonteCarloEdit::SetTrials(200)).expect("trials");
        edit(
            &mut state,
            MonteCarloEdit::SetMethod(SamplingMethod::LatinHypercube),
        )
        .expect("Latin hypercube");
        edit(
            &mut state,
            MonteCarloEdit::AddParameter {
                parameter: "vth0".into(),
                model: Some("nch".into()),
                file: "cmos180.lib".into(),
            },
        )
        .expect("a model card's parameter");
        let id = state.monte_carlo.parameters[0].id.clone();
        edit(
            &mut state,
            MonteCarloEdit::SetSigma {
                id: id.clone(),
                sigma: 4.2e-3,
                percent: false,
            },
        )
        .expect("sigma");
        edit(
            &mut state,
            MonteCarloEdit::SetVariesIn {
                id: id.clone(),
                varies_in: VariesIn::ProcessAndMismatch,
            },
        )
        .expect("both");

        let json = serde_json::to_string(&state).expect("the run set saves");
        let read: RunSetState = serde_json::from_str(&json).expect("and reads back");
        assert_eq!(read.mode, RunMode::MonteCarlo);
        assert_eq!(read.monte_carlo, state.monte_carlo);
        assert_eq!(read.monte_carlo.run_label(), "Monte Carlo, 200 trials");
        assert_eq!(read.monte_carlo.parameters[0].label(), "vth0 (nch)");

        // One edit undoes alone.
        let mid = state.snapshot();
        edit(&mut state, MonteCarloEdit::RemoveParameter { id }).expect("remove");
        assert!(state.monte_carlo.parameters.is_empty());
        state.restore_snapshot(mid);
        assert_eq!(state.monte_carlo.parameters.len(), 1);

        state.restore_snapshot(before);
        assert_eq!(state.mode, RunMode::SweepsAndCorners);
        assert!(state.monte_carlo.is_default());
    }

    #[test]
    fn a_setup_that_cannot_run_is_refused_with_what_to_change() {
        let mut state = RunSetState::default();
        let refused = edit(&mut state, MonteCarloEdit::SetTrials(0)).expect_err("no trials");
        assert!(refused.contains("at least 1"), "{refused}");
        let refused = edit(&mut state, MonteCarloEdit::SetConfidence(100.0)).expect_err("100 %");
        assert!(refused.contains("below 100"), "{refused}");
        let refused = edit(&mut state, MonteCarloEdit::SetFirstTrial(0)).expect_err("trial 0");
        assert!(refused.contains("1 or later"), "{refused}");
        let add = MonteCarloEdit::AddParameter {
            parameter: "tox".into(),
            model: None,
            file: "cmos180.lib".into(),
        };
        edit(&mut state, add.clone()).expect("tox");
        let refused = edit(&mut state, add).expect_err("twice");
        assert!(refused.contains("already in the list"), "{refused}");
        let id = state.monte_carlo.parameters[0].id.clone();
        let refused = edit(
            &mut state,
            MonteCarloEdit::SetSigma {
                id,
                sigma: -1.0,
                percent: true,
            },
        )
        .expect_err("negative sigma");
        assert!(refused.contains("0 or more"), "{refused}");
    }

    #[test]
    fn a_later_first_trial_keeps_the_design_and_counts_from_there() {
        let setup = MonteCarloSetup {
            first_trial: 51,
            trials: 10,
            ..MonteCarloSetup::default()
        };
        assert_eq!(
            setup.trial_numbers().collect::<Vec<_>>(),
            (51..61).collect::<Vec<_>>()
        );
        assert_eq!(setup.last_trial(), 60);
        assert_eq!(
            MonteCarloSetup {
                trials: 1,
                ..MonteCarloSetup::default()
            }
            .run_label(),
            "Monte Carlo, 1 trial"
        );
    }
}
