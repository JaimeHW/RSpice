//! Native translations of XSPICE analog code models.
//!
//! An A-card whose code model has a native equivalent is rewritten, before
//! any element is built, into the native elements that compute the same
//! answers. Those run every analysis the native devices run, the periodic
//! ones included, where the code-model host refuses them.
//!
//! The element that drives the A-card's output keeps the A-card's name and
//! nodes, so `.print`, `.save`, `.meas` and probes read what they read
//! before. Every other element, and every node the translation adds, is named
//! `{owner}.__{role}{n}`, and every element carries
//! [`ElementProvenance::TranslatedCodeModel`].
//!
//! Ports and parameters are resolved, defaulted and validated by the code
//! model's own declarations and `init`, exactly as the host does, so a deck
//! the code model refuses is refused with the same words. An instance a
//! translation cannot carry is refused with the reason. Only a `tline` whose
//! attenuation is a gain, `capacitoric` and `inductoric` under `.option
//! ramptime`, whose ramp no native element makes, a `core` in its
//! hysteresis mode, which has state, a `delay` whose control input sets
//! its delay, which only a variable-delay code model carries, a
//! `filesource` whose table jumps or whose times do not increase, which the
//! code model reads at a row's time as no native table does, and a `cpline`
//! with loss, whose operating point ngspice takes without it, stay on the
//! code-model host.

mod behavioral;
mod microstrip;

use super::*;
use crate::circuit::TranslatedTransfer;
use crate::netlist::rational_realization::{
    RationalTransfer, RealizationError, RealizationPart, RealizationSink, TransferInput,
    TransferQuantity, realize_rational_transfer,
};
use crate::netlist::{CodeModelTranslationRole, ElementProvenance, SourceMultiplicity, SourceSpec};
use crate::xspice::{
    AnalogInputConnection, CodeModelRegistry, InstanceParameters, PortConnection, PortSpec,
    PortType,
};

/// What a translation needs from the build besides the deck.
#[derive(Clone, Copy)]
pub(super) struct TranslationSettings {
    pub(super) temperature: f64,
    pub(super) spice_dialect: SpiceDialect,
    /// Whether `.option ramptime` ramps the code models' held values.
    pub(super) ramp_active: bool,
    /// The tolerance Newton holds every node voltage to.
    pub(super) newton: NewtonTolerance,
    /// The limits the run reads data files under.
    pub(super) resource_limits: crate::resource::ResourceLimits,
}

/// Newton's tolerance on a node voltage v: reltol·|v| + vntol.
#[derive(Clone, Copy)]
pub(super) struct NewtonTolerance {
    pub(super) reltol: f64,
    pub(super) vntol: f64,
}

impl NewtonTolerance {
    fn at(self, voltage: f64) -> f64 {
        self.reltol * voltage.abs() + self.vntol
    }
}

/// What the translation pass leaves for the rest of the build.
#[derive(Default)]
pub(super) struct Translations {
    /// The rational transfers the translated `s_xfer` instances realize.
    pub(super) transfers: Vec<TranslatedTransfer>,
    /// The lossy lines translated `tline` instances become, by element name:
    /// the model card each would otherwise need.
    pub(super) lines: HashMap<String, TransmissionLineModelParams>,
    /// Whether a translated A-card names node 0, as written.
    pub(super) name_ground: bool,
    /// The translated A-cards whose ports connect node 0, as the code-model
    /// host's ground census reads them.
    pub(super) connecting_ground: Vec<String>,
    /// The expression trees of the behavioural sources translations drive,
    /// by element name. The build compiles these rather than the elements'
    /// text, which only describes them.
    pub(super) expressions: HashMap<String, crate::expr::Expr>,
    /// The switches translations hold a state with, by element name: the
    /// model card each would otherwise need.
    pub(super) switches: HashMap<String, TranslatedSwitch>,
    /// Every A-card, translated or not, whose code model describes no noise
    /// for a part that has some, with that code model.
    pub(super) noiseless: Vec<(String, &'static str)>,
    /// The networks that N-ports translations emit are made of, by element
    /// name: the file each would otherwise need.
    pub(super) networks: HashMap<String, crate::device::nport::ClosedForm>,
}

/// An ideal switch a translation holds a two-valued state with: on above
/// `threshold + hysteresis`, off below `threshold - hysteresis`, holding its
/// state between, exactly 1 Ω on and 2 Ω off whatever the dialect's switch
/// cards do, and noiseless. Its changes are undated
/// ([`crate::device::VoltageSwitch::undated`]): the state is read only where
/// both of its values give the same output.
#[derive(Clone, Copy, Debug)]
pub(super) struct TranslatedSwitch {
    pub(super) threshold: f64,
    pub(super) hysteresis: f64,
}

impl TranslatedSwitch {
    /// Its model parameters, with its threshold and hysteresis under the
    /// names its family gives them: VT and VH, or IT and IH.
    pub(super) fn params(self, threshold: &str, hysteresis: &str) -> HashMap<String, f64> {
        HashMap::from([
            (threshold.to_string(), self.threshold),
            (hysteresis.to_string(), self.hysteresis),
            ("RON".to_string(), 1.0),
            ("ROFF".to_string(), 2.0),
        ])
    }
}

/// Rewrite every A-card in `elements` whose code model translates into its
/// native elements, in place. Every other element keeps its position.
///
/// A translated instance still chooses the reference of a deck that names
/// no node 0 as its A-card did: its native elements read and stamp node 0
/// where the code model only senses it, so the A-card's own verdicts are
/// returned for the build to use in their place.
pub(super) fn translate_code_models(
    netlist: &ModelResolution<'_>,
    registry: &CodeModelRegistry,
    elements: &mut Vec<Element>,
    settings: TranslationSettings,
) -> Result<Translations, SimulationError> {
    let mut replacements: Vec<(usize, Vec<Element>)> = Vec::new();
    let mut translations = Translations::default();
    let mut authored_nodes: Option<HashSet<String>> = None;
    // The meters read the deck as written, before any translation.
    let mut meter_readings = XspiceMeterReadings::new(
        netlist,
        elements,
        settings.temperature,
        settings.spice_dialect,
    );
    for (index, element) in elements.iter().enumerate() {
        translations
            .noiseless
            .extend(noiseless_part(netlist, element).map(|model| (element.name.clone(), model)));
        let Some(model_type) = translatable_model_type(netlist, element) else {
            continue;
        };
        // Under `.option ramptime` the reactive code models ramp their held
        // value up from zero, which a native element cannot.
        if settings.ramp_active && matches!(model_type, "capacitoric" | "inductoric") {
            continue;
        }
        if let Some(translated) = translate_instance(
            netlist,
            registry,
            element,
            model_type,
            &mut meter_readings,
            settings,
        )? {
            let nodes = authored_nodes.get_or_insert_with(|| node_names(elements));
            reject_hidden_node_collisions(&translated.elements, nodes)?;
            replacements.push((index, translated.elements));
            translations.transfers.extend(translated.transfer);
            if let Some(line) = translated.line {
                translations.lines.insert(element.name.clone(), line);
            }
            translations.expressions.extend(translated.expressions);
            translations.switches.extend(translated.switches);
            if let Some(network) = translated.network {
                translations.networks.insert(element.name.clone(), network);
            }
            translations.name_ground |= super::ground_reference::names_ground(element);
            if translated.connects_ground {
                translations.connecting_ground.push(element.name.clone());
            }
        }
    }
    if replacements.is_empty() {
        return Ok(translations);
    }
    let added: usize = replacements.iter().map(|(_, native)| native.len()).sum();
    let original = std::mem::take(elements);
    elements.reserve(original.len() + added);
    let mut replacements = replacements.into_iter().peekable();
    for (index, element) in original.into_iter().enumerate() {
        match replacements.next_if(|(at, _)| *at == index) {
            Some((_, native)) => elements.extend(native),
            None => elements.push(element),
        }
    }
    Ok(translations)
}

/// One A-card's native elements.
struct TranslatedInstance {
    elements: Vec<Element>,
    transfer: Option<TranslatedTransfer>,
    line: Option<TransmissionLineModelParams>,
    /// The expression trees of its behavioural sources, by element name.
    expressions: Vec<(String, crate::expr::Expr)>,
    /// The switches it holds a state with, by element name.
    switches: Vec<(String, TranslatedSwitch)>,
    network: Option<crate::device::nport::ClosedForm>,
    /// Whether the A-card's ports connect node 0.
    connects_ground: bool,
}

/// The code models that stand for a resistive part, a junction or a lossy
/// line, whose thermal or shot noise neither the code model nor its
/// translation describes. Every other one is an ideal block or a gate, which
/// makes no noise.
const NOISELESS_PARTS: &[&str] = &[
    "aswitch",
    "pswitch",
    "potentiometer",
    "memristor",
    "zener",
    "sidiode",
    "tline",
    "cpline",
];

/// The code model of `element` when it is one of [`NOISELESS_PARTS`]. A
/// `tline` or `cpline` card that states no attenuation is a line without
/// loss, which makes no noise either.
fn noiseless_part(netlist: &ModelResolution<'_>, element: &Element) -> Option<&'static str> {
    let ElementKind::Xspice { model, .. } = &element.kind else {
        return None;
    };
    let card = netlist.exact_model(model);
    let model_type = card.map_or(model.as_str(), |card| card.model_type.as_str());
    let name = NOISELESS_PARTS
        .iter()
        .copied()
        .find(|name| name.eq_ignore_ascii_case(model_type))?;
    let attenuation = |name: &str| {
        ["a", "ae", "ao"]
            .iter()
            .any(|a| a.eq_ignore_ascii_case(name))
    };
    let lossless = matches!(name, "tline" | "cpline")
        && !card.is_some_and(|card| {
            card.params
                .iter()
                .any(|(name, value)| attenuation(name) && *value != 0.0)
                || card.expr_params.iter().any(|(name, _)| attenuation(name))
        });
    (!lossless).then_some(name)
}

/// Whether `element` is an A-card whose code model this module translates.
pub(super) fn translates(netlist: &ModelResolution<'_>, element: &Element) -> bool {
    translatable_model_type(netlist, element).is_some()
}

/// The code model an A-card names, when it is one this module translates.
fn translatable_model_type<'a>(
    netlist: &'a ModelResolution<'_>,
    element: &'a Element,
) -> Option<&'static str> {
    let ElementKind::Xspice {
        model,
        pspice_u_timing: None,
        ..
    } = &element.kind
    else {
        return None;
    };
    let model_type = netlist
        .exact_model(model)
        .map_or(model.as_str(), |definition| definition.model_type.as_str());
    translated_name(model_type)
}

/// The translated model that `model_type`, a code model's registered name,
/// is or is another name of.
fn translated_name(model_type: &str) -> Option<&'static str> {
    TRANSLATED_MODELS
        .iter()
        .copied()
        .find(|name| name.eq_ignore_ascii_case(model_type))
        .or_else(|| {
            TRANSLATED_ALIASES
                .iter()
                .find(|(alias, _)| alias.eq_ignore_ascii_case(model_type))
                .map(|&(_, name)| name)
        })
}

/// The other names translated models are registered under: ngspice's xtradev
/// registers its reactive models under a second name and its POLY sources'
/// model under an `icm_` one, and RSpice registers `divide`, `int` and
/// `d_dt` under their long names too.
const TRANSLATED_ALIASES: &[(&str, &str)] = &[
    ("divider", "divide"),
    ("integrator", "int"),
    ("differentiator", "d_dt"),
    ("capacitor", "capacitoric"),
    ("inductor", "inductoric"),
    ("icm_spice2poly", "spice2poly"),
    ("file_source", "filesource"),
];

/// The code models this module translates.
const TRANSLATED_MODELS: &[&str] = &[
    "gain",
    "summer",
    "potentiometer",
    "cmeter",
    "lmeter",
    "s_xfer",
    "lcouple",
    "tline",
    "capacitoric",
    "inductoric",
    "mult",
    "divide",
    "limit",
    "climit",
    "pwl",
    "pwlts",
    "core",
    "aswitch",
    "zener",
    "pswitch",
    "sidiode",
    "spice2poly",
    "int",
    "d_dt",
    "memristor",
    "ilimit",
    "hyst",
    "delay",
    "filesource",
    "cpline",
    "mlin",
    "cpmlin",
    "msopen",
];

fn translate_instance(
    netlist: &ModelResolution<'_>,
    registry: &CodeModelRegistry,
    element: &Element,
    model_type: &'static str,
    meter_readings: &mut XspiceMeterReadings<'_, '_>,
    settings: TranslationSettings,
) -> Result<Option<TranslatedInstance>, SimulationError> {
    let ElementKind::Xspice {
        model,
        ports,
        params,
        expr_params,
        string_params,
        string_expr_params,
        string_vector_params,
        string_vector_expr_params,
        real_vector_params,
        real_vector_expr_params,
        ..
    } = &element.kind
    else {
        return Ok(None);
    };
    let resolved = resolve_xspice_model_instance(
        netlist,
        registry,
        model,
        XspiceInstanceParams {
            params,
            expr_params,
            string_params,
            string_expr_params,
            string_vector_params,
            string_vector_expr_params,
            real_vector_params,
            real_vector_expr_params,
        },
    )
    .map_err(|error| match error {
        SimulationError::Circuit(message) => SimulationError::Circuit(format!(
            "Failed to resolve code model '{}' for element {}: {}",
            model, element.name, message
        )),
        error => error,
    })?;
    let resolved_name = resolved.code_model.name();
    if !resolved_name.eq_ignore_ascii_case(model_type)
        && !TRANSLATED_ALIASES
            .iter()
            .any(|&(alias, name)| name == model_type && alias.eq_ignore_ascii_case(resolved_name))
    {
        return Ok(None);
    }
    let mut names = PortNames::default();
    let connections = coerce_xspice_connections(
        &mut names,
        resolved.code_model.ports(),
        ports,
        &element.name,
        resolved.code_model.name(),
    )?;
    let measured = match xspice_meter_kind(model_type) {
        Some(kind) => meter_readings.measured_value(XspiceMeterProbe {
            element_name: &element.name,
            model_name: model,
            ports,
            kind,
        })?,
        None => 0.0,
    };
    let instance = validated_instance(element, &resolved, &connections, settings.resource_limits)?;
    let ports = Ports {
        specs: resolved.code_model.ports(),
        connections: &connections,
        names: &names,
    };
    let mut emitter = Emitter::new(&element.name, model_type);
    match model_type {
        "gain" => translate_gain(&mut emitter, &ports, &instance)?,
        "summer" => translate_summer(&mut emitter, &ports, &instance)?,
        "potentiometer" => translate_potentiometer(&mut emitter, &ports, &instance)?,
        "cmeter" | "lmeter" => translate_meter(&mut emitter, &ports, &instance, measured)?,
        "s_xfer" => translate_s_xfer(&mut emitter, &ports, &instance)?,
        "lcouple" => translate_lcouple(&mut emitter, &ports, &instance)?,
        "capacitoric" | "inductoric" => {
            translate_reactive(&mut emitter, &ports, &instance, model_type)?;
        }
        "tline" => {
            if !translate_tline(&mut emitter, &ports, &instance)? {
                return Ok(None);
            }
        }
        "delay" => {
            if !translate_delay(&mut emitter, &ports, &instance)? {
                return Ok(None);
            }
        }
        "filesource" => {
            if !translate_filesource(&mut emitter, &ports, &instance, settings.resource_limits)? {
                return Ok(None);
            }
        }
        "cpline" => {
            if !translate_cpline(&mut emitter, &ports, &instance)? {
                return Ok(None);
            }
        }
        "mlin" => microstrip::translate_mlin(&mut emitter, &ports, &instance)?,
        "cpmlin" => microstrip::translate_cpmlin(&mut emitter, &ports, &instance)?,
        "msopen" => microstrip::translate_msopen(&mut emitter, &ports, &instance)?,
        "mult" | "divide" | "limit" | "climit" | "pwl" | "pwlts" | "aswitch" | "zener"
        | "pswitch" | "sidiode" | "spice2poly" | "int" | "d_dt" | "ilimit" => {
            let translate = match model_type {
                "mult" => behavioral::translate_mult,
                "divide" => behavioral::translate_divide,
                "limit" => behavioral::translate_limit,
                "climit" => behavioral::translate_climit,
                "pwl" => behavioral::translate_pwl,
                "pwlts" => behavioral::translate_pwlts,
                "aswitch" => behavioral::translate_aswitch,
                "zener" => behavioral::translate_zener,
                "pswitch" => behavioral::translate_pswitch,
                "sidiode" => behavioral::translate_sidiode,
                "spice2poly" => behavioral::translate_spice2poly,
                "int" => behavioral::translate_int,
                "d_dt" => behavioral::translate_d_dt,
                _ => behavioral::translate_ilimit,
            };
            translate(&mut emitter, &ports, &instance)?;
        }
        "memristor" => {
            behavioral::translate_memristor(&mut emitter, &ports, &instance, settings.newton)?;
        }
        "hyst" => behavioral::translate_hyst(&mut emitter, &ports, &instance)?,
        "core" => {
            if !behavioral::translate_core(&mut emitter, &ports, &instance)? {
                return Ok(None);
            }
        }
        _ => return Ok(None),
    }
    let connects_ground = resolved
        .code_model
        .ports()
        .iter()
        .zip(&connections)
        .any(|(port, connection)| super::ground_reference::port_connects_ground(port, connection));
    Ok(Some(TranslatedInstance {
        elements: emitter.elements,
        transfer: emitter.transfer,
        line: emitter.line,
        expressions: emitter.expressions,
        switches: emitter.switches,
        network: emitter.network,
        connects_ground,
    }))
}

/// The A-card's parameters, defaulted and validated by the code model's
/// declarations under the run's limits, and refused where the model refuses
/// them, in its words. Translations read their parameters from it.
fn validated_instance(
    element: &Element,
    resolved: &ResolvedXspiceModel,
    connections: &[PortConnection],
    resource_limits: crate::resource::ResourceLimits,
) -> Result<InstanceParameters, SimulationError> {
    let mut instance = InstanceParameters::new(
        &element.name,
        &resolved.code_model,
        connections,
        &resolved.numeric_params,
        CodeModelVectorParams {
            string_params: &resolved.string_params,
            string_vector_params: &resolved.string_vector_params,
            real_vector_params: &resolved.real_vector_params,
            integer_vector_params: &resolved.integer_vector_params,
        },
    )
    .map_err(|error| {
        xspice_creation_error(
            format!("Failed to create code-model instance '{}'", element.name),
            error,
        )
    })?;
    instance.set_resource_limits(resource_limits);
    instance
        .check(&element.name, &resolved.code_model)
        .map_err(|error| {
            SimulationError::Circuit(format!(
                "Failed to initialize code-model instance '{}': {}",
                element.name, error
            ))
        })?;
    Ok(instance)
}

/// The node names port coercion's numbers stand for.
#[derive(Default)]
struct PortNames {
    nodes: Vec<String>,
    branches: usize,
}

impl XspicePortNumbering for PortNames {
    fn port_node(&mut self, name: &str) -> usize {
        if crate::naming::is_spice_ground_name(name) {
            return 0;
        }
        self.nodes.push(name.to_string());
        self.nodes.len()
    }

    fn port_branch(&mut self, _name: &str) -> usize {
        self.branches += 1;
        self.branches
    }
}

impl PortNames {
    fn name(&self, node: usize) -> String {
        node.checked_sub(1)
            .and_then(|index| self.nodes.get(index))
            .cloned()
            .unwrap_or_else(|| "0".to_string())
    }
}

/// An analog quantity a port reads.
#[derive(Clone, Debug)]
enum Signal {
    /// `V(pos) - V(neg)`.
    Voltage { pos: String, neg: String },
    /// The current from `pos` to `neg` through a zero-volt source the
    /// translation inserts, as the host's `%i` input does.
    SensedCurrent { pos: String, neg: String },
    /// The current through an existing branch, as `%vnam` reads it.
    Branch(String),
}

/// How a port drives its nodes.
#[derive(Clone, Debug)]
enum Drive {
    /// An ideal voltage source from `pos` to `neg`.
    Voltage { pos: String, neg: String },
    /// A current from `pos` through the source to `neg`.
    Current { pos: String, neg: String },
}

/// The A-card's ports as port coercion assigned them, read by name.
struct Ports<'a> {
    specs: &'a [PortSpec],
    connections: &'a [PortConnection],
    names: &'a PortNames,
}

impl Ports<'_> {
    fn connection(&self, port: &str) -> Option<(&PortSpec, &PortConnection)> {
        self.specs
            .iter()
            .zip(self.connections)
            .find(|(spec, _)| spec.name.eq_ignore_ascii_case(port))
    }

    /// The signal a scalar input port reads, or `None` for a connection no
    /// translation reproduces.
    fn input(&self, port: &str) -> Option<Signal> {
        let (spec, connection) = self.connection(port)?;
        let name = |node: &usize| self.names.name(*node);
        match connection {
            PortConnection::Analog(node) if voltage_type(spec.default_type) => {
                Some(Signal::Voltage {
                    pos: name(node),
                    neg: "0".to_string(),
                })
            }
            PortConnection::Differential(pos, neg) if voltage_type(spec.default_type) => {
                Some(Signal::Voltage {
                    pos: name(pos),
                    neg: name(neg),
                })
            }
            PortConnection::CurrentProbe { pos, neg, .. } => Some(Signal::SensedCurrent {
                pos: name(pos),
                neg: name(neg),
            }),
            PortConnection::NamedBranchCurrent { source_name, .. } => {
                Some(Signal::Branch(source_name.clone()))
            }
            _ => None,
        }
    }

    /// The signals a vector input port reads, in order.
    fn vector_input(&self, port: &str) -> Option<Vec<Signal>> {
        let (spec, connection) = self.connection(port)?;
        let name = |node: &usize| self.names.name(*node);
        match connection {
            PortConnection::AnalogVector(nodes) if voltage_type(spec.default_type) => Some(
                nodes
                    .iter()
                    .map(|node| Signal::Voltage {
                        pos: name(node),
                        neg: "0".to_string(),
                    })
                    .collect(),
            ),
            PortConnection::TypedAnalogVector(entries) => entries
                .iter()
                .map(|entry| match entry {
                    AnalogInputConnection::Node(node) if voltage_type(spec.default_type) => {
                        Some(Signal::Voltage {
                            pos: name(node),
                            neg: "0".to_string(),
                        })
                    }
                    AnalogInputConnection::Differential(pos, neg) => Some(Signal::Voltage {
                        pos: name(pos),
                        neg: name(neg),
                    }),
                    AnalogInputConnection::CurrentProbe { pos, neg, .. } => {
                        Some(Signal::SensedCurrent {
                            pos: name(pos),
                            neg: name(neg),
                        })
                    }
                    AnalogInputConnection::NamedBranchCurrent { source_name, .. } => {
                        Some(Signal::Branch(source_name.clone()))
                    }
                    _ => None,
                })
                .collect(),
            _ => None,
        }
    }

    /// How a scalar output port drives its nodes.
    fn output(&self, port: &str) -> Option<Drive> {
        let (spec, connection) = self.connection(port)?;
        let name = |node: &usize| self.names.name(*node);
        match connection {
            PortConnection::Analog(node) if voltage_type(spec.default_type) => {
                Some(Drive::Voltage {
                    pos: name(node),
                    neg: "0".to_string(),
                })
            }
            PortConnection::Analog(node) if current_type(spec.default_type) => {
                Some(Drive::Current {
                    pos: name(node),
                    neg: "0".to_string(),
                })
            }
            PortConnection::VoltageOutput { pos, neg } => Some(Drive::Voltage {
                pos: name(pos),
                neg: name(neg),
            }),
            PortConnection::CurrentOutput { pos, neg } => Some(Drive::Current {
                pos: name(pos),
                neg: name(neg),
            }),
            _ => None,
        }
    }

    /// How each element of a vector output port drives its nodes, in order.
    fn vector_output(&self, port: &str) -> Option<Vec<Drive>> {
        let (spec, connection) = self.connection(port)?;
        let name = |node: &usize| self.names.name(*node);
        let typed = |pos: &usize, neg: &usize| {
            let (pos, neg) = (name(pos), name(neg));
            if voltage_type(spec.default_type) {
                Some(Drive::Voltage { pos, neg })
            } else if current_type(spec.default_type) {
                Some(Drive::Current { pos, neg })
            } else {
                None
            }
        };
        match connection {
            PortConnection::AnalogVector(nodes) => {
                nodes.iter().map(|node| typed(node, &0)).collect()
            }
            PortConnection::TypedAnalogVector(entries) => entries
                .iter()
                .map(|entry| match entry {
                    AnalogInputConnection::Node(node) => typed(node, &0),
                    AnalogInputConnection::VoltageOutput { pos, neg } => Some(Drive::Voltage {
                        pos: name(pos),
                        neg: name(neg),
                    }),
                    AnalogInputConnection::CurrentOutput { pos, neg } => Some(Drive::Current {
                        pos: name(pos),
                        neg: name(neg),
                    }),
                    _ => None,
                })
                .collect(),
            _ => None,
        }
    }
}

impl Ports<'_> {
    /// `value`, or the refusal for a port connected in a way no native
    /// element reads. The code model's port declarations admit none today;
    /// this keeps a future port type from being dropped unseen.
    fn require<T>(
        &self,
        owner: &str,
        model: &str,
        port: &str,
        value: Option<T>,
    ) -> Result<T, SimulationError> {
        value.ok_or_else(|| {
            let reason = match self.connection(port).map(|(_, connection)| connection) {
                Some(PortConnection::Digital(_) | PortConnection::DigitalInverted(_)) => {
                    "is connected to a digital node, which no analog element reads"
                }
                Some(PortConnection::Real(_) | PortConnection::RealVector(_)) => {
                    "is connected to a real-valued node, which no analog element reads"
                }
                Some(PortConnection::Null) | None => "is not connected",
                Some(_) => "has a connection type no analog element reads",
            };
            SimulationError::Circuit(format!(
                "Code-model instance '{owner}' ({model}) cannot be simulated: its port '{port}' \
                 {reason}"
            ))
        })
    }

    /// The two nodes a single-node conductance port connects, as `%g` does.
    fn conductance_node(&self, port: &str) -> Option<String> {
        match self.connection(port)? {
            (spec, PortConnection::Analog(node)) if spec.default_type == PortType::Conductance => {
                Some(self.names.name(*node))
            }
            _ => None,
        }
    }

    /// The two nodes a differential conductance port connects, as `%gd` does.
    fn conductance_pair(&self, port: &str) -> Option<(String, String)> {
        match self.connection(port)? {
            (spec, PortConnection::Differential(pos, neg))
                if spec.default_type == PortType::DifferentialConductance =>
            {
                Some((self.names.name(*pos), self.names.name(*neg)))
            }
            _ => None,
        }
    }

    /// The two nodes a conductance port connects: `%gd`'s pair, or `%g`'s
    /// node and ground.
    fn conductance(&self, port: &str) -> Option<(String, String)> {
        match self.connection(port)? {
            (spec, PortConnection::Differential(pos, neg))
                if matches!(
                    spec.default_type,
                    PortType::Conductance | PortType::DifferentialConductance
                ) =>
            {
                Some((self.names.name(*pos), self.names.name(*neg)))
            }
            (spec, PortConnection::Analog(node))
                if matches!(
                    spec.default_type,
                    PortType::Conductance | PortType::DifferentialConductance
                ) =>
            {
                Some((self.names.name(*node), "0".to_string()))
            }
            _ => None,
        }
    }

    /// The nodes of a hybrid port: its output drives `pos` to `neg`, and the
    /// current through that same branch is its input.
    fn hybrid(&self, port: &str) -> Option<(String, String)> {
        match self.connection(port)? {
            (_, PortConnection::Hybrid { pos, neg, .. }) => {
                Some((self.names.name(*pos), self.names.name(*neg)))
            }
            _ => None,
        }
    }
}

fn voltage_type(port_type: PortType) -> bool {
    matches!(port_type, PortType::Voltage | PortType::DifferentialVoltage)
}

fn current_type(port_type: PortType) -> bool {
    matches!(port_type, PortType::Current | PortType::DifferentialCurrent)
}

/// What a controlled source reads.
#[derive(Clone, Debug)]
enum Control {
    Voltage(String, String),
    Branch(String),
}

/// Builds one A-card's native elements and names them.
struct Emitter<'a> {
    owner: &'a str,
    model_type: &'static str,
    elements: Vec<Element>,
    counters: HashMap<&'static str, usize>,
    /// The rational transfer an `s_xfer` realizes.
    transfer: Option<TranslatedTransfer>,
    line: Option<TransmissionLineModelParams>,
    /// The trees of the behavioural sources it emits, by element name.
    expressions: Vec<(String, crate::expr::Expr)>,
    /// The switches it emits, by element name.
    switches: Vec<(String, TranslatedSwitch)>,
    /// The network the N-port it emits is made of.
    network: Option<crate::device::nport::ClosedForm>,
}

impl<'a> Emitter<'a> {
    fn new(owner: &'a str, model_type: &'static str) -> Self {
        Self {
            owner,
            model_type,
            elements: Vec::new(),
            counters: HashMap::new(),
            transfer: None,
            line: None,
            expressions: Vec::new(),
            switches: Vec::new(),
            network: None,
        }
    }

    /// `{owner}.__{role}{n}`, with `n` counting this role's names.
    fn hidden_name(&mut self, role: &'static str) -> String {
        let count = self.counters.entry(role).or_insert(0);
        *count += 1;
        format!("{}.__{role}{count}", self.owner)
    }

    fn push(
        &mut self,
        name: String,
        nodes: Vec<String>,
        kind: ElementKind,
        role: CodeModelTranslationRole,
    ) {
        self.elements.push(Element {
            name,
            kind,
            nodes,
            provenance: ElementProvenance::TranslatedCodeModel {
                owner: self.owner.to_string(),
                model_type: self.model_type.to_string(),
                role,
            },
        });
    }

    /// The control that reads `signal`, inserting the zero-volt source a
    /// sensed current flows through.
    fn control(&mut self, signal: &Signal) -> Control {
        match signal {
            Signal::Voltage { pos, neg } => Control::Voltage(pos.clone(), neg.clone()),
            Signal::Branch(name) => Control::Branch(name.clone()),
            Signal::SensedCurrent { pos, neg } => {
                let name = self.hidden_name("sense");
                self.push(
                    name.clone(),
                    vec![pos.clone(), neg.clone()],
                    ElementKind::VoltageSource(SourceSpec::Dc(0.0)),
                    CodeModelTranslationRole::Helper,
                );
                Control::Branch(name)
            }
        }
    }

    /// Drive `output` with `Σ gain·control + constant`: a voltage as a series
    /// chain of controlled voltage sources and a constant one, a current as
    /// parallel controlled current sources and a constant one. The first
    /// element is the principal.
    fn drive_linear(&mut self, output: &Drive, terms: &[(Control, f64)], constant: f64) {
        let constant_stage = constant != 0.0 || terms.is_empty();
        let stages = terms.len() + usize::from(constant_stage);
        match output {
            Drive::Voltage { pos, neg } => {
                let mut from = pos.clone();
                for stage in 0..stages {
                    let to = if stage + 1 == stages {
                        neg.clone()
                    } else {
                        self.hidden_name("sum")
                    };
                    let kind = match terms.get(stage) {
                        Some((Control::Voltage(cp, cn), gain)) => ElementKind::Vcvs {
                            gain: *gain,
                            gain_expr: None,
                            control_nodes: (cp.clone(), cn.clone()),
                        },
                        Some((Control::Branch(branch), gain)) => ElementKind::Ccvs {
                            transresistance: *gain,
                            transresistance_expr: None,
                            control_element: branch.clone(),
                        },
                        None => ElementKind::VoltageSource(SourceSpec::Dc(constant)),
                    };
                    let (name, role) = self.stage_name(stage, terms.get(stage).is_none());
                    self.push(name, vec![from, to.clone()], kind, role);
                    from = to;
                }
            }
            Drive::Current { pos, neg } => {
                for stage in 0..stages {
                    let kind = match terms.get(stage) {
                        Some((Control::Voltage(cp, cn), gain)) => ElementKind::Vccs {
                            transconductance: *gain,
                            transconductance_expr: None,
                            multiplicity: SourceMultiplicity::default(),
                            control_nodes: (cp.clone(), cn.clone()),
                        },
                        Some((Control::Branch(branch), gain)) => ElementKind::Cccs {
                            gain: *gain,
                            gain_expr: None,
                            control_element: branch.clone(),
                        },
                        None => ElementKind::CurrentSource(SourceSpec::Dc(constant)),
                    };
                    let (name, role) = self.stage_name(stage, terms.get(stage).is_none());
                    self.push(name, vec![pos.clone(), neg.clone()], kind, role);
                }
            }
        }
    }

    fn stage_name(&mut self, stage: usize, constant: bool) -> (String, CodeModelTranslationRole) {
        if stage == 0 {
            (self.owner.to_string(), CodeModelTranslationRole::Principal)
        } else if constant {
            (self.hidden_name("offset"), CodeModelTranslationRole::Helper)
        } else {
            (self.hidden_name("stage"), CodeModelTranslationRole::Helper)
        }
    }
}

fn node_names(elements: &[Element]) -> HashSet<String> {
    elements
        .iter()
        .flat_map(|element| element.nodes.iter())
        .map(|node| node.to_ascii_lowercase())
        .collect()
}

/// A node the translation adds must not be one the deck already names.
fn reject_hidden_node_collisions(
    native: &[Element],
    authored: &HashSet<String>,
) -> Result<(), SimulationError> {
    for element in native {
        let ElementProvenance::TranslatedCodeModel { owner, .. } = &element.provenance else {
            continue;
        };
        let private = format!("{}.__", owner.to_ascii_lowercase());
        for node in &element.nodes {
            let node = node.to_ascii_lowercase();
            if node.starts_with(&private) && authored.contains(&node) {
                return Err(SimulationError::Circuit(format!(
                    "Code-model instance '{owner}' needs a private node '{node}', which the deck \
                     already uses"
                )));
            }
        }
    }
    Ok(())
}

//=============================================================================
// Translations
//=============================================================================

/// `gain`: out = gain·(in + in_offset) + out_offset.
fn translate_gain(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let input = ports.require(emitter.owner, "gain", "in", ports.input("in"))?;
    let output = ports.require(emitter.owner, "gain", "out", ports.output("out"))?;
    let gain = instance.param("gain");
    let constant = gain * instance.param("in_offset") + instance.param("out_offset");
    let control = emitter.control(&input);
    emitter.drive_linear(&output, &[(control, gain)], constant);
    Ok(())
}

/// `summer`: out = out_gain·Σ in_gain[i]·(in[i] + in_offset[i]) + out_offset.
/// An authored `in_gain` or `in_offset` has the input's width (the code
/// model's `init` checks it); an empty one is the broadcast default.
fn translate_summer(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let inputs = ports.require(emitter.owner, "summer", "in", ports.vector_input("in"))?;
    let output = ports.require(emitter.owner, "summer", "out", ports.output("out"))?;
    let in_gain = instance.real_vector_param("in_gain").unwrap_or(&[]);
    let in_offset = instance.real_vector_param("in_offset").unwrap_or(&[]);
    for (name, values) in [("in_gain", in_gain), ("in_offset", in_offset)] {
        if let Some(index) = values.iter().position(|value| !value.is_finite()) {
            return Err(SimulationError::Circuit(format!(
                "Code-model instance '{}' (summer): {name}[{index}] is not a finite number",
                emitter.owner
            )));
        }
    }
    let out_gain = instance.param("out_gain");
    let mut terms = Vec::with_capacity(inputs.len());
    let mut offset = 0.0;
    for (index, input) in inputs.iter().enumerate() {
        let gain = in_gain.get(index).copied().unwrap_or(1.0);
        offset += gain * in_offset.get(index).copied().unwrap_or(0.0);
        let control = emitter.control(input);
        terms.push((control, out_gain * gain));
    }
    emitter.drive_linear(
        &output,
        &terms,
        out_gain * offset + instance.param("out_offset"),
    );
    Ok(())
}

/// `potentiometer`: a resistor from `r0` to the wiper and one from the wiper
/// to `r1`, split by the position (clamped inside the track) linearly or by
/// ngspice's log law r/10^(position·log_multiplier). Code models are
/// noiseless, so both resistors are.
fn translate_potentiometer(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let owner = emitter.owner;
    let r0 = ports.require(owner, "potentiometer", "r0", ports.conductance_node("r0"))?;
    let wiper = ports.require(
        owner,
        "potentiometer",
        "wiper",
        ports.conductance_node("wiper"),
    )?;
    let r1 = ports.require(owner, "potentiometer", "r1", ports.conductance_node("r1"))?;
    let position = instance.param("position");
    let position = if position <= 0.0 {
        1.0e-9
    } else if position >= 1.0 {
        0.999_999_999
    } else {
        position
    };
    let resistance = instance.param("r");
    let lower = if instance.param("log") > 0.5 {
        resistance / 10.0_f64.powf(position * instance.param("log_multiplier"))
    } else {
        position * resistance
    };
    let upper = resistance - lower;
    for (name, role, nodes, value) in [
        (
            emitter.owner.to_string(),
            CodeModelTranslationRole::Principal,
            vec![r0, wiper.clone()],
            lower,
        ),
        (
            emitter.hidden_name("upper"),
            CodeModelTranslationRole::Helper,
            vec![wiper, r1],
            upper,
        ),
    ] {
        emitter.push(name, nodes, noiseless_resistor(value), role);
    }
    Ok(())
}

fn noiseless_resistor(value: f64) -> ElementKind {
    ElementKind::Resistor {
        value,
        value_expr: None,
        model: None,
        instance_params: vec![("NOISY".to_string(), 0.0)],
        deferred_params: Vec::new(),
    }
}

/// `cmeter` and `lmeter`: the output is a constant, the gain times
/// `measured`, the capacitance or inductance at the input node.
fn translate_meter(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
    measured: Value,
) -> Result<(), SimulationError> {
    let model = emitter.model_type;
    let output = ports.require(emitter.owner, model, "out", ports.output("out"))?;
    let value = instance.param("gain") * measured;
    if !value.is_finite() {
        return Err(SimulationError::Circuit(format!(
            "Code-model instance '{}' ({model}): its gain times the value it measures is not a \
             finite number",
            emitter.owner
        )));
    }
    emitter.drive_linear(&output, &[], value);
    Ok(())
}

/// `s_xfer`: the rational transfer every LAPLACE source is realized with
/// ([`realize_rational_transfer`]), carrying the code model's gain, in_offset
/// and int_ic.
///
/// The code model realizes N(s/ω_d)/D(s/ω_d) (coefficients authored from the
/// highest power down) on states x_k with x_k' = x_{k+1} below the top and
/// x_{n-1}' = g'·u − Σ a_k x_k, u = in + in_offset, a_k = d_k ω_d^{n-k}/d_n,
/// g' = gain·ω_d^n/d_n; `int_ic` holds those states, from the top one down,
/// through every operating point. The realization keeps those states, scaled
/// by powers of two, so a held int_ic means what it means to the code model.
/// A value still outside the double range after balancing is refused by the
/// parameter it comes from.
fn translate_s_xfer(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let input = ports.require(emitter.owner, "s_xfer", "in", ports.input("in"))?;
    let output = ports.require(emitter.owner, "s_xfer", "out", ports.output("out"))?;
    // `init` has refused non-finite coefficients, a zero leading denominator
    // coefficient and a zero or non-finite denormalized_freq, in the code
    // model's words.
    let numerator = instance.real_vector_param("num_coeff").unwrap_or(&[]);
    let denominator = instance.real_vector_param("den_coeff").unwrap_or(&[]);
    let int_ic = instance.real_vector_param("int_ic").unwrap_or(&[]);
    let order = denominator.len() - 1;
    // The code model lists coefficients highest power first, and int_ic from
    // the top state down.
    let num: Vec<f64> = numerator.iter().rev().copied().collect();
    let den: Vec<f64> = denominator.iter().rev().copied().collect();
    let initial: Vec<f64> = (0..order)
        .map(|power| int_ic.get(order - 1 - power).copied().unwrap_or(0.0))
        .collect();
    // A current-probe input is a zero-volt branch whatever the transfer.
    let control = emitter.control(&input);
    // A numerator listing more coefficients than the denominator is improper,
    // and the code model, as ngspice's does, then sets its output to zero.
    if numerator.len() > denominator.len() {
        emitter.drive_linear(&output, &[], 0.0);
        return Ok(());
    }
    let owner = emitter.owner.to_string();
    let realization = realize_rational_transfer(
        &RationalTransfer {
            numerator: &num,
            denominator: &den,
            gain: instance.param("gain"),
            frequency: instance.param("denormalized_freq"),
            input_offset: instance.param("in_offset"),
            initial_states: Some(&initial),
        },
        &match &control {
            Control::Voltage(pos, neg) => TransferInput::Voltage(pos.clone(), neg.clone()),
            Control::Branch(branch) => TransferInput::Current(branch.clone()),
        },
        &mut TranslatedStates(emitter),
    )
    .map_err(|error| {
        let what = match error {
            RealizationError::OutOfRange(quantity) => match quantity {
                TransferQuantity::Frequency => "denormalized_freq".to_string(),
                TransferQuantity::InputGain => "gain".to_string(),
                TransferQuantity::InputOffset => "in_offset".to_string(),
                TransferQuantity::Quotient => "gain × num_coeff / den_coeff".to_string(),
                TransferQuantity::Feedthrough => "gain × num_coeff[0] / den_coeff[0]".to_string(),
                TransferQuantity::Numerator => "gain × num_coeff".to_string(),
                TransferQuantity::NumeratorCoefficient(power) => {
                    match numerator.len().checked_sub(1 + power) {
                        Some(index) => format!("num_coeff[{index}]"),
                        None => "num_coeff".to_string(),
                    }
                }
                TransferQuantity::DenominatorCoefficient(power) => {
                    format!("den_coeff[{}]", order - power)
                }
                TransferQuantity::InitialState(power) => format!("int_ic[{}]", order - 1 - power),
            },
            // `init` refused these first.
            other => {
                return SimulationError::Circuit(format!(
                    "Code-model instance '{owner}' (s_xfer): {other}"
                ));
            }
        };
        SimulationError::Circuit(format!(
            "Code-model instance '{owner}' (s_xfer) cannot be realized: {what} is outside the \
             double-precision range even after its transfer is balanced"
        ))
    })?;
    let mut terms: Vec<(Control, f64)> = realization
        .taps
        .iter()
        .map(|(state, tap)| (Control::Voltage(state.clone(), "0".to_string()), *tap))
        .collect();
    if realization.direct != 0.0 {
        terms.push((control, realization.direct));
    }
    emitter.drive_linear(&output, &terms, realization.constant);
    emitter.transfer = realization.poles.map(|poles| TranslatedTransfer {
        owner,
        denominator: poles.denominator,
        frequency_scale: poles.frequency_scale,
        input_gain: poles.input_gain,
    });
    Ok(())
}

/// An `s_xfer` realization's states, named and owned as the translation's:
/// each state a held integrator, each term of a derivative a helper.
struct TranslatedStates<'e, 'a>(&'e mut Emitter<'a>);

impl RealizationSink for TranslatedStates<'_, '_> {
    fn state_node(&mut self, _index: usize) -> String {
        self.0.hidden_name("state")
    }

    fn add(&mut self, part: RealizationPart<'_>, nodes: Vec<String>, kind: ElementKind) {
        let (role, name) = match part {
            RealizationPart::State { .. } => (
                CodeModelTranslationRole::HeldState,
                self.0.hidden_name("integrator"),
            ),
            RealizationPart::Derivative { .. } => {
                (CodeModelTranslationRole::Helper, self.0.hidden_name("feed"))
            }
        };
        self.0.push(name, nodes, kind, role);
    }
}

/// `lcouple`: the winding port `l` is a voltage source whose current drives
/// the magnetic port `mmf_out` as num_turns·i, and whose voltage is
/// num_turns·dΦ/dt for the flux Φ the magnetic port carries (ngspice reads
/// it as minus that port's current). An inductor of num_turns henries
/// fed with −i(mmf_out) gives that voltage on a private node, zero at DC as
/// ngspice's is.
fn translate_lcouple(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<(), SimulationError> {
    let (l_pos, l_neg) = ports.require(emitter.owner, "lcouple", "l", ports.hybrid("l"))?;
    let (m_pos, m_neg) =
        ports.require(emitter.owner, "lcouple", "mmf_out", ports.hybrid("mmf_out"))?;
    let turns = instance.param("num_turns");
    let flux = emitter.hidden_name("flux");
    let owner = emitter.owner.to_string();
    emitter.push(
        owner.clone(),
        vec![l_pos, l_neg],
        ElementKind::Vcvs {
            gain: 1.0,
            gain_expr: None,
            control_nodes: (flux.clone(), "0".to_string()),
        },
        CodeModelTranslationRole::Principal,
    );
    let mmf = emitter.hidden_name("mmf");
    emitter.push(
        mmf.clone(),
        vec![m_pos, m_neg],
        ElementKind::Ccvs {
            transresistance: turns,
            transresistance_expr: None,
            control_element: owner,
        },
        CodeModelTranslationRole::Helper,
    );
    let drive = emitter.hidden_name("drive");
    emitter.push(
        drive,
        vec!["0".to_string(), flux.clone()],
        ElementKind::Cccs {
            gain: -1.0,
            gain_expr: None,
            control_element: mmf,
        },
        CodeModelTranslationRole::Helper,
    );
    let winding = emitter.hidden_name("winding");
    emitter.push(
        winding,
        vec![flux, "0".to_string()],
        ElementKind::Inductor {
            value: turns,
            value_expr: None,
            initial_current: None,
            model: None,
            instance_params: Vec::new(),
            deferred_params: Vec::new(),
        },
        CodeModelTranslationRole::Helper,
    );
    Ok(())
}

/// `capacitoric` and `inductoric`: a capacitor of `c` across the hybrid port
/// `cap`, or an inductor of `l` across the conductance port `ind`, holding
/// its `ic` through every operating point. The code model's DC output is
/// `ic` itself, at `.op` and at every `.dc` point, not the element's
/// equilibrium, so the native element is a held state, whose IC holds there
/// in every dialect; from the transient bias on it integrates as the code
/// model does.
fn translate_reactive(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
    model_type: &'static str,
) -> Result<(), SimulationError> {
    let owner = emitter.owner.to_string();
    let ic = instance.param("ic");
    let ((pos, neg), kind) = if model_type == "capacitoric" {
        (
            ports.require(&owner, model_type, "cap", ports.hybrid("cap"))?,
            ElementKind::Capacitor {
                value: instance.param("c"),
                value_expr: None,
                initial_voltage: Some(ic),
                model: None,
                instance_params: Vec::new(),
                deferred_params: Vec::new(),
            },
        )
    } else {
        (
            ports.require(&owner, model_type, "ind", ports.conductance_pair("ind"))?,
            ElementKind::Inductor {
                value: instance.param("l"),
                value_expr: None,
                initial_current: Some(ic),
                model: None,
                instance_params: Vec::new(),
                deferred_params: Vec::new(),
            },
        )
    };
    emitter.push(
        owner,
        vec![pos, neg],
        kind,
        CodeModelTranslationRole::HeldState,
    );
    Ok(())
}

/// The speed the code models' lines propagate at, in m/s.
const SPEED_OF_LIGHT: f64 = 299_792_458.0;

/// The impedance of the line a translated `delay` launches its input into,
/// through a resistor of the same value: low, so a node shunt the deck sets
/// draws next to nothing through it.
const DELAY_LINE_IMPEDANCE: f64 = 1.0;

/// A delay the code model takes as none: the input passes straight through.
const DELAY_NONE: f64 = 1.0e-18;

/// `delay` with a fixed delay is a matched lossless line: the input, driven
/// through a resistor equal to the line's impedance, reaches the open far
/// end whole after the delay, and the output follows the far end. Before the
/// delay has passed the line holds the operating point, so the output is the
/// input's value at time zero, as the code model's is. At the operating
/// point the output is the input; in AC it is the input times e^{-jωτ}, the
/// delay's own response, where ngspice's code model sets no gain and this
/// one's passes the input with no phase. Its transient reads the input's
/// history as the line does, not ngspice's samples held on the tstep grid,
/// and it delays by any delay, where the code model takes one below the
/// step as none; `buffer_size` sets nothing, as the line keeps the history
/// it needs. A delay set by the control input stays on the code model
/// (`false`).
fn translate_delay(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<bool, SimulationError> {
    if instance.param("has_delay_cnt") > 0.5 {
        return Ok(false);
    }
    let owner = emitter.owner;
    let input = ports.require(owner, "delay", "in", ports.input("in"))?;
    let output = ports.require(owner, "delay", "out", ports.output("out"))?;
    let delay = instance.param("delay").max(0.0);
    let control = emitter.control(&input);
    if delay <= DELAY_NONE {
        emitter.drive_linear(&output, &[(control, 1.0)], 0.0);
        return Ok(true);
    }
    let far = emitter.hidden_name("far");
    emitter.drive_linear(
        &output,
        &[(Control::Voltage(far.clone(), "0".to_string()), 1.0)],
        0.0,
    );
    let source = emitter.hidden_name("source");
    let launch = emitter.hidden_name("launch");
    let drive = emitter.hidden_name("drive");
    let kind = match control {
        Control::Voltage(pos, neg) => ElementKind::Vcvs {
            gain: 1.0,
            gain_expr: None,
            control_nodes: (pos, neg),
        },
        Control::Branch(branch) => ElementKind::Ccvs {
            transresistance: 1.0,
            transresistance_expr: None,
            control_element: branch,
        },
    };
    emitter.push(
        drive,
        vec![source.clone(), "0".to_string()],
        kind,
        CodeModelTranslationRole::Helper,
    );
    let matching = emitter.hidden_name("match");
    emitter.push(
        matching,
        vec![source, launch.clone()],
        noiseless_resistor(DELAY_LINE_IMPEDANCE),
        CodeModelTranslationRole::Helper,
    );
    let line = emitter.hidden_name("line");
    emitter.push(
        line,
        vec![launch, "0".to_string(), far, "0".to_string()],
        ElementKind::TransmissionLine {
            z0: Some(DELAY_LINE_IMPEDANCE),
            td: Some(delay),
            freq: None,
            nl: None,
            model: None,
            deferred_params: Vec::new(),
        },
        CodeModelTranslationRole::Helper,
    );
    Ok(true)
}

/// `filesource`: each element of its output plays its column of the file as
/// a native PWL source, a voltage or a current as the element is typed, over
/// the rows the code model's own reader and transforms give, read under the
/// run's limits. Between rows it interpolates as the code model does, before
/// the first row and after the last it holds that row, the operating point
/// reads the table at zero, and AC sees no input. The first element's source
/// keeps the A-card's name.
///
/// A table that jumps stays on the code model (`false`): one held a row at a
/// time (`amplstep`), and one whose first row comes after zero and differs
/// from its second, which ngspice plays until the first row's time. At a
/// jump the code model gives the value its rows give at that instant, and a
/// native table the value its dialect gives a step: the one before it by
/// default, the one after it under ngspice's. So does a table whose times do
/// not increase row by row, which the code model walks as no native table
/// does.
fn translate_filesource(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
    resource_limits: crate::resource::ResourceLimits,
) -> Result<bool, SimulationError> {
    let owner = emitter.owner;
    let outputs = ports.require(owner, "filesource", "out", ports.vector_output("out"))?;
    let table = crate::xspice::models::file_source_table(instance, outputs.len(), resource_limits)
        .map_err(|error| {
            SimulationError::Circuit(format!(
                "Failed to initialize code-model instance '{owner}': {error}"
            ))
        })?;
    let rows = table.times.len();
    let starts_late = rows > 1
        && table.times[0] > 0.0
        && (0..outputs.len()).any(|column| table.value(0, column) != table.value(1, column));
    if table.step || starts_late || !table.strictly_increasing {
        return Ok(false);
    }
    for (column, output) in outputs.iter().enumerate() {
        let points = (0..rows)
            .map(|row| (table.times[row], table.value(row, column)))
            .collect();
        let spec = SourceSpec::Pwl {
            points,
            delay: 0.0,
            repeat_from: None,
        };
        let (pos, neg, kind) = match output {
            Drive::Voltage { pos, neg } => (pos, neg, ElementKind::VoltageSource(spec)),
            Drive::Current { pos, neg } => (pos, neg, ElementKind::CurrentSource(spec)),
        };
        let (name, role) = if column == 0 {
            (owner.to_string(), CodeModelTranslationRole::Principal)
        } else {
            (emitter.hidden_name("out"), CodeModelTranslationRole::Helper)
        };
        emitter.push(name, vec![pos.clone(), neg.clone()], kind, role);
    }
    Ok(true)
}

/// `cpline` without loss: the symmetric coupled pair as its even and odd
/// modes, each a native lossless line of delay l·√εr/c0 across the two
/// near ports (p1 and p4) and the two far ports (p2 and p3). The odd mode's
/// line sees the difference of an end's two port voltages, twice the mode's
/// voltage, and its current leaves one port and enters the other, so its
/// impedance is 2·zo. The even mode's line sees their sum: its other end
/// is held at the negative of the second port by a controlled source, whose
/// current, the line's, is drawn from that port too, so its impedance is
/// 2·ze. That is the impedance matrix ngspice's AC builds, and its
/// operating point, and it runs the transient that AC implies: ngspice's own
/// transient delays both modes by l/c0 whatever ere and ero are, couples
/// the ends instantly before then, and reads its history without
/// interpolating. A pair with loss stays on the code model (`false`):
/// ngspice's operating point ignores the loss its AC applies, and no native
/// line does both. A pair whose voltage-sense ports are not its own
/// terminals is refused.
fn translate_cpline(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<bool, SimulationError> {
    if instance.param("ae") > 0.0 || instance.param("ao") > 0.0 {
        return Ok(false);
    }
    let owner = emitter.owner;
    let terminal = |port: &str| ports.require(owner, "cpline", port, ports.hybrid(port));
    let terminals = [
        terminal("p1")?,
        terminal("p2")?,
        terminal("p3")?,
        terminal("p4")?,
    ];
    let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    for (sense, (pos, neg)) in ["p1s", "p2s", "p3s", "p4s"].into_iter().zip(&terminals) {
        match ports.input(sense) {
            Some(Signal::Voltage {
                pos: sense_pos,
                neg: sense_neg,
            }) if same(&sense_pos, pos) && same(&sense_neg, neg) => {}
            _ => {
                return Err(SimulationError::Circuit(format!(
                    "Code-model instance '{owner}' (cpline): its voltage-sense ports p1s to p4s must \
                     connect to its own p1 to p4 terminals"
                )));
            }
        }
    }
    let length = instance.param("l");
    // Each mode reads an end's two ports, (a, b) and (c, d), as V(a, b)
    // plus or minus V(c, d).
    let [p1, p2, p3, p4] = terminals;
    let ends = [(p1, p4), (p2, p3)];
    for (mode, sign, impedance, permittivity) in
        [("even", -1.0, "ze", "ere"), ("odd", 1.0, "zo", "ero")]
    {
        let mut nodes = Vec::with_capacity(4);
        for ((a, b), (c, d)) in &ends {
            nodes.push(a.clone());
            if sign > 0.0 && same(b, d) {
                nodes.push(c.clone());
                continue;
            }
            let image = emitter.hidden_name(mode);
            let mirror = emitter.hidden_name("mirror");
            emitter.push(
                mirror.clone(),
                vec![image.clone(), b.clone()],
                ElementKind::Vcvs {
                    gain: sign,
                    gain_expr: None,
                    control_nodes: (c.clone(), d.clone()),
                },
                CodeModelTranslationRole::Helper,
            );
            let share = emitter.hidden_name("share");
            emitter.push(
                share,
                vec![c.clone(), d.clone()],
                ElementKind::Cccs {
                    gain: -sign,
                    gain_expr: None,
                    control_element: mirror,
                },
                CodeModelTranslationRole::Helper,
            );
            nodes.push(image);
        }
        // The even mode's line keeps the A-card's name.
        let (name, role) = if mode == "even" {
            (owner.to_string(), CodeModelTranslationRole::Principal)
        } else {
            (
                emitter.hidden_name("line"),
                CodeModelTranslationRole::Helper,
            )
        };
        emitter.push(
            name,
            nodes,
            ElementKind::TransmissionLine {
                z0: Some(2.0 * instance.param(impedance)),
                td: Some(length * instance.param(permittivity).sqrt() / SPEED_OF_LIGHT),
                freq: None,
                nl: None,
                model: None,
                deferred_params: Vec::new(),
            },
            role,
        );
    }
    Ok(true)
}

/// `tline`: the native line of impedance `z` and delay l/c0 between the two
/// hybrid ports, lossless without attenuation.
///
/// With attenuation `a` (dB per unit length), the line is the one ngspice's
/// AC implies: propagation α + jω/c0 with α = a·ln10/40 nepers per unit
/// length, and the real impedance `z`. That is a distortionless line,
/// R = αz, G = α/z, L = z/c0 and C = 1/(z·c0) per unit length, and it runs
/// as one in every analysis. ngspice's own operating point and transient
/// ignore `a`: they are the lossless line's. A negative `a` is a gain no
/// passive line has, and stays on the code model.
///
/// ngspice's own transient couples the two ends instantly before one time of
/// flight and reads its history at or after t − τ without interpolating; the
/// native line does neither. A line whose voltage-sense ports are not its
/// own terminals is no line, and is refused.
fn translate_tline(
    emitter: &mut Emitter<'_>,
    ports: &Ports<'_>,
    instance: &InstanceParameters,
) -> Result<bool, SimulationError> {
    let attenuation = instance.param("a");
    if attenuation < 0.0 {
        return Ok(false);
    }
    let (p1, n1) = ports.require(emitter.owner, "tline", "in", ports.hybrid("in"))?;
    let (p2, n2) = ports.require(emitter.owner, "tline", "out", ports.hybrid("out"))?;
    let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    match (ports.input("V1sens"), ports.input("V2sens")) {
        (
            Some(Signal::Voltage { pos: s1p, neg: s1n }),
            Some(Signal::Voltage { pos: s2p, neg: s2n }),
        ) if same(&s1p, &p1) && same(&s1n, &n1) && same(&s2p, &p2) && same(&s2n, &n2) => {}
        _ => {
            return Err(SimulationError::Circuit(format!(
                "Code-model instance '{}' (tline): its voltage-sense ports V1sens and V2sens must \
                 connect to its own in and out terminals",
                emitter.owner
            )));
        }
    }
    let owner = emitter.owner.to_string();
    let (impedance, length) = (instance.param("z"), instance.param("l"));
    if attenuation > 0.0 {
        let alpha = attenuation * std::f64::consts::LN_10 / 40.0;
        let per_length = [
            ("R", alpha * impedance),
            ("L", impedance / SPEED_OF_LIGHT),
            ("G", alpha / impedance),
            ("C", 1.0 / (impedance * SPEED_OF_LIGHT)),
            ("LENGTH", length),
        ]
        .map(|(name, value)| (name.to_string(), value));
        emitter.line = Some(tline_model_params(&owner, "TXL", &per_length)?);
    }
    emitter.push(
        owner,
        vec![p1, n1, p2, n2],
        ElementKind::TransmissionLine {
            z0: Some(impedance),
            td: Some(length / SPEED_OF_LIGHT),
            freq: None,
            nl: None,
            model: None,
            deferred_params: Vec::new(),
        },
        CodeModelTranslationRole::Principal,
    );
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xspice::RegisteredModel;

    /// A model the registry only declares has nothing to evaluate, so every
    /// card of it has to translate. The translated models that can still leave
    /// a card to the simulator are these, and the registry runs them.
    #[test]
    fn the_models_with_only_a_declaration_always_translate() {
        const CAN_STAY: [&str; 7] = [
            "tline",
            "capacitoric",
            "inductoric",
            "core",
            "delay",
            "filesource",
            "cpline",
        ];
        let registry = CodeModelRegistry::with_builtins();
        for name in registry.model_names() {
            let declared = matches!(registry.get(name), Some(RegisteredModel::Declared(_)));
            let always = translated_name(name).is_some_and(|name| !CAN_STAY.contains(&name));
            assert_eq!(declared, always, "{name}");
        }
    }

    /// A code model registered under a second name runs on the code-model
    /// host when only its first name translates, and the periodic analyses
    /// then refuse it. So every registered model that declares the ports and
    /// parameters of a translated one translates too.
    #[test]
    fn every_name_of_a_translated_model_translates() {
        let registry = CodeModelRegistry::with_builtins();
        // The interface by name and type: a second name may lack the limits
        // the metadata overlay adds under the first.
        let interface = |model: &RegisteredModel| {
            let ports: Vec<_> = model
                .ports()
                .iter()
                .map(|port| (port.name.clone(), port.direction, port.default_type))
                .collect();
            let parameters: Vec<_> = model
                .parameters()
                .iter()
                .map(|parameter| {
                    (
                        parameter.name.clone(),
                        format!("{:?}", parameter.param_type),
                    )
                })
                .collect();
            format!("{ports:?} {parameters:?}")
        };
        let mut second_names = Vec::new();
        for name in registry.model_names() {
            let model = registry.get(name).expect("a listed model is registered");
            let shares = TRANSLATED_MODELS.iter().copied().find(|translated| {
                let translated = registry.get(translated).expect("a translated model");
                interface(&model) == interface(&translated)
            });
            if let Some(translated) = shares {
                assert!(
                    translated_name(name).is_some(),
                    "'{name}' declares the interface of '{translated}' and does not translate"
                );
                if !TRANSLATED_MODELS.contains(&name) {
                    second_names.push(name);
                }
            }
        }
        second_names.sort_unstable();
        assert_eq!(
            second_names,
            [
                "capacitor",
                "differentiator",
                "divider",
                "file_source",
                "icm_spice2poly",
                "inductor",
                "integrator",
            ]
        );
        for (alias, name) in TRANSLATED_ALIASES {
            assert!(registry.contains(alias), "{alias} is not registered");
            assert!(
                TRANSLATED_MODELS.contains(name),
                "{name} does not translate"
            );
        }
    }
}
