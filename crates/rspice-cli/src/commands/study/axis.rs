//! Resolve a typed axis before authorizing any task. Keep the exact source
//! snapshot, not a promise to reread a deck after validating its siblings.
use super::{CliError, Path, PreparedPoint, PreparedRunSnapshot, check_abort, invalid};
use rspice_core::analysis::monte_carlo::{Distribution, Xorshift128Plus};
use rspice_core::{Netlist, ResourceKind, ResourceLimitError, ResourceLimits};
use rspice_simulation::netlist_preparation::splice_before_terminal_end_card;
use rspice_simulation::study_document::{StudyAxis, StudyDistribution};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Coordinate {
    Sweep {
        parameter: String,
        value: f64,
    },
    Corner {
        section: String,
    },
    MonteCarlo {
        trial: usize,
        seed: u64,
        parameters: BTreeMap<String, f64>,
    },
}

pub(super) struct AxisPlan<'a> {
    pub axis: &'a StudyAxis,
    pub tasks: usize,
    pub source: &'a str,
    pub path: &'a Path,
    pub limits: ResourceLimits,
    pub model_bytes: usize,
}

fn unsupported(message: impl Into<String>) -> CliError {
    rspice_core::SimulationError::UnsupportedCapability(Box::new(
        rspice_core::UnsupportedCapabilityError::new("study.axis", message.into()),
    ))
    .into()
}

fn deck_support(deck: &Netlist) -> Result<(), CliError> {
    if !deck.bias_files.saves.is_empty()
        || !deck.wave_files.is_empty()
        || deck.options.restart.is_some()
        || deck
            .options
            .add_resistors
            .as_ref()
            .is_some_and(|r| !r.is_empty())
        || deck.options.efficiency.requested()
        || !deck.spectre_statistics.variations.is_empty()
        || !deck.options.part_tolerances.is_empty()
    {
        return Err(unsupported(
            "Use rspice run for deck-directed file writes, efficiency, native statistics and part tolerances",
        ));
    }
    Ok(())
}

impl AxisPlan<'_> {
    fn bad(&self, reason: impl Into<String>) -> CliError {
        invalid(self.path, reason.into(), None)
    }

    fn limit(
        &self,
        resource: ResourceKind,
        requested: usize,
        limit: usize,
    ) -> Result<(), CliError> {
        ResourceLimitError::ensure(resource, requested, limit).map_err(|source| {
            CliError::ResourceLimit {
                path: self.path.into(),
                source,
            }
        })
    }

    fn nominal(&self, deck: &Netlist, parameter: &str, sampled: bool) -> Result<f64, CliError> {
        let name = parameter.to_ascii_uppercase();
        if !name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            || matches!(name.as_str(), "TEMP" | "TEMPER" | "VT")
        {
            return Err(self.bad(format!("invalid study axis parameter {parameter:?}")));
        }
        if !deck.params.has_any_parameter_binding(&name) {
            return Err(self.bad(format!("Undefined study parameter {parameter:?}")));
        }
        let Some(value) = deck
            .params
            .get_complex(&name)
            .filter(|v| v.im == 0.0 && v.re.is_finite() && (!sampled || v.re != 0.0))
        else {
            return Err(self.bad(format!(
                "study parameter {parameter:?} is undefined or ineligible"
            )));
        };
        Ok(value.re)
    }

    pub fn expand(
        &self,
        mut prepare: impl FnMut(&str) -> Result<(PreparedRunSnapshot, Netlist), CliError>,
    ) -> Result<Vec<PreparedPoint>, CliError> {
        let count = match self.axis {
            StudyAxis::Sweep { values, .. } => values.len(),
            StudyAxis::Corner { sections, .. } => sections.len(),
            StudyAxis::MonteCarlo { trials, .. } => *trials,
        };
        if count == 0 {
            return Err(self.bad("A study axis requires at least one coordinate"));
        }
        self.limit(
            ResourceKind::BatchRuns,
            count.saturating_mul(self.tasks.max(1)),
            self.limits.max_batch_runs,
        )?;
        self.limit(
            ResourceKind::ExpandedSourceBytes,
            count.saturating_mul(self.source.len()),
            self.limits.max_expanded_source_bytes,
        )?;
        let nominal = if matches!(self.axis, StudyAxis::Corner { .. }) {
            None // The library may supply names required to parse even the first point.
        } else {
            let (_, deck) = prepare(self.source)?;
            deck_support(&deck)?;
            Some(deck)
        };
        let mut points = Vec::new();
        let mut expanded = 0usize;
        let mut dependencies = self.model_bytes;
        let mut add = |coordinate: Coordinate, source: &str| -> Result<(), CliError> {
            check_abort(None)?;
            let (snapshot, deck) = prepare(source)?;
            deck_support(&deck)?;
            coordinate.validate(&deck, &snapshot)?;
            expanded = expanded.saturating_add(snapshot.executable_netlist().len());
            self.limit(
                ResourceKind::ExpandedSourceBytes,
                expanded,
                self.limits.max_expanded_source_bytes,
            )?;
            dependencies = check_dependencies(&snapshot, dependencies, self.limits, self.path)?;
            points.push(PreparedPoint::new(
                snapshot,
                &deck,
                self.path,
                Some(coordinate),
            )?);
            Ok(())
        };
        match self.axis {
            StudyAxis::Sweep { parameter, values } => {
                self.nominal(nominal.as_ref().expect("sweep deck"), parameter, false)?;
                for &value in values {
                    check_abort(None)?;
                    if !value.is_finite() {
                        return Err(self.bad("Nonfinite study sweep value"));
                    }
                    let source = splice_before_terminal_end_card(
                        self.source,
                        &format!(".param {parameter}={value:e}"),
                    );
                    add(
                        Coordinate::Sweep {
                            parameter: parameter.clone(),
                            value,
                        },
                        &source,
                    )?;
                }
            }
            StudyAxis::Corner { library, sections } => {
                if library.to_str().is_none_or(|path| {
                    path.is_empty() || path.contains('"') || path.chars().any(char::is_control)
                }) {
                    return Err(self.bad("Invalid corner library path"));
                }
                let mut seen = HashSet::new();
                for section in sections {
                    check_abort(None)?;
                    if section.is_empty()
                        || !section
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                        || !seen.insert(section.to_ascii_uppercase())
                    {
                        return Err(
                            self.bad(format!("Invalid or duplicate corner section {section:?}"))
                        );
                    }
                    let source =
                        crate::commands::run::with_corner_library(self.source, library, section);
                    add(
                        Coordinate::Corner {
                            section: section.clone(),
                        },
                        &source,
                    )?;
                }
            }
            StudyAxis::MonteCarlo {
                start,
                trials,
                seed,
                parameters,
                distribution,
                spread,
            } => {
                let end = start
                    .checked_add(*trials)
                    .ok_or_else(|| self.bad("Monte Carlo trial range overflows"))?;
                self.limit(ResourceKind::BatchRuns, end, self.limits.max_batch_runs)?;
                self.limit(
                    ResourceKind::ResultValues,
                    end.saturating_mul(parameters.len()),
                    self.limits.max_result_values,
                )?;
                if parameters.is_empty() || !spread.is_finite() || *spread < 0.0 {
                    return Err(self.bad("Monte Carlo requires named parameters and a finite nonnegative relative spread"));
                }
                let mut params = BTreeMap::new();
                let deck = nominal.as_ref().expect("Monte Carlo deck");
                for name in parameters {
                    let value = self.nominal(deck, name, true)?;
                    if params.insert(name.to_ascii_uppercase(), value).is_some() {
                        return Err(self.bad(format!("Duplicate Monte Carlo parameter {name:?}")));
                    }
                }
                let law = match *distribution {
                    StudyDistribution::Uniform => Distribution::Uniform { tolerance: *spread },
                    StudyDistribution::Gaussian => Distribution::Gaussian { sigma: *spread },
                    StudyDistribution::WorstCase => Distribution::WorstCase { tolerance: *spread },
                };
                // Same normalized parameter order, generator and draw count as
                // the deck engine, including rejected Gaussian draws before START.
                let mut rng = Xorshift128Plus::new(*seed);
                for trial in 0..end {
                    check_abort(None)?;
                    let mut bindings = BTreeMap::new();
                    let mut cards = String::new();
                    for (name, &value) in &params {
                        check_abort(None)?;
                        let draw = law.sample(&mut rng, value);
                        if trial < *start {
                            continue;
                        }
                        if !draw.is_finite() {
                            return Err(self.bad(format!(
                                "Nonfinite Monte Carlo draw for {name} at trial {trial}"
                            )));
                        }
                        bindings.insert(name.clone(), draw);
                        writeln!(cards, ".param {name}={draw:e}").expect("write string");
                    }
                    if trial >= *start {
                        let source = splice_before_terminal_end_card(self.source, cards.trim_end());
                        add(
                            Coordinate::MonteCarlo {
                                trial,
                                seed: *seed,
                                parameters: bindings,
                            },
                            &source,
                        )?;
                    }
                }
            }
        }
        Ok(points)
    }
}

impl Coordinate {
    fn validate(&self, deck: &Netlist, snapshot: &PreparedRunSnapshot) -> Result<(), CliError> {
        let verify = |parameter: &str, value: f64| {
            if deck
                .params
                .get_complex(parameter)
                .is_some_and(|v| v.re == value && v.im == 0.0)
            {
                Ok(())
            } else {
                Err(unsupported(format!(
                    "The circuit did not bind {parameter} to {value} at this coordinate"
                )))
            }
        };
        match self {
            Self::Sweep { parameter, value } => verify(parameter, *value),
            Self::MonteCarlo { parameters, .. } => {
                parameters.iter().try_for_each(|(k, v)| verify(k, *v))
            }
            Self::Corner { section } => {
                if snapshot.sealed_source_dependencies().iter().any(|d| {
                    d.selected_section()
                        .is_some_and(|s| s.eq_ignore_ascii_case(section))
                }) {
                    Ok(())
                } else {
                    Err(unsupported(format!(
                        "No resolved library for corner section {section}"
                    )))
                }
            }
        }
    }
}

pub(super) fn check_dependencies(
    snapshot: &PreparedRunSnapshot,
    prior: usize,
    limits: ResourceLimits,
    path: &Path,
) -> Result<usize, CliError> {
    let mut bytes = prior.saturating_add(snapshot.sealed_data_bytes());
    let mut seen = HashSet::new();
    for dependency in snapshot.sealed_source_dependencies() {
        if seen.insert(dependency.resolved_path()) {
            bytes = bytes.saturating_add(dependency.source().len());
        }
    }
    ResourceLimitError::ensure(
        ResourceKind::DependencySourceBytes,
        bytes,
        limits.max_dependency_source_bytes,
    )
    .map_err(|source| CliError::ResourceLimit {
        path: path.into(),
        source,
    })?;
    Ok(bytes)
}
