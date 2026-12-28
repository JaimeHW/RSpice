use super::*;
use crate::circuit::{ResistorFlickerNoise, ThermalResistorState};

/// ngspice's names for the resistor model's etch corrections: `dw` spells
/// `narrow` and `dlr` spells `short` (spicelib/devices/res/res.c:47-50).
const NGSPICE_NARROW: &[&str] = &["NARROW", "DW"];
const NGSPICE_SHORT: &[&str] = &["SHORT", "DLR"];

/// Resolve the resnoise.c flicker-noise terms for a resistor instance:
/// Keep a binary scale for KF, effective noise area and M^(1-AF). Geometry
/// applies only when an instance specifies L or W (ressetup.c); the missing
/// dimension comes from its model default, or 10 um. Exact KF=0 disables
/// the mechanism; malformed active controls must not silently disable it.
fn resolve_resistor_flicker_noise(
    evaluation: &ResistorEvaluation<'_>,
) -> Result<Option<ResistorFlickerNoise>, SimulationError> {
    let Some(model_def) = evaluation.model_def else {
        return Ok(None);
    };
    let model_name = &model_def.name;
    let instance_params = evaluation.context.instance_params;
    let eval_ctx = evaluation.eval_ctx()?;
    let parameter = |names: &[&str], default: f64| -> Result<f64, SimulationError> {
        if let Some((name, value)) = model_def.string_params.iter().find(|(name, _)| {
            names
                .iter()
                .any(|candidate| name.eq_ignore_ascii_case(candidate))
        }) {
            return Err(SimulationError::Circuit(format!(
                "Resistor model '{model_name}' flicker parameter {name} must be numeric, got '{value}'"
            )));
        }
        let value = resolve_model_param(model_def, names, eval_ctx)?.unwrap_or(default);
        if !value.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Resistor model '{model_name}' flicker parameter {} must be finite, got {value}",
                names[0]
            )));
        }
        Ok(value)
    };
    let kf = parameter(&["KF"], 0.0)?;
    if kf < 0.0 {
        return Err(SimulationError::ParameterDomain(format!(
            "Resistor model '{model_name}' flicker KF must be nonnegative, got {kf}"
        )));
    }
    if kf == 0.0 {
        return Ok(None);
    }
    let af = parameter(&["AF"], 1.0)?;
    let ef = parameter(&["EF"], 1.0)?;
    let length = instance_param(instance_params, &["L", "LENGTH"]);
    let width = instance_param(instance_params, &["W", "WIDTH"]);
    let (l_eff, lf, w_eff, wf) = if length.is_some() || width.is_some() {
        let length = match length {
            Some(value) => value,
            None => parameter(&["L", "LENGTH"], 10e-6)?,
        };
        let width = match width {
            Some(value) => value,
            None => parameter(&["W", "WIDTH", "DEFW"], 10e-6)?,
        };
        let l_eff = (-2.0_f64).mul_add(parameter(NGSPICE_SHORT, 0.0)?, length);
        let w_eff = (-2.0_f64).mul_add(parameter(NGSPICE_NARROW, 0.0)?, width);
        for (label, value) in [
            ("L", length),
            ("W", width),
            ("L-2*SHORT", l_eff),
            ("W-2*NARROW", w_eff),
        ] {
            if !value.is_finite() || value <= 0.0 {
                return Err(SimulationError::Circuit(format!(
                    "Resistor model '{model_name}' flicker geometry {label} must be finite and positive, got {value}"
                )));
            }
        }
        (
            l_eff,
            parameter(&["LF"], 1.0)?,
            w_eff,
            parameter(&["WF"], 1.0)?,
        )
    } else {
        (1.0, 0.0, 1.0, 0.0)
    };

    // resnoise.c evaluates M * KF * |I_total/M|^AF / area. The circuit
    // stores the aggregate current, so the coefficient must include M^(1-AF).
    let multiplicity = instance_param(instance_params, &["M", "MULT"]).unwrap_or(1.0);
    if !multiplicity.is_finite() || multiplicity <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "Resistor model '{model_name}' flicker noise has invalid multiplicity M={multiplicity}"
        )));
    }
    let powers = [(l_eff, -lf), (w_eff, -wf), (multiplicity, 1.0 - af)];
    let factors = powers.map(|(base, exponent)| base.powf(exponent));
    let (coefficient, binary_scale) = if factors.iter().all(|value| value.is_normal()) {
        crate::numerics::product_binary_normalization(
            &[kf, factors[0], factors[1], factors[2]],
            &[],
        )
    } else {
        crate::numerics::power_product_binary_normalization(kf, 0, &powers)
    };
    if !coefficient.is_finite() || coefficient <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "Resistor model '{model_name}' nonzero flicker coefficient exceeds the retained binary exponent range after geometry and M scaling"
        )));
    }
    Ok(Some(ResistorFlickerNoise {
        coefficient,
        binary_scale,
        af,
        ef,
    }))
}

fn resolve_resistor_model_level(
    element_name: &str,
    model_name: &str,
    model_def: &crate::netlist::ModelDef,
    eval_ctx: &ModelEvaluationContext<'_>,
) -> Result<i32, SimulationError> {
    for (name, value) in &model_def.string_params {
        if name.eq_ignore_ascii_case("LEVEL") {
            return Err(SimulationError::Circuit(format!(
                "Resistor '{}' model '{}' has non-numeric LEVEL=\"{}\"; LEVEL selectors must be finite integers",
                element_name, model_name, value
            )));
        }
    }

    let Some(level) = resolve_model_param(model_def, &["LEVEL"], eval_ctx)? else {
        return Ok(1);
    };
    let rounded = level.round();
    if !level.is_finite() || (level - rounded).abs() > 1e-9 {
        return Err(SimulationError::Circuit(format!(
            "Resistor '{}' model '{}' has unsupported resistor LEVEL={} (LEVEL selectors must be finite integers)",
            element_name, model_name, level
        )));
    }

    match rounded as i32 {
        0..=2 => Ok(rounded as i32),
        level => Err(SimulationError::Circuit(format!(
            "Resistor '{}' model '{}' requests unsupported resistor LEVEL={}",
            element_name, model_name, level
        ))),
    }
}

fn model_has_param(model_def: &crate::netlist::ModelDef, names: &[&str]) -> bool {
    names.iter().any(|candidate| {
        model_def
            .params
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(candidate))
            || model_def
                .expr_params
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case(candidate))
            || model_def
                .string_params
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case(candidate))
    })
}

fn level2_requests_self_consistent_thermal_resistor(
    model_def: &crate::netlist::ModelDef,
    instance_params: &[(String, f64)],
) -> bool {
    let has_l = instance_param(instance_params, &["L", "LENGTH"]).is_some();
    let has_a = instance_param(instance_params, &["A", "AREA"]).is_some();
    let has_instance_material = instance_param(instance_params, &["RESISTIVITY"]).is_some()
        && instance_param(instance_params, &["HEATCAPACITY"]).is_some();
    let has_model_material = model_has_param(model_def, &["RESISTIVITY"])
        && model_has_param(model_def, &["HEATCAPACITY"]);

    has_l && has_a && (has_instance_material || has_model_material)
}

fn resolve_level2_thermal_resistor_static_value(
    element_name: &str,
    model_name: &str,
    model_def: &crate::netlist::ModelDef,
    instance_params: &[(String, f64)],
    eval_ctx: &ModelEvaluationContext<'_>,
) -> Result<f64, SimulationError> {
    let resistivity = resolve_instance_or_model_param(
        instance_params,
        &["RESISTIVITY"],
        Some(model_def),
        &["RESISTIVITY"],
        eval_ctx,
    )?;
    let Some(resistivity) = resistivity else {
        return Err(SimulationError::Circuit(format!(
            "Resistor '{}' model '{}' thermal DC value requires RESISTIVITY",
            element_name, model_name
        )));
    };
    let length = instance_param(instance_params, &["L", "LENGTH"]);
    let area = instance_param(instance_params, &["A", "AREA"]);
    let Some(length) = length else {
        return Err(SimulationError::Circuit(format!(
            "Resistor '{}' model '{}' thermal DC value requires instance L/LENGTH",
            element_name, model_name
        )));
    };
    let Some(area) = area else {
        return Err(SimulationError::Circuit(format!(
            "Resistor '{}' model '{}' thermal DC value requires instance A/AREA",
            element_name, model_name
        )));
    };
    let multiplicity = instance_param(instance_params, &["M", "MULT"]).unwrap_or(1.0);
    if !resistivity.is_finite()
        || resistivity <= 0.0
        || !length.is_finite()
        || length <= 0.0
        || !area.is_finite()
        || area <= 0.0
        || !multiplicity.is_finite()
        || multiplicity <= 0.0
    {
        return Err(SimulationError::Circuit(format!(
            "Resistor '{}' model '{}' thermal DC geometry/material values must be finite and positive",
            element_name, model_name
        )));
    }
    // Keep the unscaled material value here.  The common instance-scaling
    // path applies `1/M` exactly once below, while Xyce's `R` report exposes
    // this nominal value even when multiplicity changes branch conductance.
    let resistance = resistivity * length / area;
    if !resistance.is_finite() || resistance <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "Resistor '{}' model '{}' thermal DC value is invalid: {}",
            element_name, model_name, resistance
        )));
    }
    Ok(resistance)
}

/// Construct the runtime state for a self-consistent LEVEL=2 resistor.
/// Material expressions are retained verbatim so `TEMP`-dependent tables and
/// expression dependencies are reevaluated after every accepted transient
/// step, exactly at the device's current temperature.
fn resolve_level2_thermal_resistor_state(
    netlist: &ModelResolution<'_>,
    model_def: &crate::netlist::ModelDef,
    instance_params: &[(String, f64)],
    eval_ctx: &ModelEvaluationContext<'_>,
    temperature_celsius: f64,
) -> Result<Option<ThermalResistorState>, SimulationError> {
    if !level2_requests_self_consistent_thermal_resistor(model_def, instance_params) {
        return Ok(None);
    }

    let length = instance_param(instance_params, &["L", "LENGTH"]).ok_or_else(|| {
        SimulationError::Circuit("thermal resistor requires instance L/LENGTH".to_string())
    })?;
    let area = instance_param(instance_params, &["A", "AREA"]).ok_or_else(|| {
        SimulationError::Circuit("thermal resistor requires instance A/AREA".to_string())
    })?;
    let multiplicity = instance_param(instance_params, &["M", "MULT"]).unwrap_or(1.0);
    let scale = instance_param(instance_params, &["SCALE"]).unwrap_or(1.0);
    let thermal_length = instance_param(instance_params, &["THERMAL_L"]).unwrap_or(0.0);
    let thermal_area = instance_param(instance_params, &["THERMAL_A"]).unwrap_or(0.0);
    for (label, value) in [
        ("LENGTH", length),
        ("AREA", area),
        ("M", multiplicity),
        ("SCALE", scale),
        ("THERMAL_L", thermal_length),
        ("THERMAL_A", thermal_area),
    ] {
        if !value.is_finite()
            || value < 0.0
            || (label == "LENGTH" && value == 0.0)
            || (label == "AREA" && value == 0.0)
            || (label == "M" && value == 0.0)
            || (label == "SCALE" && value == 0.0)
        {
            return Err(SimulationError::Circuit(format!(
                "thermal resistor parameter {label} must be finite and positive where required: {value}"
            )));
        }
    }
    let model_tnom = resolve_model_param(model_def, &["TNOM"], eval_ctx)?
        .unwrap_or(netlist.options.tnom.unwrap_or(27.0));
    if !model_tnom.is_finite() {
        return Err(SimulationError::Circuit(format!(
            "thermal resistor TNOM is non-finite: {model_tnom}"
        )));
    }

    let mut state = ThermalResistorState {
        length,
        area,
        thermal_length,
        thermal_area,
        multiplicity,
        scale,
        temperature_celsius,
        resistivity: 0.0,
        heat_capacity: 0.0,
        thermal_heat_capacity: 0.0,
        reported_resistance: 0.0,
        output_resistance: 0.0,
        output_conductance: 0.0,
        base_context: netlist.params.retained_runtime_scope(),
        gmin: netlist.options.gmin.unwrap_or(crate::constants::GMIN),
        tnom_celsius: model_tnom,
        model_params: model_def.params.clone(),
        model_expr_params: model_def.expr_params.clone(),
        instance_resistivity: instance_param(instance_params, &["RESISTIVITY"]),
        instance_heat_capacity: instance_param(instance_params, &["HEATCAPACITY"]),
        instance_thermal_heat_capacity: instance_param(instance_params, &["THERMAL_HEATCAPACITY"]),
    };
    state
        .initialize_material(eval_ctx)
        .map_err(SimulationError::from)?;
    Ok(Some(state))
}

fn resolve_resistor_thermal_state(
    evaluation: &ResistorEvaluation<'_>,
) -> Result<Option<ThermalResistorState>, SimulationError> {
    let Some(model_def) = evaluation.model_def else {
        return Ok(None);
    };
    if evaluation.model_level != Some(2) {
        return Ok(None);
    }
    resolve_level2_thermal_resistor_state(
        evaluation.netlist,
        model_def,
        evaluation.context.instance_params,
        evaluation.eval_ctx()?,
        evaluation.temperature_celsius,
    )
}

fn resistor_uses_xyce_default_value(instance_params: &[(String, f64)]) -> bool {
    instance_param(
        instance_params,
        &[crate::netlist::XYCE_DEFAULT_RESISTOR_VALUE_MARKER],
    )
    .is_some()
}

#[derive(Debug, Clone, Copy)]
struct ResolvedResistorBaseValue {
    /// Resistance after the model multiplier, before temperature and instance
    /// scaling. This is the value from which the electrical branch is built.
    electrical_resistance: f64,
    /// Xyce's stored instance `R`: the explicit, sampled, geometry-derived,
    /// or default base value before the model multiplier and other scaling.
    reported_resistance: f64,
}

fn resolve_level2_resistor_electrical_subset(
    element_name: &str,
    model_name: &str,
    value: f64,
    value_expr: Option<&str>,
    model_def: &crate::netlist::ModelDef,
    instance_params: &[(String, f64)],
    eval_ctx: &ModelEvaluationContext<'_>,
) -> Result<ResolvedResistorBaseValue, SimulationError> {
    let uses_xyce_default = resistor_uses_xyce_default_value(instance_params);
    let mut resistance = instance_param(instance_params, &["R", "VALUE"]);
    if resistance.is_none() && !uses_xyce_default && value.is_finite() && value > 0.0 {
        resistance = Some(value);
    }
    if resistance.is_none()
        && let Some(expr) = value_expr
    {
        resistance = Some(eval_ctx.evaluate(expr).map_err(|error| {
            map_model_expression_error(error, |e| {
                format!(
                    "Resistor '{}' value expression could not be resolved: {}",
                    element_name, e
                )
            })
        })?);
    }

    if resistance.is_none() {
        let Some(rsh) = resolve_model_param(model_def, &["RSH", "SHEETRES", "SHEETR"], eval_ctx)?
        else {
            if uses_xyce_default {
                return Ok(ResolvedResistorBaseValue {
                    electrical_resistance: 1000.0,
                    reported_resistance: 1000.0,
                });
            }
            return Err(SimulationError::Circuit(format!(
                "Resistor '{}' model '{}' requires instance R or RSH with L/W geometry for native Xyce LEVEL=2",
                element_name, model_name
            )));
        };
        if !rsh.is_finite() || rsh <= 0.0 {
            return Err(SimulationError::Circuit(format!(
                "Resistor '{}' model '{}' has invalid RSH={} (must be finite and > 0)",
                element_name, model_name, rsh
            )));
        }

        let l = resolve_instance_or_model_param(
            instance_params,
            &["L", "LENGTH"],
            Some(model_def),
            &["L", "LENGTH"],
            eval_ctx,
        )?;
        if uses_xyce_default && l.is_none() {
            return Ok(ResolvedResistorBaseValue {
                electrical_resistance: 1000.0,
                reported_resistance: 1000.0,
            });
        }
        let l = l.ok_or_else(|| {
            SimulationError::Circuit(format!(
                "Resistor '{}' model '{}' requires L/LENGTH when using RSH with native Xyce LEVEL=2",
                element_name, model_name
            ))
        })?;
        let w = resolve_instance_or_model_param(
            instance_params,
            &["W", "WIDTH"],
            Some(model_def),
            &["W", "WIDTH", "DEFW"],
            eval_ctx,
        )?
        .unwrap_or(10.0e-6);
        let narrow = resolve_model_param(model_def, &["NARROW"], eval_ctx)?.unwrap_or(0.0);
        let l_eff = l - narrow;
        let w_eff = w - narrow;
        if !l_eff.is_finite() || !w_eff.is_finite() || l_eff <= 0.0 || w_eff < 0.0 {
            if uses_xyce_default {
                return Ok(ResolvedResistorBaseValue {
                    electrical_resistance: 1000.0,
                    reported_resistance: 1000.0,
                });
            }
            return Err(SimulationError::Circuit(format!(
                "Resistor '{}' has invalid Xyce LEVEL=2 effective geometry (L={}, W={}, NARROW={})",
                element_name, l, w, narrow
            )));
        }
        resistance = Some(if w_eff == 0.0 {
            f64::INFINITY
        } else {
            rsh * l_eff / w_eff
        });
    }

    let multiplier = resolve_model_param(model_def, &["R"], eval_ctx)?.unwrap_or(1.0);
    if !multiplier.is_finite() || multiplier <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "Resistor '{}' model '{}' has invalid LEVEL=2 model R multiplier {} (must be finite and > 0)",
            element_name, model_name, multiplier
        )));
    }

    let reported_resistance = resistance.ok_or_else(|| {
        SimulationError::Circuit(format!(
            "Resistor '{}' model '{}' LEVEL=2 value could not be resolved",
            element_name, model_name
        ))
    })?;
    Ok(ResolvedResistorBaseValue {
        electrical_resistance: reported_resistance * multiplier,
        reported_resistance,
    })
}

fn apply_resistor_instance_scaling(
    element_name: &str,
    quantity_label: &str,
    mut resistance: f64,
    instance_params: &[(String, f64)],
) -> Result<f64, SimulationError> {
    if let Some(scale) = instance_param(instance_params, &["SCALE"]) {
        if !scale.is_finite() || scale <= 0.0 {
            return Err(SimulationError::Circuit(format!(
                "Resistor '{}' has invalid SCALE={} (must be finite and > 0)",
                element_name, scale
            )));
        }
        resistance *= scale;
    }

    // A negative M is a negative conductance `M/R`, as in ngspice and
    // LTspice, the same element a negative R is.
    if let Some(mult) = instance_param(instance_params, &["M", "MULT"]) {
        if !mult.is_finite() || mult == 0.0 {
            return Err(SimulationError::Circuit(format!(
                "Resistor '{}' has invalid multiplicity M={} (must be finite and nonzero)",
                element_name, mult
            )));
        }
        resistance /= mult;
    }

    if resistance.is_infinite() && resistance.is_sign_positive() {
        return Ok(resistance);
    }

    if !resistance.is_finite() {
        return Err(SimulationError::Circuit(format!(
            "Resistor '{}' resolved to invalid {} {}",
            element_name, quantity_label, resistance
        )));
    }

    Ok(resistance)
}

fn resolve_level1_model_geometry_resistance(
    element_name: &str,
    model_def: &crate::netlist::ModelDef,
    instance_params: &[(String, f64)],
    eval_ctx: &ModelEvaluationContext<'_>,
    expression_dialect: crate::config::ExpressionDialect,
    spice_dialect: SpiceDialect,
) -> Result<Option<f64>, SimulationError> {
    let rsh = resolve_model_param(model_def, &["RSH", "SHEETRES", "SHEETR"], eval_ctx)?;
    let Some(rsh) = rsh.filter(|value| value.is_finite() && *value != 0.0) else {
        return Ok(None);
    };

    let squares = if let Some(nsq) =
        instance_param(instance_params, &["NRS", "NRSQ", "NSQ", "SQUARES"])
    {
        nsq
    } else if let Some(nsq) =
        resolve_model_param(model_def, &["NRS", "NRSQ", "NSQ", "SQUARES"], eval_ctx)?
    {
        nsq
    } else if let Some(l) = resolve_instance_or_model_param(
        instance_params,
        &["L", "LENGTH"],
        Some(model_def),
        &["L", "LENGTH"],
        eval_ctx,
    )?
    .or_else(|| (spice_dialect == SpiceDialect::Ngspice).then_some(10.0e-6))
    .filter(|value| value.is_finite() && *value != 0.0)
    {
        let w = resolve_instance_or_model_param(
            instance_params,
            &["W", "WIDTH"],
            Some(model_def),
            &["W", "WIDTH", "DEFW"],
            eval_ctx,
        )?
        .unwrap_or(10.0e-6);
        let (narrow, short) = if expression_dialect == crate::config::ExpressionDialect::Xyce {
            let narrow = resolve_model_param(model_def, &["NARROW"], eval_ctx)?.unwrap_or(0.0);
            (narrow, 0.0)
        } else {
            (
                resolve_model_param(model_def, NGSPICE_NARROW, eval_ctx)?.unwrap_or(0.0),
                resolve_model_param(model_def, NGSPICE_SHORT, eval_ctx)?.unwrap_or(0.0),
            )
        };
        let (l_eff, w_eff) = if expression_dialect == crate::config::ExpressionDialect::Xyce {
            // Xyce 7.10 defines no resistor-model SHORT parameter and uses
            // the same one-sided NARROW correction for both dimensions.
            (l - narrow, w - narrow)
        } else {
            // ngspice follows the SPICE3 two-sided etch corrections.
            (l - 2.0 * short, w - 2.0 * narrow)
        };
        if !l_eff.is_finite() || !w_eff.is_finite() || l_eff <= 0.0 || w_eff < 0.0 {
            return Err(SimulationError::Circuit(format!(
                "Resistor '{}' has invalid effective geometry (L={}, W={}, SHORT={}, NARROW={})",
                element_name, l, w, short, narrow
            )));
        }
        if w_eff == 0.0 {
            f64::INFINITY
        } else {
            l_eff / w_eff
        }
    } else {
        return Ok(None);
    };

    if !(squares.is_infinite() && squares.is_sign_positive())
        && (!squares.is_finite() || squares <= 0.0)
    {
        return Err(SimulationError::Circuit(format!(
            "Resistor '{}' has invalid number of squares {}",
            element_name, squares
        )));
    }

    Ok(Some(rsh * squares))
}

/// How one resistor's value is resolved: the model card it may name, the
/// instance overrides, the temperature the card is evaluated at, and the
/// dialect whose parameter semantics apply.
#[derive(Clone, Copy)]
pub(in crate::engine::builder) struct ResistorResolutionContext<'a> {
    pub model_name: Option<&'a str>,
    pub instance_params: &'a [(String, f64)],
    pub temperature_kelvin: f64,
    pub spice_dialect: SpiceDialect,
}

/// One model evaluation per physical instance. Electrical, thermal and noise
/// consumers share its resolved values and statistical samples.
pub(in crate::engine::builder) struct ResistorEvaluation<'a> {
    netlist: &'a ModelResolution<'a>,
    element_name: &'a str,
    context: ResistorResolutionContext<'a>,
    model_def: Option<&'a crate::netlist::ModelDef>,
    /// Filled by [`Self::new`] when building it has an effect, and otherwise
    /// by the first expression that reads it.
    eval_ctx: std::cell::OnceCell<ModelEvaluationContext<'a>>,
    temperature_celsius: f64,
    tnom_celsius: f64,
    model_level: Option<i32>,
}

impl<'a> ResistorEvaluation<'a> {
    pub(in crate::engine::builder) fn new(
        netlist: &'a ModelResolution<'a>,
        element_name: &'a str,
        context: ResistorResolutionContext<'a>,
    ) -> Result<Self, SimulationError> {
        let ResistorResolutionContext {
            model_name,
            instance_params,
            temperature_kelvin,
            ..
        } = context;
        let model_def = if let Some(model_name) = model_name {
            let model_def = netlist.exact_model(model_name).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "Resistor '{}' references unknown model '{}'",
                    element_name, model_name
                ))
            })?;
            ensure_model_type(
                "Resistor",
                element_name,
                model_name,
                model_def,
                &["R", "RES", "RESISTOR"],
            )?;
            Some(model_def)
        } else {
            None
        };

        // A card with no model reads a context only to evaluate a value
        // expression, and with no retained parameter expression to materialize
        // building one draws no statistical sample: most cards need none.
        let (eval_ctx, current_temp_c, tnom_c, resistor_level) =
            if model_def.is_none() && !netlist.params.has_retained_parameter_expressions() {
                (
                    std::cell::OnceCell::new(),
                    passive_instance_temperature_celsius(instance_params, temperature_kelvin),
                    netlist.options.tnom.unwrap_or(27.0),
                    None,
                )
            } else {
                let (eval_ctx, current_temp_c, tnom_c) = resolve_passive_eval_context(
                    netlist,
                    model_def,
                    instance_params,
                    temperature_kelvin,
                )?;
                let resistor_level = match (model_def, model_name) {
                    (Some(model_def), Some(model_name)) => Some(resolve_resistor_model_level(
                        element_name,
                        model_name,
                        model_def,
                        &eval_ctx,
                    )?),
                    _ => None,
                };
                (
                    std::cell::OnceCell::from(eval_ctx),
                    current_temp_c,
                    tnom_c,
                    resistor_level,
                )
            };

        Ok(Self {
            netlist,
            element_name,
            context,
            model_def,
            eval_ctx,
            temperature_celsius: current_temp_c,
            tnom_celsius: tnom_c,
            model_level: resistor_level,
        })
    }

    fn eval_ctx(&self) -> Result<&ModelEvaluationContext<'a>, SimulationError> {
        if let Some(context) = self.eval_ctx.get() {
            return Ok(context);
        }
        let context = modelless_passive_eval_context(
            self.netlist,
            self.temperature_celsius,
            self.tnom_celsius,
        )?;
        Ok(self.eval_ctx.get_or_init(|| context))
    }

    pub(in crate::engine::builder) fn effective_parameters(
        &self,
        value: f64,
        value_expr: Option<&str>,
    ) -> Result<ResolvedResistorParameters, SimulationError> {
        resolve_resistor_parameters(self, value, value_expr)
    }

    pub(in crate::engine::builder) fn small_signal_resistance(
        &self,
        dc_resistance: f64,
    ) -> Result<f64, SimulationError> {
        let params = self.context.instance_params;
        if let Some(ac) = resistor_ac_override(self.netlist, self.element_name, params)? {
            return Ok(ac);
        }
        if dc_resistance.is_nan() || dc_resistance == f64::NEG_INFINITY {
            return Err(SimulationError::Circuit(format!(
                "Resistor '{}' resolved to invalid small-signal resistance {}",
                self.element_name, dc_resistance
            )));
        }
        Ok(dc_resistance)
    }

    pub(in crate::engine::builder) fn thermal_state(
        &self,
    ) -> Result<Option<ThermalResistorState>, SimulationError> {
        resolve_resistor_thermal_state(self)
    }

    pub(in crate::engine::builder) fn noise_policy(
        &self,
    ) -> Result<crate::circuit::ResistorNoisePolicy, SimulationError> {
        let params = self.context.instance_params;
        // Ports specify NOISETEMP in kelvin. Native TEMP is an absolute
        // Celsius temperature. Keep it absolute even for a very hot ambient.
        // Preserve ngspice resnoise.c's TEMP_K + TNOM_C and the pre-existing
        // Xyce behavior on those explicit compatibility paths.
        let absolute_temperature = instance_param(params, &["NOISETEMP"]).or_else(|| {
            instance_param(params, &["TEMP"]).map(|c| {
                let kelvin = crate::constants::celsius_to_kelvin(c);
                match self.context.spice_dialect {
                    SpiceDialect::BestAvailable => kelvin,
                    SpiceDialect::Ngspice | SpiceDialect::Xyce => kelvin + self.tnom_celsius,
                }
            })
        });
        Ok(crate::circuit::ResistorNoisePolicy {
            enabled: instance_param(params, &["NOISY", "NOISE"]) != Some(0.),
            absolute_temperature,
            temperature_offset: if absolute_temperature.is_none() {
                instance_param(params, &["DTEMP"]).unwrap_or(0.)
            } else {
                0.
            },
            flicker: self.flicker_noise()?,
        })
    }

    pub(in crate::engine::builder) fn flicker_noise(
        &self,
    ) -> Result<Option<ResistorFlickerNoise>, SimulationError> {
        resolve_resistor_flicker_noise(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
/// Resistor parameters after `.PARAM`, model-card, and `.STEP` resolution.
pub struct ResolvedResistorParameters {
    pub resistance: f64,
    /// Value stored in the instance `R` parameter and reported by Xyce's
    /// `R:<name>` probe. Ordinary resistors retain their explicit, sampled,
    /// geometry-derived, or default base value before model multiplication,
    /// temperature correction, `SCALE`, and `M`. LEVEL=2 thermal resistors
    /// retain their nominal material value while `M` scales conductance.
    pub reported_resistance: f64,
    pub width: f64,
    pub tc1: f64,
    pub tc2: f64,
    pub temperature_celsius: f64,
    /// Resolved model nominal temperature after model-card TNOM precedence.
    pub tnom_celsius: f64,
}

/// Resolve the effective scalar parameters of a native resistor instance.
///
/// This is the canonical source for both circuit construction and device-
/// parameter reporting. In particular, Xyce resistor parameters which are
/// copied from a model remain live model values after a model-parameter STEP:
/// `W` inherits the model `DEFW` (then the Xyce 10 um default), `TC1` and
/// `TC2` inherit their model values (then zero), and `TEMP` inherits the
/// active circuit temperature when the instance has no override.
pub(in crate::engine::builder) fn resolve_resistor_effective_parameters(
    netlist: &ModelResolution<'_>,
    element_name: &str,
    value: f64,
    value_expr: Option<&str>,
    context: ResistorResolutionContext<'_>,
) -> Result<ResolvedResistorParameters, SimulationError> {
    ResistorEvaluation::new(netlist, element_name, context)?.effective_parameters(value, value_expr)
}

fn resolve_resistor_parameters(
    evaluation: &ResistorEvaluation<'_>,
    value: f64,
    value_expr: Option<&str>,
) -> Result<ResolvedResistorParameters, SimulationError> {
    let netlist = evaluation.netlist;
    let element_name = evaluation.element_name;
    let ResistorResolutionContext {
        model_name,
        instance_params,
        temperature_kelvin,
        spice_dialect,
    } = evaluation.context;
    let model_def = evaluation.model_def;
    let eval_ctx = || evaluation.eval_ctx();
    let current_temp_c = evaluation.temperature_celsius;
    let tnom_c = evaluation.tnom_celsius;
    let resistor_level = evaluation.model_level;
    let uses_xyce_default = resistor_uses_xyce_default_value(instance_params);

    let (mut resistance, mut reported_resistance) =
        if let (Some(2), Some(model_def), Some(model_name)) =
            (resistor_level, model_def, model_name)
        {
            if level2_requests_self_consistent_thermal_resistor(model_def, instance_params) {
                let resistance = resolve_level2_thermal_resistor_static_value(
                    element_name,
                    model_name,
                    model_def,
                    instance_params,
                    eval_ctx()?,
                )?;
                (Some(resistance), Some(resistance))
            } else {
                let resolved = resolve_level2_resistor_electrical_subset(
                    element_name,
                    model_name,
                    value,
                    value_expr,
                    model_def,
                    instance_params,
                    eval_ctx()?,
                )?;
                (
                    Some(resolved.electrical_resistance),
                    Some(resolved.reported_resistance),
                )
            }
        } else {
            let mut resistance = instance_param(instance_params, &["R", "VALUE"]);
            if resistance.is_none() && uses_xyce_default && model_def.is_none() {
                resistance = Some(1000.0);
            }
            if resistance.is_none()
                && !uses_xyce_default
                && (value.is_finite() || (value.is_infinite() && value.is_sign_positive()))
            {
                resistance = Some(value);
            }
            if resistance.is_none()
                && let Some(expr) = value_expr
            {
                resistance = Some(eval_ctx()?.evaluate(expr).map_err(|error| {
                    map_model_expression_error(error, |e| {
                        format!(
                            "Resistor '{}' value expression could not be resolved: {}",
                            element_name, e
                        )
                    })
                })?);
            }
            (resistance, None)
        };

    if let Some(model_def) = model_def {
        // Xyce's resistor model names its multiplier R and nothing else
        // (N_DEV_Resistor.C:254); the parser warns that Xyce ignores the
        // other spellings.
        let model_resistance_names: &[&str] = if spice_dialect == SpiceDialect::Xyce {
            &["R"]
        } else {
            &["R", "RES", "R0", "VALUE", "RESISTANCE"]
        };
        let model_resistance = resolve_model_param(model_def, model_resistance_names, eval_ctx()?)?;

        if resistor_level != Some(2) {
            let geometry_resistance = if resistance.is_none() {
                resolve_level1_model_geometry_resistance(
                    element_name,
                    model_def,
                    instance_params,
                    eval_ctx()?,
                    netlist.params.expression_dialect(),
                    spice_dialect,
                )?
            } else {
                None
            };

            match spice_dialect {
                SpiceDialect::Ngspice => {
                    // ngspice treats model R/RES as an absolute fallback:
                    // explicit instance R wins, followed by usable RSH geometry,
                    // then model R, then its 1 mOhm safety default.
                    if resistance.is_none() {
                        resistance = geometry_resistance.or(model_resistance).or(Some(1.0e-3));
                    }
                    reported_resistance = resistance;
                }
                SpiceDialect::BestAvailable => {
                    // LTspice and QSPICE multiply an explicit value by model R
                    // and build RSH geometry without it. A value-less card with
                    // no geometry they refuse ("Missing resistance value"), and
                    // ngspice then reads model R as the resistance. Follow them
                    // where they decide and ngspice where they refuse.
                    let instance_resistance = resistance;
                    resistance = match instance_resistance {
                        Some(value) => Some(value * model_resistance.unwrap_or(1.0)),
                        None => geometry_resistance.or(model_resistance).or(Some(1000.0)),
                    };
                    reported_resistance = instance_resistance.or(resistance);
                }
                SpiceDialect::Xyce => {
                    // Xyce: a value-less instance has a 1 kOhm base, and model R
                    // is a multiplier applied to explicit values and RSH geometry.
                    if resistance.is_none() {
                        resistance = Some(geometry_resistance.unwrap_or(1000.0));
                    }
                    // Xyce's instance `R` member is fixed here. Its model `R`
                    // is a separate electrical multiplier and must not alter
                    // the value returned by an `R:<name>` parameter probe.
                    reported_resistance = resistance;
                    let resistance_multiplier = model_resistance.unwrap_or(1.0);
                    resistance = resistance.map(|value| value * resistance_multiplier);
                }
            }
        }
    } else if resistance.is_none() && uses_xyce_default {
        resistance = Some(1000.0);
    }

    if reported_resistance.is_none() {
        reported_resistance = resistance;
    }

    let mut resolved = resistance.ok_or_else(|| {
        if model_name.is_some() {
            SimulationError::Circuit(format!(
                "Resistor '{}' model-based value could not be resolved",
                element_name
            ))
        } else {
            SimulationError::Circuit(format!(
                "Resistor '{}' has no valid resistance value",
                element_name
            ))
        }
    })?;
    let reported_resistance = reported_resistance.ok_or_else(|| {
        SimulationError::Circuit(format!(
            "Resistor '{}' has no reportable base resistance value",
            element_name
        ))
    })?;

    let reported_temp_c = instance_param(instance_params, &["TEMP"])
        .map(normalize_temperature_param_to_celsius)
        .unwrap_or_else(|| crate::constants::kelvin_to_celsius(temperature_kelvin));
    let width = if let Some(width) = instance_param(instance_params, &["W", "WIDTH"]) {
        width
    } else if let Some(model_def) = model_def {
        resolve_model_param(model_def, &["DEFW"], eval_ctx()?)?.unwrap_or(10.0e-6)
    } else {
        10.0e-6
    };
    let tc1 = if let Some(tc1) = instance_param(instance_params, &["TC1"]) {
        tc1
    } else if let Some(model_def) = model_def {
        resolve_model_param(model_def, &["TC1"], eval_ctx()?)?.unwrap_or(0.0)
    } else {
        0.0
    };
    let tc2 = if let Some(tc2) = instance_param(instance_params, &["TC2"]) {
        tc2
    } else if let Some(model_def) = model_def {
        resolve_model_param(model_def, &["TC2"], eval_ctx()?)?.unwrap_or(0.0)
    } else {
        0.0
    };
    for (name, value) in [
        ("W", width),
        ("TC1", tc1),
        ("TC2", tc2),
        ("TEMP", reported_temp_c),
        ("effective TEMP", current_temp_c),
        ("TNOM", tnom_c),
    ] {
        if !value.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Resistor '{}' resolved effective {} to non-finite value {}",
                element_name, name, value
            )));
        }
    }

    let tce = if let Some(tce) = instance_param(instance_params, &["TCE"]) {
        Some(tce)
    } else if let Some(model_def) = model_def {
        resolve_model_param(model_def, &["TCE"], eval_ctx()?)?
    } else {
        None
    };
    if let Some(tce) = tce {
        let temp_delta_c = current_temp_c - tnom_c;
        let scale = 1.01_f64.powf(tce * temp_delta_c);
        if !scale.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Resistor '{}' TCE temperature scaling produced non-finite resistance multiplier {}",
                element_name, scale
            )));
        }
        resolved *= scale;
    } else {
        // LTspice's `tc` polynomial continues past TC2 with TC3·dT³, ...
        let higher_orders = if instance_params.is_empty() {
            Vec::new()
        } else {
            (3..)
                .map_while(|order| {
                    let name = format!("TC{order}");
                    instance_param(instance_params, &[name.as_str()])
                })
                .collect::<Vec<_>>()
        };
        if let Some(value) = higher_orders.iter().find(|value| !value.is_finite()) {
            return Err(SimulationError::Circuit(format!(
                "Resistor '{element_name}' resolved a temperature coefficient to non-finite value {value}"
            )));
        }
        if tc1 != 0.0 || tc2 != 0.0 || higher_orders.iter().any(|value| *value != 0.0) {
            let temp_ctx =
                crate::analysis::TemperatureContext::from_celsius(current_temp_c, tnom_c);
            let dt = temp_ctx.delta_t;
            let higher = higher_orders
                .iter()
                .zip(3..)
                .map(|(coefficient, order)| coefficient * dt.powi(order))
                .sum::<f64>();
            resolved = crate::analysis::ResistorTempCoeffs::new(tc1, tc2)
                .scale_resistance(resolved, &temp_ctx)
                + resolved * higher;
        }
    }

    let resistance =
        apply_resistor_instance_scaling(element_name, "resistance", resolved, instance_params)?;
    Ok(ResolvedResistorParameters {
        resistance,
        reported_resistance,
        width,
        tc1,
        tc2,
        temperature_celsius: reported_temp_c,
        tnom_celsius: tnom_c,
    })
}

#[cfg(test)]
fn resolve_resistor_instance_value(
    netlist: &ModelResolution<'_>,
    element_name: &str,
    value: f64,
    value_expr: Option<&str>,
    context: ResistorResolutionContext<'_>,
) -> Result<f64, SimulationError> {
    let ResistorResolutionContext {
        model_name,
        instance_params,
        temperature_kelvin,
        spice_dialect,
    } = context;
    resolve_resistor_effective_parameters(
        netlist,
        element_name,
        value,
        value_expr,
        ResistorResolutionContext {
            model_name,
            instance_params,
            temperature_kelvin,
            spice_dialect,
        },
    )
    .map(|parameters| parameters.resistance)
}

pub(in crate::engine::builder) struct ResolvedBehavioralResistorPolicy {
    pub ac_resistance: Option<f64>,
    pub noise: crate::circuit::ResistorNoisePolicy,
    pub scale: f64,
    pub temperature_celsius: f64,
}

/// Resolve the state-independent policy which surrounds a
/// solution-dependent resistor's raw `R` expression. Supplying a unit base
/// resistance deliberately exercises the same model, temperature, and
/// multiplicity policy as a scalar instance: an explicit expression owns the
/// base resistance, while model `R`, the selected temperature law, and `1/M`
/// remain applicable.
pub(in crate::engine::builder) fn resolve_behavioral_resistor_policy(
    netlist: &ModelResolution<'_>,
    element_name: &str,
    context: ResistorResolutionContext<'_>,
) -> Result<ResolvedBehavioralResistorPolicy, SimulationError> {
    let evaluation = ResistorEvaluation::new(netlist, element_name, context)?;
    let scale = evaluation.effective_parameters(1.0, None)?.resistance;
    let params = evaluation.context.instance_params;
    let ac_resistance = resistor_ac_override(netlist, element_name, params)?;
    if let Some(ac) = ac_resistance
        && (!ac.is_finite() || !ac.recip().is_finite())
    {
        return Err(SimulationError::Circuit(format!(
            "Resistor '{element_name}' AC={ac} requires a finite nonzero resistance for a behavioral value"
        )));
    }
    Ok(ResolvedBehavioralResistorPolicy {
        ac_resistance,
        noise: evaluation.noise_policy()?,
        scale,
        temperature_celsius: evaluation.temperature_celsius,
    })
}

/// LTspice and QSPICE use AC=0 to select the ordinary resistance. Check
/// the resolved card value before scaling or choosing the branch topology.
fn resistor_ac_override(
    netlist: &Netlist,
    element_name: &str,
    instance_params: &[(String, f64)],
) -> Result<Option<f64>, SimulationError> {
    use crate::netlist::SpiceInputProfile;
    let Some(ac) = instance_param(instance_params, &["AC"]) else {
        return Ok(None);
    };
    if ac == 0.
        && matches!(
            netlist.ast_overlay().input_profile,
            SpiceInputProfile::Ltspice | SpiceInputProfile::Qspice
        )
    {
        return Ok(None);
    }
    apply_resistor_instance_scaling(element_name, "small-signal resistance", ac, instance_params)
        .map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve_resistor_from_source(source: &str, name: &str) -> (f64, Option<f64>) {
        resolve_resistor_from_source_at(source, name, crate::constants::TEMP_REFERENCE)
    }

    fn resolve_resistor_from_source_at(
        source: &str,
        name: &str,
        temperature_kelvin: f64,
    ) -> (f64, Option<f64>) {
        let netlist = crate::netlist::Netlist::parse(source).expect("test netlist parses");
        resolve_resistor_from_netlist_at(
            &netlist,
            name,
            temperature_kelvin,
            SpiceDialect::BestAvailable,
        )
    }

    fn resolve_xyce_resistor_from_source(source: &str, name: &str) -> f64 {
        let netlist = crate::netlist::Netlist::parse_with_options(
            source,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..crate::netlist::NetlistParseOptions::default()
            },
        )
        .expect("Xyce test netlist parses");
        resolve_resistor_from_netlist_at(
            &netlist,
            name,
            crate::constants::TEMP_REFERENCE,
            SpiceDialect::Xyce,
        )
        .0
    }

    fn resolve_ngspice_resistor_from_source(source: &str, name: &str) -> f64 {
        let netlist = crate::netlist::Netlist::parse(source).expect("ngspice test netlist parses");
        resolve_resistor_from_netlist_at(
            &netlist,
            name,
            crate::constants::TEMP_REFERENCE,
            SpiceDialect::Ngspice,
        )
        .0
    }

    fn resolve_resistor_from_netlist_at(
        netlist: &crate::netlist::Netlist,
        name: &str,
        temperature_kelvin: f64,
        spice_dialect: SpiceDialect,
    ) -> (f64, Option<f64>) {
        let element = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case(name))
            .expect("test resistor exists");

        let crate::netlist::ElementKind::Resistor {
            value,
            value_expr,
            model,
            instance_params,
            ..
        } = &element.kind
        else {
            panic!("test element is not a resistor");
        };

        let dc = resolve_resistor_instance_value(
            &ModelResolution::new(netlist, &NoAbort),
            &element.name,
            *value,
            value_expr.as_deref(),
            ResistorResolutionContext {
                model_name: model.as_deref(),
                instance_params,
                temperature_kelvin,
                spice_dialect,
            },
        )
        .expect("resistor resolves");
        let ac = resistor_ac_override(netlist, &element.name, instance_params)
            .expect("resistor AC value resolves");

        (dc, ac)
    }

    fn resolve_effective_parameters_from_source(
        source: &str,
        name: &str,
    ) -> ResolvedResistorParameters {
        let netlist = crate::netlist::Netlist::parse_with_options(
            source,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..crate::netlist::NetlistParseOptions::default()
            },
        )
        .expect("Xyce resistor parameter deck parses");
        let element = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case(name))
            .expect("test resistor exists");
        let crate::netlist::ElementKind::Resistor {
            value,
            value_expr,
            model,
            instance_params,
            ..
        } = &element.kind
        else {
            panic!("test element is not a resistor");
        };
        resolve_resistor_effective_parameters(
            &ModelResolution::new(&netlist, &NoAbort),
            &element.name,
            *value,
            value_expr.as_deref(),
            ResistorResolutionContext {
                model_name: model.as_deref(),
                instance_params,
                temperature_kelvin: crate::constants::celsius_to_kelvin(
                    netlist.options.temp.unwrap_or(27.0),
                ),
                spice_dialect: SpiceDialect::Xyce,
            },
        )
        .expect("effective resistor parameters resolve")
    }

    #[test]
    fn effective_parameter_accessor_uses_instance_model_and_global_precedence() {
        let model_inherited = resolve_effective_parameters_from_source(
            r#"model inherited resistor parameters
.options temp=35
R1 a 0 rm L=1000u
.model rm R (RSH=1 W=9u DEFW=4u TC1=2e-2 TC2=3e-4 TNOM=27)
.end
"#,
            "R1",
        );
        assert_eq!(model_inherited.width, 4e-6);
        assert_eq!(model_inherited.tc1, 2e-2);
        assert_eq!(model_inherited.tc2, 3e-4);
        assert_eq!(model_inherited.temperature_celsius, 35.0);

        let instance_overrides = resolve_effective_parameters_from_source(
            r#"instance resistor parameters win
.options temp=35
R1 a 0 rm L=1000u W=5u TC1=4e-2 TC2=6e-4 TEMP=31
.model rm R (RSH=1 DEFW=4u TC1=2e-2 TC2=3e-4 TNOM=27)
.end
"#,
            "R1",
        );
        assert!((instance_overrides.width - 5e-6).abs() < 1e-20);
        assert_eq!(instance_overrides.tc1, 4e-2);
        assert_eq!(instance_overrides.tc2, 6e-4);
        assert_eq!(instance_overrides.temperature_celsius, 31.0);

        let scalar_tc = resolve_effective_parameters_from_source(
            r#"scalar resistor temperature coefficients
.options temp=35
R1 a 0 1k rm TEMP=31 TC1=4e-2 TC2=6e-4
.model rm R (TC1=-2e-2 TC2=-3e-4 TNOM=27)
.end
"#,
            "R1",
        );
        let vector_tc = resolve_effective_parameters_from_source(
            r#"vector resistor temperature coefficients
.options temp=35
R1 a 0 1k rm TEMP=31 TC=4e-2,6e-4
.model rm R (TC1=-2e-2 TC2=-3e-4 TNOM=27)
.end
"#,
            "R1",
        );
        assert_eq!(vector_tc, scalar_tc);
        assert_eq!(vector_tc.tc1, 4e-2);
        assert_eq!(vector_tc.tc2, 6e-4);

        let defaults = resolve_effective_parameters_from_source(
            r#"default resistor report values
R1 a 0 1k
.end
"#,
            "R1",
        );
        assert_eq!(defaults.width, 10e-6);
        assert_eq!(defaults.tc1, 0.0);
        assert_eq!(defaults.tc2, 0.0);
        assert_eq!(defaults.temperature_celsius, 27.0);

        let dtemp = resolve_effective_parameters_from_source(
            r#"DTEMP changes resistance temperature, not reported TEMP
.options temp=35
R1 a 0 1k TC1=0.1 DTEMP=5
.end
"#,
            "R1",
        );
        assert_eq!(dtemp.temperature_celsius, 35.0);
        assert_eq!(dtemp.resistance, 2_300.0);
    }

    #[test]
    fn ordinary_reported_resistance_retains_base_instance_value() {
        let resolved = resolve_effective_parameters_from_source(
            r#"raw instance resistance remains the reported parameter
.options temp=37
R1 a 0 8 RMOD M=2
.model RMOD R (R=3 TC1=0.1 TNOM=27)
.end
"#,
            "R1",
        );

        // The electrical load is 8 * model-R(3) * temperature(2) / M(2).
        assert_eq!(resolved.resistance.to_bits(), 24.0_f64.to_bits());
        // Xyce's parameter map still points at the instance R member.
        assert_eq!(resolved.reported_resistance.to_bits(), 8.0_f64.to_bits());
    }

    #[test]
    fn thermal_level2_static_dc_scales_branch_once_and_supports_transient_state() {
        let source = r#"thermal resistor static boundary
V1 in 0 1
R1 in 0 RMOD L=2 A=1 M=2
.MODEL RMOD R (LEVEL=2 RESISTIVITY=1e-8 HEATCAPACITY=1)
.DC V1 1 1 1
.PRINT DC R1:R V(in) I(R1)
.END
"#;
        let resolved = resolve_effective_parameters_from_source(source, "R1");
        assert_eq!(resolved.resistance, 1.0e-8);
        assert_eq!(resolved.reported_resistance, 2.0e-8);

        let transient_source = source.replace(".DC V1 1 1 1", ".TRAN 1n 1u");
        let netlist = crate::netlist::Netlist::parse_with_options(
            &transient_source,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..crate::netlist::NetlistParseOptions::default()
            },
        )
        .expect("Xyce thermal transient boundary deck parses");
        let element = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("R1"))
            .expect("thermal resistor exists");
        let crate::netlist::ElementKind::Resistor {
            value,
            value_expr,
            model,
            instance_params,
            ..
        } = &element.kind
        else {
            panic!("thermal boundary fixture is not a resistor");
        };
        let resolved_transient = resolve_resistor_effective_parameters(
            &ModelResolution::new(&netlist, &NoAbort),
            &element.name,
            *value,
            value_expr.as_deref(),
            ResistorResolutionContext {
                model_name: model.as_deref(),
                instance_params,
                temperature_kelvin: crate::constants::TEMP_REFERENCE,
                spice_dialect: SpiceDialect::Xyce,
            },
        )
        .expect("transient thermal material resolves");
        assert_eq!(resolved_transient.resistance, 1.0e-8);
        assert_eq!(resolved_transient.reported_resistance, 2.0e-8);
        let state = ResistorEvaluation::new(
            &ModelResolution::new(&netlist, &NoAbort),
            "R1",
            ResistorResolutionContext {
                model_name: model.as_deref(),
                instance_params,
                temperature_kelvin: crate::constants::TEMP_REFERENCE,
                spice_dialect: SpiceDialect::Xyce,
            },
        )
        .expect("thermal model resolves")
        .thermal_state()
        .expect("transient thermal state resolves")
        .expect("thermal state is present");
        assert_eq!(state.length, 2.0);
        assert_eq!(state.area, 1.0);
        assert_eq!(state.multiplicity, 2.0);
    }

    #[test]
    fn resistor_tce_uses_xyce_percent_compounding_and_precedence() {
        let temperature_kelvin = crate::constants::celsius_to_kelvin(37.0);
        let expected_instance = 1.01_f64.powf(3.0 * 10.0);
        let expected_model = 1.01_f64.powf(4.0 * 10.0);
        let expected_override = 1.01_f64.powf(-6.0 * 10.0);

        let (instance_tce, _) = resolve_resistor_from_source_at(
            r#"instance TCE overrides polynomial TC
R1 a 0 1 TC1=1 TC2=2 TCE=3
.end
"#,
            "R1",
            temperature_kelvin,
        );
        assert!(
            (instance_tce - expected_instance).abs() < 1e-12,
            "instance TCE resistance {instance_tce}, expected {expected_instance}"
        );

        let (model_tce, _) = resolve_resistor_from_source_at(
            r#"model TCE overrides instance polynomial TC
R2 a 0 1 RMOD TC1=1 TC2=2
.model RMOD R (TCE=4)
.end
"#,
            "R2",
            temperature_kelvin,
        );
        assert!(
            (model_tce - expected_model).abs() < 1e-12,
            "model TCE resistance {model_tce}, expected {expected_model}"
        );

        let (instance_overrides_model, _) = resolve_resistor_from_source_at(
            r#"instance TCE overrides model TCE
R3 a 0 1 RMOD TCE=-6
.model RMOD R (TCE=4)
.end
"#,
            "R3",
            temperature_kelvin,
        );
        assert!(
            (instance_overrides_model - expected_override).abs() < 1e-12,
            "instance override TCE resistance {instance_overrides_model}, expected {expected_override}"
        );
    }

    #[test]
    fn rsh_geometry_subtracts_short_and_narrow_from_both_edges() {
        let (dc, ac) = resolve_resistor_from_source(
            r#"finite geometry
R1 n 0 rmod L=12u W=4u
.model rmod R RSH=1000 NARROW=1u SHORT=1u
.end
"#,
            "R1",
        );

        assert!((dc - 5_000.0).abs() < 1e-9, "resolved DC resistance {dc}");
        assert_eq!(ac, None);
    }

    #[test]
    fn rsh_geometry_with_zero_effective_width_is_open_in_dc() {
        let source = r#"res_array geometry
R3 4 0 rmodel1 L=11u W=2u ac=2.5k
.model rmodel1 R RSH=1000 NARROW=1u
.end
"#;

        let (dc, ac) = resolve_resistor_from_source(source, "R3");

        assert!(dc.is_infinite() && dc.is_sign_positive());
        assert_eq!(ac, Some(2_500.0));

        let netlist = crate::netlist::Netlist::parse(source).expect("test netlist parses");
        let circuit = crate::engine::Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");
        let resistor_idx = circuit
            .resistors
            .names
            .iter()
            .position(|resistor_name| resistor_name.eq_ignore_ascii_case("R3"))
            .expect("R3 stored");

        assert_eq!(circuit.resistors.conductances[resistor_idx], 0.0);
        assert_eq!(
            circuit.resistors.small_signal_conductance(resistor_idx),
            1.0 / 2_500.0
        );
    }

    #[test]
    fn direct_negative_resistance_is_valid_spice() {
        let (dc, ac) = resolve_resistor_from_source(
            r#"negative resistor
R1 a 0 -100
.end
"#,
            "R1",
        );

        assert_eq!(dc, -100.0);
        assert_eq!(ac, None);
    }

    #[test]
    fn direct_zero_resistance_resolves_for_branch_form_stamping() {
        let netlist = crate::netlist::Netlist::parse(
            r#"zero resistor
R1 a 0 0
.end
"#,
        )
        .expect("test netlist parses");
        let element = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("R1"))
            .expect("test resistor exists");
        let crate::netlist::ElementKind::Resistor {
            value,
            value_expr,
            model,
            instance_params,
            ..
        } = &element.kind
        else {
            panic!("test element is not a resistor");
        };

        let resolved = resolve_resistor_instance_value(
            &ModelResolution::new(&netlist, &NoAbort),
            &element.name,
            *value,
            value_expr.as_deref(),
            ResistorResolutionContext {
                model_name: model.as_deref(),
                instance_params,
                temperature_kelvin: crate::constants::TEMP_REFERENCE,
                spice_dialect: SpiceDialect::BestAvailable,
            },
        )
        .expect("zero-ohm resistor resolves before branch-form stamping");

        assert_eq!(resolved, 0.0);
    }

    #[test]
    fn xyce_value_less_resistors_default_to_one_kilohm() {
        let (plain, _) = resolve_resistor_from_source(
            r#"value-less resistor
R1 a 0
.end
"#,
            "R1",
        );
        assert_eq!(plain, 1000.0);

        let (level1, _) = resolve_resistor_from_source(
            r#"value-less level1 resistor
R2 a 0 rmod
.model rmod R RSH=1 LEVEL=1
.end
"#,
            "R2",
        );
        assert_eq!(level1, 1000.0);

        let (level2, _) = resolve_resistor_from_source(
            r#"value-less level2 resistor
R3 a 0 rmod
.model rmod R RSH=2 LEVEL=2
.end
"#,
            "R3",
        );
        assert_eq!(level2, 1000.0);
    }

    #[test]
    fn xyce_value_less_level1_modeled_resistor_multiplies_the_one_kilohm_default() {
        let model_r = resolve_xyce_resistor_from_source(
            r#"value-less modeled resistor
R1 a 0 rmod
.model rmod R R=2
.end
"#,
            "R1",
        );
        assert_eq!(model_r, 2000.0);
    }

    /// The default dialect against the four reference simulators, as the
    /// resistance each one reaches for the card (ngspice-46, Xyce 7.10,
    /// LTspice 26.1.1, QSPICE):
    ///
    /// | card                                   | ngspice | Xyce | LTspice | QSPICE  |
    /// |----------------------------------------|---------|------|---------|---------|
    /// | `R1 a 0 rmod`, `R=2k`                  | 2k      | 2M   | refused | refused |
    /// | `R1 a 0 rmod`, `RESISTANCE=2k`         | 2k      | 1k   | refused | refused |
    /// | `R1 a 0 rmod 3k`, `R=2`                | 3k      | 6k   | 6k      | 6k      |
    /// | `L=1000u W=1u`, `RSH=1 R=2`            | 1k      | 2k   | 1k      | 1k      |
    /// | `3k L=1000u W=1u`, `RSH=1 R=2`         | 3k      | 6k   | 6k      | 6k      |
    #[test]
    fn default_model_r_follows_ltspice_and_qspice_and_ngspice_where_they_refuse() {
        let cases = [
            ("R1 a 0 rmod", "R=2k", 2_000.0, 2_000_000.0),
            ("R1 a 0 rmod 3k", "R=2", 6_000.0, 6_000.0),
            ("R1 a 0 rmod L=1000u W=1u", "RSH=1 R=2", 1_000.0, 2_000.0),
            ("R1 a 0 rmod 3k L=1000u W=1u", "RSH=1 R=2", 6_000.0, 6_000.0),
        ];
        for (instance, model, default_expected, xyce_expected) in cases {
            let source = format!("model R\n{instance}\n.model rmod R {model}\n.end\n");
            let (default, _) = resolve_resistor_from_source(&source, "R1");
            assert!(
                (default - default_expected).abs() <= 1.0e-9 * default_expected,
                "default R={default} for {instance} / {model}"
            );
            let xyce = resolve_xyce_resistor_from_source(&source, "R1");
            assert!(
                (xyce - xyce_expected).abs() <= 1.0e-9 * xyce_expected,
                "Xyce R={xyce} for {instance} / {model}"
            );
        }

        for (model, expected) in [("RESISTANCE=2k", 2_000.0), ("RES=0.5", 0.5)] {
            let source = format!("model alias\nR1 a 0 rmod\n.model rmod R {model}\n.end\n");
            let (default, _) = resolve_resistor_from_source(&source, "R1");
            assert_eq!(default, expected, "default R for {model}");
        }
    }

    #[test]
    fn ngspice_level1_model_r_is_an_absolute_fallback() {
        let model_only = resolve_ngspice_resistor_from_source(
            r#"ngspice model default resistance
R1 a 0 rmod
.model rmod R R=2k
.end
"#,
            "R1",
        );
        assert_eq!(model_only, 2_000.0);

        let explicit_instance = resolve_ngspice_resistor_from_source(
            r#"ngspice explicit resistance wins over model default
R2 a 0 500 rmod
.model rmod R R=2k
.end
"#,
            "R2",
        );
        assert_eq!(explicit_instance, 500.0);

        let sheet_geometry = resolve_ngspice_resistor_from_source(
            r#"ngspice sheet geometry wins over model default
R3 a 0 rmod L=2 W=1
.model rmod R RSH=100 R=2k
.end
"#,
            "R3",
        );
        assert_eq!(sheet_geometry, 200.0);

        let safety_default = resolve_ngspice_resistor_from_source(
            r#"ngspice missing resistance safety default
R4 a 0 rmod
.model rmod R TC1=0
.end
"#,
            "R4",
        );
        assert_eq!(safety_default, 1.0e-3);
    }

    #[test]
    fn xyce_ignores_model_resistance_spellings_other_than_r() {
        // Xyce 7.10 warns "No model parameter RESISTANCE found for model RMOD
        // of type R, parameter ignored." and uses its 1 kOhm default.
        for model in ["RESISTANCE=2k", "RES=2k", "R0=2k", "VALUE=2k"] {
            let source = format!("model alias\nR1 a 0 rmod\n.model rmod R {model}\n.end\n");
            assert_eq!(
                resolve_xyce_resistor_from_source(&source, "R1"),
                1_000.0,
                "Xyce R for {model}"
            );
        }
    }

    #[test]
    fn xyce_level1_geometry_keeps_model_r_multiplier_path() {
        let source = r#"modeled resistor geometry with multiplier
R1 a 0 rmod L=2 W=1
.model rmod R RSH=100 R=2
.end
"#;
        assert_eq!(resolve_xyce_resistor_from_source(source, "R1"), 400.0);
        let (default, _) = resolve_resistor_from_source(source, "R1");
        assert_eq!(default, 200.0);
    }

    #[test]
    fn level1_geometry_follows_the_selected_simulator_dialect() {
        let source = r#"modeled resistor dialect geometry
R1 a 0 rmod L=12u W=4u
.model rmod R RSH=100 NARROW=1u SHORT=1u
.end
"#;

        let xyce = resolve_xyce_resistor_from_source(source, "R1");
        let (ngspice, _) = resolve_resistor_from_source(source, "R1");

        let xyce_expected = 100.0 * 11.0 / 3.0;
        let ngspice_expected = 100.0 * 10.0 / 2.0;
        assert!((xyce - xyce_expected).abs() < 1.0e-12, "Xyce R={xyce}");
        assert!(
            (ngspice - ngspice_expected).abs() < 1.0e-12,
            "ngspice R={ngspice}"
        );
    }
}
