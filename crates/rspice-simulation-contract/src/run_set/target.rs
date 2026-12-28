//! What an axis varies, named by a typed reference.
//!
//! An axis is bound to the plan's temperature, to one of the test's
//! variables, to one independent source of the design, to one parameter of
//! one part of the drawing, to the design's supply sources, or to one model
//! file, whose sections it steps. A name is checked against what the test
//! and the design hold when it is typed, and again whenever the run set is
//! checked, because the variable, the source, the part or the file it names
//! can be removed afterwards.

use rspice_vocabulary::hierarchy_path::InstancePath;
use serde::{Deserialize, Serialize};

use super::RunSetDimensionKind;
use crate::design_variable_quantity::DesignVariableQuantity;

/// What one axis varies.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum AxisTarget {
    /// The temperature every device is evaluated at, in degrees Celsius.
    Temperature,
    /// One model file the test reads, by the name the project gives it,
    /// `None` until one is named: the axis's values are the file's own
    /// sections, which the run reads from it in place of the ones the
    /// test chooses.
    ModelFile { file: Option<String> },
    /// One of the test's variables; `None` until one is named.
    Variable { name: Option<String> },
    /// One independent source of the design, by its deck name; `None` until
    /// one is named.
    Source { name: Option<String> },
    /// One numeric parameter of one part of the drawing: the part by its
    /// path from the design root (`/R3`, or `/amp/R3` for the R3 of the copy
    /// `amp`), `None` until one is named, and the parameter by its name,
    /// [`PRINCIPAL_VALUE`] for the part's value (a resistance, a capacitance,
    /// a source's DC value). The drawing keeps the value it shows; the run
    /// sets the part to each of the axis's values.
    InstanceParameter {
        part: Option<InstancePath>,
        parameter: String,
    },
    /// The design's supply sources, by their deck names; empty until named.
    Supply { sources: Vec<String> },
}

impl AxisTarget {
    /// An axis of `kind` that names nothing yet.
    #[must_use]
    pub fn unbound(kind: RunSetDimensionKind) -> Self {
        match kind {
            RunSetDimensionKind::Temperature => Self::Temperature,
            RunSetDimensionKind::ModelSection => Self::ModelFile { file: None },
            RunSetDimensionKind::Parameter => Self::Variable { name: None },
            RunSetDimensionKind::Source => Self::Source { name: None },
            RunSetDimensionKind::InstanceParameter => Self::InstanceParameter {
                part: None,
                parameter: PRINCIPAL_VALUE.to_owned(),
            },
            RunSetDimensionKind::Supply => Self::Supply {
                sources: Vec::new(),
            },
        }
    }

    /// The kind of axis this reference makes.
    #[must_use]
    pub const fn kind(&self) -> RunSetDimensionKind {
        match self {
            Self::Temperature => RunSetDimensionKind::Temperature,
            Self::ModelFile { .. } => RunSetDimensionKind::ModelSection,
            Self::Variable { .. } => RunSetDimensionKind::Parameter,
            Self::Source { .. } => RunSetDimensionKind::Source,
            Self::InstanceParameter { .. } => RunSetDimensionKind::InstanceParameter,
            Self::Supply { .. } => RunSetDimensionKind::Supply,
        }
    }

    /// Whether the axis is bound by names a person types.
    #[must_use]
    pub const fn takes_names(&self) -> bool {
        matches!(
            self,
            Self::Variable { .. }
                | Self::Source { .. }
                | Self::InstanceParameter { .. }
                | Self::Supply { .. }
                | Self::ModelFile { .. }
        )
    }

    /// The names the reference holds, in the form its field shows and reads
    /// them: a part by its path, followed by the parameter where that is not
    /// the part's value (`/M1:w`).
    #[must_use]
    pub fn names_text(&self) -> String {
        match self {
            Self::Variable { name } | Self::Source { name } | Self::ModelFile { file: name } => {
                name.clone().unwrap_or_default()
            }
            Self::InstanceParameter { part: None, .. } => String::new(),
            Self::InstanceParameter {
                part: Some(part),
                parameter,
            } if parameter == PRINCIPAL_VALUE => part.to_string(),
            Self::InstanceParameter {
                part: Some(part),
                parameter,
            } => format!("{part}:{parameter}"),
            Self::Supply { sources } => sources.join(", "),
            Self::Temperature => String::new(),
        }
    }

    /// What the field holding the names is called.
    #[must_use]
    pub const fn names_label(&self) -> &'static str {
        match self {
            Self::Variable { .. } => "Variable",
            Self::Source { .. } => "Source",
            Self::InstanceParameter { .. } => "Part",
            Self::Supply { .. } => "Sources",
            Self::ModelFile { .. } => "Model file",
            Self::Temperature => "",
        }
    }

    /// The variable this axis sets, when it sets one.
    #[must_use]
    pub fn variable(&self) -> Option<&str> {
        match self {
            Self::Variable { name } => name.as_deref(),
            _ => None,
        }
    }

    /// The source this axis sets, when it sets one.
    #[must_use]
    pub fn source(&self) -> Option<&str> {
        match self {
            Self::Source { name } => name.as_deref(),
            _ => None,
        }
    }

    /// The part and the parameter of it this axis sets, when it sets one.
    #[must_use]
    pub fn instance_parameter(&self) -> Option<(&InstancePath, &str)> {
        match self {
            Self::InstanceParameter {
                part: Some(part),
                parameter,
            } => Some((part, parameter)),
            _ => None,
        }
    }

    /// The model file whose sections this axis steps, when it names one.
    #[must_use]
    pub fn model_file(&self) -> Option<&str> {
        match self {
            Self::ModelFile { file } => file.as_deref(),
            _ => None,
        }
    }

    /// The supply sources this axis scales; empty for any other axis.
    #[must_use]
    pub fn supply_sources(&self) -> &[String] {
        match self {
            Self::Supply { sources } => sources,
            _ => &[],
        }
    }

    /// The reference `text` names for an axis of this kind, read against
    /// what `targets` holds. Text that names nothing is refused, saying why.
    pub fn parse(&self, text: &str, targets: &RunSetTargets) -> Result<Self, String> {
        match self {
            Self::Variable { .. } => {
                let name = one_name(text, "variable")?;
                Ok(Self::Variable {
                    name: Some(targets.variable_named(&name)?),
                })
            }
            Self::Source { .. } => {
                let name = one_name(text, "source")?;
                Ok(Self::Source {
                    name: Some(targets.source_named(&name)?),
                })
            }
            Self::InstanceParameter { parameter, .. } => {
                // `/amp/R3` keeps the parameter the axis sets; `/amp/R3:w`
                // names it.
                let name = one_name(text, "part")?;
                let (name, parameter) = match name.rsplit_once(':') {
                    Some((name, named)) if !named.trim().is_empty() => {
                        (name.to_owned(), named.trim().to_ascii_lowercase())
                    }
                    _ => (name, parameter.clone()),
                };
                let part = targets.part_named(&name, &parameter)?;
                Ok(Self::InstanceParameter {
                    part: Some(part),
                    parameter,
                })
            }
            Self::Supply { .. } => {
                let mut sources: Vec<String> = Vec::new();
                for name in text
                    .split([',', ' ', '\t', '\n'])
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                {
                    let name = targets.source_named(name)?;
                    if sources.iter().any(|held| held.eq_ignore_ascii_case(&name)) {
                        return Err(format!("{name} is named twice."));
                    }
                    sources.push(name);
                }
                if sources.is_empty() {
                    return Err("Name the supply sources this axis sets.".to_owned());
                }
                Ok(Self::Supply { sources })
            }
            Self::ModelFile { .. } => {
                let name = one_name(text, "model file")?;
                Ok(Self::ModelFile {
                    file: Some(targets.model_file_named(&name)?.name.clone()),
                })
            }
            Self::Temperature => Err("This axis names nothing.".to_owned()),
        }
    }

    /// Why this reference cannot run against `targets`, or `None` when it
    /// can. A target the caller does not know is not checked.
    #[must_use]
    pub fn standing(&self, targets: &RunSetTargets) -> Option<String> {
        match self {
            Self::Variable { name: None } => Some("Name the variable this axis sweeps.".to_owned()),
            Self::Variable { name: Some(name) } => targets.variable_named(name).err(),
            Self::Source { name: None } => Some("Name the source this axis sets.".to_owned()),
            Self::Source { name: Some(name) } => targets.source_named(name).err(),
            Self::InstanceParameter { part: None, .. } => {
                Some("Name the part this axis sets.".to_owned())
            }
            Self::InstanceParameter {
                part: Some(part),
                parameter,
            } => targets.part_named(&part.to_string(), parameter).err(),
            Self::Supply { sources } if sources.is_empty() => {
                Some("Name the supply sources this axis sets.".to_owned())
            }
            Self::Supply { sources } => sources
                .iter()
                .find_map(|name| targets.source_named(name).err()),
            Self::ModelFile { file: None } => Some("Name the model file this row sets.".to_owned()),
            Self::ModelFile { file: Some(file) } => targets.model_file_named(file).err(),
            Self::Temperature => None,
        }
    }
}

/// `text` as one name, or why it is not one.
fn one_name(text: &str, noun: &str) -> Result<String, String> {
    let name = text.trim();
    if name.is_empty() {
        return Err(format!("Name the {noun} this axis sets."));
    }
    if name.split_whitespace().nth(1).is_some() || name.contains(',') {
        return Err(format!("An axis sets one {noun}; {name:?} names more."));
    }
    Ok(name.to_owned())
}

/// The name [`AxisTarget::InstanceParameter`] gives a part's principal
/// value: the value its drawing shows beside it.
pub const PRINCIPAL_VALUE: &str = "value";

/// One part of the drawing an axis may sweep: its path from the design root
/// and the numeric parameters it owns, [`PRINCIPAL_VALUE`] among them when
/// its value is a number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartTarget {
    pub path: InstancePath,
    pub parameters: Vec<String>,
}

/// One model file the test reads, which a row may step: its name, as the
/// project gives it, and the sections the file declares, as it spells them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFileTarget {
    pub name: String,
    pub sections: Vec<String>,
}

/// What an axis may name: the test's variables, the independent sources
/// drawn on the testbench, the drawing's parts and the model files the test
/// reads. A list the caller cannot say is `None`, and a name is then taken
/// as written. Beside them, the quantity each variable is labelled with,
/// which a unit written on its axis must agree with, and the machine the
/// run set's points are held on, which bounds how many it may make.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunSetTargets {
    pub variables: Option<Vec<String>>,
    pub sources: Option<Vec<String>>,
    pub parts: Option<Vec<PartTarget>>,
    pub model_files: Option<Vec<ModelFileTarget>>,
    /// The quantity each of the test's variables is labelled with, by name.
    pub quantities: Vec<(String, DesignVariableQuantity)>,
    pub machine: super::RunSetMachine,
}

impl RunSetTargets {
    /// Targets that check nothing, for a caller that knows neither list nor
    /// the machine.
    #[must_use]
    pub const fn unchecked() -> Self {
        Self {
            variables: None,
            sources: None,
            parts: None,
            model_files: None,
            quantities: Vec::new(),
            machine: super::RunSetMachine::unknown(),
        }
    }

    /// These targets, for a run set held on `machine`.
    #[must_use]
    pub const fn on(mut self, machine: super::RunSetMachine) -> Self {
        self.machine = machine;
        self
    }

    /// Targets holding the test's `variables`, with the sources unknown.
    #[must_use]
    pub fn of_variables(variables: &[crate::design_variable::DesignVariable]) -> Self {
        Self {
            variables: Some(
                variables
                    .iter()
                    .map(|variable| variable.name.clone())
                    .collect(),
            ),
            sources: None,
            parts: None,
            model_files: None,
            quantities: quantities_of(variables),
            machine: super::RunSetMachine::unknown(),
        }
    }

    /// What an axis bound to `target` takes, when a unit written on its
    /// values must agree with one: the quantity, and the words that say so
    /// ("the variable RLOAD takes a resistance"). `None` where nothing
    /// says: a variable with no label, or one these targets do not know.
    #[must_use]
    pub fn takes(&self, target: &AxisTarget) -> Option<(DesignVariableQuantity, String)> {
        let (quantity, owner) = match target {
            AxisTarget::Temperature => {
                return Some((
                    DesignVariableQuantity::Temperature,
                    "a temperature axis takes degrees Celsius".to_owned(),
                ));
            }
            AxisTarget::Supply { .. } => {
                (DesignVariableQuantity::Voltage, "a supply axis".to_owned())
            }
            AxisTarget::Source { name: Some(name) } => {
                // An independent source's deck name says its kind.
                let quantity = match name.chars().next()?.to_ascii_uppercase() {
                    'V' => DesignVariableQuantity::Voltage,
                    'I' => DesignVariableQuantity::Current,
                    _ => return None,
                };
                (quantity, format!("the source {name}"))
            }
            AxisTarget::Variable { name: Some(name) } => {
                let quantity = self
                    .quantities
                    .iter()
                    .find(|(held, _)| held.eq_ignore_ascii_case(name))
                    .map(|(_, quantity)| *quantity)
                    .filter(|quantity| *quantity != DesignVariableQuantity::Dimensionless)?;
                (quantity, format!("the variable {name}"))
            }
            AxisTarget::ModelFile { .. }
            | AxisTarget::Source { name: None }
            | AxisTarget::Variable { name: None }
            | AxisTarget::InstanceParameter { .. } => return None,
        };
        Some((quantity, format!("{owner} takes {}", quantity.noun())))
    }

    /// The test's variable `name`, spelled as the test spells it.
    pub fn variable_named(&self, name: &str) -> Result<String, String> {
        named(self.variables.as_deref(), name, "variable", "test")
    }

    /// The testbench's source `name`, spelled as the deck spells it. A
    /// source drawn inside a cell is not one: a run sets only the sources at
    /// the top of its deck.
    pub fn source_named(&self, name: &str) -> Result<String, String> {
        named(self.sources.as_deref(), name, "source", "testbench")
    }

    /// The test's model file `name`, found ignoring case. A file the test no
    /// longer reads, or one with no sections, is refused by its name.
    pub fn model_file_named(&self, name: &str) -> Result<ModelFileTarget, String> {
        let Some(files) = self.model_files.as_deref() else {
            return Ok(ModelFileTarget {
                name: name.to_owned(),
                sections: Vec::new(),
            });
        };
        let file = files
            .iter()
            .find(|file| file.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("This test reads no model file {name}."))?;
        if file.sections.is_empty() {
            return Err(format!("{} has no sections to step.", file.name));
        }
        Ok(file.clone())
    }

    /// The sections `sections` names of the model file `file`, each spelled
    /// as the file spells it, or why the file has no such section. Where the
    /// caller cannot say what the file holds, they are taken as written.
    pub fn sections_of(&self, file: &str, sections: &[String]) -> Result<Vec<String>, String> {
        let held = self.model_file_named(file)?;
        if self.model_files.is_none() {
            return Ok(sections.to_vec());
        }
        sections
            .iter()
            .map(|section| {
                held.sections
                    .iter()
                    .find(|named| named.eq_ignore_ascii_case(section))
                    .cloned()
                    .ok_or_else(|| format!("{} has no section {section}.", held.name))
            })
            .collect()
    }

    /// The part `name` names, a path from the design root (`/amp/R3`) or a
    /// part of the root drawing by its name (`R3`), when it owns the
    /// numeric `parameter`. A part the drawing no longer holds is refused by
    /// its name, so a sweep left behind by a deleted part says which.
    pub fn part_named(&self, name: &str, parameter: &str) -> Result<InstancePath, String> {
        let written = name.trim();
        let path = if written.starts_with('/') {
            InstancePath::parse(written)
        } else {
            InstancePath::root().child(written)
        }
        .map_err(|_| format!("{written:?} does not name a part."))?;
        let Some(parts) = self.parts.as_deref() else {
            return Ok(path);
        };
        let shown = path.segments().last().map_or(written, String::as_str);
        let part = parts
            .iter()
            .find(|part| {
                part.path
                    .to_string()
                    .eq_ignore_ascii_case(&path.to_string())
            })
            .ok_or_else(|| format!("{shown} is not in the design any more."))?;
        if !part
            .parameters
            .iter()
            .any(|owned| owned.eq_ignore_ascii_case(parameter))
        {
            return Err(if parameter == PRINCIPAL_VALUE {
                format!("{shown} has no numeric value to sweep.")
            } else {
                format!("{shown} has no parameter {parameter} to sweep.")
            });
        }
        Ok(part.path.clone())
    }
}

/// The quantity each of `variables` is labelled with, by name.
#[must_use]
pub fn quantities_of(
    variables: &[crate::design_variable::DesignVariable],
) -> Vec<(String, DesignVariableQuantity)> {
    variables
        .iter()
        .map(|variable| (variable.name.clone(), variable.quantity))
        .collect()
}

fn named(held: Option<&[String]>, name: &str, noun: &str, owner: &str) -> Result<String, String> {
    let Some(held) = held else {
        return Ok(name.to_owned());
    };
    held.iter()
        .find(|candidate| candidate.eq_ignore_ascii_case(name))
        .cloned()
        .ok_or_else(|| {
            if held.is_empty() {
                format!("This {owner} has no {noun}s, so it has no {noun} {name}.")
            } else {
                format!("This {owner} has no {noun} {name}.")
            }
        })
}

/// One part parameter a run sets, as the run's deck binds it: the axis that
/// sets it, the part and the parameter, and the deck parameter
/// (`rspice_sweep_1`) the part's value is written as for the run, which each
/// point then sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartSweep {
    pub dimension_id: String,
    pub part: InstancePath,
    pub parameter: String,
    pub deck_name: String,
}

impl PartSweep {
    /// The name a point's results label this part by: the part's path below
    /// the root (`R1`, `amp/R3`), then the parameter when it is not the
    /// part's own value (`M1:w`).
    #[must_use]
    pub fn shown(&self) -> String {
        let part = self.part.segments().join("/");
        if self.parameter == PRINCIPAL_VALUE {
            part
        } else {
            format!("{part}:{}", self.parameter)
        }
    }
}

/// Every part parameter the enabled axes of `state` set, in axis order, each
/// with its own deck parameter.
#[must_use]
pub fn part_sweeps(state: &super::RunSetState) -> Vec<PartSweep> {
    state
        .dimensions
        .iter()
        .filter(|dimension| dimension.enabled)
        .filter_map(|dimension| {
            dimension
                .target
                .instance_parameter()
                .map(|(part, parameter)| (dimension.id.clone(), part.clone(), parameter))
        })
        .enumerate()
        .map(|(index, (dimension_id, part, parameter))| PartSweep {
            dimension_id,
            part,
            parameter: parameter.to_owned(),
            deck_name: format!("rspice_sweep_{}", index + 1),
        })
        .collect()
}
