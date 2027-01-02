//! A numerical result cannot close a task whose authored checks disappeared.
//! Freeze required names while the exact parsed source is available.
use super::{CliError, Path, PreparedRunSnapshot, invalid};
use rspice_core::Netlist;
use rspice_results::analysis_result::AnalysisResult;
use rspice_results::analysis_type::AnalysisType;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(super) struct RequiredChecks(HashMap<AnalysisType, Expected>);

struct Expected {
    assertions: Vec<String>,
    measurements: Vec<String>,
}

fn unsupported(message: String) -> CliError {
    rspice_core::SimulationError::UnsupportedCapability(Box::new(
        rspice_core::UnsupportedCapabilityError::new("study.checks", message),
    ))
    .into()
}

impl RequiredChecks {
    pub(super) fn collect(
        deck: &Netlist,
        snapshot: &PreparedRunSnapshot,
        path: &Path,
    ) -> Result<Self, CliError> {
        let mut required = Self::default();
        if deck.measurements.is_empty() && deck.assertions.is_empty() {
            return Ok(required);
        }
        let receipt = snapshot
            .prepared_run_receipt()
            .map_err(|e| invalid(path, e.to_string(), None))?;
        // Several analyses can share a card, and different cards can share a
        // name. Track identities only while the parsed slices are borrowed.
        let mut assertions = HashSet::new();
        let mut measurements = HashSet::new();
        for task in receipt.tasks() {
            let ty = task.result_analysis_type();
            if required.0.contains_key(&ty) {
                continue;
            }
            let kind = ty.spice_command().trim_start_matches('.');
            let mut expected = Expected {
                assertions: vec![],
                measurements: vec![],
            };
            for card in crate::checks::required_assertions(deck, kind) {
                assertions.insert(std::ptr::from_ref(card));
                expected.assertions.push(card.name.clone());
            }
            for card in crate::checks::required_measurements(deck, kind) {
                if card.analysis.ends_with("_CONT") {
                    return Err(unsupported(format!(
                        "Study tasks cannot retain continuous measurement {}. Use rspice run for the full record sequence",
                        card.name
                    )));
                }
                if ty == AnalysisType::DcOp {
                    return Err(unsupported(format!(
                        "Operating point study tasks cannot retain .MEAS OP {}. Run the authored deck with rspice run",
                        card.name
                    )));
                }
                measurements.insert(std::ptr::from_ref(card));
                // A result names a measurement as its card writes it.
                let written = deck.measurement_as_written(&card.name);
                expected
                    .measurements
                    .push(written.unwrap_or(&card.name).to_owned());
            }
            required.0.insert(ty, expected);
        }
        if let Some(card) = deck
            .measurements
            .iter()
            .find(|card| !measurements.contains(&std::ptr::from_ref(*card)))
        {
            return Err(unsupported(format!(
                "No study task evaluates .MEAS {} {}",
                card.analysis, card.name
            )));
        }
        if let Some(card) = deck
            .assertions
            .iter()
            .find(|card| !assertions.contains(&std::ptr::from_ref(*card)))
        {
            return Err(unsupported(format!(
                "No study task evaluates .ASSERT {}",
                card.name
            )));
        }
        Ok(required)
    }

    pub(super) fn verify(&self, ty: AnalysisType, result: &AnalysisResult) -> Result<(), CliError> {
        use crate::checks::unaccounted;
        let Some(required) = self.0.get(&ty) else {
            return Ok(());
        };
        let missing = unaccounted(
            required.assertions.iter().map(String::as_str),
            result.checks.assertions.iter().map(|a| a.name.as_str()),
        )
        .next()
        .map(|name| format!("assertion {name}"))
        .or_else(|| {
            unaccounted(
                required.measurements.iter().map(String::as_str),
                result.measurements.iter().map(|m| m.name.as_str()),
            )
            .next()
            .map(|name| format!("measurement {name}"))
        });
        if let Some(check) = missing {
            return Err(unsupported(format!(
                "Study task {} did not retain required {check}",
                ty.spice_command()
            )));
        }
        Ok(())
    }
}
