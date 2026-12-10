use super::*;
use crate::netlist::expr::{
    ModelEvaluationContext, ModelNominalTemperature, set_model_temperature_scalars,
};
use crate::netlist::model_bin::bin_bound_equal;
// Defined in `netlist`, below the engine, so a reader of a card's bin bounds
// applies the containment rule without depending on the engine.
pub use crate::netlist::model_bin::{
    ModelBinAxisRange, ModelBinCardGeometry, ModelBinCardInspection, ModelBinCoverageGap,
    ModelBinDecisions, ModelBinInspection, ModelBinInstanceInspection, ModelBinSelectionKind,
};

/// Explicit cancellation policy shared by model resolution during one build.
/// Inspectors use `NoAbort`; cancellable construction supplies its caller's signal.
pub(super) struct ModelResolution<'a> {
    netlist: &'a Netlist,
    abort: &'a dyn AbortSignal,
}

impl<'a> ModelResolution<'a> {
    pub(super) fn new(netlist: &'a Netlist, abort: &'a dyn AbortSignal) -> Self {
        Self { netlist, abort }
    }
}

impl std::ops::Deref for ModelResolution<'_> {
    type Target = Netlist;
    fn deref(&self) -> &Self::Target {
        self.netlist
    }
}

fn map_model_expression_error(
    error: crate::netlist::expr::ExpressionEvaluationError,
    describe: impl FnOnce(crate::netlist::expr::ExprError) -> String,
) -> SimulationError {
    match error {
        crate::netlist::expr::ExpressionEvaluationError::Aborted => SimulationError::Aborted,
        crate::netlist::expr::ExpressionEvaluationError::Expression(error) => {
            SimulationError::Circuit(describe(error))
        }
    }
}

fn materialize_model_parameters(
    context: &mut crate::netlist::ParamContext,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    crate::netlist::expr::materialize_available_parameter_expressions_with_abort(context, abort)
        .map(|_| ())
        .map_err(|error| match error {
            crate::netlist::expr::ParameterResolutionError::Aborted => SimulationError::Aborted,
            error => SimulationError::Circuit(error.to_string()),
        })
}

mod capacitors;
mod inductors;
mod magnetic;
mod resistors;
mod transmission;
mod xspice;

pub use capacitors::XYCE_DEFAULT_CAPACITOR_AGE_DEGRADATION;
pub(super) use capacitors::*;
pub(super) use inductors::*;
pub(super) use magnetic::*;
pub use resistors::ResolvedResistorParameters;
pub(super) use resistors::*;
pub use transmission::validate_native_xyce_ltra_model_contract;
pub(super) use transmission::*;
pub(super) use xspice::*;

pub(super) fn model_param(params: &[(String, f64)], names: &[&str]) -> Option<f64> {
    params.iter().find_map(|(name, value)| {
        if names
            .iter()
            .any(|candidate| name.eq_ignore_ascii_case(candidate))
        {
            Some(*value)
        } else {
            None
        }
    })
}

pub(super) fn instance_param(params: &[(String, f64)], names: &[&str]) -> Option<f64> {
    names.iter().copied().for_each(note_instance_param_read);
    params.iter().find_map(|(name, value)| {
        if names
            .iter()
            .any(|candidate| name.eq_ignore_ascii_case(candidate))
        {
            Some(*value)
        } else {
            None
        }
    })
}

/// Read a finite `.model` card parameter by its canonical uppercase name.
///
/// Diode geometry parameters are read back out of the already-uppercased model
/// map after `with_model_params` has run, because the instance scaling needs
/// the card's AREA/PJ defaults and its LEVEL=3 overlap dimensions.
pub(super) fn diode_model_param(
    params: &std::collections::HashMap<String, f64>,
    name: &str,
) -> Option<f64> {
    params.get(name).copied().filter(|value| value.is_finite())
}

/// What a diode `.MODEL` card alone decides, read once per card rather than
/// once per instance: its parameters keyed in upper case, which of them were
/// given, and a diode at SPICE defaults with the card applied.
pub(super) struct DiodeModelSetup {
    pub params: std::collections::HashMap<String, f64>,
    pub rs_given: bool,
    pub cj0_given: bool,
    pub sidewall_cj0_given: bool,
    /// Unnamed and unconnected; each instance takes a copy.
    prototype: Diode,
}

impl DiodeModelSetup {
    /// Validate `card` for the instance `element_name` and apply it.
    pub(super) fn new(
        element_name: &str,
        model: &str,
        card: &crate::netlist::ModelDef,
    ) -> Result<Self, SimulationError> {
        let params = model_params_upper_map(&card.params);
        super::model_policy::validate_diode_model_level(
            element_name,
            model,
            &params,
            &card.expr_params,
            &card.string_params,
            !card.string_vector_params.is_empty()
                || !card.real_vector_params.is_empty()
                || !card.real_vector_expr_params.is_empty()
                || !card.integer_vector_params.is_empty(),
        )?;
        Ok(Self {
            rs_given: params.contains_key("RS"),
            cj0_given: ["CJO", "CJ0", "CJ"]
                .iter()
                .any(|name| params.contains_key(*name)),
            sidewall_cj0_given: ["CJSW", "CJP"]
                .iter()
                .any(|name| params.contains_key(*name)),
            prototype: Diode::spice_defaults(String::new(), 0, 0).with_model_params(&params),
            params,
        })
    }

    /// The card applied to one named, connected instance.
    pub(super) fn instance(&self, name: String, anode: usize, cathode: usize) -> Diode {
        let mut diode = self.prototype.clone();
        diode.name = name;
        diode.node_anode = anode;
        diode.node_cathode = cathode;
        diode
    }
}

fn normalize_temperature_param_to_celsius(value: f64) -> f64 {
    // Netlist TEMP/TNOM parameters are specified in Celsius. Device internals
    // convert to Kelvin explicitly at their API boundary.
    value
}

pub(super) fn base_eval_context(netlist: &Netlist) -> crate::netlist::ParamContext {
    let mut ctx = netlist.params.clone();
    ctx.set(
        "GMIN",
        netlist.options.gmin.unwrap_or(crate::constants::GMIN),
    );
    ctx
}

/// The context one instance's own scalar parameter expressions are evaluated
/// in: the deck's `.param` scope plus the temperature scalars an instance
/// expression may name.
///
/// `temperature_kelvin` is *that instance's* operating temperature, not
/// necessarily the circuit's, so an instance carrying `DTEMP` sees its own
/// `TEMPER` and `VT` — the same rule [`resolve_passive_eval_context`] applies
/// to a resistor. A deck that binds one of these names itself keeps its own
/// binding: a `.param TEMPER=...` is a parameter like any other, and the
/// engine's value is a default for the name, not an override of it.
pub(super) fn instance_parameter_eval_context(
    netlist: &Netlist,
    temperature_kelvin: f64,
) -> crate::netlist::ParamContext {
    let mut context = base_eval_context(netlist);
    let temp_c = crate::constants::kelvin_to_celsius(temperature_kelvin);
    for (name, value) in [
        ("TEMP", temp_c),
        ("TEMPER", temp_c),
        ("VT", crate::constants::thermal_voltage(temperature_kelvin)),
    ] {
        if !context.has_parameter_binding(name) {
            context.set(name, value);
        }
    }
    if !context.has_any_parameter_binding("TNOM") {
        context.set("TNOM", netlist.options.tnom.unwrap_or(27.0));
    }
    context
}

/// The number a scalar element value expression resolves to at build time, or
/// `None` when the deck's spelling is not a number at all.
///
/// The builder resolves such an expression in two places — the scalar-primary
/// branch of a passive element's arm, which binds it as a parameter, and
/// [`resolve_resistor_effective_parameters`]'s fallback, which evaluates it in
/// the passive evaluation context — and keeps the result only in the built
/// circuit. A caller that has to know the value from the netlist alone asks
/// here instead of evaluating a second time against a context of its own.
///
/// `None` says the expression is not a constant of this deck: one that reads
/// circuit state builds a behavioural element, which has no scalar value, and
/// one that does not evaluate at all is left to the device's own resolution to
/// refuse by name.
pub(in crate::engine) fn resolved_element_value_expression(
    netlist: &Netlist,
    temperature_kelvin: f64,
    expression: &str,
) -> Option<f64> {
    let mut context = instance_parameter_eval_context(netlist, temperature_kelvin);
    crate::netlist::expr::materialize_available_parameter_expressions(&mut context);
    let prepared =
        crate::netlist::expr::prepare_behavioral_expression(expression, &context).ok()?;
    if super::behavioral::expression_references_circuit_state(&prepared) {
        return None;
    }
    let value = context
        .evaluate_parameter_binding(expression)
        .map(|(value, _)| value.re)
        .or_else(|_| crate::netlist::expr::eval_expression(&prepared, &context))
        .ok()?;
    value.is_finite().then_some(value)
}

/// The value a `.model` card gives one of its parameters in a circuit at
/// `temperature_kelvin`: the number it authors, or its expression evaluated
/// as the builder evaluates the card's expressions, `TEMPER` the circuit's
/// temperature. `None` when the card does not author the parameter.
pub(in crate::engine) fn model_card_parameter(
    netlist: &Netlist,
    model_def: &crate::netlist::ModelDef,
    temperature_kelvin: f64,
    name: &str,
    abort: &dyn AbortSignal,
) -> Result<Option<f64>, SimulationError> {
    let resolution = ModelResolution::new(netlist, abort);
    let context = build_model_eval_context(
        &resolution,
        model_def,
        crate::constants::kelvin_to_celsius(temperature_kelvin),
        netlist.options.tnom.unwrap_or(27.0),
    )?;
    resolve_model_param(model_def, &[name], &context)
}

/// [`instance_parameter_eval_context`] built at most once per instance, and
/// only for an instance that has an expression to evaluate.
///
/// The context is a clone of the whole `.param` scope, so building one per
/// card would put a copy of the deck's parameters behind every instance of
/// every family that consults it. Most cards carry only resolved numbers and
/// need none.
#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
pub(super) struct InstanceParameterContext<'a> {
    netlist: &'a Netlist,
    temperature_kelvin: f64,
    context: Option<crate::netlist::ParamContext>,
}

#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
impl<'a> InstanceParameterContext<'a> {
    pub(super) fn new(netlist: &'a Netlist, temperature_kelvin: f64) -> Self {
        Self {
            netlist,
            temperature_kelvin,
            context: None,
        }
    }

    /// Re-target the context at this instance's own temperature.
    ///
    /// Discards an already-built context only when the temperature actually
    /// moved, so the common instance — the one at the circuit temperature —
    /// builds nothing twice.
    ///
    /// Only the Verilog-A routes re-target: the generated route reads its
    /// card's temperature keys as numbers and needs no second context.
    #[cfg(feature = "veriloga")]
    pub(super) fn retarget(&mut self, temperature_kelvin: f64) {
        if temperature_kelvin != self.temperature_kelvin {
            self.temperature_kelvin = temperature_kelvin;
            self.context = None;
        }
    }

    pub(super) fn get(&mut self) -> &crate::netlist::ParamContext {
        self.context.get_or_insert_with(|| {
            instance_parameter_eval_context(self.netlist, self.temperature_kelvin)
        })
    }
}

/// Build the expression-evaluation context for a passive instance (R/C/L),
/// honoring instance `TEMP`/`DTEMP` overrides and the model card's `TNOM`.
///
/// Returns `(context, instance_temperature_celsius, tnom_celsius)`.
fn resolve_passive_eval_context<'a>(
    netlist: &ModelResolution<'a>,
    model_def: Option<&crate::netlist::ModelDef>,
    instance_params: &[(String, f64)],
    temperature_kelvin: f64,
) -> Result<(ModelEvaluationContext<'a>, f64, f64), SimulationError> {
    let current_temp_c = passive_instance_temperature_celsius(instance_params, temperature_kelvin);
    let base_tnom_c = netlist.options.tnom.unwrap_or(27.0);
    let Some(model_def) = model_def else {
        return Ok((
            modelless_passive_eval_context(netlist, current_temp_c, base_tnom_c)?,
            current_temp_c,
            base_tnom_c,
        ));
    };

    let ctx = build_model_eval_context(netlist, model_def, current_temp_c, base_tnom_c)?;
    let model_tnom_c = resolve_model_param(model_def, &["TNOM"], &ctx)?
        .map(normalize_temperature_param_to_celsius)
        .unwrap_or(base_tnom_c);

    Ok((ctx, current_temp_c, model_tnom_c))
}

/// A passive instance's own temperature in Celsius: its `TEMP`, else the
/// circuit's plus its `DTEMP`.
fn passive_instance_temperature_celsius(
    instance_params: &[(String, f64)],
    temperature_kelvin: f64,
) -> f64 {
    if let Some(temp) = instance_param(instance_params, &["TEMP"]) {
        normalize_temperature_param_to_celsius(temp)
    } else {
        let circuit_c = crate::constants::kelvin_to_celsius(temperature_kelvin);
        match instance_param(instance_params, &["DTEMP"]) {
            Some(dtemp) => circuit_c + dtemp,
            None => circuit_c,
        }
    }
}

/// The evaluation context of a passive instance that names no model: the
/// deck's parameters with the instance's temperature scalars.
fn modelless_passive_eval_context<'a>(
    netlist: &ModelResolution<'a>,
    current_temp_c: f64,
    tnom_c: f64,
) -> Result<ModelEvaluationContext<'a>, SimulationError> {
    let mut ctx = base_eval_context(netlist);
    set_model_temperature_scalars(&mut ctx, current_temp_c, tnom_c);
    materialize_model_parameters(&mut ctx, netlist.abort)?;
    Ok(ModelEvaluationContext::new(ctx, netlist.abort))
}

fn build_model_eval_context<'a>(
    netlist: &ModelResolution<'a>,
    model_def: &crate::netlist::ModelDef,
    current_temp_c: f64,
    tnom_c: f64,
) -> Result<ModelEvaluationContext<'a>, SimulationError> {
    ModelEvaluationContext::resolve(
        &netlist.params,
        base_eval_context(netlist),
        &model_def.params,
        &model_def.expr_params,
        current_temp_c,
        ModelNominalTemperature::Default(tnom_c),
        netlist.abort,
    )
    .map_err(|error| match error {
        crate::netlist::expr::ParameterResolutionError::Aborted => SimulationError::Aborted,
        error => SimulationError::Circuit(format!("Model '{}': {error}", model_def.name)),
    })
}

fn resolve_model_param(
    model_def: &crate::netlist::ModelDef,
    names: &[&str],
    ctx: &ModelEvaluationContext<'_>,
) -> Result<Option<f64>, SimulationError> {
    if let Some(value) = model_param(&model_def.params, names) {
        return Ok(Some(value));
    }

    for candidate in names {
        if let Some((name, expr)) = model_def
            .expr_params
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(candidate))
        {
            let value = ctx.real_model_expression(name, expr).map_err(|error| {
                map_model_expression_error(error, |e| {
                    format!(
                        "Model '{}' parameter '{}' could not be resolved: {}",
                        model_def.name, name, e
                    )
                })
            })?;
            return Ok(Some(value));
        }
    }

    Ok(None)
}

/// Evaluate a model fallback only when the instance does not override it.
/// Invalid expressions are errors, not omitted parameters.
fn resolve_instance_or_model_param(
    instance_params: &[(String, f64)],
    instance_names: &[&str],
    model_def: Option<&crate::netlist::ModelDef>,
    model_names: &[&str],
    ctx: &ModelEvaluationContext<'_>,
) -> Result<Option<f64>, SimulationError> {
    if let Some(value) = instance_param(instance_params, instance_names) {
        return Ok(Some(value));
    }
    model_def.map_or(Ok(None), |model| {
        resolve_model_param(model, model_names, ctx)
    })
}

/// Resolve a native card for this instance while retaining selector policies.
/// Borrow numeric cards directly; an expression-bearing card is private to the
/// instance so temperature overrides cannot freeze its siblings' parameters.
pub(super) fn resolve_native_model_card<'a>(
    netlist: &ModelResolution<'_>,
    model: Option<&'a crate::netlist::ModelDef>,
    instance_params: &[(String, f64)],
    temperature_kelvin: f64,
) -> Result<Option<std::borrow::Cow<'a, crate::netlist::ModelDef>>, SimulationError> {
    let Some(model) = model else {
        return Ok(None);
    };
    if model.expr_params.is_empty() {
        return Ok(Some(std::borrow::Cow::Borrowed(model)));
    }
    let (context, _, _) =
        resolve_passive_eval_context(netlist, Some(model), instance_params, temperature_kelvin)?;
    let mut resolved = model.clone();
    resolved
        .expr_params
        .retain(|(name, _)| name.eq_ignore_ascii_case("LEVEL"));
    for (name, expression) in &model.expr_params {
        if name.eq_ignore_ascii_case("LEVEL") {
            continue;
        }
        let value = context
            .real_model_expression(name, expression)
            .map_err(|error| {
                map_model_expression_error(error, |error| {
                    format!(
                        "Model '{}' parameter '{}' could not be resolved: {}",
                        model.name, name, error
                    )
                })
            })?;
        if !value.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Model '{}' parameter '{}' must resolve to a finite real value, got {}",
                model.name, name, value
            )));
        }
        resolved
            .params
            .retain(|(key, _)| !key.eq_ignore_ascii_case(name));
        resolved.params.push((name.clone(), value));
    }
    Ok(Some(std::borrow::Cow::Owned(resolved)))
}

fn canonical_supported_model_param<'a>(name: &str, supported: &'a [&'a str]) -> Option<&'a str> {
    supported
        .iter()
        .copied()
        .find(|candidate| name.eq_ignore_ascii_case(candidate))
}

pub(super) fn resolve_supported_model_params_upper_map(
    netlist: &ModelResolution<'_>,
    model_def: &crate::netlist::ModelDef,
    element_kind: &str,
    element_name: &str,
    model_name: &str,
    supported: &[&str],
    temperature_kelvin: f64,
) -> Result<std::collections::HashMap<String, f64>, SimulationError> {
    let (ctx, _, _) =
        resolve_passive_eval_context(netlist, Some(model_def), &[], temperature_kelvin)?;
    let mut params = std::collections::HashMap::new();

    for (name, value) in &model_def.params {
        if let Some(param) = canonical_supported_model_param(name, supported) {
            if !value.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "{} '{}' model '{}' uses non-finite model parameter {}={}",
                    element_kind, element_name, model_name, param, value
                )));
            }
            params.insert(param.to_string(), *value);
        }
    }

    for (name, value) in &model_def.string_params {
        if let Some(param) = canonical_supported_model_param(name, supported) {
            return Err(SimulationError::Circuit(format!(
                "{} '{}' model '{}' uses non-numeric model parameter {}=\"{}\"; model parameters must be finite scalar numeric values",
                element_kind, element_name, model_name, param, value
            )));
        }
    }

    for (name, values) in &model_def.string_vector_params {
        if let Some(param) = canonical_supported_model_param(name, supported) {
            return Err(SimulationError::Circuit(format!(
                "{} '{}' model '{}' uses non-numeric model parameter {}={:?}; model parameters must be finite scalar numeric values",
                element_kind, element_name, model_name, param, values
            )));
        }
    }

    for (name, values) in &model_def.real_vector_params {
        if let Some(param) = canonical_supported_model_param(name, supported) {
            return Err(SimulationError::Circuit(format!(
                "{} '{}' model '{}' uses vector-valued model parameter {}={:?}; model parameters must be finite scalar numeric values",
                element_kind, element_name, model_name, param, values
            )));
        }
    }

    for (name, values) in &model_def.real_vector_expr_params {
        if let Some(param) = canonical_supported_model_param(name, supported) {
            return Err(SimulationError::Circuit(format!(
                "{} '{}' model '{}' uses vector-valued model parameter {}={:?}; model parameters must be finite scalar numeric values",
                element_kind, element_name, model_name, param, values
            )));
        }
    }

    for (name, values) in &model_def.integer_vector_params {
        if let Some(param) = canonical_supported_model_param(name, supported) {
            return Err(SimulationError::Circuit(format!(
                "{} '{}' model '{}' uses vector-valued model parameter {}={:?}; model parameters must be finite scalar numeric values",
                element_kind, element_name, model_name, param, values
            )));
        }
    }

    for (name, expr) in &model_def.expr_params {
        if let Some(param) = canonical_supported_model_param(name, supported) {
            let value = ctx.real_model_expression(name, expr).map_err(|error| {
                map_model_expression_error(error, |err| {
                    format!(
                        "{} '{}' model '{}' parameter {} could not be resolved: {}",
                        element_kind, element_name, model_name, param, err
                    )
                })
            })?;
            if !value.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "{} '{}' model '{}' uses non-finite model parameter {}={}",
                    element_kind, element_name, model_name, param, value
                )));
            }
            params.insert(param.to_string(), value);
        }
    }

    Ok(params)
}

/// What geometry-bin selection needs from the builder: a card's bounds
/// evaluated in the deck's parameter scope, and an instance's authored
/// geometry tested against them. The bin types and the containment rule are
/// plain data in `netlist::model_bin`, below the engine.
pub(super) trait ResolveBinGeometry: Sized {
    fn resolve(
        netlist: &ModelResolution<'_>,
        model_def: &crate::netlist::ModelDef,
        temperature_kelvin: f64,
    ) -> Result<Option<Self>, SimulationError>;

    fn matches(self, instance_params: &[(String, f64)]) -> bool;

    /// Whether the instance sits strictly below this card's upper bound on
    /// every bounded axis: the half-open `min <= x < max` of HSPICE and
    /// Spectre, which decides a geometry on the edge two cards share.
    fn holds_below_upper_edges(self, instance_params: &[(String, f64)]) -> bool;
}

impl ResolveBinGeometry for ModelBinCardGeometry {
    fn resolve(
        netlist: &ModelResolution<'_>,
        model_def: &crate::netlist::ModelDef,
        temperature_kelvin: f64,
    ) -> Result<Option<Self>, SimulationError> {
        const BOUNDS: [&str; 6] = ["LMIN", "LMAX", "WMIN", "WMAX", "NFINMIN", "NFINMAX"];
        if !BOUNDS
            .iter()
            .any(|name| model_parameter_is_declared(model_def, name))
        {
            return Ok(None);
        }

        let current_temp_c = crate::constants::kelvin_to_celsius(temperature_kelvin);
        let tnom_c = netlist.options.tnom.unwrap_or(27.0);
        let context = build_model_eval_context(netlist, model_def, current_temp_c, tnom_c)?;
        let bound = |name: &str| -> Result<Option<f64>, SimulationError> {
            if !model_parameter_is_declared(model_def, name) {
                return Ok(None);
            }
            let value = resolve_model_param(model_def, &[name], &context)?.ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "Model '{}' geometry-bin bound {} must resolve to one finite scalar numeric value",
                    model_def.name, name
                ))
            })?;
            if !value.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "Model '{}' geometry-bin bound {} is non-finite ({value})",
                    model_def.name, name
                )));
            }
            Ok(Some(value))
        };
        let geometry = Self {
            length: ModelBinAxisRange {
                min: bound("LMIN")?,
                max: bound("LMAX")?,
            },
            width: ModelBinAxisRange {
                min: bound("WMIN")?,
                max: bound("WMAX")?,
            },
            nfin: ModelBinAxisRange {
                min: bound("NFINMIN")?,
                max: bound("NFINMAX")?,
            },
        };
        validate_model_bin_range(model_def, "L", geometry.length)?;
        validate_model_bin_range(model_def, "W", geometry.width)?;
        validate_model_bin_range(model_def, "NFIN", geometry.nfin)?;
        Ok(Some(geometry))
    }

    fn matches(self, instance_params: &[(String, f64)]) -> bool {
        self.contains(
            instance_param(instance_params, &["L", "LENGTH"]),
            instance_param(instance_params, &["W", "WIDTH"]),
            instance_param(instance_params, &["NFIN"]),
        )
    }

    fn holds_below_upper_edges(self, instance_params: &[(String, f64)]) -> bool {
        let below = |value: Option<f64>, max: Option<f64>| {
            value
                .zip(max)
                .is_none_or(|(value, max)| !bin_bound_equal(value, max))
        };
        below(
            instance_param(instance_params, &["L", "LENGTH"]),
            self.length.max,
        ) && below(
            instance_param(instance_params, &["W", "WIDTH"]),
            self.width.max,
        ) && below(instance_param(instance_params, &["NFIN"]), self.nfin.max)
    }
}

fn model_parameter_is_declared(model_def: &crate::netlist::ModelDef, name: &str) -> bool {
    model_def
        .params
        .iter()
        .any(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
        || model_def
            .expr_params
            .iter()
            .any(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
        || model_def
            .string_params
            .iter()
            .any(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
        || model_def
            .string_vector_params
            .iter()
            .any(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
        || model_def
            .real_vector_params
            .iter()
            .any(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
        || model_def
            .real_vector_expr_params
            .iter()
            .any(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
        || model_def
            .integer_vector_params
            .iter()
            .any(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
}

fn validate_model_bin_range(
    model_def: &crate::netlist::ModelDef,
    axis: &str,
    range: ModelBinAxisRange,
) -> Result<(), SimulationError> {
    if range.is_reversed() {
        let min = range.min.expect("a reversed range has a minimum");
        let max = range.max.expect("a reversed range has a maximum");
        return Err(SimulationError::Circuit(format!(
            "Model '{}' has a reversed geometry-bin range for {axis}: minimum {min} exceeds maximum {max}",
            model_def.name
        )));
    }
    Ok(())
}

pub(super) fn resolve_bjt_type_from_model(model_type: &str) -> Option<crate::netlist::BjtType> {
    if model_type.eq_ignore_ascii_case("NPN") {
        Some(crate::netlist::BjtType::Npn)
    } else if model_type.eq_ignore_ascii_case("PNP") || is_lpnp_bjt_model_type(model_type) {
        Some(crate::netlist::BjtType::Pnp)
    } else {
        None
    }
}

pub(super) fn is_lpnp_bjt_model_type(model_type: &str) -> bool {
    model_type.eq_ignore_ascii_case("LPNP")
}

pub(super) fn resolve_mos_type_from_model(model_type: &str) -> Option<crate::netlist::MosType> {
    if model_type.eq_ignore_ascii_case("NMOS") {
        Some(crate::netlist::MosType::Nmos)
    } else if model_type.eq_ignore_ascii_case("PMOS") {
        Some(crate::netlist::MosType::Pmos)
    } else {
        None
    }
}

pub(super) fn is_vdmos_model_type(model_type: &str) -> bool {
    model_type.eq_ignore_ascii_case("VDMOS")
        || model_type.eq_ignore_ascii_case("NVDMOS")
        || model_type.eq_ignore_ascii_case("PVDMOS")
        || model_type.eq_ignore_ascii_case("VDMOSN")
        || model_type.eq_ignore_ascii_case("VDMOSP")
}

pub(super) fn resolve_vdmos_type_from_model(
    model_type: &str,
    params: &HashMap<String, f64>,
) -> Option<crate::netlist::MosType> {
    if model_type.eq_ignore_ascii_case("NVDMOS") || model_type.eq_ignore_ascii_case("VDMOSN") {
        return Some(crate::netlist::MosType::Nmos);
    }
    if model_type.eq_ignore_ascii_case("PVDMOS") || model_type.eq_ignore_ascii_case("VDMOSP") {
        return Some(crate::netlist::MosType::Pmos);
    }
    if !model_type.eq_ignore_ascii_case("VDMOS") {
        return None;
    }

    let flag_set = |names: &[&str]| {
        names
            .iter()
            .any(|name| params.get(*name).copied().is_some_and(|value| value != 0.0))
    };

    if flag_set(&["PCHAN", "PCHANNEL", "PMOS"]) {
        Some(crate::netlist::MosType::Pmos)
    } else {
        Some(crate::netlist::MosType::Nmos)
    }
}

pub(super) fn resolve_jfet_type_from_model(model_type: &str) -> Option<crate::netlist::JfetType> {
    if model_type.eq_ignore_ascii_case("NJF") {
        Some(crate::netlist::JfetType::Njf)
    } else if model_type.eq_ignore_ascii_case("PJF") {
        Some(crate::netlist::JfetType::Pjf)
    } else {
        None
    }
}

pub(super) fn resolve_mesfet_type_from_model(
    model_type: &str,
) -> Option<crate::netlist::MesfetType> {
    if model_type.eq_ignore_ascii_case("NMF") || model_type.eq_ignore_ascii_case("NHFET") {
        Some(crate::netlist::MesfetType::Nmf)
    } else if model_type.eq_ignore_ascii_case("PMF") || model_type.eq_ignore_ascii_case("PHFET") {
        Some(crate::netlist::MesfetType::Pmf)
    } else {
        None
    }
}

pub(super) fn find_model_def<'a>(
    netlist: &'a Netlist,
    model_name: &str,
) -> Option<&'a crate::netlist::ModelDef> {
    netlist
        .models
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case(model_name))
}

pub(super) fn model_bin_family_name(model_name: &str) -> &str {
    model_name
        .rsplit_once('.')
        .map(|(family, _)| family)
        .filter(|family| !family.is_empty())
        .unwrap_or(model_name)
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ResolvedModelBinMatch<'a> {
    pub model: &'a crate::netlist::ModelDef,
    pub selection: ModelBinSelectionKind,
    pub match_count: usize,
}

pub(super) fn resolve_binned_model_def<'a>(
    netlist: &'a ModelResolution<'_>,
    element_name: &str,
    model_name: &str,
    instance_params: &[(String, f64)],
    temperature_kelvin: f64,
) -> Result<Option<ResolvedModelBinMatch<'a>>, SimulationError> {
    if let Some(exact) = find_model_def(netlist, model_name) {
        return Ok(Some(ResolvedModelBinMatch {
            model: exact,
            selection: ModelBinSelectionKind::ExactCard,
            match_count: 1,
        }));
    }

    let prefix = format!("{model_name}.");

    // Inclusive bounds legitimately produce two matches when adjacent bins
    // touch on an edge; the card the geometry sits at the lower edge of wins
    // there, whatever the declaration order (HSPICE and Spectre bin half-open;
    // ngspice prepends each model, `inpmkmod.c`, so its last-declared match
    // wins, which is the same card for a table written in ascending order).
    // A positive-area overlap is materially different: more than one model is
    // valid throughout a finite region, so selecting one silently would make
    // the simulated device depend on source order instead of geometry.
    let mut matches = Vec::new();
    let mut saw_binned_candidate = false;
    for model_def in &netlist.models {
        if model_def.name.len() <= prefix.len()
            || !model_def.name[..prefix.len()].eq_ignore_ascii_case(&prefix)
        {
            continue;
        }
        let Some(geometry) = ModelBinCardGeometry::resolve(netlist, model_def, temperature_kelvin)?
        else {
            continue;
        };
        saw_binned_candidate = true;
        if geometry.matches(instance_params) {
            matches.push((model_def, geometry));
        }
    }

    let preferred = matches
        .iter()
        .find(|(_, geometry)| geometry.holds_below_upper_edges(instance_params))
        .or(matches.first())
        .copied();
    let Some((winner, _)) = preferred else {
        if saw_binned_candidate {
            return Err(SimulationError::Circuit(format!(
                "MOSFET '{element_name}' geometry is uncovered by model family '{model_name}'; no declared bin card matches every required L, W, and NFIN bound",
            )));
        }
        return Ok(None);
    };
    for (left_index, (left_model, left_geometry)) in matches.iter().enumerate() {
        for (right_model, right_geometry) in matches.iter().skip(left_index + 1) {
            if left_geometry.overlaps_with_positive_area(*right_geometry) {
                return Err(SimulationError::Circuit(format!(
                    "MOSFET '{element_name}' model family '{model_name}' is ambiguous for its declared geometry: matching cards '{}' and '{}' overlap across a positive-area bin region; correct the model-bin bounds before simulation",
                    left_model.name, right_model.name
                )));
            }
        }
    }

    Ok(Some(ResolvedModelBinMatch {
        model: winner,
        selection: if matches.len() == 1 {
            ModelBinSelectionKind::FamilyMatch
        } else {
            ModelBinSelectionKind::SharedBoundary
        },
        match_count: matches.len(),
    }))
}

/// The coverage gap [`resolve_binned_model_def`] refuses for this instance,
/// or `None` when it resolves or names no bin family.
///
/// The candidates, their order and the containment test are that resolver's,
/// so an instance is a gap here exactly when construction reports it
/// uncovered.
pub(super) fn model_bin_coverage_gap(
    netlist: &ModelResolution<'_>,
    element_name: &str,
    model_name: &str,
    instance_params: &[(String, f64)],
    temperature_kelvin: f64,
) -> Result<Option<ModelBinCoverageGap>, SimulationError> {
    if find_model_def(netlist, model_name).is_some() {
        return Ok(None);
    }
    let prefix = format!("{model_name}.");
    let length = instance_param(instance_params, &["L", "LENGTH"]);
    let width = instance_param(instance_params, &["W", "WIDTH"]);
    let nfin = instance_param(instance_params, &["NFIN"]);
    let mut nearest: Option<(f64, ModelBinCardInspection)> = None;
    for (declaration_order, model_def) in netlist.models.iter().enumerate() {
        if model_def.name.len() <= prefix.len()
            || !model_def.name[..prefix.len()].eq_ignore_ascii_case(&prefix)
        {
            continue;
        }
        let Some(geometry) = ModelBinCardGeometry::resolve(netlist, model_def, temperature_kelvin)?
        else {
            continue;
        };
        if geometry.matches(instance_params) {
            return Ok(None);
        }
        let distance = relative_excess(length, geometry.length)
            + relative_excess(width, geometry.width)
            + relative_excess(nfin, geometry.nfin);
        if nearest.as_ref().is_none_or(|(best, _)| distance < *best) {
            nearest = Some((
                distance,
                ModelBinCardInspection {
                    model: model_def.name.clone(),
                    family: model_bin_family_name(&model_def.name).to_owned(),
                    model_type: model_def.model_type.clone(),
                    declaration_order,
                    geometry,
                },
            ));
        }
    }
    Ok(nearest.map(|(_, nearest)| ModelBinCoverageGap {
        element: element_name.to_owned(),
        family: model_name.to_owned(),
        length,
        width,
        nfin,
        nearest,
    }))
}

/// How far `value` lies outside `range`, squared and relative to the bound it
/// passes. An axis the card does not bound, or a value it lacks, adds nothing.
fn relative_excess(value: Option<f64>, range: ModelBinAxisRange) -> f64 {
    let Some(value) = value else {
        return 0.0;
    };
    let excess = |bound: f64| {
        let scale = bound.abs().max(f64::MIN_POSITIVE);
        ((value - bound) / scale).powi(2)
    };
    match (range.min, range.max) {
        (Some(min), _) if value < min && !bin_bound_equal(value, min) => excess(min),
        (_, Some(max)) if value > max && !bin_bound_equal(value, max) => excess(max),
        _ => 0.0,
    }
}

pub(super) fn find_binned_model_def<'a>(
    netlist: &'a ModelResolution<'_>,
    element_name: &str,
    model_name: &str,
    instance_params: &[(String, f64)],
    temperature_kelvin: f64,
) -> Result<Option<&'a crate::netlist::ModelDef>, SimulationError> {
    resolve_binned_model_def(
        netlist,
        element_name,
        model_name,
        instance_params,
        temperature_kelvin,
    )
    .map(|resolved| resolved.map(|resolved| resolved.model))
}

pub(super) fn expected_model_type_text(expected_types: &[&str]) -> String {
    match expected_types {
        [] => String::new(),
        [single] => (*single).to_string(),
        [left, right] => format!("{left} or {right}"),
        _ => expected_types.join(", "),
    }
}

pub(super) fn ensure_model_type(
    element_kind: &str,
    element_name: &str,
    model_name: &str,
    model_def: &crate::netlist::ModelDef,
    expected_types: &[&str],
) -> Result<(), SimulationError> {
    if expected_types
        .iter()
        .any(|kind| model_def.model_type.eq_ignore_ascii_case(kind))
    {
        return Ok(());
    }

    let expected = expected_model_type_text(expected_types);
    Err(SimulationError::Circuit(format!(
        "{} '{}' references model '{}' with incompatible type '{}'; expected {}",
        element_kind, element_name, model_name, model_def.model_type, expected
    )))
}

pub(super) fn map_switch_state(state: crate::netlist::SwitchState) -> crate::device::SwitchState {
    match state {
        crate::netlist::SwitchState::On => crate::device::SwitchState::On,
        crate::netlist::SwitchState::Off => crate::device::SwitchState::Off,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A deck that defines one model name twice runs the first definition:
    /// the netlister writes model files in lookup order, so the first one is
    /// the one the lookup chose.
    #[test]
    fn a_model_defined_twice_runs_the_first_definition() {
        let netlist = crate::netlist::Netlist::parse(
            "twice
V1 a 0 1
D1 a 0 dup
.model dup D(IS=1e-14)
.model DUP D(IS=2e-12)
.op
.end
",
        )
        .expect("deck parses");
        let model = find_model_def(&netlist, "Dup").expect("the model is defined");
        let saturation = model
            .params
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("is"))
            .map(|(_, value)| *value)
            .expect("the card states IS");
        assert!((saturation - 1e-14).abs() < 1e-28, "{saturation}");
    }
}
