//! The engine's own structural refusals, stated against the drawing.
//!
//! Once a run is prepared, every deck it dispatches is built the way the runner
//! builds it, and what the engine refuses there is a blocker
//! (`PreparedRunSnapshot::engine_refusals`). A refusal stated here is one the
//! engine makes, never one drawn from a DC-conduction model of the drawing's
//! own, which would refuse coupling capacitors the engine solves, ignore
//! `.OPTIONS RSHUNT`, and restate the voltage-source loop the design rules
//! already own.
//!
//! The engine names deck nodes and elements. Each is read back to the object
//! drawn in the occurrence it belongs to, through the configured hierarchy the
//! deck was written from, so a finding opens that occurrence's cell view with
//! the object selected. An element inside a part's own subcircuit opens the
//! part. A name with no drawn object — a node inside a library model, an
//! element the deck adds — is located in the deck instead.

use std::sync::Arc;

use rspice_design::connectivity::summary::DesignNet;
use rspice_simulation::execution::{DeckConverters, EngineRefusal, EngineRefusalKind, RefusedTask};

use crate::workbench::app_state::run_preflight::{CheckedConverter, CheckedConverters};
use rspice_simulation_contract::options::SimulationOptions;
use rspice_vocabulary::hierarchy_path::InstancePath;

use crate::simulation::plan::NumericOverrideOption;
use crate::state::{CellViewRef, Component};
use crate::state::{DrawnObject, PreflightIssue, PreflightRemediation};
use crate::workbench::model_bins::{DrawnElement, drawn_element};
use rspice_app_state::workbench::app_state::model::Model;

/// Row labels the Solver surface states as enforced contract. The refusal and
/// the statement of the rule use one vocabulary.
const NO_DC_PATH_CHECK: &str = "Nodes without a DC path";
const LOOP_CHECK: &str = "Voltage-source loops";
const BIN_CHECK: &str = "Model-bin coverage";
const BUILD_CHECK: &str = "Netlist";
const VALUE_CHECK: &str = "Component value";
const CONNECT_CHECK: &str = "Connect rules";
const NPORT_CHECK: &str = "S-parameter block";
const TONE_CHECK: &str = "Harmonic-balance tones";
const QUASI_PERIODIC_TONE_CHECK: &str = "Quasi-periodic tones";

/// How many refused tasks a finding names before it counts the rest.
const QUOTED_TASK_LIMIT: usize = 4;

/// Whether a finding's rule code is this check's refusal of a transistor no
/// bin holds, whichever producer's family the store files it under.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn is_uncovered_bin_code(code: &str) -> bool {
    code.ends_with(
        &rspice_app_state::workbench::app_state::diagnostic_store::producers::screaming_code(
            "", BIN_CHECK,
        ),
    )
}

/// One blocker per object each refusal names.
pub(in crate::workbench) fn engine_refusal_issues(
    model: &Model,
    refusals: &[EngineRefusal],
) -> Vec<PreflightIssue> {
    if refusals.is_empty() {
        return Vec::new();
    }
    let drawing = DrawnDesign::configured(model);
    refusals
        .iter()
        .flat_map(|refusal| issues_for(refusal, &drawing))
        .collect()
}

/// The blocker an instance's value that reads a name nothing defines stands
/// as, on the instance drawn with it.
pub(super) fn undefined_value_issue(
    model: &Model,
    value: &rspice_core::netlist::UndefinedInstanceValueError,
) -> PreflightIssue {
    let (instance, remediation) =
        DrawnDesign::configured(model).element(&value.qualified_instance_name);
    // The engine folds a name's case; the reader looks for it as written.
    let written = value
        .expression
        .to_ascii_lowercase()
        .find(&value.missing.to_ascii_lowercase())
        .and_then(|start| value.expression.get(start..start + value.missing.len()))
        .unwrap_or(&value.missing);
    PreflightIssue {
        check: VALUE_CHECK.to_owned(),
        headline: None,
        observed: format!(
            "{instance} sets {} to '{}', but nothing defines '{written}'.",
            value.parameter_name.to_ascii_lowercase(),
            value.expression
        ),
        required: Some("Write a number, or define the parameter the value names".to_owned()),
        remediation,
    }
}

/// The converters the checked decks insert, each with the drawn net it
/// converts.
pub(super) fn checked_converters(model: &Model, sets: &[DeckConverters]) -> Vec<CheckedConverters> {
    if sets.is_empty() {
        return Vec::new();
    }
    let drawing = DrawnDesign::configured(model);
    sets.iter()
        .map(|set| CheckedConverters {
            tasks: set.tasks.iter().map(|task| task.label.clone()).collect(),
            converters: set
                .converters
                .iter()
                .map(|converter| CheckedConverter {
                    cells: converter.report_row(),
                    location: converter.location.clone(),
                    values: converter
                        .supply
                        .iter()
                        .map(ToString::to_string)
                        .chain(converter.parameters.iter().map(ToString::to_string))
                        .collect(),
                    net: drawing.node(&converter.boundary).1,
                })
                .collect(),
        })
        .collect()
}

/// The blocker for a build pass that ended without saying what the engine
/// refuses. A run the pass could not speak for is not authorized.
pub(super) fn no_verdict_issue() -> PreflightIssue {
    PreflightIssue {
        check: BUILD_CHECK.to_owned(),
        headline: None,
        observed: "The engine stopped building the decks before it decided.".to_owned(),
        required: None,
        remediation: PreflightRemediation::NetlistSource { line: None },
    }
}

fn issues_for(refusal: &EngineRefusal, drawing: &DrawnDesign<'_>) -> Vec<PreflightIssue> {
    let refused_by = refused_by(&refusal.tasks);
    match &refusal.kind {
        EngineRefusalKind::NoDcPath { nodes } => nodes
            .iter()
            .map(|node| {
                let (named, remediation) = drawing.node(node);
                PreflightIssue {
                    check: NO_DC_PATH_CHECK.to_owned(),
                    headline: None,
                    observed: format!(
                        "No DC path to ground from node {named}, and a source forces current \
                         into it: capacitors and current sources do not conduct at DC, so \
                         nothing sets its operating-point voltage. Refused by {refused_by}."
                    ),
                    // The setting as the Solver page labels it, so the
                    // reader can find it; the card only says what it writes.
                    required: Some(format!(
                        "Give the node a conducting path to ground, or set {} on the {} \
                         page, which shunts every node to ground",
                        NumericOverrideOption::Rshunt.label(),
                        crate::state::SimulationPage::Solver.label()
                    )),
                    remediation,
                }
            })
            .collect(),
        // A loop of voltage sources alone is also the design rule's, and a
        // loop it finds is an error that cannot be lowered or waived: the
        // pass stops on it before any deck is built. So a loop the engine
        // refuses here is one the rule did not report — sources a text or
        // model-library cell writes, or a card the netlister adds, such as a
        // loop probe's — and this row is the only one that states it.
        EngineRefusalKind::BranchVoltageLoop(branch_loop) => {
            let members: Vec<String> = branch_loop
                .members
                .iter()
                .map(|member| drawing.element(member).0)
                .collect();
            // The element that closed the loop is where it is shown.
            let closing = branch_loop.members.last().map_or(
                PreflightRemediation::NetlistSource { line: None },
                |member| drawing.element(member).1,
            );
            let (observed, required) = if branch_loop.through_inductor {
                (
                    format!(
                        "Voltage sources and inductors {} form a closed loop: the DC solve \
                         shorts each inductor, so the current around the loop is undetermined.",
                        members.join(", ")
                    ),
                    "Add a resistive element inside the loop",
                )
            } else {
                (
                    format!(
                        "Voltage sources {} form a closed loop: the current around the loop is \
                         undetermined.",
                        members.join(", ")
                    ),
                    "Add a series element inside the loop, or remove one source",
                )
            };
            vec![PreflightIssue {
                check: LOOP_CHECK.to_owned(),
                headline: None,
                observed: format!("{observed} Refused by {refused_by}."),
                required: Some(required.to_owned()),
                remediation: closing,
            }]
        }
        EngineRefusalKind::UncoveredModelBin(gap) => vec![uncovered_bin_issue(
            gap,
            &format!("Refused by {refused_by}."),
            drawing,
        )],
        // A boundary is shown on the instance whose port it is; a refusal
        // about the rules themselves on the page where the block is named.
        // Either way the setting is named, because naming a block is the
        // remedy a design that ships several needs, and the only one a
        // library the reader cannot edit leaves.
        EngineRefusalKind::ConnectRules { message, instance } => {
            let (required, remediation) = match instance.as_deref() {
                Some(instance) => (
                    format!(
                        "Add a connect rule that converts across this boundary, in the block \
                         named in {} on the Connect rules page",
                        SimulationOptions::CONNECT_RULES_LABEL
                    ),
                    drawing.element(instance).1,
                ),
                None => (
                    format!(
                        "Name one connectrules block the design declares in {} on the \
                         Connect rules page, when it declares more than one",
                        SimulationOptions::CONNECT_RULES_LABEL
                    ),
                    PreflightRemediation::ConnectRules,
                ),
            };
            vec![PreflightIssue {
                check: CONNECT_CHECK.to_owned(),
                headline: None,
                observed: format!(
                    "{}. Refused by {refused_by}.",
                    message.trim_end_matches('.')
                ),
                required: Some(required),
                remediation,
            }]
        }
        // A tone off the basis is shown on the source that plays it.
        EngineRefusalKind::OffBasisTone {
            message,
            source,
            quasi_periodic,
        } => {
            let (check, analysis) = if *quasi_periodic {
                (QUASI_PERIODIC_TONE_CHECK, "quasi-periodic steady state")
            } else {
                (TONE_CHECK, "harmonic balance")
            };
            vec![PreflightIssue {
                check: check.to_owned(),
                headline: None,
                observed: format!(
                    "{}. Refused by {refused_by}.",
                    message.trim_end_matches('.')
                ),
                required: Some(format!(
                    "Add the tone to the {analysis}, or remove it from the source"
                )),
                remediation: drawing.element(source).1,
            }]
        }
        // Settings the harmonic balance cannot solve on are shown in them.
        EngineRefusalKind::HarmonicBalance { message, remedy } => vec![PreflightIssue {
            check: TONE_CHECK.to_owned(),
            headline: None,
            observed: format!(
                "{}. Refused by {refused_by}.",
                message.trim_end_matches('.')
            ),
            required: remedy.map(str::to_owned),
            remediation: PreflightRemediation::SimulationPlan {
                analysis: refusal.tasks.first().map(|task| task.analysis),
            },
        }],
        EngineRefusalKind::NPort { message, instance } => vec![PreflightIssue {
            check: NPORT_CHECK.to_owned(),
            headline: None,
            observed: format!(
                "{}. Refused by {refused_by}.",
                message.trim_end_matches('.')
            ),
            required: Some(
                "Give the block a Touchstone file with as many ports as it connects".to_owned(),
            ),
            remediation: drawing.element(instance).1,
        }],
        EngineRefusalKind::PointValues {
            message,
            dimension_id,
        } => vec![super::row_value_issue(message, dimension_id.as_deref())],
        EngineRefusalKind::Build { message, instance } => {
            let remediation = instance.as_deref().map_or(
                PreflightRemediation::NetlistSource { line: None },
                |instance| drawing.element(instance).1,
            );
            vec![PreflightIssue {
                check: BUILD_CHECK.to_owned(),
                headline: None,
                observed: format!(
                    "{}. Refused by {refused_by}.",
                    message.trim_end_matches('.')
                ),
                required: None,
                remediation,
            }]
        }
    }
}

/// The refused tasks, as the run labels them, quoted up to the limit.
fn refused_by(tasks: &[RefusedTask]) -> String {
    let quoted = tasks
        .iter()
        .take(QUOTED_TASK_LIMIT)
        .map(|task| task.label.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    match tasks.len().saturating_sub(QUOTED_TASK_LIMIT) {
        0 => quoted,
        remaining => format!("{quoted} (and {remaining} more)"),
    }
}

/// The blockers for a design whose transistors no bin of their family holds,
/// when preparing the test refused it before any deck was built: one on each
/// transistor as drawn, as the engine pass states it for a deck it refuses.
/// None when the engine's decisions over the design deck name no such
/// transistor, and the refusal is stated as preparation failed.
pub(super) fn uncovered_design_bins(model: &Model) -> Vec<PreflightIssue> {
    let Ok(decisions) = crate::workbench::model_bins::design_bin_decisions(model) else {
        return Vec::new();
    };
    if decisions.gaps.is_empty() {
        return Vec::new();
    }
    let drawing = DrawnDesign::configured(model);
    decisions
        .gaps
        .iter()
        .map(|gap| uncovered_bin_issue(gap, "Every point of the test is refused.", &drawing))
        .collect()
}

/// The blocker on a transistor no bin of its family holds: its size, the
/// family, and the nearest bin's window, then `refused`, which says what the
/// run cannot do.
fn uncovered_bin_issue(
    gap: &rspice_core::engine::ModelBinCoverageGap,
    refused: &str,
    drawing: &DrawnDesign<'_>,
) -> PreflightIssue {
    let (named, remediation) = drawing.element(&gap.element);
    let family = rspice_core::netlist::card_as_written(&gap.family, &gap.element);
    let bin = rspice_core::netlist::card_as_written(&gap.nearest.model, &gap.element);
    let nearest = &gap.nearest.geometry;
    let mut evaluated = vec![
        format!("L={}", length(gap.length)),
        format!("W={}", length(gap.width)),
    ];
    let mut covered = vec![
        format!("L {}", span(nearest.length.min, nearest.length.max)),
        format!("W {}", span(nearest.width.min, nearest.width.max)),
    ];
    if gap.nfin.is_some() || nearest.nfin.min.is_some() || nearest.nfin.max.is_some() {
        evaluated.push(format!("NFIN={}", count(gap.nfin)));
        covered.push(format!(
            "NFIN {}–{}",
            count(nearest.nfin.min),
            count(nearest.nfin.max)
        ));
    }
    PreflightIssue {
        check: BIN_CHECK.to_owned(),
        headline: None,
        observed: format!(
            "{named} at {} falls in no bin of model {family}; the nearest bin, {bin}, covers {}. \
             {refused}",
            evaluated.join(", "),
            covered.join(", ")
        ),
        required: Some("Size the device inside a bin of its model at every point".to_owned()),
        remediation,
    }
}

/// A length in micrometres, the unit model bins are authored in.
fn length(metres: Option<f64>) -> String {
    metres.map_or_else(
        || "unset".to_owned(),
        |metres| format!("{} µm", significant(metres * 1e6)),
    )
}

fn span(min: Option<f64>, max: Option<f64>) -> String {
    let bound = |metres: Option<f64>| {
        metres.map_or_else(|| "any".to_owned(), |metres| significant(metres * 1e6))
    };
    format!("{}–{} µm", bound(min), bound(max))
}

fn count(value: Option<f64>) -> String {
    value.map_or_else(|| "unset".to_owned(), significant)
}

/// Four decimals, or four significant figures of a smaller value, without
/// trailing zeros: a size a thousand times too small is not written as none.
fn significant(value: f64) -> String {
    let decimals = if value == 0.0 || !value.is_finite() {
        4
    } else {
        (3 - value.abs().log10().floor() as i32).clamp(4, 20) as usize
    };
    let text = format!("{value:.decimals$}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text.is_empty() || text == "-" {
        "0".to_owned()
    } else {
        text.to_owned()
    }
}

/// One occurrence of the configured design: where it sits, the cell view that
/// draws it, and what that view draws.
struct DrawnOccurrence {
    path: InstancePath,
    cell_view: CellViewRef,
    components: Vec<Component>,
    nets: Arc<Vec<DesignNet>>,
}

/// The configured design as the deck was written from it. An occurrence is
/// looked up when a finding names it, so a design of a million instances
/// costs what its findings name, not what it expands to.
struct DrawnDesign<'a> {
    model: &'a Model,
    /// None when the configuration no longer projects, in which case every
    /// name is located in the deck.
    projection: Option<rspice_design::projection::ConfigurationExecutionProjection>,
}

impl<'a> DrawnDesign<'a> {
    fn configured(model: &'a Model) -> Self {
        Self {
            model,
            projection: model.plan_execution_projection().ok(),
        }
    }

    /// The occurrence an engine name belongs to, when it draws a schematic,
    /// and the name below it.
    fn occurrence(&self, engine_name: &str) -> Option<(DrawnOccurrence, DrawnElement)> {
        let projection = self.projection.as_ref()?;
        let drawn = drawn_element(projection, engine_name)?;
        let key = drawn.cell_view.key();
        let components = projection
            .schematic_buffers()
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(&key))
            .map(|(_, schematic)| schematic.document().components.clone())?;
        let nets = rspice_design::connectivity::summary::projection_nets(
            self.model.library_manager.catalog(),
            projection,
            &key,
        );
        Some((
            DrawnOccurrence {
                path: drawn.path.clone(),
                cell_view: drawn.cell_view.clone(),
                components,
                nets,
            },
            drawn,
        ))
    }

    /// How a finding names a deck node, and where it is shown.
    fn node(&self, engine_name: &str) -> (String, PreflightRemediation) {
        let drawn = self
            .occurrence(engine_name)
            .and_then(|(occurrence, drawn)| {
                // A node inside a part's own subcircuit is drawn nowhere.
                let net = occurrence
                    .nets
                    .iter()
                    .filter(|_| !drawn.inside)
                    .find(|net| net.name.eq_ignore_ascii_case(&drawn.element))?;
                Some((
                    quoted_in(&net.name, &occurrence),
                    PreflightRemediation::Drawing {
                        cell_view: occurrence.cell_view.clone(),
                        object: DrawnObject::Net {
                            name: net.name.clone(),
                            wire: net.wire_ids.first().copied(),
                            component: net.terminals.first().map(|terminal| terminal.component_id),
                        },
                    },
                ))
            });
        drawn.unwrap_or_else(|| {
            (
                format!("'{engine_name}'"),
                PreflightRemediation::NetlistSource { line: None },
            )
        })
    }

    /// How a finding names a deck element, and where it is shown. One inside
    /// a part's own subcircuit is shown at the part, and named by it where
    /// the part is the built-in transistor the subcircuit stands for.
    fn element(&self, engine_name: &str) -> (String, PreflightRemediation) {
        let drawn = self
            .occurrence(engine_name)
            .and_then(|(occurrence, drawn)| {
                let component = if drawn.inside {
                    occurrence.components.iter().find(|component| {
                        self.model
                            .element_run_as(component)
                            .eq_ignore_ascii_case(&drawn.element)
                    })?
                } else {
                    rspice_design::schematic::component::component_for_engine_device(
                        &occurrence.components,
                        &occurrence.path,
                        engine_name,
                    )?
                };
                let name = if component.name.trim().is_empty() {
                    format!("component #{}", component.id)
                } else {
                    component.name.clone()
                };
                let mut named = quoted_in(&name, &occurrence);
                if drawn.inside && component.library_cell.is_some() {
                    named = format!("'{engine_name}', inside {named},");
                }
                Some((
                    named,
                    PreflightRemediation::Drawing {
                        cell_view: occurrence.cell_view.clone(),
                        object: DrawnObject::Component {
                            id: component.id,
                            name,
                        },
                    },
                ))
            });
        drawn.unwrap_or_else(|| {
            (
                format!("'{engine_name}'"),
                PreflightRemediation::NetlistSource { line: None },
            )
        })
    }
}

/// A drawn name, with the occurrence it is drawn in when that is not the
/// configured root.
fn quoted_in(name: &str, occurrence: &DrawnOccurrence) -> String {
    if occurrence.path.is_root() {
        format!("'{name}'")
    } else {
        format!("'{name}' in {}", occurrence.path)
    }
}
