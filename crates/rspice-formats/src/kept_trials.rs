//! A Monte Carlo campaign's kept trials, as Export kept trials writes them
//! and Import kept trials reads them: the campaign the trials were drawn
//! for, and the record of the run that kept them.
//!
//! The record is the run's project record with every sample held in it, so
//! the file reads back in any project without the store the run wrote it
//! from.

use rspice_results::run_facts::MonteCarloCampaign;
use serde::{Deserialize, Serialize};

use crate::project_results::ProjectSimulationRun;

/// The extension a kept-trials file carries.
pub const EXTENSION: &str = "rspice-trials";

const FORMAT: &str = "rspice.kept-trials";
const VERSION: u32 = 1;

/// A decoded kept-trials file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeptTrials {
    format: String,
    version: u32,
    /// The campaign the trials were drawn for.
    pub campaign: MonteCarloCampaign,
    /// The record of the run that kept them.
    pub run: ProjectSimulationRun,
}

/// The file for `run`'s kept trials of `campaign`.
pub fn encode(campaign: &MonteCarloCampaign, run: ProjectSimulationRun) -> Result<String, String> {
    serde_json::to_string(&KeptTrials {
        format: FORMAT.to_owned(),
        version: VERSION,
        campaign: campaign.clone(),
        run,
    })
    .map_err(|error| format!("The kept trials could not be written: {error}"))
}

/// Read a kept-trials file. Refused where it is another kind of file, a
/// later version, or a run that does not keep the campaign it names.
pub fn decode(text: &str) -> Result<KeptTrials, String> {
    let file: KeptTrials = serde_json::from_str(text)
        .map_err(|error| format!("The file is not a kept-trials file RSpice can read: {error}"))?;
    if file.format != FORMAT {
        return Err("The file is not a kept-trials file.".to_owned());
    }
    if file.version != VERSION {
        return Err(format!(
            "The file is kept-trials version {}; this RSpice reads version {VERSION}.",
            file.version
        ));
    }
    let kept = file
        .run
        .facts
        .as_ref()
        .and_then(|facts| facts.monte_carlo.as_ref());
    if kept != Some(&file.campaign) {
        return Err("The file's run does not keep the campaign the file names.".to_owned());
    }
    Ok(file)
}
