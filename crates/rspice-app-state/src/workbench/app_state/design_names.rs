//! The design's names an analysis field can refer to, by kind, and what a
//! name the design does not hold is called.
//!
//! The nets and parts are read off the drawing the deck is written from,
//! every occurrence of it, so a net inside an instance is listed in the
//! address the engine knows it by: `x1.out`. The form offers these lists, the
//! check before a run refuses a name outside them, and both say it in the
//! same words: "No net vref in ota2s".

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use crate::state::ViewType;
use rspice_design::projection::DesignProjection;
use rspice_design::schematic::component_edit;
use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::design_names::{DesignNameKind, listed_names};
use rspice_vocabulary::hierarchy_path::{InstancePath, ProbeTarget};

use super::model::Model;

/// One parameter of a bound model a sweep can step, as its card runs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelParameter {
    /// The name as the card spells it, in capitals.
    pub name: String,
    /// The value with its unit, for the reader: `700mV`, or the expression
    /// the card reads it from.
    pub value: String,
    /// The card leaves it out, so the engine runs it at its default.
    pub defaulted: bool,
}

/// The parameters a sweep of `card` can step: the ones it states, then the
/// ones its type and level take at the engine's defaults, each in the order
/// a designer reads them.
#[must_use]
pub fn card_parameters(card: &rspice_model_library::DeviceModel) -> Vec<ModelParameter> {
    let defaults = card
        .spice_type
        .as_deref()
        .and_then(|spice_type| rspice_core::library::card_defaults(spice_type, card.spice_level));
    let table = defaults.map_or(&[][..], |defaults| defaults.parameters);
    let unit = |name: &str| {
        table
            .iter()
            .find(|default| default.is_named(name))
            .map_or("", |default| default.unit)
    };
    // What says which model it is, not a value of it.
    let selects = |name: &str| {
        ["LEVEL", "VERSION"]
            .iter()
            .any(|key| key.eq_ignore_ascii_case(name))
    };
    let mut stated: Vec<ModelParameter> = card
        .parameters
        .iter()
        .filter(|(name, _)| !selects(name))
        .map(|(name, value)| ModelParameter {
            name: name.to_ascii_uppercase(),
            value: with_unit(*value, unit(name)),
            defaulted: false,
        })
        .chain(
            card.string_parameters
                .iter()
                .filter(|(name, _)| !selects(name))
                .map(|(name, expression)| ModelParameter {
                    name: name.to_ascii_uppercase(),
                    value: expression.trim().to_owned(),
                    defaulted: false,
                }),
        )
        .collect();
    let place = |name: &str| {
        table
            .iter()
            .position(|default| default.is_named(name))
            .unwrap_or(table.len())
    };
    stated.sort_by(|left, right| {
        place(&left.name)
            .cmp(&place(&right.name))
            .then_with(|| left.name.cmp(&right.name))
    });
    stated.dedup_by(|left, right| left.name == right.name);
    // A parameter with no default runs at no value the card leaves it out
    // at, so there is nothing of it to step.
    let defaulted: Vec<ModelParameter> = table
        .iter()
        .filter(|default| !stated.iter().any(|held| default.is_named(&held.name)))
        .filter_map(|default| {
            Some(ModelParameter {
                name: default.name.to_owned(),
                value: with_unit(default.default?, default.unit),
                defaulted: true,
            })
        })
        .collect();
    stated.extend(defaulted);
    stated
}

/// `value` as every readout in the app spells it, to the readout's default
/// digits: `700 mV`, `1 mA/V²`, `0 V`, `1.2`.
fn with_unit(value: f64, unit: &str) -> String {
    use rspice_results::display_preferences::DisplayedSignificantDigits;
    rspice_results::number_format::fmt_reading(
        value,
        unit,
        usize::from(DisplayedSignificantDigits::DEFAULT),
    )
}

/// The names of the design a test runs, by kind, in the address the engine
/// knows each by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesignNames {
    /// The cell the test runs, which a stale name is said to be missing from.
    design: String,
    nets: Vec<String>,
    sources: Vec<String>,
    parts: Vec<String>,
    /// The resistors among `parts`.
    resistors: Vec<String>,
    probes: Vec<String>,
    /// The differential loop probes among `probes`.
    differential_probes: Vec<String>,
    /// The models the design's parts are bound to, by card name.
    models: Vec<String>,
    /// The parameters of each bound model whose card a library holds.
    model_parameters: Vec<(String, Vec<ModelParameter>)>,
    /// `V(net)` for every net and `I(part)` for every part.
    signals: Vec<String>,
    /// Why the design could not be read, when it could not be. No name is
    /// called stale then: there is nothing to look it up in.
    unavailable: Option<String>,
}

impl DesignNames {
    /// The lists as given, each in the order a reader scans: the root's
    /// names first, then each instance's.
    #[must_use]
    pub fn listed(
        design: impl Into<String>,
        nets: Vec<String>,
        sources: Vec<String>,
        parts: Vec<String>,
        probes: Vec<String>,
    ) -> Self {
        let signals = nets
            .iter()
            .filter(|net| *net != "0")
            .map(|net| format!("V({net})"))
            .chain(parts.iter().map(|part| format!("I({part})")))
            .collect();
        let resistors = parts.iter().filter(|part| is_resistor(part));
        let resistors = resistors.cloned().collect();
        Self {
            design: design.into(),
            nets,
            sources,
            parts,
            resistors,
            probes,
            differential_probes: Vec::new(),
            models: Vec::new(),
            model_parameters: Vec::new(),
            signals,
            unavailable: None,
        }
    }

    /// The same names, with the models the design's parts are bound to.
    #[must_use]
    pub fn with_models(mut self, models: Vec<String>) -> Self {
        self.models = models;
        self
    }

    /// The models the design's parts are bound to, by card name.
    #[must_use]
    pub fn models(&self) -> &[String] {
        &self.models
    }

    /// The same names, with the parameters of each bound model whose card a
    /// library holds.
    #[must_use]
    pub fn with_model_parameters(mut self, parameters: Vec<(String, Vec<ModelParameter>)>) -> Self {
        self.model_parameters = parameters;
        self
    }

    /// The parameters a sweep of `model` can step, as its card runs them;
    /// `None` when no library holds the card, so only the engine can say.
    #[must_use]
    pub fn model_parameters(&self, model: &str) -> Option<&[ModelParameter]> {
        let model = model.trim();
        self.model_parameters
            .iter()
            .find(|(held, _)| held.eq_ignore_ascii_case(model))
            .map(|(_, parameters)| parameters.as_slice())
    }

    /// What is missing when a model-parameter sweep names `model`: no part
    /// of the design is bound to it.
    #[must_use]
    pub fn stale_model(&self, model: &str) -> Option<String> {
        let model = model.trim();
        (self.unavailable.is_none()
            && !self.design.is_empty()
            && !model.is_empty()
            && !holds(&self.models, model))
        .then(|| format!("No model {model} in {}", self.design))
    }

    /// What is missing when a model-parameter sweep names `parameter` of
    /// `model`: a card a library holds that neither states it nor takes it
    /// at a default. A card no library holds is the engine's to check.
    #[must_use]
    pub fn stale_model_parameter(&self, model: &str, parameter: &str) -> Option<String> {
        let parameter = parameter.trim();
        let parameters = self.model_parameters(model)?;
        (!parameter.is_empty()
            && !parameters
                .iter()
                .any(|held| held.name.eq_ignore_ascii_case(parameter)))
        .then(|| format!("Model {} has no parameter {parameter}", model.trim()))
    }

    /// The same names, with the differential loop probes among the probes.
    #[must_use]
    pub fn with_differential_probes(mut self, differential_probes: Vec<String>) -> Self {
        self.differential_probes = differential_probes;
        self
    }

    /// Whether `name` is a placed differential loop probe, by its drawn name
    /// or by the card it writes.
    #[must_use]
    pub fn is_differential_probe(&self, name: &str) -> bool {
        rspice_design::schematic::component_edit::placed_loop_probe(&self.differential_probes, name)
            .is_some()
    }

    /// No design: nothing listed and nothing called stale.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            design: String::new(),
            nets: Vec::new(),
            sources: Vec::new(),
            parts: Vec::new(),
            resistors: Vec::new(),
            probes: Vec::new(),
            differential_probes: Vec::new(),
            models: Vec::new(),
            model_parameters: Vec::new(),
            signals: Vec::new(),
            unavailable: None,
        }
    }

    /// A design that could not be read, and why.
    #[must_use]
    pub fn unavailable(design: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            design: design.into(),
            unavailable: Some(reason.into()),
            ..Self::default()
        }
    }

    /// The cell the test runs.
    #[must_use]
    pub fn design(&self) -> &str {
        &self.design
    }

    /// Why the design could not be read, when it could not be.
    #[must_use]
    pub fn unavailable_reason(&self) -> Option<&str> {
        self.unavailable.as_deref()
    }

    /// What a field of `kind` offers, all of it.
    #[must_use]
    pub fn offered(&self, kind: DesignNameKind) -> &[String] {
        match kind {
            DesignNameKind::Net => &self.nets,
            DesignNameKind::Signal => &self.signals,
            DesignNameKind::Source | DesignNameKind::Swept => &self.sources,
            DesignNameKind::Instance => &self.parts,
            DesignNameKind::Resistor => &self.resistors,
            DesignNameKind::Probe => &self.probes,
        }
    }

    /// The name `value` that a new analysis opens on, a whole one, as the
    /// design spells it; `None` where the design has no such name. An output
    /// called OUT there is the design's VOUT where that is what it has, and
    /// the other way round.
    fn spelled(&self, kind: DesignNameKind, value: &str) -> Option<&str> {
        const OUTPUTS: [[&str; 2]; 2] = [["out", "vout"], ["V(out)", "V(vout)"]];
        let held = |name: &str| {
            let mut offered = self.offered(kind).iter();
            offered
                .find(|held| held.eq_ignore_ascii_case(name))
                .map(String::as_str)
        };
        held(value).or_else(|| {
            let outputs = OUTPUTS
                .iter()
                .find(|names| names.iter().any(|name| name.eq_ignore_ascii_case(value)))?;
            outputs.iter().find_map(|name| held(name))
        })
    }

    /// Write each name `draft`, a new analysis, opens on as the design spells
    /// it. One the design does not have stays as it is, for its field to say
    /// so.
    pub fn spell(&self, draft: &mut AnalysisDraft) {
        for field in draft.design_name_fields_mut() {
            if let Some(spelled) = self.spelled(field.kind, field.value.trim()) {
                *field.value = spelled.to_owned();
            }
        }
    }

    /// The first name `value` holds that the design does not, said as its
    /// field says it. A `list` holds several names; `variables` are the
    /// test's design variables, which a DC sweep may step.
    #[must_use]
    pub fn stale(
        &self,
        kind: DesignNameKind,
        list: bool,
        value: &str,
        variables: &[String],
    ) -> Option<String> {
        if self.unavailable.is_some() || self.design.is_empty() {
            return None;
        }
        if list {
            listed_names(value)
                .into_iter()
                .find_map(|name| self.stale_name(kind, &value[name], variables))
        } else {
            Some(value.trim())
                .filter(|name| !name.is_empty())
                .and_then(|name| self.stale_name(kind, name, variables))
        }
    }

    fn stale_name(&self, kind: DesignNameKind, name: &str, variables: &[String]) -> Option<String> {
        let missing = |what: &str| Some(format!("No {what} {name} in {}", self.design));
        match kind {
            DesignNameKind::Net => (!self.holds_net(name)).then(|| missing("net")).flatten(),
            DesignNameKind::Source => (!holds(&self.sources, name))
                .then(|| missing("source"))
                .flatten(),
            DesignNameKind::Instance => (!holds(&self.parts, name))
                .then(|| missing("part"))
                .flatten(),
            DesignNameKind::Resistor => (!holds(&self.resistors, name))
                .then(|| missing("resistor"))
                .flatten(),
            // A loop probe may be saved under its drawn name (`LOOP1`) as
            // well as the card it writes (`VLOOP1`).
            DesignNameKind::Probe => {
                (rspice_design::schematic::component_edit::placed_loop_probe(&self.probes, name)
                    .is_none()
                    && !holds(&self.sources, name))
                .then(|| missing("loop probe"))
                .flatten()
            }
            DesignNameKind::Signal => self.stale_signal(name),
            DesignNameKind::Swept => {
                if name.eq_ignore_ascii_case("TEMP")
                    || name.eq_ignore_ascii_case("TEMPER")
                    || holds(variables, name)
                    || name.contains('@')
                {
                    None
                } else if let Some((part, parameter)) = name.split_once(':') {
                    if holds(&self.parts, part.trim()) {
                        None
                    } else if holds(&self.models, part.trim()) {
                        // A card no library holds is the engine's to check,
                        // which refuses a parameter the model does not have
                        // by name.
                        if parameter.trim().is_empty() {
                            Some(format!("No parameter of model {} is chosen", part.trim()))
                        } else {
                            self.stale_model_parameter(part, parameter)
                        }
                    } else {
                        Some(format!(
                            "No part or model {} in {}",
                            part.trim(),
                            self.design
                        ))
                    }
                } else {
                    (!holds(&self.sources, name))
                        .then(|| missing("source or design variable"))
                        .flatten()
                }
            }
        }
    }

    /// A probe names only nodes and parts the design holds: a raw probe,
    /// `V(a)`, `V(a, b)`, `I(R1)` or `@M1[id]`, or an expression of them. An
    /// expression neither grammar reads is its own field's problem, not a
    /// missing name.
    fn stale_signal(&self, expression: &str) -> Option<String> {
        let expression = expression.trim();
        if let Some((device, _)) = rspice_vocabulary::raw_probe::device_trace_probe(expression) {
            return self.stale_argument(false, device);
        }
        if rspice_vocabulary::raw_probe::validate_raw_probe(expression).is_ok() {
            let open = expression.find('(')?;
            let voltage = expression[..open].trim().eq_ignore_ascii_case("V");
            return expression[open + 1..expression.len() - 1]
                .split(',')
                .find_map(|name| self.stale_argument(voltage, name));
        }
        let arguments = rspice_results::calculator::parser::Parser::new(
            expression,
            rspice_results::spice_value::parse_spice_literal,
        )
        .try_parse_probe_arguments()
        .ok()?;
        arguments
            .into_iter()
            .find_map(|argument| self.stale_argument(argument.voltage, &argument.name))
    }

    /// A voltage probe's node, or a current probe's part, the design does
    /// not hold.
    fn stale_argument(&self, voltage: bool, name: &str) -> Option<String> {
        let name = name.trim();
        if voltage {
            (!self.holds_net(name)).then(|| format!("No net {name} in {}", self.design))
        } else {
            (!holds(&self.parts, name)).then(|| format!("No part {name} in {}", self.design))
        }
    }

    /// Ground is every design's, and a net may be written in the design's
    /// address (`/X1/out`) as well as the engine's (`x1.out`).
    fn holds_net(&self, name: &str) -> bool {
        name == "0"
            || holds(&self.nets, name)
            || ProbeTarget::parse(name)
                .ok()
                .and_then(|target| target.engine_name().ok())
                .is_some_and(|engine| holds(&self.nets, &engine))
    }
}

fn holds(list: &[String], name: &str) -> bool {
    list.iter().any(|held| held.eq_ignore_ascii_case(name))
}

/// `leaf` inside `occurrence`, in the engine's address: bare at the root,
/// `x1.out` below it.
fn address(occurrence: &InstancePath, leaf: &str) -> Option<String> {
    if occurrence.is_root() {
        Some(leaf.to_owned())
    } else {
        occurrence.engine_name_for(leaf).ok()
    }
}

/// Whether the deck writes `written` as an independent source.
fn is_independent_source(written: &str) -> bool {
    written
        .chars()
        .next()
        .is_some_and(|first| matches!(first.to_ascii_uppercase(), 'V' | 'I'))
}

/// Whether the deck writes the part at `address` as a resistor.
fn is_resistor(address: &str) -> bool {
    let written = address.rsplit('.').next().unwrap_or(address);
    written.starts_with(['R', 'r'])
}

impl Model {
    /// The card a part bound to `model` runs: the card of that name among
    /// the sections the open test reads of the library (or outside any
    /// section), else in the file's first section that has it, or the first
    /// bin of the family it names; from a library the plan binds, else from
    /// any, libraries taken by name.
    fn bound_model_card(&self, model: &str) -> Option<&rspice_model_library::DeviceModel> {
        let model = model.trim();
        let bound = |library: &str| {
            rspice_model_library::reads_model_file(&self.sim_setup.model_file_choices, library)
        };
        self.model_library_manager
            .catalog()
            .libraries()
            .filter_map(|library| {
                library
                    .model_reading(model, &self.sections_read(library))
                    .or_else(|| {
                        library
                            .models
                            .values()
                            .find(|card| card.name.eq_ignore_ascii_case(model))
                    })
                    .or_else(|| library.executable_cards(model).into_iter().next())
                    .map(|card| ((!bound(&library.name), library.name.as_str()), card))
            })
            .min_by(|left, right| left.0.cmp(&right.0))
            .map(|(_, card)| card)
    }

    /// The names of the design the active test runs, whichever drawing is
    /// open: listed once per design, and kept while it, the model files and
    /// what the test reads of them are unchanged.
    pub fn design_names(&self) -> Arc<DesignNames> {
        type Listed = (Weak<DesignProjection>, u64, Arc<DesignNames>);
        thread_local! {
            /// The design and the model files last asked about, and the names
            /// read from them.
            static LISTED: std::cell::RefCell<Option<Listed>> =
                const { std::cell::RefCell::new(None) };
        }
        let design = self.plan_root_reference().cell;
        let read = self
            .plan_execution_projection()
            .map_err(|error| error.to_string())
            .and_then(|projection| Ok((projection, self.simulation_occurrence_nets()?)));
        let (projection, occurrences) = match read {
            Ok(read) => read,
            Err(reason) => return Arc::new(DesignNames::unavailable(design, reason)),
        };
        let model_files = self.model_lookup_key();
        let held = LISTED.with_borrow(|slot| {
            slot.as_ref()
                .filter(|(at, files, _)| {
                    std::ptr::eq(at.as_ptr(), Arc::as_ptr(&projection)) && *files == model_files
                })
                .map(|(_, _, names)| Arc::clone(names))
        });
        if let Some(names) = held {
            return names;
        }
        let DrawnNames {
            probes,
            differential_probes,
            models,
        } = DrawnNames::of(&projection);
        let mut nets = vec!["0".to_owned()];
        let mut sources = Vec::new();
        let mut parts = Vec::new();
        for place in occurrences.iter() {
            let occurrence = place.occurrence();
            nets.extend(
                place
                    .nets()
                    .iter()
                    .filter(|net| net.name != "0")
                    .filter_map(|net| address(occurrence, &net.name)),
            );
            for device in place.devices() {
                let Some(name) = address(occurrence, &device.written) else {
                    continue;
                };
                if is_independent_source(&device.written) {
                    sources.push(name.clone());
                }
                parts.push(name);
            }
        }
        nets.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
        let model_parameters = models
            .iter()
            .filter_map(|model| {
                self.bound_model_card(model)
                    .map(|card| (model.clone(), card_parameters(card)))
            })
            .collect();
        let names = Arc::new(
            DesignNames::listed(design, nets, sources, parts, probes)
                .with_differential_probes(differential_probes)
                .with_models(models)
                .with_model_parameters(model_parameters),
        );
        // Names a stopped walk cut short are not kept.
        if !rspice_design::interrupt::interrupted() {
            LISTED.with_borrow_mut(|slot| {
                *slot = Some((Arc::downgrade(&projection), model_files, Arc::clone(&names)));
            });
        }
        names
    }
}

/// What a design's drawings hold that the netlist's parts do not say: the
/// loop probes of every instance, in the engine's address, the root's first,
/// and the models its parts are bound to, by card name, each once.
#[derive(Default)]
struct DrawnNames {
    probes: Vec<String>,
    differential_probes: Vec<String>,
    models: Vec<String>,
}

impl DrawnNames {
    /// Every drawing is read once, however many instances of it are placed.
    fn of(projection: &DesignProjection) -> Self {
        let drawings = projection
            .schematic_buffers()
            .iter()
            .map(|(key, schematic)| (key.to_ascii_lowercase(), schematic.document()))
            .collect::<BTreeMap<_, _>>();
        let mut names = Self::default();
        let mut probes_of = BTreeMap::new();
        let mut read = |names: &mut Self, occurrence: &InstancePath, drawing: String| {
            let Some(document) = drawings.get(&drawing) else {
                return;
            };
            let (probes, differential) = probes_of.entry(drawing).or_insert_with(|| {
                names
                    .models
                    .extend(component_edit::bound_model_names(document));
                (
                    component_edit::placed_loop_probe_names(document),
                    component_edit::placed_differential_probe_names(document),
                )
            });
            let here = |name: &String| address(occurrence, name);
            names.probes.extend(probes.iter().filter_map(here));
            names
                .differential_probes
                .extend(differential.iter().filter_map(here));
        };
        read(
            &mut names,
            &InstancePath::root(),
            projection.root().key().to_ascii_lowercase(),
        );
        let below = projection.plan().bindings_where(|binding| {
            matches!(
                binding.resolved_view_type(),
                ViewType::Schematic | ViewType::Testbench
            )
        });
        for binding in below.filter(|binding| !binding.instance_path().is_root()) {
            let drawing = binding.resolved_reference().key().to_ascii_lowercase();
            read(&mut names, binding.instance_path(), drawing);
        }
        names.models.sort_by_key(|name| name.to_ascii_uppercase());
        names
            .models
            .dedup_by(|left, right| left.eq_ignore_ascii_case(right));
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> DesignNames {
        DesignNames::listed(
            "ota2s",
            vec!["0".into(), "out".into(), "x1.out".into()],
            vec!["VIN".into()],
            vec!["VIN".into(), "R1".into(), "x1.m1".into(), "x1.r2".into()],
            vec!["VLOOP1".into()],
        )
    }

    #[test]
    fn a_resistor_field_offers_the_resistors_and_refuses_any_other_part() {
        let names = names();
        assert_eq!(names.offered(DesignNameKind::Resistor), ["R1", "x1.r2"]);
        let stale = |name: &str| names.stale(DesignNameKind::Resistor, false, name, &[]);
        assert_eq!(stale("X1.R2"), None);
        assert_eq!(stale("VIN"), Some("No resistor VIN in ota2s".to_owned()));
    }

    #[test]
    fn a_name_the_design_does_not_hold_says_what_is_missing_from_where() {
        let names = names();
        assert_eq!(
            names.stale(DesignNameKind::Net, false, "vref", &[]),
            Some("No net vref in ota2s".to_owned())
        );
        assert_eq!(names.stale(DesignNameKind::Net, false, "X1.OUT", &[]), None);
        assert_eq!(
            names.stale(DesignNameKind::Net, false, "/X1/out", &[]),
            None
        );
        assert_eq!(names.stale(DesignNameKind::Net, true, "out, 0", &[]), None);
        assert_eq!(names.stale(DesignNameKind::Net, true, "V(out)", &[]), None);
        assert_eq!(
            names.stale(DesignNameKind::Net, true, "V(x1.out, vref)", &[]),
            Some("No net vref in ota2s".to_owned())
        );
        assert_eq!(
            names.stale(DesignNameKind::Source, true, "VIN V9", &[]),
            Some("No source V9 in ota2s".to_owned())
        );
        assert_eq!(
            names.stale(DesignNameKind::Source, false, "V9", &[]),
            Some("No source V9 in ota2s".to_owned())
        );
        assert_eq!(
            names.stale(DesignNameKind::Signal, false, "V(out)-V(x1.nope)", &[]),
            Some("No net x1.nope in ota2s".to_owned())
        );
        assert_eq!(
            names.stale(DesignNameKind::Signal, false, "V(out, vref)", &[]),
            Some("No net vref in ota2s".to_owned())
        );
        assert_eq!(
            names.stale(DesignNameKind::Signal, false, "@M7[id]", &[]),
            Some("No part M7 in ota2s".to_owned())
        );
        assert_eq!(
            names.stale(DesignNameKind::Signal, false, "I(R1)", &[]),
            None
        );
        assert_eq!(names.stale(DesignNameKind::Probe, false, "VIN", &[]), None);
        assert_eq!(
            names.stale(DesignNameKind::Probe, false, "LOOP1", &[]),
            None
        );
        assert_eq!(
            names.stale(DesignNameKind::Probe, false, "LOOP9", &[]),
            Some("No loop probe LOOP9 in ota2s".to_owned())
        );
        assert_eq!(
            names.stale(DesignNameKind::Swept, false, "R2:R", &[]),
            Some("No part or model R2 in ota2s".to_owned())
        );
        // A parameter of a model the design's parts are bound to: one its
        // card states or takes at a default, or any of a card no library
        // holds, which the engine checks.
        let modelled = names
            .clone()
            .with_models(vec!["NM".into(), "QX".into()])
            .with_model_parameters(vec![(
                "NM".into(),
                vec![ModelParameter {
                    name: "VTO".into(),
                    value: "700mV".into(),
                    defaulted: false,
                }],
            )]);
        assert_eq!(
            modelled.stale(DesignNameKind::Swept, false, "nm:vto", &[]),
            None
        );
        assert_eq!(
            modelled.stale(DesignNameKind::Swept, false, "NM:TOX", &[]),
            Some("Model NM has no parameter TOX".to_owned())
        );
        assert_eq!(
            modelled.stale(DesignNameKind::Swept, false, "QX:BF", &[]),
            None
        );
        assert_eq!(
            modelled.stale(DesignNameKind::Swept, false, "NM:", &[]),
            Some("No parameter of model NM is chosen".to_owned())
        );
        assert_eq!(modelled.stale_model("nm"), None);
        assert_eq!(
            modelled.stale_model("PM"),
            Some("No model PM in ota2s".to_owned())
        );
        assert_eq!(
            names.stale(DesignNameKind::Swept, false, "rload", &["RLOAD".into()]),
            None
        );
        assert_eq!(names.stale(DesignNameKind::Swept, false, "temp", &[]), None);
    }

    /// A differential loop probe is offered with the loop probes and known
    /// as differential by either of its names; a one-probe loop is not.
    #[test]
    fn a_differential_probe_is_known_by_either_name() {
        let names = DesignNames::listed(
            "fda",
            vec!["0".into()],
            Vec::new(),
            Vec::new(),
            vec!["VDLOOP1".into(), "VLOOP1".into()],
        )
        .with_differential_probes(vec!["VDLOOP1".into()]);
        assert!(names.is_differential_probe("VDLOOP1"));
        assert!(names.is_differential_probe("dloop1"));
        assert!(!names.is_differential_probe("VLOOP1"));
        assert_eq!(
            names.stale(DesignNameKind::Probe, false, "VDLOOP1", &[]),
            None
        );
    }

    #[test]
    fn an_unreadable_design_calls_no_name_stale() {
        let names = DesignNames::unavailable("ota2s", "the cell does not resolve");
        assert_eq!(names.stale(DesignNameKind::Net, false, "vref", &[]), None);
        assert_eq!(
            names.unavailable_reason(),
            Some("the cell does not resolve")
        );
    }

    /// A card lists what it states, then what its type takes at the
    /// engine's defaults, each with its value and unit; what picks the model
    /// (its level) is not a value to sweep.
    #[test]
    fn a_card_offers_what_it_states_then_its_defaults() {
        let mut card =
            rspice_model_library::DeviceModel::new("NM", rspice_model_library::ModelType::Nmos);
        card.spice_type = Some("NMOS".into());
        card.spice_level = Some(1);
        card.parameters.insert("level".into(), 1.0);
        card.parameters.insert("vto".into(), 0.7);
        card.parameters.insert("lambda".into(), 0.02);
        card.string_parameters.insert("kp".into(), "{kp_n}".into());
        let parameters = card_parameters(&card);
        let named = |name: &str| {
            parameters
                .iter()
                .find(|parameter| parameter.name == name)
                .unwrap_or_else(|| panic!("{name} is offered"))
        };
        let names: Vec<&str> = parameters.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(&names[..3], ["VTO", "KP", "LAMBDA"], "{names:?}");
        assert!(!names.contains(&"LEVEL"));
        assert_eq!(named("VTO").value, "700 mV");
        assert!(!named("VTO").defaulted);
        assert_eq!(named("KP").value, "{kp_n}");
        assert_eq!(named("GAMMA").value, "0 V^0.5");
        assert!(named("GAMMA").defaulted);
        assert_eq!(named("PHI").value, "600 mV");
        assert_eq!(named("IS").value, "10 fA");
        assert_eq!(named("RSH").value, "0 Ω/sq");

        // A card at another level is another parameter set: what it states
        // comes first, the level's own names in its order, then that level's
        // defaults.
        card.spice_level = Some(54);
        let bsim: Vec<String> = card_parameters(&card)
            .into_iter()
            .map(|parameter| parameter.name)
            .collect();
        assert_eq!(bsim[..3], ["LAMBDA", "KP", "VTO"], "{bsim:?}");
        assert!(bsim.iter().any(|name| name == "U0"), "{bsim:?}");
        assert!(!bsim.iter().any(|name| name == "PHI"), "{bsim:?}");
    }
}
