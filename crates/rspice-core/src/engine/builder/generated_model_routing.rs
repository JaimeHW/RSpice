use super::version_metadata::parse_dotted_version_metadata;
use super::*;
use crate::device::veriloga_builtins::{
    BuiltinParameterAssignment, BuiltinVerilogAInstance, GeneratedTerminalCurrentAlias, builtins,
    instantiate_builtin_in_environment, instantiate_builtin_scoped_in_environment,
    unconnected_terminal_net,
};
use crate::netlist::{Element, ModelDef, ParametricValue};
use rspice_veriloga_runtime::{GeneratedParameterOrigin, GeneratedVerilogAParameterScope};

/// X cards use the same temperature keywords and expression context as an
/// external module. Declared parameters and aliases own their names even
/// when a keyword has the same spelling.
pub(super) fn try_build_generated_x(
    circuit: &mut CircuitData,
    netlist: &Netlist,
    element: &Element,
    model: &str,
    params: &[(String, ParametricValue)],
    ambient: f64,
) -> Result<Option<BuiltinVerilogAInstance>, SimulationError> {
    if builtins::descriptor(model).is_none() {
        return Ok(None);
    }
    let declares = |name: &str| builtins::parameter_scope(model, name).is_some();
    let mut context = InstanceParameterContext::new(netlist, ambient);
    let temperature = veriloga_instance_temperature(
        &element.name,
        model,
        params,
        &declares,
        &mut context,
        ambient,
    )?;
    context.retarget(temperature);
    // The common numeric card can pass its original slice straight through.
    let resolved;
    let params = if params.iter().any(|(name, value)| {
        !matches!(value, ParametricValue::Resolved(_))
            || veriloga_instance_temperature_key(name, &declares).is_some()
    }) {
        let mut values = Vec::with_capacity(params.len());
        for (name, value) in params {
            if veriloga_instance_temperature_key(name, &declares).is_some() {
                continue;
            }
            let number =
                veriloga_instance_numeric_value(&element.name, model, name, value, &mut context)?;
            values.push((name.clone(), ParametricValue::Resolved(number)));
        }
        resolved = values;
        &resolved[..]
    } else {
        params
    };
    Ok(instantiate_builtin_in_environment(
        model,
        rspice_veriloga_runtime::GeneratedInstanceEnvironment {
            instance_name: &element.name,
            temperature,
            thermal_voltage_per_kelvin: crate::constants::PhysicalConstants::CODATA_2018
                .thermal_voltage_per_kelvin,
            ..Default::default()
        },
        &element.nodes,
        params,
        &netlist.params,
        circuit,
    )?)
}

#[derive(Clone, Copy)]
struct GeneratedTarget {
    model_name: &'static str,
    pass_level_parameter: bool,
    consumes_geometry_bin_metadata: bool,
    consumes_version_metadata: bool,
    optional_internal_nodes: &'static [&'static str],
    /// Model parameters the route gives the module where the card is silent,
    /// before the card's own: the defaults of the simulator whose LEVEL the
    /// card selects, where they differ from the module's.
    card_defaults: &'static [(&'static str, f64)],
    /// Whether a card that gives no TNOM takes the deck's nominal temperature
    /// (`.OPTIONS TNOM`, 27 C) rather than the module's own default, as the
    /// simulator whose LEVEL the card selects does.
    tnom_defaults_to_the_decks: bool,
}

impl GeneratedTarget {
    const fn new(model_name: &'static str) -> Self {
        Self {
            model_name,
            pass_level_parameter: false,
            consumes_geometry_bin_metadata: false,
            consumes_version_metadata: false,
            optional_internal_nodes: &[],
            card_defaults: &[],
            tnom_defaults_to_the_decks: false,
        }
    }

    const fn with_level_parameter(model_name: &'static str) -> Self {
        Self {
            pass_level_parameter: true,
            ..Self::new(model_name)
        }
    }

    const fn consuming_geometry_bin_metadata(model_name: &'static str) -> Self {
        Self {
            consumes_geometry_bin_metadata: true,
            ..Self::new(model_name)
        }
    }

    const fn with_card_defaults(mut self, defaults: &'static [(&'static str, f64)]) -> Self {
        self.card_defaults = defaults;
        self
    }

    const fn with_tnom_defaulting_to_the_decks(mut self) -> Self {
        self.tnom_defaults_to_the_decks = true;
        self
    }

    /// The card's VERSION chose this module and is not one of its parameters.
    const fn consuming_version_metadata(mut self) -> Self {
        self.consumes_version_metadata = true;
        self
    }

    const fn with_optional_internal_nodes(mut self, names: &'static [&'static str]) -> Self {
        self.optional_internal_nodes = names;
        self
    }

    fn is_available(self) -> bool {
        builtins::node_count(self.model_name).is_some()
    }
}

/// The parameter context a generated-model routing decision is made in: the
/// instance overrides, the parameters whose expressions are still deferred,
/// the dialect whose semantics apply, the temperature the card is evaluated
/// at, and whether the deck's `DEVICE VOLTLIM` leaves `$limit` on.
#[derive(Clone, Copy)]
pub(super) struct GeneratedRoutingContext<'a> {
    pub instance_params: &'a [(String, f64)],
    pub deferred_params: &'a [(String, String)],
    pub spice_dialect: crate::config::SpiceDialect,
    pub temperature: f64,
    pub voltage_limiting: bool,
}

/// Where a SPICE card goes on the generated route: the module, the nodes it
/// is instantiated on — the card's own, then one for each terminal the card
/// leaves out, as [`OmittedTerminal`] places it — and how many of those the
/// card wrote.
struct GeneratedCardRoute<'a> {
    target: GeneratedTarget,
    nodes: Vec<String>,
    authored: usize,
    model_def: Option<&'a ModelDef>,
}

/// The nodes a generated instance is built on, and how many of its leading
/// terminals the card wrote: those the card connects, as `$port_connected`
/// answers. The rest sit where [`OmittedTerminal`] puts them.
struct CardTerminals<'a> {
    nodes: &'a [String],
    authored: usize,
}

impl GeneratedCardRoute<'_> {
    fn build(
        self,
        circuit: &mut CircuitData,
        netlist: &Netlist,
        element: &Element,
        context: GeneratedRoutingContext<'_>,
    ) -> Result<bool, SimulationError> {
        add_generated_instance(
            circuit,
            netlist,
            element,
            self.target,
            CardTerminals {
                nodes: &self.nodes,
                authored: self.authored,
            },
            self.model_def,
            context,
        )?;
        Ok(true)
    }
}

/// What a deck's terminal meters need of a SPICE card the generated route
/// builds, `R1 in a r2_cmc`.
pub(super) struct GeneratedCardTerminals {
    /// The generated module's catalog name.
    pub(super) model_name: &'static str,
    /// How many of the module's leading terminals the card's own nodes
    /// connect, in order; the rest are the card's omitted terminals.
    pub(super) authored: usize,
    /// The card's other spellings of a terminal's current, a diode's `id`.
    pub(super) aliases: &'static [GeneratedTerminalCurrentAlias],
}

/// The generated module a SPICE card will be built as, decided by the routing
/// the build itself runs, so a meter goes on the terminal the device is
/// instantiated on.
///
/// `None` for a card that stays native, and for one whose route fails: the
/// build reports that failure where it routes the card.
pub(super) fn generated_card_terminals(
    netlist: &ModelResolution<'_>,
    element: &Element,
    config: &crate::engine::SimulationConfig,
) -> Option<GeneratedCardTerminals> {
    let route = match &element.kind {
        ElementKind::Resistor {
            model: Some(model), ..
        } => generated_resistor_route(netlist, element, model),
        ElementKind::Diode { model, .. } => generated_diode_route(netlist, element, model),
        ElementKind::Bjt { model, .. } => generated_bjt_route(
            element,
            model,
            netlist.exact_model(model),
            config.spice_dialect,
        ),
        ElementKind::Mosfet {
            model,
            compact_syntax,
            instance_params,
            ..
        } => find_binned_model_def(
            netlist,
            &element.name,
            model,
            instance_params,
            config.temperature,
        )
        .and_then(|model_def| {
            generated_mos_route(
                element,
                model,
                model_def,
                *compact_syntax,
                config.spice_dialect,
            )
        }),
        _ => return None,
    };
    let route = route.ok().flatten()?;
    Some(GeneratedCardTerminals {
        model_name: route.target.model_name,
        authored: route.authored,
        aliases: generated_card_current_aliases(route.target, element),
    })
}

pub(super) fn try_route_generated_resistor_model(
    circuit: &mut CircuitData,
    netlist: &ModelResolution<'_>,
    element: &Element,
    model_name: &str,
    context: GeneratedRoutingContext<'_>,
) -> Result<bool, SimulationError> {
    match generated_resistor_route(netlist, element, model_name)? {
        Some(route) => route.build(circuit, netlist, element, context),
        None => Ok(false),
    }
}

fn generated_resistor_route<'a>(
    netlist: &'a ModelResolution<'_>,
    element: &Element,
    model_name: &str,
) -> Result<Option<GeneratedCardRoute<'a>>, SimulationError> {
    let model_def = netlist.exact_model(model_name);
    let target = generated_resistor_target(model_name, model_def)?;
    let Some(target) = target.filter(|target| target.is_available()) else {
        return Ok(None);
    };

    let expected = expected_terminal_count(element, target)?;
    if element.nodes.len() > expected {
        return Err(generated_terminal_error(
            element,
            target,
            element.nodes.len(),
            expected,
        ));
    }
    if target.model_name.eq_ignore_ascii_case("R3_CMC") && element.nodes.len() < expected {
        return Err(SimulationError::Circuit(format!(
            "Resistor '{}': generated Verilog-A model '{}' requires explicit control and thermal terminals; instantiate it as an X-device instead of a two-terminal R element",
            element.name, target.model_name
        )));
    }
    Ok(Some(GeneratedCardRoute {
        target,
        nodes: padded_nodes(
            element,
            target,
            element.nodes.clone(),
            expected,
            OmittedTerminal::Private,
        ),
        authored: element.nodes.len(),
        model_def,
    }))
}

pub(super) fn try_route_generated_diode_model(
    circuit: &mut CircuitData,
    netlist: &ModelResolution<'_>,
    element: &Element,
    model_name: &str,
    context: GeneratedRoutingContext<'_>,
) -> Result<bool, SimulationError> {
    match generated_diode_route(netlist, element, model_name)? {
        Some(route) => route.build(circuit, netlist, element, context),
        None => Ok(false),
    }
}

fn generated_diode_route<'a>(
    netlist: &'a ModelResolution<'_>,
    element: &Element,
    model_name: &str,
) -> Result<Option<GeneratedCardRoute<'a>>, SimulationError> {
    let model_def = netlist.exact_model(model_name);
    let target = generated_diode_target(model_name, model_def)?;
    let Some(target) = target.filter(|target| target.is_available()) else {
        return Ok(None);
    };
    Ok(Some(GeneratedCardRoute {
        target,
        nodes: exact_or_padded_nodes(element, target, 0, OmittedTerminal::Private)?,
        authored: element.nodes.len(),
        model_def,
    }))
}

pub(super) fn try_route_generated_bjt_model(
    circuit: &mut CircuitData,
    netlist: &Netlist,
    element: &Element,
    model_name: &str,
    model_def: Option<&ModelDef>,
    context: GeneratedRoutingContext<'_>,
) -> Result<bool, SimulationError> {
    match generated_bjt_route(element, model_name, model_def, context.spice_dialect)? {
        Some(route) => route.build(circuit, netlist, element, context),
        None => Ok(false),
    }
}

fn generated_bjt_route<'a>(
    element: &Element,
    model_name: &str,
    model_def: Option<&'a ModelDef>,
    spice_dialect: crate::config::SpiceDialect,
) -> Result<Option<GeneratedCardRoute<'a>>, SimulationError> {
    let target = generated_bjt_target(model_name, model_def, element.nodes.len(), spice_dialect)?;
    let Some(target) = target else {
        return Ok(None);
    };
    if !target.is_available() {
        // A model type the Verilog-A program owns gets the routing-boundary
        // rejection that names its module and feature; a level-selected route
        // keeps the dialect-compatibility wording, because there the deck
        // asked for a dialect's device rather than for a named module.
        let model_type = model_def
            .map(|model| model.model_type.as_str())
            .unwrap_or(model_name);
        if let Some(delivered) = verilog_a_delivered_bjt_model(model_type) {
            return Err(verilog_a_delivered_bjt_model_error(
                &element.name,
                model_name,
                model_type,
                delivered,
            ));
        }
        return Err(SimulationError::Circuit(format!(
            "BJT '{}': model '{}' selects generated Verilog-A model '{}' under {:?} compatibility, but that exact model is not available in this build",
            element.name, model_name, target.model_name, spice_dialect
        )));
    }

    let expected = expected_terminal_count(element, target)?;
    let max_implicit_ground_nodes = expected.saturating_sub(3);
    Ok(Some(GeneratedCardRoute {
        target,
        nodes: exact_or_padded_nodes(
            element,
            target,
            max_implicit_ground_nodes,
            OmittedTerminal::Ground,
        )?,
        authored: element.nodes.len(),
        model_def,
    }))
}

pub(super) fn try_route_generated_mos_model(
    circuit: &mut CircuitData,
    netlist: &Netlist,
    element: &Element,
    model_name: &str,
    model_def: Option<&ModelDef>,
    compact_syntax: bool,
    context: GeneratedRoutingContext<'_>,
) -> Result<bool, SimulationError> {
    match generated_mos_route(
        element,
        model_name,
        model_def,
        compact_syntax,
        context.spice_dialect,
    )? {
        Some(route) => {
            let known = |name: &str| {
                let known = generated_mos_instance_key_is_known(route.target, name);
                if !known {
                    warn_ignored_instance_param(&element.name, name);
                }
                known
            };
            let instance_params = context
                .instance_params
                .iter()
                .filter(|(name, _)| known(name))
                .cloned()
                .collect::<Vec<_>>();
            let deferred_params = context
                .deferred_params
                .iter()
                .filter(|(name, _)| known(name))
                .cloned()
                .collect::<Vec<_>>();
            route.build(
                circuit,
                netlist,
                element,
                GeneratedRoutingContext {
                    instance_params: &instance_params,
                    deferred_params: &deferred_params,
                    ..context
                },
            )
        }
        None => Ok(false),
    }
}

/// Whether a MOS card's instance key means anything to `target`: a parameter
/// the module declares, for instances or for the model (see
/// [`generated_instance_line_assignment`]), or a keyword the route owns. A
/// multiplier stays too: M is the instance's multiplicity on every module.
fn generated_mos_instance_key_is_known(target: GeneratedTarget, name: &str) -> bool {
    is_internal_routing_param(name)
        || matches_model_type(name, &["M", "MULT"])
        || !matches!(
            generated_instance_key_role(target, name),
            GeneratedInstanceKeyRole::Parameter
        )
        || builtins::parameter_scope(target.model_name, name).is_some()
}

/// An instance-line value for a generated module. A parameter the module
/// declares for the model alone takes it too, for this instance only, over the
/// card's value: HSPICE and ADS let any Verilog-A parameter be given on the
/// instance and the instance value win. PSP 102's own reference flow relies on
/// it, passing W, L and the junction geometry on the instance; its source
/// marks them `type="instance"` only through a macro that compiles to nothing.
///
/// The card's M is the exception: it is the engine multiplicity on every
/// module, including one that declares an `m` of its own (see
/// [`GENERATED_ENGINE_MULTIPLICITY`]).
fn generated_instance_line_assignment(
    target: GeneratedTarget,
    name: &str,
    value: ParametricValue,
) -> BuiltinParameterAssignment {
    if is_card_multiplicity(name) {
        return BuiltinParameterAssignment::instance(GENERATED_ENGINE_MULTIPLICITY, value);
    }
    if matches!(
        builtins::parameter_scope(target.model_name, name),
        Some(GeneratedVerilogAParameterScope::Model)
    ) {
        BuiltinParameterAssignment::model_card(name, value)
    } else {
        BuiltinParameterAssignment::instance(name, value)
    }
}

fn generated_mos_route<'a>(
    element: &Element,
    model_name: &str,
    model_def: Option<&'a ModelDef>,
    compact_syntax: bool,
    spice_dialect: crate::config::SpiceDialect,
) -> Result<Option<GeneratedCardRoute<'a>>, SimulationError> {
    let target = generated_mos_target(model_name, model_def, spice_dialect)?;
    let Some(target) = target.filter(|target| target.is_available()) else {
        return Ok(None);
    };
    let expected = expected_terminal_count(element, target)?;
    let (nodes, authored) = if compact_syntax {
        compact_generated_mos_nodes(element, target, expected)?
    } else {
        let max_omitted_nodes = expected.saturating_sub(4);
        (
            exact_or_padded_nodes(element, target, max_omitted_nodes, OmittedTerminal::Private)?,
            element.nodes.len(),
        )
    };
    Ok(Some(GeneratedCardRoute {
        target,
        nodes,
        authored,
        model_def,
    }))
}

/// A compact MOS card's nodes, and how many of them the card wrote.
fn compact_generated_mos_nodes(
    element: &Element,
    target: GeneratedTarget,
    expected: usize,
) -> Result<(Vec<String>, usize), SimulationError> {
    let prefix_len = if expected == 3
        || (match_normalized(target.model_name, &["ANGELOV_GAN"]) && expected == 5)
    {
        3
    } else if match_normalized(target.model_name, &["EPFL_HEMT_10A"]) && expected == 5 {
        4
    } else {
        return Err(SimulationError::Circuit(format!(
            "MOSFET '{}': generated Verilog-A model '{}' requires explicit MOS terminals; compact three-terminal syntax is not accepted for this model",
            element.name, target.model_name
        )));
    };
    let nodes = compact_generated_mos_prefix_nodes(element, target, prefix_len, expected)?;
    Ok((nodes, prefix_len))
}

fn compact_generated_mos_prefix_nodes(
    element: &Element,
    target: GeneratedTarget,
    prefix_len: usize,
    expected: usize,
) -> Result<Vec<String>, SimulationError> {
    if element.nodes.len() < prefix_len {
        return Err(generated_terminal_error(
            element,
            target,
            element.nodes.len(),
            prefix_len,
        ));
    }
    Ok(padded_nodes(
        element,
        target,
        element.nodes[..prefix_len].to_vec(),
        expected,
        OmittedTerminal::Private,
    ))
}

/// The generated module a card of its own runs on, and what its route
/// gives the module.
pub(super) struct GeneratedCardModule {
    /// The module's name.
    pub(super) module: &'static str,
    /// The model parameters the route gives the module where the card is
    /// silent.
    pub(super) route_defaults: &'static [(&'static str, f64)],
    /// Whether a silent TNOM is the deck's.
    pub(super) tnom_is_the_decks: bool,
}

/// The generated module a card of its own, with no element, runs on in
/// `dialect`: `None` for a card the engine runs natively, or does not run.
/// A bipolar card is read as a three-terminal transistor's.
pub(super) fn generated_card_module(
    card: &ModelDef,
    spice_dialect: crate::config::SpiceDialect,
) -> Option<GeneratedCardModule> {
    let name = card.name.as_str();
    let target = [
        generated_resistor_target(name, Some(card)),
        generated_diode_target(name, Some(card)),
        generated_bjt_target(name, Some(card), 3, spice_dialect),
        generated_mos_target(name, Some(card), spice_dialect),
    ]
    .into_iter()
    .find_map(|target| target.ok().flatten())?;
    target.is_available().then_some(GeneratedCardModule {
        module: target.model_name,
        route_defaults: target.card_defaults,
        tnom_is_the_decks: target.tnom_defaults_to_the_decks,
    })
}

/// Whether a resistor card runs on a generated module. Each of them, R2_CMC,
/// R2_ET_CMC and R3_CMC, multiplies its drawn geometry by `$simparam("scale")`
/// itself.
pub(super) fn is_generated_resistor(netlist: &ModelResolution<'_>, model_name: &str) -> bool {
    generated_resistor_target(model_name, netlist.exact_model(model_name))
        .ok()
        .flatten()
        .is_some_and(GeneratedTarget::is_available)
}

fn generated_resistor_target(
    model_name: &str,
    model_def: Option<&ModelDef>,
) -> Result<Option<GeneratedTarget>, SimulationError> {
    let type_name = model_def
        .map(|model| model.model_type.as_str())
        .unwrap_or(model_name);
    let exact = if match_normalized(type_name, &["R2_CMC", "R2"]) {
        Some(GeneratedTarget::with_level_parameter("R2_CMC"))
    } else if match_normalized(type_name, &["R2_ET_CMC", "R2_ET"]) {
        Some(GeneratedTarget::with_level_parameter("R2_ET_CMC"))
    } else if match_normalized(type_name, &["R3_CMC", "R3"]) {
        Some(GeneratedTarget::with_level_parameter("R3_CMC"))
    } else {
        None
    };
    if exact.is_some() {
        return Ok(exact);
    }

    let Some(model) = model_def else {
        return Ok(None);
    };
    if !is_resistor_model_type(&model.model_type) {
        return Ok(None);
    }
    Ok(match checked_model_level("Resistor", model_name, model)? {
        Some(1002) => Some(GeneratedTarget::with_level_parameter("R2_CMC")),
        Some(1003) => Some(GeneratedTarget::with_level_parameter("R3_CMC")),
        _ => None,
    })
}

fn generated_diode_target(
    model_name: &str,
    model_def: Option<&ModelDef>,
) -> Result<Option<GeneratedTarget>, SimulationError> {
    let type_name = model_def
        .map(|model| model.model_type.as_str())
        .unwrap_or(model_name);
    if match_normalized(type_name, &["DIODE_CMC"]) {
        return Ok(Some(GeneratedTarget::with_level_parameter("DIODE_CMC")));
    }
    if match_normalized(type_name, &["JUNCAP200"]) {
        return Ok(Some(GeneratedTarget::with_level_parameter("JUNCAP200")));
    }

    let Some(model) = model_def else {
        return Ok(None);
    };
    if !matches_model_type(&model.model_type, &["D", "DIODE"]) {
        return Ok(None);
    }
    Ok(match checked_model_level("Diode", model_name, model)? {
        Some(200) => Some(GeneratedTarget::with_level_parameter("JUNCAP200")),
        Some(2002) => Some(GeneratedTarget::with_level_parameter("DIODE_CMC")),
        _ => None,
    })
}

/// Resolve explicit generated BJT types and Q-level devices.
///
/// Xyce 7.10 registers its ADMS VBIC 1.3 devices directly as Q LEVEL=11
/// (three electrical terminals, `N_DEV_ADMSvbic13.C:9194`, generated from
/// `vbic_1p3.va`) and Q LEVEL=12 (four electrical terminals,
/// `N_DEV_ADMSvbic13_4t.C:10175`). Both expose optional internal nodes in
/// order: dt, cx, ci, bx, bi, ei. The LEVEL=11 thermal variant already
/// declares dt as its fourth terminal. Neither LTspice 26.1.1 nor QSPICE
/// gives these two levels a model of its own (LTspice refuses them; QSPICE
/// runs every level it does not know as Gummel-Poon), and ngspice's VBIC is
/// LEVEL=4/9, so they mean Xyce's VBIC 1.3 in every dialect. A build with the
/// generated module runs the card on it; a build without it refuses the
/// card, because RSpice has no other VBIC 1.3.
/// Mextram's LEVEL=504/505 are Xyce's registrations alone. Explicit module
/// types route to their module in every dialect.
fn generated_bjt_target(
    model_name: &str,
    model_def: Option<&ModelDef>,
    instance_terminal_count: usize,
    spice_dialect: crate::config::SpiceDialect,
) -> Result<Option<GeneratedTarget>, SimulationError> {
    let type_name = model_def
        .map(|model| model.model_type.as_str())
        .unwrap_or(model_name);
    let explicit = match_normalized(type_name, &["HICUML0VA", "HICUML0"])
        .then_some(GeneratedTarget::new("hicumL0va"))
        .or_else(|| {
            match_normalized(type_name, &["HICUML2VA", "HICUML2"])
                .then_some(GeneratedTarget::new("hicumL2va"))
        })
        .or_else(|| {
            match_normalized(type_name, &["BJT505_VA", "MEXTRAM505"])
                .then_some(GeneratedTarget::new("bjt505_va"))
        })
        .or_else(|| {
            match_normalized(type_name, &["BJT505T_VA", "MEXTRAM505T"])
                .then_some(GeneratedTarget::new("bjt505t_va"))
        })
        .or_else(|| {
            match_normalized(type_name, &["BJTD505_VA"])
                .then_some(GeneratedTarget::new("bjtd505_va"))
        })
        .or_else(|| {
            match_normalized(type_name, &["BJTD505T_VA"])
                .then_some(GeneratedTarget::new("bjtd505t_va"))
        })
        .or_else(|| {
            match_normalized(type_name, &["BJT504VA", "MEXTRAM504"])
                .then_some(GeneratedTarget::new("bjt504va"))
        })
        .or_else(|| {
            match_normalized(type_name, &["BJT504TVA", "MEXTRAM504T"])
                .then_some(GeneratedTarget::new("bjt504tva"))
        })
        .or_else(|| {
            match_normalized(type_name, &["BJTD504VA"]).then_some(GeneratedTarget::new("bjtd504va"))
        })
        .or_else(|| {
            match_normalized(type_name, &["BJTD504TVA"])
                .then_some(GeneratedTarget::new("bjtd504tva"))
        })
        .or_else(|| {
            match_normalized(type_name, &["VBIC", "VBIC13", "VBIC13_4T", "VBIC1P3"])
                .then_some(GeneratedTarget::new("vbic13_4t"))
        })
        .or_else(|| {
            match_normalized(type_name, &["VBIC_4T_ET_CF"])
                .then_some(GeneratedTarget::new("vbic_4T_et_cf"))
        });
    if explicit.is_some() {
        return Ok(explicit);
    }

    let Some(model) = model_def else {
        return Ok(None);
    };
    if is_lpnp_bjt_model_type(&model.model_type)
        || resolve_bjt_type_from_model(&model.model_type).is_none()
    {
        return Ok(None);
    }
    let xyce = spice_dialect == crate::config::SpiceDialect::Xyce;

    Ok(match checked_model_level("BJT", model_name, model)? {
        Some(11) if instance_terminal_count >= 4 => cfg!(feature = "veriloga-model-vbic13-3t-et")
            .then(|| {
                GeneratedTarget::new("vbic13_3t_et")
                    .with_optional_internal_nodes(&["cx", "ci", "bx", "bi", "ei"])
            }),
        Some(11) => cfg!(feature = "veriloga-model-vbic13").then(|| GeneratedTarget::new("vbic13")),
        Some(12) => cfg!(feature = "veriloga-model-vbic13-4t").then(|| {
            GeneratedTarget::new("vbic13_4t")
                .with_optional_internal_nodes(&["dt", "cx", "ci", "bx", "bi", "ei"])
        }),
        // Xyce registers Mextram 504.12.1 as Q LEVEL=504 (bjt504va) and its
        // self-heating variant as LEVEL=505 (bjt504tva); neither is Mextram 505.
        Some(504) if xyce => Some(GeneratedTarget::new("bjt504va")),
        Some(505) if xyce => Some(GeneratedTarget::new("bjt504tva")),
        _ => None,
    })
}

fn generated_mos_target(
    model_name: &str,
    model_def: Option<&ModelDef>,
    spice_dialect: crate::config::SpiceDialect,
) -> Result<Option<GeneratedTarget>, SimulationError> {
    let type_name = model_def
        .map(|model| model.model_type.as_str())
        .unwrap_or(model_name);
    let explicit = generated_mos_target_by_type(type_name);
    if explicit.is_some() {
        return Ok(explicit);
    }

    let Some(model) = model_def else {
        return Ok(None);
    };
    if resolve_mos_type_from_model(&model.model_type).is_none()
        && !matches_model_type(&model.model_type, &["VDMOS"])
    {
        return Ok(None);
    }
    let xyce = spice_dialect == crate::config::SpiceDialect::Xyce;
    Ok(match checked_model_level("MOSFET", model_name, model)? {
        // Xyce registers PSP 102.5.0 as MOS LEVEL=102 (PSP102VA) and PSP
        // 103.4.0 as LEVEL=103 (PSP103VA) and LEVEL=1031 (PSP103TVA, with a
        // thermal node). Its PSP102VA copy adds the LMIN/LMAX/WMIN/WMAX
        // binning labels so a deck can bin the unbinned module; they select a
        // bin here and never reach a module.
        Some(102) if xyce => Some(GeneratedTarget::consuming_geometry_bin_metadata("PSP102VA")),
        Some(103) if xyce => Some(GeneratedTarget::consuming_geometry_bin_metadata("PSP103VA")),
        Some(1031) if xyce => Some(GeneratedTarget::consuming_geometry_bin_metadata(
            "PSP103TVA",
        )),
        Some(104) => Some(GeneratedTarget::with_level_parameter("PSP104VA")),
        // Xyce registers the canonical BSIM-SOI 4.6.1 ADMS device as MOS
        // LEVEL=70. LEVEL=10/57 select Xyce's native BSIM3-SOI front, while
        // 55/56/57 are RSpice's native per-family compatibility selectors;
        // they must not be shadowed merely because this generated artifact is
        // compiled into the same binary.
        Some(70) => Some(GeneratedTarget::new("bsimsoi_va")),
        // B4SOI, BSIM-SOI 4.x, as `selects_b4soi` reads LEVEL=10 and 58 under
        // the deck's dialect. ngspice runs it at VERSION 4.4 unless the card
        // says otherwise (b4soiset.c:124); the 4.6.1 equations branch on
        // VERSION only at 4.1, 4.2 and 4.4 (bsimsoi.va:3095, 4170, 4773,
        // 4921), so a 4.4 card runs the code path it names.
        Some(level @ (10 | 58)) if selects_b4soi(spice_dialect, level, card_version(model)) => {
            Some(GeneratedTarget::new("bsimsoi_va"))
        }
        // Xyce registers each BSIM-CMG release it ships as its own LEVEL: 107,
        // 108, 110 and 111 (111.2.1), and each runs on the built-in of that
        // release.
        Some(level @ (107 | 108 | 110 | 111)) => bsimcmg_release_target(model, level),
        // EKV 2.6: Xyce's 260 in every dialect, and in the Best dialect the
        // numbers LTspice and QSPICE give it too. This reads the card's own
        // LEVEL, before Xyce's LEVEL=10 is mapped to a native SOI family.
        Some(level) if selects_ekv26(spice_dialect, level) => Some(ekv26_target(level, model)),
        // LEVEL=301 is Xyce's number for EKV3, so a card that uses it was
        // written for Xyce and takes Xyce's defaults where it is silent.
        Some(301) => Some(GeneratedTarget::new("ekv3_rf").with_card_defaults(XYCE_EKV3_DEFAULTS)),
        Some(70470) => Some(GeneratedTarget::new("bsimsoi__18c250bc")),
        Some(1000) => Some(GeneratedTarget::with_level_parameter("mosvar")),
        // Xyce's LEVEL=2002 is MVSG 1.1.0 (mvsg_cmc_1.1.0.va, VERSION 1.00
        // unless the card says otherwise); the built-in is MVSG 4.0.0, so only a
        // card whose own VERSION is 4.x is run on it.
        Some(2002) => card_version_in(model, 4.0..5.0).then_some(GeneratedTarget::new("mvsg_cmc")),
        Some(10240) => Some(GeneratedTarget::new("l_utsoi__832ce87d")),
        _ => None,
    })
}

/// Xyce 7.10's EKV3 (MOS LEVEL=301) model defaults wherever they differ from
/// EKV3 302.00's, as `Xyce -param` lists them under "EKV3 MOSFET". Every other
/// shared parameter has the same default in both. Xyce turns the reverse
/// short-channel PHIF tuning (FLR) off, and the junction diodes too: no
/// saturation, tunnelling or capacitance unless the card gives it. 302.00 has
/// FLR 1, CJ* 5e-4/5e-10, JS* 1e-4, XTS* 0.02, VTS* 10, NJTS* 20, PB* 1 and
/// MJ* 0.5/0.33 (its gate-edge sidewall PB and MJ default to the sidewall
/// ones; Xyce's are fixed).
const XYCE_EKV3_DEFAULTS: &[(&str, f64)] = &[
    ("FLR", 0.0),
    ("CJS", 0.0),
    ("CJSWS", 0.0),
    ("CJD", 0.0),
    ("CJSWD", 0.0),
    ("JSS", 0.0),
    ("JSD", 0.0),
    ("XTSS", 0.0),
    ("XTSSWS", 0.0),
    ("XTSSWGS", 0.0),
    ("XTSD", 0.0),
    ("XTSSWD", 0.0),
    ("XTSSWGD", 0.0),
    ("VTSS", 0.0),
    ("VTSSWS", 0.0),
    ("VTSSWGS", 0.0),
    ("VTSD", 0.0),
    ("VTSSWD", 0.0),
    ("VTSSWGD", 0.0),
    ("NJTSS", 1.0),
    ("NJTSSWS", 1.0),
    ("NJTSSWGS", 1.0),
    ("NJTSD", 1.0),
    ("NJTSSWD", 1.0),
    ("NJTSSWGD", 1.0),
    ("PBS", 0.8),
    ("PBSWS", 0.6),
    ("PBSWGS", 0.6),
    ("PBD", 0.8),
    ("PBSWD", 0.6),
    ("PBSWGD", 0.6),
    ("MJS", 0.9),
    ("MJSWS", 0.7),
    ("MJSWGS", 0.7),
    ("MJD", 0.9),
    ("MJSWD", 0.7),
    ("MJSWGD", 0.7),
];

/// EKV 2.6 for a card whose LEVEL selects it. LEVEL=260 is Xyce's number, so
/// such a card takes the Verilog-A's defaults, which are Xyce's. LEVEL 5, 12,
/// 44 and 55, which only the Best dialect reads as EKV 2.6, are LTspice's and
/// QSPICE's numbers, so such a card takes their defaults where it is silent
/// ([`BEST_EKV26_NMOS_DEFAULTS`]), and their nominal temperature, the deck's
/// TNOM, where the Verilog-A has 25 C.
fn ekv26_target(level: i32, model: &ModelDef) -> GeneratedTarget {
    let target = GeneratedTarget::new("ekv_va");
    if level == 260 {
        return target;
    }
    let defaults = match resolve_mos_type_from_model(&model.model_type) {
        Some(crate::netlist::MosType::Pmos) => BEST_EKV26_PMOS_DEFAULTS,
        _ => BEST_EKV26_NMOS_DEFAULTS,
    };
    target
        .with_card_defaults(defaults)
        .with_tnom_defaulting_to_the_decks()
}

/// LTspice's and QSPICE's EKV 2.6 model defaults wherever they differ from
/// the Verilog-A's, for an NMOS card, followed by `$pmos`, the PMOS card's
/// own. Each was measured one parameter at a time in LTspice 26.1.1 (LEVEL=12)
/// and QSPICE (LEVEL=12): a card that sets the parameter to the value here
/// runs at exactly the drain current of one that leaves it out, at a
/// subthreshold, a linear and a saturation bias, in both. The Verilog-A's own
/// default follows each.
///
/// HDIF, which sizes the Verilog-A's series resistances and junction areas
/// from RSH and W, has no counterpart in either: LTspice runs an RSH card at
/// the current of one without it, so HDIF is 0. The Verilog-A reads a PMOS
/// card's VTO and TCV with their signs, so their PMOS defaults are negative:
/// its own VTO, 0.5, would make a PMOS card that gives none a depletion
/// device. LTspice reads the PMOS TCV so too, and QSPICE by its magnitude,
/// so both default to a threshold whose magnitude falls 1 mV per kelvin.
macro_rules! best_ekv26_defaults {
    ($($pmos:expr),* $(,)?) => {
        &[
            ("COX", 0.7e-3),   // 2.0e-3 F/m^2
            ("XJ", 0.1e-6),    // 0.3e-6 m
            ("GAMMA", 1.0),    // 0.7 V^0.5
            ("PHI", 0.7),      // 0.5 V
            ("KP", 50.0e-6),   // 150e-6 A/V^2
            ("E0", 1.0e12),    // 1.0e8 V/m
            ("UCRIT", 1.0e8),  // 2.0e6 V/m
            ("LAMBDA", 0.5),   // 0.8
            ("DL", 0.0),       // -0.01e-6 m
            ("DW", 0.0),       // -0.01e-6 m
            ("WETA", 0.25),    // 0.2
            ("LETA", 0.1),     // 0.3
            ("Q0", 0.0),       // 230e-6 C/m^2
            ("LK", 0.29e-6),   // 0.4e-6 m
            ("IBA", 0.0),      // 5.0e8 1/m
            ("IBB", 3.0e8),    // 4.0e8 V/m
            ("HDIF", 0.0),     // 0.5e-6 m
            $($pmos),*
        ]
    };
}
const BEST_EKV26_NMOS_DEFAULTS: &[(&str, f64)] = best_ekv26_defaults!();
const BEST_EKV26_PMOS_DEFAULTS: &[(&str, f64)] = best_ekv26_defaults!(
    ("VTO", -0.5),    // 0.5 V
    ("TCV", -1.0e-3), // 1.0e-3 V/K
);

/// Whether the card's own VERSION falls in `releases`: the card asks for the
/// release a built-in is, rather than for the one its LEVEL names.
fn card_version_in(model: &ModelDef, releases: std::ops::Range<f64>) -> bool {
    card_version(model).is_some_and(|version| releases.contains(&version))
}

/// The BSIM-CMG release a LEVEL 107, 108, 110 or 111 card runs. A card
/// VERSION picks the release, as Spectre's and HSPICE's version selector
/// does: 107, 108, 110, 111 (111.2.1) or 112 (112.1.0); any other VERSION
/// names a release this build lacks and the card is refused. Without one the
/// LEVEL names it. No release declares VERSION, so it never reaches a module.
fn bsimcmg_release_target(model: &ModelDef, level: i32) -> Option<GeneratedTarget> {
    let release = match card_version(model) {
        Some(version) if (107.0..113.0).contains(&version) => version.trunc() as i32,
        Some(_) => return None,
        None => level,
    };
    let module = match release {
        107 => "bsimcmg107",
        108 => "bsimcmg108",
        110 => "bsimcmg110",
        111 => "bsimcmg111",
        112 => "bsimcmg_va",
        _ => return None,
    };
    Some(GeneratedTarget::consuming_geometry_bin_metadata(module).consuming_version_metadata())
}

/// The card's VERSION, numeric or dotted (`4.6.1`).
fn card_version(model: &ModelDef) -> Option<f64> {
    let numeric = model
        .params
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("VERSION"))
        .map(|(_, value)| *value);
    let dotted = || {
        model
            .string_params
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("VERSION"))
            .and_then(|(_, value)| parse_dotted_version_metadata(value))
    };
    numeric.or_else(dotted)
}

fn generated_mos_target_by_type(model_type: &str) -> Option<GeneratedTarget> {
    match_normalized(model_type, &["BSIMBULK"])
        .then_some(GeneratedTarget::new("bsimbulk"))
        .or_else(|| {
            match_normalized(model_type, &["BSIMCMG", "BSIMCMG_VA"]).then_some(
                GeneratedTarget::consuming_geometry_bin_metadata("bsimcmg_va"),
            )
        })
        .or_else(|| {
            ["bsimcmg107", "bsimcmg108", "bsimcmg110", "bsimcmg111"]
                .into_iter()
                .find(|release| match_normalized(model_type, &[release]))
                .map(GeneratedTarget::consuming_geometry_bin_metadata)
        })
        .or_else(|| {
            match_normalized(model_type, &["BSIMIMG"]).then_some(GeneratedTarget::new("bsimimg"))
        })
        .or_else(|| {
            match_normalized(model_type, &["BSIMSOI_VA", "BSIMSOI46", "BSIMSOI461"])
                .then_some(GeneratedTarget::new("bsimsoi_va"))
        })
        .or_else(|| {
            match_normalized(
                model_type,
                &["BSIMSOI", "BSIM-SOI", "BSIMSOI4", "BSIMSOI47"],
            )
            .then_some(GeneratedTarget::new("bsimsoi__18c250bc"))
        })
        .or_else(|| {
            match_normalized(model_type, &["BSIMSOI100", "BSIMSOI__E2AFF994"])
                .then_some(GeneratedTarget::new("bsimsoi__e2aff994"))
        })
        .or_else(|| {
            match_normalized(model_type, &["PSP104", "PSP104VA"])
                .then_some(GeneratedTarget::with_level_parameter("PSP104VA"))
        })
        .or_else(|| {
            match_normalized(model_type, &["PSP104TVA"])
                .then_some(GeneratedTarget::with_level_parameter("PSP104TVA"))
        })
        .or_else(|| {
            match_normalized(model_type, &["PSPNQS104VA", "PSP104NQS"])
                .then_some(GeneratedTarget::with_level_parameter("PSPNQS104VA"))
        })
        .or_else(|| {
            match_normalized(model_type, &["PSP103", "PSP103VA"])
                .then_some(GeneratedTarget::with_level_parameter("PSP103VA"))
        })
        .or_else(|| {
            match_normalized(model_type, &["PSP103TVA"])
                .then_some(GeneratedTarget::with_level_parameter("PSP103TVA"))
        })
        .or_else(|| {
            match_normalized(model_type, &["PSPNQS103VA", "PSP103NQS"])
                .then_some(GeneratedTarget::with_level_parameter("PSPNQS103VA"))
        })
        .or_else(|| {
            match_normalized(model_type, &["PSP102", "PSP102VA"])
                .then_some(GeneratedTarget::with_level_parameter("PSP102VA"))
        })
        .or_else(|| {
            match_normalized(model_type, &["PSP102BVA"])
                .then_some(GeneratedTarget::with_level_parameter("PSP102BVA"))
        })
        .or_else(|| {
            match_normalized(model_type, &["PSP102EVA"])
                .then_some(GeneratedTarget::with_level_parameter("PSP102EVA"))
        })
        .or_else(|| {
            match_normalized(model_type, &["PSPNQS102VA", "PSP102NQS"])
                .then_some(GeneratedTarget::with_level_parameter("PSPNQS102VA"))
        })
        .or_else(|| {
            match_normalized(model_type, &["PSPNQS102BVA"])
                .then_some(GeneratedTarget::with_level_parameter("PSPNQS102BVA"))
        })
        .or_else(|| {
            match_normalized(model_type, &["PSPNQS102EVA"])
                .then_some(GeneratedTarget::with_level_parameter("PSPNQS102EVA"))
        })
        .or_else(|| {
            match_normalized(model_type, &["L_UTSOI", "LUTSOI", "L_UTSOI__832CE87D"])
                .then_some(GeneratedTarget::new("l_utsoi__832ce87d"))
        })
        .or_else(|| {
            match_normalized(model_type, &["L_UTSOI_NQS", "L_UTSOI__485E0AC9"])
                .then_some(GeneratedTarget::new("l_utsoi__485e0ac9"))
        })
        .or_else(|| {
            match_normalized(model_type, &["MVSG", "MVSG_CMC"])
                .then_some(GeneratedTarget::new("mvsg_cmc"))
        })
        .or_else(|| {
            match_normalized(model_type, &["MOSVAR"])
                .then_some(GeneratedTarget::with_level_parameter("mosvar"))
        })
        .or_else(|| {
            match_normalized(model_type, &["EKV", "EKV26", "EKV26VA", "EKV_VA"])
                .then_some(GeneratedTarget::new("ekv_va"))
        })
        // EKV3 302.00 by its own name, at the source's defaults. A LEVEL=301
        // card reaches the same module with Xyce's defaults
        // ([`XYCE_EKV3_DEFAULTS`]).
        .or_else(|| {
            match_normalized(model_type, &["EKV3", "EKV3_RF"])
                .then_some(GeneratedTarget::new("ekv3_rf"))
        })
        .or_else(|| {
            match_normalized(model_type, &["HISIMHV", "HISIMHV_VA"])
                .then_some(GeneratedTarget::new("hisimhv_va"))
        })
        .or_else(|| {
            match_normalized(model_type, &["HISIMSOI", "HISIMSOI_VA"])
                .then_some(GeneratedTarget::new("hisimsoi_va__5be18005"))
        })
        .or_else(|| {
            match_normalized(model_type, &["HISIMSOTB", "HISIMSOTB_VA"])
                .then_some(GeneratedTarget::new("hisimsotb_va"))
        })
        .or_else(|| {
            match_normalized(model_type, &["ASMHEMT"]).then_some(GeneratedTarget::new("asmhemt"))
        })
        .or_else(|| {
            match_normalized(model_type, &["ANGELOV"]).then_some(GeneratedTarget::new("angelov"))
        })
        .or_else(|| {
            match_normalized(model_type, &["ANGELOV_GAN", "ANGELOVGAN"])
                .then_some(GeneratedTarget::new("angelov_gan"))
        })
        .or_else(|| {
            match_normalized(model_type, &["EPFL_HEMT", "EPFL_HEMT_10A", "EPFLHEMT"])
                .then_some(GeneratedTarget::new("EPFL_HEMT_10a"))
        })
}

fn add_generated_instance(
    circuit: &mut CircuitData,
    netlist: &Netlist,
    element: &Element,
    target: GeneratedTarget,
    terminals: CardTerminals<'_>,
    model_def: Option<&ModelDef>,
    context: GeneratedRoutingContext<'_>,
) -> Result<(), SimulationError> {
    let GeneratedRoutingContext {
        instance_params,
        deferred_params,
        spice_dialect,
        temperature,
        voltage_limiting,
    } = context;
    let keywords = generated_card_keywords(
        target,
        element,
        model_def,
        instance_params,
        deferred_params,
        netlist,
        temperature,
    )?;
    let mut params = generated_params(
        target,
        model_def,
        instance_params,
        deferred_params,
        spice_dialect,
    )?;
    if target.tnom_defaults_to_the_decks {
        // First, so that a TNOM the card gives wins.
        params.insert(
            0,
            BuiltinParameterAssignment::model_card(
                "TNOM",
                ParametricValue::Resolved(netlist.options.tnom.unwrap_or(27.0)),
            ),
        );
    }
    if let ElementKind::Resistor {
        value, value_expr, ..
    } = &element.kind
    {
        append_generated_resistor_value(
            target,
            element,
            ResistorCardValue {
                value: *value,
                expression: value_expr.as_deref(),
            },
            &context,
            netlist,
            &mut params,
        )?;
    }
    let Some(mut device) = instantiate_builtin_scoped_in_environment(
        target.model_name,
        rspice_veriloga_runtime::GeneratedInstanceEnvironment {
            instance_name: &element.name,
            temperature: keywords.temperature,
            thermal_voltage_per_kelvin: crate::constants::PhysicalConstants::CODATA_2018
                .thermal_voltage_per_kelvin,
            connected_terminals: Some(terminals.authored),
            ..Default::default()
        },
        terminals.nodes,
        &params,
        &netlist.params,
        circuit,
        target.optional_internal_nodes,
    )?
    else {
        return Ok(());
    };
    device.set_voltage_limiting_enabled(voltage_limiting);
    device
        .set_terminal_current_aliases(generated_card_current_aliases(target, element))
        .map_err(SimulationError::Circuit)?;
    if let ElementKind::Mosfet { compact_syntax, .. } = &element.kind {
        let authored = if *compact_syntax {
            3
        } else {
            element.nodes.len()
        };
        let terminals = device.external_terminals();
        // Use declared electrical ports only. Omitted thermal or internal
        // ports cannot become a fabricated external body connection.
        let find = |names: &[&str]| {
            terminals.iter().take(authored).position(|terminal| {
                terminal.discipline.eq_ignore_ascii_case("electrical")
                    && names
                        .iter()
                        .any(|name| terminal.name.eq_ignore_ascii_case(name))
            })
        };
        let canonical_fet = find(&["d", "drain"]) == Some(0)
            && find(&["g", "gate", "fg"]) == Some(1)
            && find(&["s", "source"]) == Some(2);
        if canonical_fet {
            circuit.record_mos_terminal_layout(
                &element.name,
                crate::circuit::MosTerminalLayout {
                    body: find(&["b", "bulk", "body"]),
                    back_gate: find(&["e", "bg", "backgate", "back_gate"]),
                },
            );
        }
    }
    if matches!(element.kind, ElementKind::Bjt { .. }) {
        let find = |names: &[&str]| {
            device
                .external_terminals()
                .iter()
                .take(element.nodes.len())
                .position(|terminal| {
                    terminal.discipline.eq_ignore_ascii_case("electrical")
                        && names
                            .iter()
                            .any(|name| terminal.name.eq_ignore_ascii_case(name))
                })
        };
        if find(&["c", "collector"]) == Some(0)
            && find(&["b", "base"]) == Some(1)
            && find(&["e", "emitter"]) == Some(2)
        {
            circuit.record_bjt_terminal_layout(
                &element.name,
                crate::circuit::BjtTerminalLayout {
                    substrate: find(&["s", "sub", "substrate"]),
                },
            );
        }
    }
    if let Some(safety) = circuit
        .device_model_safety
        .get_mut(&element.name.to_ascii_uppercase())
    {
        safety.generated = true;
        // The generated VBIC modules take a VBIC card on the collector, base,
        // emitter and substrate terminals of the native VBIC, so the SOA
        // checks read its ratings the same way.
        if matches!(element.kind, ElementKind::Bjt { .. })
            && ["vbic13", "vbic13_3t_et", "vbic13_4t", "vbic_4T_et_cf"]
                .iter()
                .any(|module| target.model_name.eq_ignore_ascii_case(module))
        {
            safety.bjt_family = Some(crate::circuit::BjtModelSafetyFamily::Vbic);
        }
    }
    device.set_initially_off(keywords.initial_off);
    super::ground_reference::note_generated(circuit, &device);
    circuit.add_generated_veriloga_device(device);
    Ok(())
}

/// The instance parameter every CMC resistor declares for its resistance:
/// R2_CMC, R2_ET_CMC and R3_CMC each have `r`, "resistance (per segment, total
/// resistance is r/m)".
const GENERATED_RESISTANCE_PARAMETER: &str = "r";

/// The geometry a CMC resistor computes its resistance from instead of `r`
/// when both are given: "Either l and w are both specified, in which case they
/// over-ride specification of r" (`r2_cmc_body.include`).
const GENERATED_RESISTOR_OVERRIDING_GEOMETRY: [&str; 2] = ["w", "l"];

/// What an `R` card says its resistance is, before routing reads it.
#[derive(Clone, Copy)]
struct ResistorCardValue<'a> {
    /// The card's value. The parser folds the positional value, `R=` and
    /// `VALUE=` into this one field.
    value: f64,
    /// The card's value as an expression still to evaluate, when it is one.
    expression: Option<&'a str>,
}

/// Hand an `R` card's value to the generated resistor as its resistance `r`.
///
/// The card's value is the resistance. That is Xyce's rule (a resistor's
/// unlabeled value is its primary parameter `R`, `N_DEV_Resistor.h`) and what
/// the X card `X1 a b r2_cmc r=1k` says by name. ngspice settles nothing here:
/// it has no `R`-card route to a compiled model, and its `N` card refuses an
/// unlabeled value outright (`inp2n.c`).
///
/// A card without a value carries the parser's marker instead, and leaves the
/// module's own default in force. A value the card states twice, or beside a
/// geometry the module would let override it, is refused rather than ordered.
fn append_generated_resistor_value(
    target: GeneratedTarget,
    element: &Element,
    card: ResistorCardValue<'_>,
    context: &GeneratedRoutingContext<'_>,
    netlist: &Netlist,
    params: &mut Vec<BuiltinParameterAssignment>,
) -> Result<(), SimulationError> {
    let refuse = |detail: String| -> SimulationError {
        crate::ElaborationError::new(crate::ElaborationErrorKind::ParameterValue, detail)
            .instance(element.name.as_str())
            .module(target.model_name)
            .into()
    };
    let mut evaluation = super::InstanceParameterContext::new(netlist, context.temperature);
    let card_value = match card.expression {
        Some(expression) if expression_references_circuit_state(expression) => {
            return Err(refuse(format!(
                "the card's value {{{expression}}} depends on circuit state, but the module's \
                 resistance '{GENERATED_RESISTANCE_PARAMETER}' is a parameter fixed for the \
                 analysis; write a behavioural resistor without the model instead"
            )));
        }
        Some(expression) => Some(
            crate::netlist::expr::eval_expression(expression, evaluation.get()).map_err(
                |error| {
                    refuse(format!(
                        "cannot resolve the card's value {{{expression}}}: {error}"
                    ))
                },
            )?,
        ),
        None if card.value.is_nan()
            || context
                .instance_params
                .iter()
                .any(|(name, _)| is_internal_routing_param(name)) =>
        {
            None
        }
        None => Some(card.value),
    };

    // The resistance stated as an instance parameter too, which `.step` on a
    // model resistor writes beside the value. It agrees with the value or the
    // card is refused.
    let mut stated = card_value;
    let explicit = context
        .instance_params
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case(GENERATED_RESISTANCE_PARAMETER))
        .map(|(_, value)| Ok(*value))
        .chain(
            context
                .deferred_params
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case(GENERATED_RESISTANCE_PARAMETER))
                .map(|(_, expression)| {
                    crate::netlist::expr::eval_expression(expression, evaluation.get()).map_err(
                        |error| {
                            refuse(format!(
                                "cannot resolve instance parameter \
                                 {GENERATED_RESISTANCE_PARAMETER}={expression}: {error}"
                            ))
                        },
                    )
                }),
        )
        .collect::<Result<Vec<_>, _>>()?;
    for value in explicit {
        match stated {
            Some(previous) if previous != value => {
                return Err(refuse(format!(
                    "the card states its resistance twice, as {previous} and as instance \
                     parameter '{GENERATED_RESISTANCE_PARAMETER}'={value}; give one value"
                )));
            }
            _ => stated = Some(value),
        }
    }

    if stated.is_some()
        && GENERATED_RESISTOR_OVERRIDING_GEOMETRY
            .iter()
            .all(|geometry| {
                params
                    .iter()
                    .any(|assignment| assignment.name.eq_ignore_ascii_case(geometry))
            })
    {
        return Err(refuse(format!(
            "the card gives a resistance and both '{}' and '{}'; module '{}' computes its \
             resistance from '{}' and '{}' when both are given and would ignore the value, so \
             give either the value or the geometry",
            GENERATED_RESISTOR_OVERRIDING_GEOMETRY[0],
            GENERATED_RESISTOR_OVERRIDING_GEOMETRY[1],
            target.model_name,
            GENERATED_RESISTOR_OVERRIDING_GEOMETRY[0],
            GENERATED_RESISTOR_OVERRIDING_GEOMETRY[1],
        )));
    }

    if let Some(resistance) = card_value {
        params.push(BuiltinParameterAssignment::instance(
            GENERATED_RESISTANCE_PARAMETER,
            ParametricValue::Resolved(resistance),
        ));
    }
    Ok(())
}

/// SPICE instance keywords a card carries that are solver directives rather
/// than Verilog-A parameters.
///
/// A netlist that reaches a generated implementation must mean what it means on
/// the native one. These are the keys where the two vocabularies do not
/// overlap: no Verilog-A module declares them, so forwarding them as parameters
/// could only ever fail, and dropping them would change the answer in silence.
#[derive(Clone, Copy, Debug)]
struct GeneratedCardKeywords {
    initial_off: bool,
    /// This device's operating temperature in kelvin, already folded from the
    /// circuit temperature and whatever the card said about it.
    temperature: f64,
}

/// What the generated route does with one instance-tail key.
enum GeneratedInstanceKeyRole {
    /// A parameter the selected module declares; forward it unchanged.
    Parameter,
    /// The `OFF` keyword, honoured by the generated-device adapter.
    InitiallyOff,
    /// `TEMP=`, this instance's absolute operating temperature in Celsius.
    AbsoluteTemperature,
    /// `DTEMP=`/`TRISE=`, an offset from the circuit temperature in kelvin.
    TemperatureOffset,
    /// Card semantics this generated module cannot express. The payload is the
    /// user-facing reason, which must name what the deck actually wrote.
    Unsupported(String),
}

/// The `IC=` vector components every junction-device card expands into.
///
/// The user writes `IC=0.7,3`; the parser splits it into these per-component
/// keys. They are read only by the `UIC` transient startup, which seeds native
/// device branch voltages directly, and a generated module has no such entry
/// point — so an error here has to name `IC=` and not the component key the
/// deck never contained.
const GENERATED_INSTANCE_IC_KEYS: &[&str] = &[
    "IC", "IC_VDS", "IC_VGS", "IC_VBS", "IC_VES", "IC_VPS", "IC_VBE", "IC_VCE",
];

/// Instance temperature keys the native junction-device cards accept, and the
/// generated route honours by heating this one device.
///
/// A generated module that declares the name itself keeps it: the lookup below
/// asks the module first, so a card key is an engine keyword only where the
/// module has no parameter to bind it to.
///
/// These are the two spellings the card grammars admit for a MOSFET, diode or
/// BJT instance (`netlist::parser::elements::is_mosfet_assignment_name` and
/// its neighbours); the Verilog-A X-card route, whose tail is free-form, also
/// takes `TRISE`.
const GENERATED_INSTANCE_ABSOLUTE_TEMPERATURE_KEYS: &[&str] = &["TEMP"];
const GENERATED_INSTANCE_TEMPERATURE_OFFSET_KEYS: &[&str] = &["DTEMP"];

fn generated_instance_key_role(target: GeneratedTarget, name: &str) -> GeneratedInstanceKeyRole {
    // `OFF` is a bare keyword in the card grammar and a solver directive in
    // every SPICE that has one. It is never a module parameter, so it is
    // claimed before the declaration lookup rather than after it.
    if matches_model_type(name, &["OFF"]) {
        return GeneratedInstanceKeyRole::InitiallyOff;
    }
    let declared = builtins::parameter_scope(target.model_name, name);
    if matches!(
        declared,
        Some(GeneratedVerilogAParameterScope::Instance | GeneratedVerilogAParameterScope::Dual)
    ) {
        return GeneratedInstanceKeyRole::Parameter;
    }
    if matches_model_type(name, GENERATED_INSTANCE_IC_KEYS) {
        return GeneratedInstanceKeyRole::Unsupported(format!(
            "instance IC= seeds a native device's branch voltages for a UIC transient start, and generated Verilog-A model '{}' has no such entry point; remove IC= from the card or use .IC on the nodes",
            target.model_name
        ));
    }
    // A temperature keyword heats only this instance, including its
    // parameter setup. A module declaring the name has claimed it above.
    if matches_model_type(name, GENERATED_INSTANCE_ABSOLUTE_TEMPERATURE_KEYS) {
        return GeneratedInstanceKeyRole::AbsoluteTemperature;
    }
    if matches_model_type(name, GENERATED_INSTANCE_TEMPERATURE_OFFSET_KEYS) {
        return GeneratedInstanceKeyRole::TemperatureOffset;
    }
    // Everything else is a parameter name. An undeclared one still fails, but
    // it fails at the instantiation site with the module and the exact key the
    // deck wrote, which is the message that key deserves.
    GeneratedInstanceKeyRole::Parameter
}

/// Read the card-level instance keywords off one element's tail.
///
/// This runs before parameter lowering so an unsupported keyword is reported
/// against the card the user wrote, with the element named, rather than
/// surfacing later as an unknown module parameter.
fn generated_card_keywords(
    target: GeneratedTarget,
    element: &Element,
    model_def: Option<&ModelDef>,
    instance_params: &[(String, f64)],
    deferred_params: &[(String, String)],
    netlist: &Netlist,
    circuit_temperature_kelvin: f64,
) -> Result<GeneratedCardKeywords, SimulationError> {
    let mut keywords = GeneratedCardKeywords {
        initial_off: false,
        temperature: circuit_temperature_kelvin,
    };
    let mut absolute_temperature: Option<f64> = None;
    let mut temperature_offset: Option<f64> = None;
    let unsupported = |reason: String| {
        SimulationError::Circuit(format!(
            "{} '{}': {}",
            element_kind_name(element),
            element.name,
            reason
        ))
    };
    let mut context = super::InstanceParameterContext::new(netlist, circuit_temperature_kelvin);
    for (name, value) in instance_params {
        if is_internal_routing_param(name) {
            continue;
        }
        match generated_instance_key_role(target, name) {
            GeneratedInstanceKeyRole::Parameter => {}
            GeneratedInstanceKeyRole::InitiallyOff => keywords.initial_off |= *value != 0.0,
            GeneratedInstanceKeyRole::AbsoluteTemperature => absolute_temperature = Some(*value),
            GeneratedInstanceKeyRole::TemperatureOffset => temperature_offset = Some(*value),
            GeneratedInstanceKeyRole::Unsupported(reason) => {
                return Err(unsupported(reason));
            }
        }
    }
    for (name, expr) in deferred_params {
        let role = generated_instance_key_role(target, name);
        if matches!(role, GeneratedInstanceKeyRole::Parameter) {
            continue;
        }
        let resolve = |context: &crate::netlist::ParamContext| {
            crate::netlist::expr::eval_expression(expr, context).map_err(|error| {
                unsupported(format!(
                    "cannot resolve instance keyword {}={}: {}",
                    name.to_ascii_uppercase(),
                    expr,
                    error
                ))
            })
        };
        match role {
            GeneratedInstanceKeyRole::Parameter => {}
            GeneratedInstanceKeyRole::InitiallyOff => {
                keywords.initial_off |= resolve(context.get())? != 0.0;
            }
            GeneratedInstanceKeyRole::AbsoluteTemperature => {
                absolute_temperature = Some(resolve(context.get())?);
            }
            GeneratedInstanceKeyRole::TemperatureOffset => {
                temperature_offset = Some(resolve(context.get())?);
            }
            GeneratedInstanceKeyRole::Unsupported(reason) => {
                return Err(unsupported(reason));
            }
        }
    }
    // An absolute instance temperature wins over an offset, as it does for a
    // passive (`model_resolution::resolve_passive_eval_context`). An EKV 2.6
    // card's own TEMP is absolute too, and the instance's wins over it.
    let absolute_temperature = match absolute_temperature {
        Some(celsius) => Some(celsius),
        None => ekv26_card_temperature(target, model_def, &mut context)?,
    };
    keywords.temperature = match (absolute_temperature, temperature_offset) {
        (Some(celsius), _) => crate::constants::celsius_to_kelvin(celsius),
        (None, Some(offset)) => circuit_temperature_kelvin + offset,
        (None, None) => circuit_temperature_kelvin,
    };
    if !keywords.temperature.is_finite() || keywords.temperature <= 0.0 {
        return Err(unsupported(format!(
            "the card's temperature resolves to {} K, which is not a temperature a device can \
             run at",
            keywords.temperature
        )));
    }
    Ok(keywords)
}

/// Whether `target` reads a `.model` card's TEMP as its device temperature.
///
/// EKV 2.6 means TEMP in Celsius ("Device temp [C]", `T = TEMP + P_CELSIUS0`)
/// and so does Xyce, whose LEVEL=260 card with TEMP=50 gives the answer
/// `.options device temp=50` gives and with TEMP=323.15 runs the device at
/// 323.15 C. The module bounds the parameter `from [P_CELSIUS0:inf]`, though, a
/// kelvin floor that refuses every temperature below 273.15 C. So the route
/// takes TEMP off the card and runs the device at it instead, which the module
/// reads through `$temperature`, the one place it reads the temperature when
/// TEMP is not given.
fn reads_card_temp_as_device_temperature(target: GeneratedTarget) -> bool {
    target.model_name.eq_ignore_ascii_case("ekv_va")
}

/// The device temperature a `.model` card's TEMP states, in Celsius, for a
/// target that [reads it](reads_card_temp_as_device_temperature).
fn ekv26_card_temperature(
    target: GeneratedTarget,
    model_def: Option<&ModelDef>,
    context: &mut super::InstanceParameterContext<'_>,
) -> Result<Option<f64>, SimulationError> {
    let Some(model) = model_def.filter(|_| reads_card_temp_as_device_temperature(target)) else {
        return Ok(None);
    };
    // The card's expressions follow its numbers into the module, so an
    // expression TEMP is the one the module would have read.
    if let Some((_, expr)) = model
        .expr_params
        .iter()
        .rev()
        .find(|(name, _)| name.eq_ignore_ascii_case("TEMP"))
    {
        return crate::netlist::expr::eval_expression(expr, context.get())
            .map(Some)
            .map_err(|error| {
                SimulationError::Circuit(format!(
                    "model '{}': cannot resolve TEMP={}: {}",
                    model.name, expr, error
                ))
            });
    }
    Ok(model
        .params
        .iter()
        .rev()
        .find(|(name, _)| name.eq_ignore_ascii_case("TEMP"))
        .map(|(_, value)| *value))
}

/// Whether the route reads this `.model` card key in the module's place: TEMP
/// where it is the device temperature, and TRISE beside it, which the module
/// ignores once TEMP is given (`T = TEMP + P_CELSIUS0`, not `$temperature +
/// Trise`).
fn card_temperature_consumes(target: GeneratedTarget, model: &ModelDef, name: &str) -> bool {
    if !reads_card_temp_as_device_temperature(target) {
        return false;
    }
    let states_temp = || {
        model
            .params
            .iter()
            .map(|(name, _)| name)
            .chain(model.expr_params.iter().map(|(name, _)| name))
            .any(|name| name.eq_ignore_ascii_case("TEMP"))
    };
    name.eq_ignore_ascii_case("TEMP") || (name.eq_ignore_ascii_case("TRISE") && states_temp())
}

const DIODE_CURRENT_ALIASES: &[GeneratedTerminalCurrentAlias] = &[GeneratedTerminalCurrentAlias {
    parameter: "id",
    terminal: "a",
}];
const EXTERNAL_E_BULK_CURRENT_ALIASES: &[GeneratedTerminalCurrentAlias] =
    &[GeneratedTerminalCurrentAlias {
        parameter: "ib",
        terminal: "e",
    }];
const BSIMIMG_CURRENT_ALIASES: &[GeneratedTerminalCurrentAlias] = &[
    GeneratedTerminalCurrentAlias {
        parameter: "ig",
        terminal: "fg",
    },
    GeneratedTerminalCurrentAlias {
        parameter: "ib",
        terminal: "bg",
    },
];

fn generated_card_current_aliases(
    target: GeneratedTarget,
    element: &Element,
) -> &'static [GeneratedTerminalCurrentAlias] {
    match element.kind {
        ElementKind::Diode { .. } => DIODE_CURRENT_ALIASES,
        ElementKind::Mosfet { .. } if match_normalized(target.model_name, &["BSIMIMG"]) => {
            BSIMIMG_CURRENT_ALIASES
        }
        ElementKind::Mosfet { .. }
            if match_normalized(
                target.model_name,
                &[
                    "BSIMCMG_VA",
                    "BSIMCMG107",
                    "BSIMCMG108",
                    "BSIMCMG110",
                    "BSIMCMG111",
                    "BSIMSOI_VA",
                    "HISIMSOI_VA__5BE18005",
                    "HISIMSOI_VA__242BC21D",
                    "HISIMSOI_VA__38074D06",
                    "HISIMSOTB_VA",
                ],
            ) =>
        {
            EXTERNAL_E_BULK_CURRENT_ALIASES
        }
        _ => &[],
    }
}

fn generated_params(
    target: GeneratedTarget,
    model_def: Option<&ModelDef>,
    instance_params: &[(String, f64)],
    deferred_params: &[(String, String)],
    spice_dialect: crate::config::SpiceDialect,
) -> Result<Vec<BuiltinParameterAssignment>, SimulationError> {
    let model_count = model_def
        .map(|model| model.params.len() + model.expr_params.len() + model.string_params.len())
        .unwrap_or(0);
    let mut params = Vec::with_capacity(
        target.card_defaults.len() + model_count + instance_params.len() + deferred_params.len(),
    );
    // First, so that anything the card or the instance gives wins.
    params.extend(target.card_defaults.iter().map(|&(name, value)| {
        BuiltinParameterAssignment::model_card(name, ParametricValue::Resolved(value))
    }));
    if let Some(model) = model_def {
        refuse_qspice_capacitance_selector(target, model, spice_dialect)?;
        let passes = |name: &str| {
            should_pass_model_param(target, name) && !card_temperature_consumes(target, model, name)
        };
        for (name, value) in &model.params {
            if passes(name)
                && let Some(assignment) = generated_model_card_assignment(
                    target,
                    name,
                    ParametricValue::Resolved(*value),
                    spice_dialect,
                )?
            {
                params.push(assignment);
            }
        }
        for (name, expr) in &model.expr_params {
            if passes(name)
                && let Some(assignment) = generated_model_card_assignment(
                    target,
                    name,
                    ParametricValue::Expression(expr.clone()),
                    spice_dialect,
                )?
            {
                params.push(assignment);
            }
        }
        for (name, value) in &model.string_params {
            if passes(name) {
                let Some(scope) = generated_model_parameter_scope(target, name, spice_dialect)?
                else {
                    continue;
                };
                if name.eq_ignore_ascii_case("VERSION") {
                    let version = parse_dotted_version_metadata(value).ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "Generated Verilog-A model '{}' cannot route invalid VERSION=\"{}\" from .model '{}'; VERSION metadata must be a finite dotted numeric version such as 4.6.1",
                            target.model_name, value, model.name
                        ))
                    })?;
                    params.push(generated_model_card_assignment_for_scope(
                        target,
                        name,
                        ParametricValue::Resolved(version),
                        spice_dialect,
                        scope,
                    )?);
                    continue;
                }
                return Err(SimulationError::Circuit(format!(
                    "Generated Verilog-A model '{}' cannot route non-numeric model parameter {}=\"{}\" from .model '{}'",
                    target.model_name, name, value, model.name
                )));
            }
        }
    }
    append_generated_mos_polarity_param(target, model_def, &mut params);
    append_generated_bjt_polarity_param(target, model_def, &mut params);
    let instance_start = params.len();
    append_generated_instance_params(target, &mut params, instance_params, deferred_params)?;
    preserve_card_overrides(target, &mut params, instance_start);
    refuse_ekv3_gate_type_zero(target, model_def, &params)?;
    Ok(params)
}

/// Xyce permits instance defaults on a model card. Conversely, an instance
/// line can override a model-only slot. Both cards then target the same
/// storage, so use the instance's spelling for the shadowed default. Keep
/// both values for validation. If the card itself mixed names, leave them
/// intact for the generated constructor to reject.
fn preserve_card_overrides(
    target: GeneratedTarget,
    params: &mut [BuiltinParameterAssignment],
    instance_start: usize,
) {
    let (defaults, instance) = params.split_at_mut(instance_start);
    if defaults.is_empty() || instance.is_empty() {
        return;
    }
    let Some(model) = builtins::descriptor(target.model_name) else {
        return;
    };
    for parameter in model.parameters {
        if parameter.aliases.is_empty() || parameter.scope == GeneratedVerilogAParameterScope::Dual
        {
            continue;
        }
        let names_slot = |name: &str| {
            name.eq_ignore_ascii_case(parameter.name)
                || parameter
                    .aliases
                    .iter()
                    .any(|alias| name.eq_ignore_ascii_case(alias))
        };
        let Some(local) = instance
            .iter()
            .find(|assignment| names_slot(&assignment.name))
        else {
            continue;
        };
        let shadowed = |assignment: &BuiltinParameterAssignment| {
            assignment.origin == local.origin && names_slot(&assignment.name)
        };
        let mut previous = defaults.iter().filter(|assignment| shadowed(assignment));
        let Some(first) = previous.next() else {
            continue;
        };
        if first.name.eq_ignore_ascii_case(&local.name)
            || previous.any(|assignment| !assignment.name.eq_ignore_ascii_case(&first.name))
        {
            continue;
        }
        for assignment in defaults
            .iter_mut()
            .filter(|assignment| shadowed(assignment))
        {
            assignment.name.clone_from(&local.name);
        }
    }
}

/// QSPICE's EKV 2.6 reads CAPOP, which chooses among its capacitance models;
/// a LEVEL=55 card written for it may carry one. The Verilog-A has the EKV
/// charge model alone and no CAPOP, so the card is refused, naming what CAPOP
/// is, rather than run on a capacitance model it did not ask for. The Xyce
/// dialect ignores a parameter the module does not declare, as Xyce does.
fn refuse_qspice_capacitance_selector(
    target: GeneratedTarget,
    model: &ModelDef,
    spice_dialect: crate::config::SpiceDialect,
) -> Result<(), SimulationError> {
    let sets_capop = || {
        model
            .params
            .iter()
            .map(|(name, _)| name)
            .chain(model.expr_params.iter().map(|(name, _)| name))
            .chain(model.string_params.iter().map(|(name, _)| name))
            .any(|name| name.eq_ignore_ascii_case("CAPOP"))
    };
    if !target.model_name.eq_ignore_ascii_case("ekv_va")
        || spice_dialect == crate::config::SpiceDialect::Xyce
        || !sets_capop()
    {
        return Ok(());
    }
    Err(SimulationError::Circuit(format!(
        "EKV 2.6 model '{}' sets CAPOP, which chooses among QSPICE's capacitance models. \
         RSpice's EKV 2.6 has only the EKV charge model, so it cannot run a card that sets \
         CAPOP; remove CAPOP from the card to run it on that model.",
        model.name
    )))
}

/// EKV3 302.00 declares TG, the gate type, as -1 or 1 and excludes 0. Xyce
/// accepts TG=0 and runs it as a gate without polysilicon depletion, so a
/// LEVEL=301 card may carry it; the module refuses it, and this names the
/// values it takes.
fn refuse_ekv3_gate_type_zero(
    target: GeneratedTarget,
    model_def: Option<&ModelDef>,
    params: &[BuiltinParameterAssignment],
) -> Result<(), SimulationError> {
    if !target.model_name.eq_ignore_ascii_case("ekv3_rf") {
        return Ok(());
    }
    let gate_type = params
        .iter()
        .rev()
        .find(|assignment| assignment.name.eq_ignore_ascii_case("TG"));
    match gate_type.map(|assignment| &assignment.value) {
        Some(ParametricValue::Resolved(value)) if *value == 0.0 => {
            Err(SimulationError::Circuit(format!(
                "EKV3 model '{}' sets TG=0. EKV3 302.00 takes TG=-1 (enhancement-type gate) \
                 or TG=1 (depletion-type gate); Xyce runs TG=0 as a gate without polysilicon \
                 depletion, which this model does not define.",
                model_def.map_or("", |model| model.name.as_str())
            )))
        }
        _ => Ok(()),
    }
}

fn generated_model_card_assignment(
    target: GeneratedTarget,
    name: &str,
    value: ParametricValue,
    spice_dialect: crate::config::SpiceDialect,
) -> Result<Option<BuiltinParameterAssignment>, SimulationError> {
    if generated_model_card_param_is_exact_zero_inert(target, name, &value) {
        return Ok(None);
    }
    // The card's M is the multiplicity of every instance that gives none of
    // its own. It goes first as an instance value, so that an instance M,
    // which follows, overrides it.
    if is_card_multiplicity(name) && module_m_counts_devices(target) {
        return Ok(Some(BuiltinParameterAssignment::instance(
            GENERATED_ENGINE_MULTIPLICITY,
            value,
        )));
    }
    let Some(scope) = generated_model_parameter_scope(target, name, spice_dialect)? else {
        return Ok(None);
    };
    Ok(Some(generated_model_card_assignment_for_scope(
        target,
        name,
        value,
        spice_dialect,
        scope,
    )?))
}

/// The name the generated registry reads as the instance multiplicity
/// whether or not the module declares an `m` of its own: `$mfactor`, as
/// Verilog-AMS names it.
///
/// A card's M means that many identical devices in parallel, in every
/// dialect, so an instance line's M reaches every module by this name, and
/// the engine scales each of its currents, charges and noise sources by it.
/// Three modules declare an `m` of their own, which then keeps its default
/// unless the model card sets it:
/// - Angelov GaN's `m` is a coefficient of its gate-source depletion
///   capacitance (0.5, read under CAPMOD 3 and 4), not a device count at all.
/// - EKV 2.6's `M` ("Parallel multiple device number") multiplies only its
///   junction diodes, their charges and its narrow-channel term: the channel
///   current, the intrinsic charges and the noise stay those of one device.
///   LTspice and QSPICE run an EKV card at M=2 and M=4 at exactly twice and
///   four times its M=1 drain current. Xyce, which hands M to the module,
///   differs on purpose.
/// - EKV3's `M` ("Multiplicity Factor") multiplies the device's own currents,
///   charges and noise; the engine multiplicity does the same once.
const GENERATED_ENGINE_MULTIPLICITY: &str = "$mfactor";

/// Whether a card key is its multiplicity, M.
fn is_card_multiplicity(name: &str) -> bool {
    name.eq_ignore_ascii_case("M")
}

/// Whether `target`'s own M counts devices in parallel, so that a model
/// card's M is the default multiplicity of its instances rather than a model
/// parameter. Xyce takes an EKV 2.6 card's M (`xyceAlsoModel`) as the value
/// of every instance that gives none; RSpice does so in every dialect, as the
/// engine multiplicity, and for EKV3, whose M means the same, too. Angelov
/// GaN's `m` is a model parameter of another meaning, which its card sets as
/// usual.
fn module_m_counts_devices(target: GeneratedTarget) -> bool {
    match_normalized(target.model_name, &["EKV_VA", "EKV3_RF"])
}

fn generated_model_card_param_is_exact_zero_inert(
    target: GeneratedTarget,
    name: &str,
    value: &ParametricValue,
) -> bool {
    target.model_name.eq_ignore_ascii_case("ekv_va")
        && matches!(value, ParametricValue::Resolved(value) if *value == 0.0)
        && matches_model_type(name, &["FNOIMOD", "NOIA", "CGSO", "CGDO", "CGBO"])
}

fn generated_model_parameter_scope(
    target: GeneratedTarget,
    name: &str,
    spice_dialect: crate::config::SpiceDialect,
) -> Result<Option<GeneratedVerilogAParameterScope>, SimulationError> {
    let Some(scope) = builtins::parameter_scope(target.model_name, name) else {
        if spice_dialect == crate::config::SpiceDialect::Xyce {
            // Xyce warns and ignores model-card names that the selected ADMS
            // device does not declare. Preserve that compatibility behavior
            // without inventing aliases or weakening canonical assignments.
            log::warn!(
                "Generated Verilog-A model '{}' has no declared model parameter '{}'; parameter ignored in Xyce compatibility mode",
                target.model_name,
                name
            );
            return Ok(None);
        }
        return Err(SimulationError::Circuit(format!(
            "Generated Verilog-A model '{}' has no unambiguous declaration-scope metadata for model-card parameter '{}'",
            target.model_name, name
        )));
    };
    Ok(Some(scope))
}

fn generated_model_card_assignment_for_scope(
    target: GeneratedTarget,
    name: &str,
    value: ParametricValue,
    spice_dialect: crate::config::SpiceDialect,
    scope: GeneratedVerilogAParameterScope,
) -> Result<BuiltinParameterAssignment, SimulationError> {
    let origin = match scope {
        GeneratedVerilogAParameterScope::Model | GeneratedVerilogAParameterScope::Dual => {
            GeneratedParameterOrigin::ModelCard
        }
        GeneratedVerilogAParameterScope::Instance
            if spice_dialect == crate::config::SpiceDialect::Xyce =>
        {
            // Xyce accepts canonical instance parameters on a .MODEL card as
            // per-instance defaults. These assignments precede explicit
            // instance-card assignments below, so the explicit value retains
            // normal SPICE override precedence.
            GeneratedParameterOrigin::Instance
        }
        GeneratedVerilogAParameterScope::Instance => {
            return Err(SimulationError::Circuit(format!(
                "Generated Verilog-A model '{}' parameter '{}' is declared instance-only; model-card defaults for instance parameters require the Xyce compatibility dialect",
                target.model_name, name
            )));
        }
    };
    Ok(BuiltinParameterAssignment::new(name, value, origin))
}

fn should_pass_model_param(target: GeneratedTarget, name: &str) -> bool {
    let consumed_by_routing = (target.consumes_geometry_bin_metadata
        && is_model_binning_metadata(name))
        || (target.consumes_version_metadata && name.eq_ignore_ascii_case("VERSION"))
        || (!target.pass_level_parameter && name.eq_ignore_ascii_case("LEVEL"))
        || is_undeclared_safety_rating(target, name);
    !consumed_by_routing
}

/// A safe-operating-area rating such as VBE_MAX or BVCE is read off the card
/// by the SOA checks, not by the device. A module that does not declare the
/// name never receives it, so a rating on the card cannot stop the build.
fn is_undeclared_safety_rating(target: GeneratedTarget, name: &str) -> bool {
    model_safety::is_rating(&name.to_ascii_uppercase())
        && builtins::parameter_scope(target.model_name, name).is_none()
}

fn is_model_binning_metadata(name: &str) -> bool {
    ModelBinCardGeometry::BOUNDS
        .iter()
        .any(|metadata| name.eq_ignore_ascii_case(metadata))
}

fn append_generated_mos_polarity_param(
    target: GeneratedTarget,
    model_def: Option<&ModelDef>,
    params: &mut Vec<BuiltinParameterAssignment>,
) {
    let Some(polarity) = generated_mos_polarity(target.model_name) else {
        return;
    };
    if params.iter().any(|assignment| {
        polarity
            .stated_by
            .iter()
            .any(|name| assignment.name.eq_ignore_ascii_case(name))
    }) {
        return;
    }
    let Some(model) = model_def else {
        return;
    };
    let Some(mos_type) = resolve_mos_type_from_model(&model.model_type) else {
        return;
    };
    let value = match mos_type {
        crate::netlist::MosType::Nmos => polarity.nmos,
        crate::netlist::MosType::Pmos => polarity.pmos,
    };
    params.push(BuiltinParameterAssignment::model_card(
        polarity.parameter,
        ParametricValue::Resolved(value),
    ));
}

/// The parameter a generated MOS module reads its channel from, its NMOS and
/// PMOS values, and every parameter by which a card states the channel itself.
struct GeneratedMosPolarity {
    parameter: &'static str,
    nmos: f64,
    pmos: f64,
    stated_by: &'static [&'static str],
}

fn generated_mos_polarity(model_name: &str) -> Option<GeneratedMosPolarity> {
    // BSIM-CMG 107 reads DEVTYPE, 1 NMOS and 0 PMOS. 108 and 110 read TYPE
    // with the same values, defaulting to DEVTYPE, so a card stating either
    // has stated its channel.
    if match_normalized(model_name, &["BSIMCMG107"]) {
        return Some(GeneratedMosPolarity {
            parameter: "DEVTYPE",
            nmos: 1.0,
            pmos: 0.0,
            stated_by: &["DEVTYPE"],
        });
    }
    if match_normalized(model_name, &["BSIMCMG108", "BSIMCMG110"]) {
        return Some(GeneratedMosPolarity {
            parameter: "TYPE",
            nmos: 1.0,
            pmos: 0.0,
            stated_by: &["TYPE", "DEVTYPE"],
        });
    }
    // EKV3 reads SIGN, 1 NMOS and -1 PMOS.
    if match_normalized(model_name, &["EKV3_RF"]) {
        return Some(GeneratedMosPolarity {
            parameter: "SIGN",
            nmos: 1.0,
            pmos: -1.0,
            stated_by: &["SIGN"],
        });
    }
    needs_inferred_generated_mos_type(model_name).then_some(GeneratedMosPolarity {
        parameter: "TYPE",
        nmos: 1.0,
        pmos: -1.0,
        stated_by: &["TYPE"],
    })
}

/// The generated MOS modules an `NMOS`/`PMOS` card reaches by LEVEL whose
/// `TYPE` is the channel polarity, +1 NMOS and -1 PMOS. The card's own type
/// is then the polarity unless it sets TYPE itself; without this a PMOS card
/// runs as the module's NMOS default. MOSVAR is not here: its TYPE is the
/// substrate doping, -1 n-type by default, not the card's channel.
fn needs_inferred_generated_mos_type(model_name: &str) -> bool {
    match_normalized(
        model_name,
        &[
            "EKV_VA",
            "BSIMSOI_VA",
            "BSIMCMG_VA",
            "BSIMCMG111",
            "PSP102VA",
            "PSP103VA",
            "PSP103TVA",
            "PSP104VA",
            "BSIMSOI__18C250BC",
            "L_UTSOI__832CE87D",
            "MVSG_CMC",
        ],
    )
}

fn append_generated_bjt_polarity_param(
    target: GeneratedTarget,
    model_def: Option<&ModelDef>,
    params: &mut Vec<BuiltinParameterAssignment>,
) {
    if !needs_inferred_generated_bjt_type(target.model_name) {
        return;
    }
    let keyword = model_def
        .and_then(|model| resolve_bjt_type_from_model(&model.model_type))
        .map(|bjt_type| match bjt_type {
            crate::netlist::BjtType::Npn => 1.0,
            crate::netlist::BjtType::Pnp => -1.0,
        });
    let given = |names: &[&str]| {
        params
            .iter()
            .any(|assignment| matches_model_type(&assignment.name, names))
    };
    let polarity = if is_vbic13_module(target.model_name) {
        // VBIC 1.3 takes its polarity from NPN if the card gives it, then PNP,
        // then TYPE, whatever value the flag carries (vbic_1p3.va:562-570).
        // The junction limiting it runs reads TYPE alone (vbic_1p3.va:808),
        // so TYPE always carries the polarity the flags chose. Xyce 7.10 lets
        // the card's NPN or PNP keyword stand in for TYPE and win over it.
        if given(&["NPN"]) {
            Some(1.0)
        } else if given(&["PNP"]) {
            Some(-1.0)
        } else {
            keyword
        }
    } else if given(&["TYPE", "NPN", "PNP"]) {
        None
    } else {
        keyword
    };
    if let Some(polarity) = polarity {
        params.push(BuiltinParameterAssignment::model_card(
            "type",
            ParametricValue::Resolved(polarity),
        ));
    }
}

/// The modules built from `vbic_1p3.va`, which pick their polarity from the
/// NPN and PNP flags before TYPE.
fn is_vbic13_module(model_name: &str) -> bool {
    match_normalized(model_name, &["VBIC13", "VBIC13_3T_ET", "VBIC13_4T"])
}

fn needs_inferred_generated_bjt_type(model_name: &str) -> bool {
    match_normalized(
        model_name,
        &[
            "VBIC13",
            "VBIC13_3T_ET",
            "VBIC13_4T",
            "VBIC_4T_ET_CF",
            "BJT504VA",
            "BJT504TVA",
        ],
    )
}

fn append_generated_instance_params(
    target: GeneratedTarget,
    params: &mut Vec<BuiltinParameterAssignment>,
    instance_params: &[(String, f64)],
    deferred_params: &[(String, String)],
) -> Result<(), SimulationError> {
    if !is_generated_bjt_target(target.model_name) {
        for (name, value) in instance_params {
            if is_internal_routing_param(name) || is_generated_card_keyword(target, name) {
                continue;
            }
            params.push(generated_instance_line_assignment(
                target,
                name,
                ParametricValue::Resolved(*value),
            ));
        }
        for (name, expr) in deferred_params {
            if is_generated_card_keyword(target, name) {
                continue;
            }
            params.push(generated_instance_line_assignment(
                target,
                name,
                ParametricValue::Expression(expr.clone()),
            ));
        }
        return Ok(());
    }

    let mut multiplier = 1.0;
    let mut multiplier_given = false;
    let mut multiplier_exprs = Vec::new();
    for (name, value) in instance_params {
        if is_internal_routing_param(name) || is_generated_card_keyword(target, name) {
            continue;
        } else if is_bjt_multiplier_param(name) {
            if !value.is_finite() || *value <= 0.0 {
                return Err(SimulationError::Circuit(format!(
                    "Generated Verilog-A BJT model '{}' instance parameter {}={} must be finite and > 0",
                    target.model_name, name, value
                )));
            }
            multiplier *= *value;
            multiplier_given = true;
        } else {
            params.push(BuiltinParameterAssignment::instance(
                name,
                ParametricValue::Resolved(*value),
            ));
        }
    }
    for (name, expr) in deferred_params {
        if is_generated_card_keyword(target, name) {
            continue;
        } else if is_bjt_multiplier_param(name) {
            multiplier_exprs.push(expr.clone());
            multiplier_given = true;
        } else {
            params.push(BuiltinParameterAssignment::instance(
                name,
                ParametricValue::Expression(expr.clone()),
            ));
        }
    }

    if multiplier_given {
        if multiplier_exprs.is_empty() {
            params.push(BuiltinParameterAssignment::instance(
                "m",
                ParametricValue::Resolved(multiplier),
            ));
        } else {
            let expr = if multiplier == 1.0 {
                multiplier_exprs
                    .into_iter()
                    .map(|expr| format!("({expr})"))
                    .collect::<Vec<_>>()
                    .join("*")
            } else {
                format!(
                    "{multiplier}*{}",
                    multiplier_exprs
                        .into_iter()
                        .map(|expr| format!("({expr})"))
                        .collect::<Vec<_>>()
                        .join("*")
                )
            };
            params.push(BuiltinParameterAssignment::instance(
                "m",
                ParametricValue::Expression(expr),
            ));
        }
    }
    Ok(())
}

/// Whether the adapter, and not the generated module, owns this key.
///
/// [`generated_card_keywords`] has already read it off the card and rejected
/// the ones the module cannot honour, so anything still classified as card
/// semantics here must not also reach `apply_parameters`.
fn is_generated_card_keyword(target: GeneratedTarget, name: &str) -> bool {
    matches!(
        generated_instance_key_role(target, name),
        GeneratedInstanceKeyRole::InitiallyOff
            | GeneratedInstanceKeyRole::AbsoluteTemperature
            | GeneratedInstanceKeyRole::TemperatureOffset
    )
}

fn is_internal_routing_param(name: &str) -> bool {
    // Parser-owned metadata controls compatibility resolution and is not a
    // Verilog-A instance parameter. Generated devices must see only canonical
    // model/instance parameters from the user's netlist.
    name.eq_ignore_ascii_case(crate::netlist::XYCE_DEFAULT_RESISTOR_VALUE_MARKER)
}

fn is_generated_bjt_target(model_name: &str) -> bool {
    needs_inferred_generated_bjt_type(model_name)
        || match_normalized(
            model_name,
            &[
                "HICUML0VA",
                "HICUML2VA",
                "BJT505_VA",
                "BJT505T_VA",
                "BJTD505_VA",
                "BJTD505T_VA",
                "BJTD504VA",
                "BJTD504TVA",
            ],
        )
}

fn is_bjt_multiplier_param(name: &str) -> bool {
    matches_model_type(name, &["AREA", "M", "MULT"])
}

/// Where a SPICE card puts a trailing terminal of the module it leaves out.
#[derive(Clone, Copy)]
enum OmittedTerminal {
    /// On node 0, because the card letter's own syntax connects it there: a
    /// Q card's substrate and thermal node, as SPICE3 and ngspice tie them
    /// ("tie missing ports to ground", ngspice `inp2q.c`).
    Ground,
    /// On a net of the instance's own, which is what the Verilog-AMS LRM makes
    /// an unconnected port's net and what an OSDI simulator builds for it
    /// (ngspice `osdisetup.c` creates a node for every terminal past the
    /// connected ones). An M card leaves a node it does not give for the
    /// device to place (ngspice `inp2m.c` marks it -1, and BSIM-SOI and
    /// HiSIM-HV make an internal body or temperature node of it); an R card
    /// has no syntax for a third terminal; an X card names the module itself.
    Private,
}

/// `nodes`, the ones the card wrote, followed by one for each of the
/// `expected` terminals it leaves out, placed as `omitted` says.
fn padded_nodes(
    element: &Element,
    target: GeneratedTarget,
    mut nodes: Vec<String>,
    expected: usize,
    omitted: OmittedTerminal,
) -> Vec<String> {
    let terminals =
        builtins::descriptor(target.model_name).map_or(&[][..], |descriptor| descriptor.terminals);
    while nodes.len() < expected {
        let index = nodes.len();
        nodes.push(match omitted {
            OmittedTerminal::Ground => "0".to_string(),
            OmittedTerminal::Private => unconnected_terminal_net(
                &element.name,
                terminals.get(index).map_or("", |terminal| terminal.name),
                index,
            ),
        });
    }
    nodes
}

fn exact_or_padded_nodes(
    element: &Element,
    target: GeneratedTarget,
    max_omitted_nodes: usize,
    omitted: OmittedTerminal,
) -> Result<Vec<String>, SimulationError> {
    let expected = expected_terminal_count(element, target)?;
    let maximum = expected + target.optional_internal_nodes.len();
    if element.nodes.len() > maximum {
        if !target.optional_internal_nodes.is_empty() {
            return Err(SimulationError::Circuit(format!(
                "{} '{}': generated Verilog-A model '{}' accepts at most {} terminals ({} declared and {} optional internal nodes), found {}",
                element_kind_name(element),
                element.name,
                target.model_name,
                maximum,
                expected,
                target.optional_internal_nodes.len(),
                element.nodes.len()
            )));
        }
        return Err(generated_terminal_error(
            element,
            target,
            element.nodes.len(),
            expected,
        ));
    }
    let missing = expected.saturating_sub(element.nodes.len());
    if missing > max_omitted_nodes {
        return Err(SimulationError::Circuit(format!(
            "{} '{}': generated Verilog-A model '{}' expects {} terminals, found {}; missing terminals cannot be inferred for .model routing",
            element_kind_name(element),
            element.name,
            target.model_name,
            expected,
            element.nodes.len()
        )));
    }
    Ok(padded_nodes(
        element,
        target,
        element.nodes.clone(),
        expected,
        omitted,
    ))
}

fn expected_terminal_count(
    element: &Element,
    target: GeneratedTarget,
) -> Result<usize, SimulationError> {
    builtins::node_count(target.model_name).ok_or_else(|| {
        SimulationError::Circuit(format!(
            "{} '{}': generated Verilog-A model '{}' is not available in the built-in registry",
            element_kind_name(element),
            element.name,
            target.model_name
        ))
    })
}

fn generated_terminal_error(
    element: &Element,
    target: GeneratedTarget,
    found: usize,
    expected: usize,
) -> SimulationError {
    SimulationError::Circuit(format!(
        "{} '{}': generated Verilog-A model '{}' expects {} terminals, found {}",
        element_kind_name(element),
        element.name,
        target.model_name,
        expected,
        found
    ))
}

fn checked_model_level(
    element_kind: &str,
    model_name: &str,
    model: &ModelDef,
) -> Result<Option<i32>, SimulationError> {
    let params = model_params_upper_map(&model.params);
    checked_integer_model_level(
        element_kind,
        model_name,
        &model.name,
        &params,
        &model.expr_params,
        &model.string_params,
    )
}

fn element_kind_name(element: &Element) -> &'static str {
    match element.kind {
        ElementKind::Resistor { .. } => "Resistor",
        ElementKind::Diode { .. } => "Diode",
        ElementKind::Bjt { .. } => "BJT",
        ElementKind::Mosfet { .. } => "MOSFET",
        _ => "Device",
    }
}

fn is_resistor_model_type(model_type: &str) -> bool {
    matches_model_type(model_type, &["R", "RES", "RESISTOR"])
}

fn matches_model_type(model_type: &str, expected: &[&str]) -> bool {
    expected
        .iter()
        .any(|name| model_type.eq_ignore_ascii_case(name))
}

fn match_normalized(value: &str, candidates: &[&str]) -> bool {
    let normalized = normalize_generated_key(value);
    candidates
        .iter()
        .any(|candidate| normalized == normalize_generated_key(candidate))
}

fn normalize_generated_key(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(char::to_uppercase)
        .collect()
}

#[cfg(test)]
mod exact_zero_compatibility_tests {
    use super::*;

    #[test]
    fn ekv_exact_zero_inert_parameters_are_narrowly_scoped() {
        let target = GeneratedTarget::new("ekv_va");
        for name in ["FNOIMOD", "NOIA", "CGSO", "CGDO", "CGBO"] {
            assert!(generated_model_card_param_is_exact_zero_inert(
                target,
                name,
                &ParametricValue::Resolved(0.0)
            ));
        }

        assert!(!generated_model_card_param_is_exact_zero_inert(
            target,
            "FNOIMOD",
            &ParametricValue::Resolved(1.0)
        ));
        assert!(!generated_model_card_param_is_exact_zero_inert(
            target,
            "FNOIMOD",
            &ParametricValue::Expression("0".to_string())
        ));
        assert!(!generated_model_card_param_is_exact_zero_inert(
            target,
            "UNKNOWN",
            &ParametricValue::Resolved(0.0)
        ));
        assert!(!generated_model_card_param_is_exact_zero_inert(
            GeneratedTarget::new("vbic13"),
            "FNOIMOD",
            &ParametricValue::Resolved(0.0)
        ));
    }
}

#[cfg(all(test, feature = "veriloga-model-ekv-va"))]
mod card_keyword_tests {
    use super::*;

    const EKV: GeneratedTarget = GeneratedTarget::new("ekv_va");

    fn mos_card(tail: &str) -> (Netlist, Element) {
        let netlist = Netlist::parse(&format!(
            "generated EKV26 instance tail admission\n\
             M1 d g 0 0 n w=10u l=1u{tail}\n\
             .MODEL n NMOS LEVEL=260\n\
             .END\n"
        ))
        .expect("EKV26 instance-tail fixture parses");
        let element = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("M1"))
            .expect("fixture contains M1")
            .clone();
        (netlist, element)
    }

    /// The numeric instance parameters and the deferred `name=expr` pairs an
    /// authored MOSFET card carries, in authored order.
    type CardTail<'a> = (&'a [(String, f64)], &'a [(String, String)]);

    fn card_tail(element: &Element) -> CardTail<'_> {
        let ElementKind::Mosfet {
            instance_params,
            deferred_params,
            ..
        } = &element.kind
        else {
            panic!("M1 is a MOSFET");
        };
        (instance_params, deferred_params)
    }

    /// The circuit temperature these fixtures run at, in kelvin (27 C).
    const CIRCUIT_TEMPERATURE: f64 = 300.15;

    fn keywords(tail: &str) -> Result<GeneratedCardKeywords, SimulationError> {
        let (netlist, element) = mos_card(tail);
        let (instance_params, deferred_params) = card_tail(&element);
        generated_card_keywords(
            EKV,
            &element,
            find_model_def(&netlist, "n"),
            instance_params,
            deferred_params,
            &netlist,
            CIRCUIT_TEMPERATURE,
        )
    }

    #[test]
    fn off_is_read_off_the_card_and_never_lowered_to_a_module_parameter() {
        assert!(
            !keywords("")
                .expect("a bare card carries no keywords")
                .initial_off
        );
        assert!(
            keywords(" OFF")
                .expect("the generated route accepts OFF")
                .initial_off
        );
        assert!(
            !keywords(" OFF=0")
                .expect("an explicit OFF=0 is accepted")
                .initial_off,
            "OFF=0 leaves the instance active, as it does on the native route"
        );

        let (netlist, element) = mos_card(" OFF");
        let (instance_params, deferred_params) = card_tail(&element);
        let assignments = generated_params(
            EKV,
            find_model_def(&netlist, "n"),
            instance_params,
            deferred_params,
            crate::config::SpiceDialect::BestAvailable,
        )
        .expect("OFF does not reach the module's parameter table");
        assert!(
            assignments
                .iter()
                .all(|assignment| !assignment.name.eq_ignore_ascii_case("OFF")),
            "OFF is a solver directive; lowering it as a parameter is what made \
             a standard SPICE deck fail on this route"
        );
    }

    #[test]
    fn card_keywords_the_module_cannot_honour_are_refused_by_name() {
        for (tail, fragments) in [(" IC=0.2,0.3", ["M1", "IC=", "ekv_va"])] {
            let message = keywords(tail)
                .expect_err("ekv_va cannot honour this card keyword")
                .to_string();
            for fragment in fragments {
                assert!(
                    message.contains(fragment),
                    "'{tail}' must be refused naming '{fragment}', got: {message}"
                );
            }
        }
    }

    /// An instance temperature is the engine's to apply, so the generated
    /// route folds it off the card instead of refusing it.
    ///
    /// This replaces the refusal these keys used to get, which sent a deck to
    /// `.OPTIONS TEMP` — a global — for something the card said about one
    /// device. An absolute `TEMP` wins over a `DTEMP` offset, which is the
    /// precedence a passive instance has.
    #[test]
    fn an_instance_temperature_is_folded_off_the_card_rather_than_refused() {
        let expect = |tail: &str, kelvin: f64| {
            let resolved = keywords(tail)
                .unwrap_or_else(|error| panic!("'{tail}' is an instance temperature: {error}"))
                .temperature;
            assert!(
                (resolved - kelvin).abs() < 1e-9,
                "'{tail}' must run at {kelvin} K, got {resolved}"
            );
        };
        expect("", CIRCUIT_TEMPERATURE);
        expect(" TEMP=85", 358.15);
        expect(" DTEMP=10", CIRCUIT_TEMPERATURE + 10.0);
        expect(" TEMP=85 DTEMP=10", 358.15);
        expect(" DTEMP={5+5}", CIRCUIT_TEMPERATURE + 10.0);

        let message = keywords(" TEMP=-400")
            .expect_err("nothing runs below absolute zero")
            .to_string();
        assert!(message.contains("M1"), "unexpected refusal: {message}");
    }

    #[test]
    fn a_mos_card_keeps_the_keys_the_module_declares_and_the_route_owns() {
        for key in ["W", "l", "OFF", "dtemp", "M"] {
            assert!(generated_mos_instance_key_is_known(EKV, key), "{key}");
        }
        for key in ["WW", "nrd"] {
            assert!(!generated_mos_instance_key_is_known(EKV, key), "{key}");
        }
    }

    #[test]
    fn an_undeclared_instance_parameter_still_fails_naming_the_module_and_the_key() {
        let (netlist, element) = mos_card(" nrd=3");
        let (instance_params, deferred_params) = card_tail(&element);
        generated_card_keywords(
            EKV,
            &element,
            find_model_def(&netlist, "n"),
            instance_params,
            deferred_params,
            &netlist,
            CIRCUIT_TEMPERATURE,
        )
        .expect("NRD is a parameter name, not a card keyword");
        let params = generated_params(
            EKV,
            find_model_def(&netlist, "n"),
            instance_params,
            deferred_params,
            crate::config::SpiceDialect::BestAvailable,
        )
        .expect("NRD lowers as an ordinary instance parameter");

        let mut circuit = CircuitData::new();
        let nodes = ["d", "g", "0", "0"].map(str::to_string);
        let message = crate::device::veriloga_builtins::instantiate_builtin_scoped(
            "ekv_va",
            "M1",
            &nodes,
            &params,
            &netlist.params,
            &mut circuit,
            &[],
            nodes.len(),
        )
        .expect_err("ekv_va declares no NRD")
        .to_string();
        assert!(
            message.contains("NRD") && message.contains("ekv_va"),
            "an undeclared parameter must name the module and the key, got: {message}"
        );
    }
}

#[cfg(all(test, feature = "veriloga-model-diode-cmc"))]
#[test]
fn model_and_instance_cards_can_use_different_aliases_for_the_same_storage() {
    let assignments = |card: &str| {
        let netlist = Netlist::parse(&format!("aliases\n.model test D ({card})\n.end\n")).unwrap();
        generated_params(
            GeneratedTarget::new("diode_cmc"),
            Some(find_model_def(&netlist, "test").unwrap()),
            &[("pt".into(), 4.0), ("area".into(), 3e-6)],
            &[],
            crate::config::SpiceDialect::Xyce,
        )
        .unwrap()
    };
    let params = assignments("xti=2 ab=1e-6");
    for (name, origin, expected) in [
        ("pt", GeneratedParameterOrigin::ModelCard, [2.0, 4.0]),
        ("area", GeneratedParameterOrigin::Instance, [1e-6, 3e-6]),
    ] {
        let values = params
            .iter()
            .filter(|assignment| assignment.name.eq_ignore_ascii_case(name))
            .map(|assignment| {
                assert_eq!(assignment.origin, origin);
                let ParametricValue::Resolved(value) = assignment.value else {
                    panic!("expected a literal assignment")
                };
                value
            })
            .collect::<Vec<_>>();
        assert_eq!(values, expected);
    }
    let conflicting = assignments("xti=2 pt=3");
    assert!(
        conflicting
            .iter()
            .any(|assignment| assignment.name.eq_ignore_ascii_case("xti"))
    );
}

#[cfg(all(test, feature = "veriloga-model-psp102va"))]
mod instance_line_model_parameter_tests {
    use super::*;

    /// PSP 102 declares W for the model; the instance line still sets it, for
    /// that instance, after the card's own value.
    #[test]
    fn an_instance_line_sets_a_parameter_the_module_declares_for_the_model() {
        let target = GeneratedTarget::consuming_geometry_bin_metadata("PSP102VA");
        assert_eq!(
            builtins::parameter_scope(target.model_name, "W"),
            Some(GeneratedVerilogAParameterScope::Model)
        );
        assert!(generated_mos_instance_key_is_known(target, "W"));
        assert!(!generated_mos_instance_key_is_known(target, "WW"));
        let assignment =
            generated_instance_line_assignment(target, "W", ParametricValue::Resolved(1.0e-6));
        assert_eq!(assignment.origin, GeneratedParameterOrigin::ModelCard);
    }
}

#[cfg(all(test, feature = "veriloga-model-vbic13"))]
mod tests {
    use super::*;

    /// A parsed deck with the instance and deferred parameter lists that go
    /// with it.
    type VbicScopeFixture = (Netlist, Vec<(String, f64)>, Vec<(String, String)>);

    fn vbic_scope_fixture() -> VbicScopeFixture {
        let netlist = Netlist::parse(
            "generated VBIC parameter-scope lowering\n\
             Q1 c b e model sw_noise=1\n\
             .MODEL model NPN LEVEL=11 sw_noise=0\n\
             .END\n",
        )
        .expect("VBIC scope fixture parses");
        let element = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("Q1"))
            .expect("fixture contains Q1");
        let ElementKind::Bjt {
            instance_params,
            deferred_params,
            ..
        } = &element.kind
        else {
            panic!("Q1 is a BJT");
        };
        (
            netlist.clone(),
            instance_params.clone(),
            deferred_params.clone(),
        )
    }

    #[test]
    fn xyce_model_instance_defaults_keep_explicit_instance_precedence() {
        let (netlist, instance_params, deferred_params) = vbic_scope_fixture();
        let model = find_model_def(&netlist, "model").expect("fixture model exists");
        let assignments = generated_params(
            GeneratedTarget::new("VBIC13"),
            Some(model),
            &instance_params,
            &deferred_params,
            crate::config::SpiceDialect::Xyce,
        )
        .expect("Xyce lowers model-card instance defaults");
        let sw_noise = assignments
            .iter()
            .filter(|assignment| assignment.name.eq_ignore_ascii_case("SW_NOISE"))
            .collect::<Vec<_>>();
        assert_eq!(sw_noise.len(), 2);
        assert_eq!(sw_noise[0].origin, GeneratedParameterOrigin::Instance);
        assert_eq!(sw_noise[1].origin, GeneratedParameterOrigin::Instance);
        assert!(matches!(sw_noise[0].value, ParametricValue::Resolved(0.0)));
        assert!(matches!(sw_noise[1].value, ParametricValue::Resolved(1.0)));
    }

    #[test]
    fn non_xyce_model_instance_defaults_fail_closed() {
        let (netlist, instance_params, deferred_params) = vbic_scope_fixture();
        let model = find_model_def(&netlist, "model").expect("fixture model exists");
        for dialect in [
            crate::config::SpiceDialect::BestAvailable,
            crate::config::SpiceDialect::Ngspice,
        ] {
            let error = generated_params(
                GeneratedTarget::new("VBIC13"),
                Some(model),
                &instance_params,
                &deferred_params,
                dialect,
            )
            .expect_err("non-Xyce model-card instance defaults must fail closed");
            let message = error.to_string();
            assert!(
                message.contains("SW_NOISE")
                    && message.contains("instance-only")
                    && message.contains("Xyce"),
                "unexpected scope error: {message}"
            );
        }
    }

    #[test]
    fn xyce_ignores_only_undeclared_generated_model_parameters() {
        let netlist = Netlist::parse(
            "generated VBIC unknown model-card compatibility\n\
             Q1 c b e model\n\
             .MODEL model NPN LEVEL=11 rb=4 rc=5 legacy_label=\"ignored\" rbx=2\n\
             .END\n",
        )
        .expect("VBIC compatibility fixture parses");
        let model = find_model_def(&netlist, "model").expect("fixture model exists");
        let assignments = generated_params(
            GeneratedTarget::new("VBIC13"),
            Some(model),
            &[],
            &[],
            crate::config::SpiceDialect::Xyce,
        )
        .expect("Xyce ignores undeclared ADMS model parameters");

        assert!(
            assignments
                .iter()
                .all(|assignment| !matches_model_type(&assignment.name, &["RB", "RC"])),
            "undeclared legacy BJT parameters must not be fabricated as canonical VBIC parameters"
        );
        let rbx = assignments
            .iter()
            .find(|assignment| assignment.name.eq_ignore_ascii_case("RBX"))
            .expect("declared canonical RBX remains assigned");
        assert_eq!(rbx.origin, GeneratedParameterOrigin::ModelCard);
        assert!(matches!(rbx.value, ParametricValue::Resolved(2.0)));

        let error = generated_params(
            GeneratedTarget::new("VBIC13"),
            Some(model),
            &[],
            &[],
            crate::config::SpiceDialect::BestAvailable,
        )
        .expect_err("non-Xyce routing must continue to reject undeclared parameters");
        let message = error.to_string();
        assert!(
            message.contains("RB") || message.contains("RC"),
            "unexpected undeclared-parameter error: {message}"
        );
    }

    #[test]
    fn safety_ratings_on_a_generated_card_are_left_to_the_soa_checks() {
        let netlist = Netlist::parse(
            "generated VBIC safety ratings\n\
             Q1 c b e model\n\
             .MODEL model NPN LEVEL=11 rbx=2 BVBE=0.5 vbe_max=0.6 VCE_MAX=1.1\n\
             .END\n",
        )
        .expect("VBIC ratings fixture parses");
        let model = find_model_def(&netlist, "model").expect("fixture model exists");
        for dialect in EVERY_DIALECT {
            let assignments = generated_params(
                GeneratedTarget::new("VBIC13"),
                Some(model),
                &[],
                &[],
                dialect,
            )
            .expect("a rating on the card does not stop the build");
            assert!(
                assignments.iter().all(|assignment| !matches_model_type(
                    &assignment.name,
                    &["BVBE", "VBE_MAX", "VCE_MAX"]
                )),
                "{dialect:?}: the module declares no rating"
            );
            assert!(
                assignments
                    .iter()
                    .any(|assignment| assignment.name.eq_ignore_ascii_case("RBX")),
                "{dialect:?}: declared RBX still reaches the module"
            );
        }
    }

    const EVERY_DIALECT: [crate::config::SpiceDialect; 3] = [
        crate::config::SpiceDialect::BestAvailable,
        crate::config::SpiceDialect::Ngspice,
        crate::config::SpiceDialect::Xyce,
    ];

    /// Xyce's VBIC levels select their exact generated variant in every
    /// dialect when the build has it, and a build without it refuses the
    /// card, whatever else is built.
    #[test]
    fn vbic_q_levels_select_the_exact_registered_variant_in_every_dialect() {
        for dialect in EVERY_DIALECT {
            for (level, terminals, expected, built) in [
                (11, 3, "vbic13", cfg!(feature = "veriloga-model-vbic13")),
                (
                    11,
                    4,
                    "vbic13_3t_et",
                    cfg!(feature = "veriloga-model-vbic13-3t-et"),
                ),
                (
                    12,
                    4,
                    "vbic13_4t",
                    cfg!(feature = "veriloga-model-vbic13-4t"),
                ),
            ] {
                let netlist = Netlist::parse(&format!(
                    "VBIC level routing\nQ1 c b e model\n.MODEL model NPN LEVEL={level}\n.END\n"
                ))
                .expect("VBIC level fixture parses");
                let model = find_model_def(&netlist, "model").expect("fixture model exists");
                let target = generated_bjt_target("model", Some(model), terminals, dialect)
                    .expect("VBIC level resolves");
                assert_eq!(
                    target.map(|target| target.model_name),
                    built.then_some(expected),
                    "LEVEL={level} with {terminals} terminals under {dialect:?}"
                );
            }
        }
    }

    /// LEVEL=13 and the lateral-PNP type keep the native BJT in every dialect.
    #[test]
    fn other_q_levels_and_lateral_pnp_cards_do_not_select_generated_vbic() {
        for dialect in EVERY_DIALECT {
            for card in ["NPN LEVEL=13", "LPNP LEVEL=11", "LPNP LEVEL=12"] {
                let netlist = Netlist::parse(&format!(
                    "VBIC level routing\nQ1 c b e model\n.MODEL model {card}\n.END\n"
                ))
                .expect("VBIC level fixture parses");
                let model = find_model_def(&netlist, "model").expect("fixture model exists");
                assert!(
                    generated_bjt_target("model", Some(model), 3, dialect)
                        .expect("level classification succeeds")
                        .is_none(),
                    "{card} under {dialect:?} must not select a generated VBIC implementation"
                );
            }
        }
    }
}

#[cfg(test)]
mod release_routing_tests {
    use super::*;

    fn mos_model(card: &str) -> Netlist {
        Netlist::parse(&format!(
            "generated MOS release routing\nM1 d g s b model\n.MODEL model {card}\n.END\n"
        ))
        .expect("release routing fixture parses")
    }

    fn mos_model_target(card: &str) -> Option<GeneratedTarget> {
        let netlist = mos_model(card);
        let model = find_model_def(&netlist, "model").expect("fixture model exists");
        generated_mos_target("model", Some(model), crate::config::SpiceDialect::Xyce)
            .expect("level classification succeeds")
    }

    #[test]
    fn xyce_bsimcmg_release_levels_run_their_own_release() {
        for (card, module) in [
            ("NMOS LEVEL=107", "bsimcmg107"),
            ("PMOS LEVEL=108", "bsimcmg108"),
            ("NMOS LEVEL=110", "bsimcmg110"),
            ("NMOS LEVEL=111", "bsimcmg111"),
            ("NMOS LEVEL=107 VERSION=111.2", "bsimcmg111"),
            ("NMOS LEVEL=111 VERSION=\"110.0.0\"", "bsimcmg110"),
            ("NMOS LEVEL=110 VERSION=108", "bsimcmg108"),
            ("BSIMCMG107", "bsimcmg107"),
            ("BSIMCMG108", "bsimcmg108"),
            ("BSIMCMG110", "bsimcmg110"),
            ("BSIMCMG111", "bsimcmg111"),
        ] {
            let target =
                mos_model_target(card).unwrap_or_else(|| panic!("`{card}` selects a release"));
            assert_eq!(target.model_name, module, "{card}");
            assert!(!should_pass_model_param(target, "NFINMAX"), "{card}");
        }
        assert!(
            !should_pass_model_param(
                mos_model_target("NMOS LEVEL=110 VERSION=110").expect("release 110"),
                "VERSION"
            ),
            "no BSIM-CMG release declares VERSION"
        );
        for card in ["NMOS LEVEL=107 VERSION=109", "NMOS LEVEL=111 VERSION=4.6"] {
            assert!(
                mos_model_target(card).is_none(),
                "`{card}` names a BSIM-CMG release this build lacks"
            );
        }
    }

    /// BSIM-CMG 107 reads its channel from DEVTYPE and 108 and 110 from TYPE,
    /// 1 NMOS and 0 PMOS, as Xyce sets them from the card's type; 111.2.1
    /// reads TYPE, 1 and -1.
    #[test]
    fn a_bsimcmg_card_runs_its_release_with_the_card_polarity() {
        for (level, parameter, pmos) in [
            ("107", "DEVTYPE", 0.0),
            ("108", "TYPE", 0.0),
            ("110", "TYPE", 0.0),
            ("111", "TYPE", -1.0),
        ] {
            for (polarity, expected) in [("NMOS", 1.0), ("PMOS", pmos)] {
                let card = format!("{polarity} LEVEL={level}");
                let netlist = mos_model(&card);
                let model = find_model_def(&netlist, "model").expect("fixture model exists");
                let target =
                    generated_mos_target("model", Some(model), crate::config::SpiceDialect::Xyce)
                        .expect("level classification succeeds")
                        .unwrap_or_else(|| panic!("`{card}` selects a release"));
                let mut params = Vec::new();
                append_generated_mos_polarity_param(target, Some(model), &mut params);
                assert_eq!(params.len(), 1, "{card}");
                assert!(
                    params[0].name.eq_ignore_ascii_case(parameter)
                        && matches!(params[0].value, ParametricValue::Resolved(value) if value == expected),
                    "`{card}` must run with {parameter}={expected}, got {:?}",
                    params[0]
                );
            }
        }
        // A 108 card stating DEVTYPE has stated its channel; TYPE defaults to it.
        let netlist = mos_model("PMOS LEVEL=108 DEVTYPE=0");
        let model = find_model_def(&netlist, "model").expect("fixture model exists");
        let target = generated_mos_target("model", Some(model), crate::config::SpiceDialect::Xyce)
            .expect("level classification succeeds")
            .expect("LEVEL=108 selects release 108");
        let mut params = vec![BuiltinParameterAssignment::model_card(
            "DEVTYPE",
            ParametricValue::Resolved(0.0),
        )];
        append_generated_mos_polarity_param(target, Some(model), &mut params);
        assert_eq!(
            params.len(),
            1,
            "an authored DEVTYPE is the 108 card's channel"
        );
    }

    #[test]
    fn a_bsimcmg_card_that_selects_release_112_runs_on_the_built_in() {
        for card in [
            "NMOS LEVEL=107 VERSION=112.1",
            "NMOS LEVEL=111 VERSION=\"112.1.0\"",
            "BSIMCMG",
            "BSIMCMG_VA",
        ] {
            let target =
                mos_model_target(card).unwrap_or_else(|| panic!("`{card}` selects BSIM-CMG 112"));
            assert_eq!(target.model_name, "bsimcmg_va", "{card}");
            assert!(!should_pass_model_param(target, "LMIN"), "{card}");
        }
        let by_version = mos_model_target("NMOS LEVEL=107 VERSION=112.1")
            .expect("VERSION=112.1 selects BSIM-CMG 112");
        assert!(
            !should_pass_model_param(by_version, "VERSION"),
            "the selecting VERSION is not a bsimcmg_va parameter"
        );
    }

    #[test]
    fn b4soi_levels_run_on_the_bsimsoi_built_in_under_the_dialect_that_reads_them_so() {
        use crate::config::SpiceDialect::{BestAvailable, Ngspice, Xyce};
        for (card, dialect, expected) in [
            ("LEVEL=10", Ngspice, Some("bsimsoi_va")),
            ("LEVEL=10 VERSION=3.2", Ngspice, Some("bsimsoi_va")),
            ("LEVEL=58", Ngspice, Some("bsimsoi_va")),
            ("LEVEL=58", BestAvailable, Some("bsimsoi_va")),
            ("LEVEL=10 VERSION=4.4", BestAvailable, Some("bsimsoi_va")),
            (
                "LEVEL=10 VERSION=\"4.6.1\"",
                BestAvailable,
                Some("bsimsoi_va"),
            ),
            ("LEVEL=10", BestAvailable, None),
            ("LEVEL=10 VERSION=3.2", BestAvailable, None),
            ("LEVEL=10 VERSION=2.2", BestAvailable, None),
            ("LEVEL=10 VERSION=4.4", Xyce, None),
            ("LEVEL=58", Xyce, None),
            ("LEVEL=57", Ngspice, None),
        ] {
            let netlist = mos_model(&format!("NMOS {card}"));
            let model = find_model_def(&netlist, "model").expect("fixture model exists");
            let target = generated_mos_target("model", Some(model), dialect)
                .expect("level classification succeeds");
            assert_eq!(
                target.map(|target| target.model_name),
                expected,
                "{card} under {dialect:?}"
            );
        }
    }

    #[test]
    fn xyce_mvsg_level_runs_on_the_4_0_built_in_only_for_a_4_x_card() {
        for card in [
            "NMOS LEVEL=2002",
            "NMOS LEVEL=2002 VERSION=1.1",
            "PMOS LEVEL=2002 VERSION=5",
        ] {
            assert!(
                mos_model_target(card).is_none(),
                "`{card}` is MVSG 1.1.0 or another release than the 4.0.0 built-in"
            );
        }
        for card in [
            "NMOS LEVEL=2002 VERSION=4",
            "PMOS LEVEL=2002 VERSION=4.0",
            "MVSG",
        ] {
            let target =
                mos_model_target(card).unwrap_or_else(|| panic!("`{card}` selects MVSG 4.0.0"));
            assert_eq!(target.model_name, "mvsg_cmc", "{card}");
        }
    }

    #[test]
    fn a_pmos_card_routed_by_level_runs_its_module_as_a_pmos() {
        for (level, module) in [
            ("102", "PSP102VA"),
            ("103", "PSP103VA"),
            ("1031", "PSP103TVA"),
            ("104", "PSP104VA"),
            ("70", "bsimsoi_va"),
            ("70470", "bsimsoi__18c250bc"),
            ("10240", "l_utsoi__832ce87d"),
            ("2002 VERSION=4", "mvsg_cmc"),
            ("260", "ekv_va"),
        ] {
            for (polarity, expected) in [("NMOS", 1.0), ("PMOS", -1.0)] {
                let card = format!("{polarity} LEVEL={level}");
                let netlist = mos_model(&card);
                let model = find_model_def(&netlist, "model").expect("fixture model exists");
                let target =
                    generated_mos_target("model", Some(model), crate::config::SpiceDialect::Xyce)
                        .expect("level classification succeeds")
                        .unwrap_or_else(|| panic!("`{card}` selects a generated module"));
                assert_eq!(target.model_name, module, "{card}");
                let mut params = Vec::new();
                append_generated_mos_polarity_param(target, Some(model), &mut params);
                let inferred = params
                    .iter()
                    .find(|assignment| assignment.name.eq_ignore_ascii_case("TYPE"))
                    .map(|assignment| assignment.value.clone());
                assert!(
                    matches!(inferred, Some(ParametricValue::Resolved(value)) if value == expected),
                    "`{card}` on {module} must run with TYPE={expected}, got {inferred:?}"
                );
            }
        }
    }

    /// EKV 2.6 is LEVEL=260 in every dialect. The Best dialect also takes the
    /// numbers LTspice and QSPICE give it, 5, 12, 44 and 55; ngspice and Xyce
    /// do not, and Xyce's LEVEL=10 stays off EKV for its native SOI families.
    #[test]
    fn ekv26_levels_route_by_dialect() {
        use crate::config::SpiceDialect::{BestAvailable, Ngspice, Xyce};
        for (dialect, level, ekv) in [
            (BestAvailable, 5, true),
            (BestAvailable, 12, true),
            (BestAvailable, 44, true),
            (BestAvailable, 55, true),
            (BestAvailable, 260, true),
            (Ngspice, 5, false),
            (Ngspice, 12, false),
            (Ngspice, 44, false),
            (Ngspice, 55, false),
            (Ngspice, 260, true),
            (Xyce, 5, false),
            (Xyce, 12, false),
            (Xyce, 44, false),
            (Xyce, 55, false),
            (Xyce, 10, false),
            (Xyce, 260, true),
        ] {
            let netlist = mos_model(&format!("NMOS LEVEL={level}"));
            let model = find_model_def(&netlist, "model").expect("fixture model exists");
            let module = generated_mos_target("model", Some(model), dialect)
                .expect("level classification succeeds")
                .map(|target| target.model_name);
            assert_eq!(
                module == Some("ekv_va"),
                ekv,
                "{dialect:?} LEVEL={level} selects {module:?}"
            );
        }
    }

    /// LEVEL=102, 103 and 1031 are Xyce's numbers for PSP 102 and 103; under
    /// another dialect they name nothing this build runs.
    #[test]
    fn psp_102_and_103_levels_route_only_under_the_xyce_dialect() {
        for level in ["102", "103", "1031"] {
            let netlist = mos_model(&format!("NMOS LEVEL={level}"));
            let model = find_model_def(&netlist, "model").expect("fixture model exists");
            for dialect in [
                crate::config::SpiceDialect::Ngspice,
                crate::config::SpiceDialect::BestAvailable,
            ] {
                let target = generated_mos_target("model", Some(model), dialect)
                    .expect("level classification succeeds");
                assert!(target.is_none(), "LEVEL={level} under {dialect:?}");
            }
        }
    }

    #[test]
    fn a_card_that_sets_type_itself_keeps_it() {
        let netlist = mos_model("PMOS LEVEL=70470 TYPE=1");
        let model = find_model_def(&netlist, "model").expect("fixture model exists");
        let target = generated_mos_target("model", Some(model), crate::config::SpiceDialect::Xyce)
            .expect("level classification succeeds")
            .expect("LEVEL=70470 selects BSIM-SOI 4.7.0");
        let mut params = vec![BuiltinParameterAssignment::model_card(
            "TYPE",
            ParametricValue::Resolved(1.0),
        )];
        append_generated_mos_polarity_param(target, Some(model), &mut params);
        assert_eq!(params.len(), 1, "an authored TYPE is never overridden");
    }

    fn bjt_level_target(
        card: &str,
        dialect: crate::config::SpiceDialect,
    ) -> Option<GeneratedTarget> {
        let netlist = Netlist::parse(&format!(
            "BJT level routing\nQ1 c b e s model\n{card}\n.END\n"
        ))
        .expect("BJT level fixture parses");
        let model = find_model_def(&netlist, "model").expect("fixture model exists");
        generated_bjt_target("model", Some(model), 4, dialect)
            .expect("level classification succeeds")
    }

    #[test]
    fn xyce_mextram_levels_select_release_504_and_never_505() {
        for (card, expected) in [
            (".MODEL model NPN LEVEL=504", "bjt504va"),
            (".MODEL model PNP LEVEL=504", "bjt504va"),
            (".MODEL model NPN LEVEL=505", "bjt504tva"),
        ] {
            let target = bjt_level_target(card, crate::config::SpiceDialect::Xyce)
                .expect("Xyce Mextram level selects a generated model");
            assert_eq!(target.model_name, expected, "{card}");
        }
        for dialect in [
            crate::config::SpiceDialect::BestAvailable,
            crate::config::SpiceDialect::Ngspice,
        ] {
            assert!(
                bjt_level_target(".MODEL model NPN LEVEL=504", dialect).is_none(),
                "LEVEL=504 is Xyce's registration, not {dialect:?}'s"
            );
        }
    }

    #[test]
    fn a_level_selected_mextram_504_card_runs_its_module_with_the_card_polarity() {
        let netlist = Netlist::parse(
            "Mextram 504 polarity\nQ1 c b e s model\n.MODEL model PNP LEVEL=504 IS=1e-17\n.END\n",
        )
        .expect("Mextram polarity fixture parses");
        let model = find_model_def(&netlist, "model").expect("fixture model exists");
        let mut params = Vec::new();
        append_generated_bjt_polarity_param(
            GeneratedTarget::new("bjt504va"),
            Some(model),
            &mut params,
        );
        assert_eq!(params.len(), 1);
        assert!(params[0].name.eq_ignore_ascii_case("type"));
        assert!(matches!(params[0].value, ParametricValue::Resolved(value) if value == -1.0));
    }
}

#[cfg(all(test, feature = "veriloga-model-ekv3-rf"))]
mod ekv3_level_tests {
    use super::*;
    use crate::config::SpiceDialect;

    /// The value the module is finally handed for `name`: the last assignment.
    fn assigned(params: &[BuiltinParameterAssignment], name: &str) -> Option<f64> {
        params
            .iter()
            .rev()
            .find(|assignment| assignment.name.eq_ignore_ascii_case(name))
            .and_then(|assignment| match assignment.value {
                ParametricValue::Resolved(value) => Some(value),
                _ => None,
            })
    }

    fn card_params(card: &str) -> (GeneratedTarget, Vec<BuiltinParameterAssignment>) {
        let netlist = Netlist::parse(&format!(
            "EKV3 LEVEL routing\nM1 d g s b model W=1u L=1u\n.MODEL model {card}\n.END\n"
        ))
        .expect("EKV3 routing fixture parses");
        let model = find_model_def(&netlist, "model").expect("fixture model exists");
        let target = generated_mos_target("model", Some(model), SpiceDialect::BestAvailable)
            .expect("level classification succeeds")
            .unwrap_or_else(|| panic!("`{card}` selects a generated module"));
        let params = generated_params(target, Some(model), &[], &[], SpiceDialect::BestAvailable)
            .expect("the card's parameters route");
        (target, params)
    }

    /// LEVEL=301 is Xyce's EKV3: the card runs on `ekv3_rf` with its channel
    /// as SIGN, and where it is silent on a junction parameter it takes
    /// Xyce's default, not 302.00's.
    #[test]
    fn a_level_301_card_runs_ekv3_with_its_polarity_and_xyce_defaults() {
        for (polarity, sign) in [("NMOS", 1.0), ("PMOS", -1.0)] {
            let (target, params) = card_params(&format!("{polarity} LEVEL=301 CJD=1e-3"));
            assert_eq!(target.model_name, "ekv3_rf", "{polarity}");
            assert_eq!(assigned(&params, "SIGN"), Some(sign), "{polarity}");
            assert_eq!(
                assigned(&params, "CJD"),
                Some(1.0e-3),
                "the card's own value wins"
            );
            for (name, xyce) in [("CJS", 0.0), ("JSD", 0.0), ("MJD", 0.9), ("PBSWGS", 0.6)] {
                assert_eq!(assigned(&params, name), Some(xyce), "{polarity} {name}");
            }
            assert_eq!(
                assigned(&params, "LEVEL"),
                None,
                "LEVEL selects, it is no parameter"
            );
        }
    }

    /// A card that states its channel by SIGN keeps it.
    #[test]
    fn a_level_301_card_that_sets_sign_keeps_it() {
        let (_, params) = card_params("NMOS LEVEL=301 SIGN=-1");
        assert_eq!(assigned(&params, "SIGN"), Some(-1.0));
    }

    /// Xyce's TG=0 is refused by the values EKV3 302.00 takes.
    #[test]
    fn a_level_301_card_with_tg_zero_is_refused_naming_the_gate_types() {
        let netlist = Netlist::parse(
            "EKV3 TG=0\nM1 d g s b model W=1u L=1u\n.MODEL model NMOS LEVEL=301 TG=0\n.END\n",
        )
        .expect("EKV3 TG fixture parses");
        let model = find_model_def(&netlist, "model").expect("fixture model exists");
        let target = generated_mos_target("model", Some(model), SpiceDialect::Xyce)
            .expect("level classification succeeds")
            .expect("LEVEL=301 selects EKV3");
        let message = generated_params(target, Some(model), &[], &[], SpiceDialect::Xyce)
            .expect_err("TG=0 is refused")
            .to_string();
        assert!(
            message.contains("TG=-1")
                && message.contains("TG=1")
                && message.to_ascii_lowercase().contains("'model'"),
            "{message}"
        );
    }

    /// EKV3 by its own name is the model as written, at 302.00's defaults.
    #[test]
    fn an_ekv3_card_by_name_keeps_the_source_defaults() {
        let (target, params) = card_params("EKV3 VTO=0.4");
        assert_eq!(target.model_name, "ekv3_rf");
        assert_eq!(assigned(&params, "CJS"), None);
        assert_eq!(assigned(&params, "VTO"), Some(0.4));
    }
}
