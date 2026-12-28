use super::*;

/// Refuse, by name, an inductance that reads the circuit solution.
///
/// QSPICE and LTspice define an inductor that varies only by the flux it
/// links (`Flux=<expression>`, V = dFlux/dt, with x the inductor's current);
/// neither takes an inductance that reads a voltage or current. Xyce refuses
/// one, and ngspice reads it as L·di/dt. That reading and d(L·i)/dt differ
/// by i·dL/dt whenever L varies, so the card cannot say which it means, and
/// the flux form says both.
pub(in crate::engine::builder) fn refuse_solution_dependent_inductance(
    params: &crate::netlist::ParamContext,
    element_name: &str,
    expression: &str,
) -> Result<(), SimulationError> {
    let prepared = crate::netlist::expr::prepare_behavioral_expression(expression, params)
        .unwrap_or_else(|_| expression.to_string());
    let Some(probe) = crate::netlist::expr::parameter_expression_circuit_probe(&prepared) else {
        return Ok(());
    };
    Err(SimulationError::Circuit(format!(
        "Inductor '{element_name}': its inductance reads {}, which leaves L*di/dt and \
         d(L*i)/dt apart; write the flux it links instead, Flux=<expression>, with x the \
         current through the inductor",
        probe.reference
    )))
}

/// Resolve the effective inductance of a linear inductor instance.
///
/// Resolution order:
/// 1. Explicit instance value (`L1 a b 1m`, or `L=`/`VALUE=` named form)
/// 2. Model-card `L`/`IND` value for non-Xyce dialects
/// 3. Ngspice-compatible `NT` plus `LENGTH` and `DIA`/`CSECT` geometry
///
/// followed by the Xyce model-card `L` multiplier when enabled,
/// TC1/TC2 temperature scaling about the model's TNOM, and
/// instance scaling: `SCALE` multiplies the value, `M`/`MULT` parallel
/// multiplicity divides it (m parallel inductors of value L behave as L/m).
pub(in crate::engine::builder) fn resolve_inductor_instance_value(
    netlist: &ModelResolution<'_>,
    element_name: &str,
    value: f64,
    model_name: Option<&str>,
    instance_params: &[(String, f64)],
    temperature_kelvin: f64,
    spice_dialect: SpiceDialect,
) -> Result<f64, SimulationError> {
    let model_def = if let Some(model_name) = model_name {
        let model_def = netlist.exact_model(model_name).ok_or_else(|| {
            SimulationError::Circuit(format!(
                "Inductor '{}' references unknown model '{}'",
                element_name, model_name
            ))
        })?;
        ensure_model_type(
            "Inductor",
            element_name,
            model_name,
            model_def,
            &["L", "IND", "INDUCTOR"],
        )?;
        Some(model_def)
    } else {
        None
    };

    if spice_dialect == SpiceDialect::Xyce
        && let Some((model_def, unsupported)) = model_def.and_then(|model_def| {
            first_model_param_name(model_def, &["NT", "LENGTH", "DIA", "CSECT", "MU"])
                .map(|unsupported| (model_def, unsupported))
        })
    {
        return Err(SimulationError::unsupported_capability(
            "device.inductor.geometry_model_parameter",
            format!(
                "Inductor '{}' model '{}' parameter '{}' is not supported by Xyce linear-inductor models; Xyce requires an instance L value and treats model L as a multiplier",
                element_name, model_def.name, unsupported
            ),
        ));
    }

    let (eval_ctx, current_temp_c, tnom_c) =
        resolve_passive_eval_context(netlist, model_def, instance_params, temperature_kelvin)?;

    let mut inductance = instance_param(instance_params, &["L", "IND", "VALUE"]);
    // Only NaN denotes an omitted positional value; preserve invalid explicit
    // values so a model default cannot silently replace the authored input.
    if inductance.is_none() && !value.is_nan() {
        inductance = Some(value);
    }

    let mut xyce_model_multiplier = 1.0;
    if let Some(model_def) = model_def {
        if spice_dialect == SpiceDialect::Xyce {
            xyce_model_multiplier =
                resolve_model_param(model_def, &["L"], &eval_ctx)?.unwrap_or(1.0);
        } else if inductance.is_none() {
            inductance =
                resolve_model_param(model_def, &["L", "IND", "VALUE", "INDUCTANCE"], &eval_ctx)?;
            if inductance.is_none() {
                inductance = synthesize_ngspice_geometry_inductance(
                    element_name,
                    model_def,
                    instance_params,
                    &eval_ctx,
                )?;
            }
        }

        if inductance.is_none() {
            let requirement = if spice_dialect == SpiceDialect::Xyce {
                "requires an instance L/IND value; Xyce model L is only a multiplier"
            } else {
                "requires an L/IND value or a complete NT/LENGTH/DIA-or-CSECT geometry"
            };
            return Err(SimulationError::Circuit(format!(
                "Inductor '{}' model '{}' {requirement}",
                element_name,
                model_name.unwrap_or_default()
            )));
        }
    }

    let mut resolved = inductance.ok_or_else(|| {
        SimulationError::Circuit(format!(
            "Inductor '{}' has no valid inductance value",
            element_name
        ))
    })?;

    resolved *= xyce_model_multiplier;

    let tc1 = match instance_param(instance_params, &["TC1"]) {
        Some(value) => value,
        None => match model_def {
            Some(model_def) => resolve_model_param(model_def, &["TC1"], &eval_ctx)?.unwrap_or(0.0),
            None => 0.0,
        },
    };
    let tc2 = match instance_param(instance_params, &["TC2"]) {
        Some(value) => value,
        None => match model_def {
            Some(model_def) => resolve_model_param(model_def, &["TC2"], &eval_ctx)?.unwrap_or(0.0),
            None => 0.0,
        },
    };
    if tc1 != 0.0 || tc2 != 0.0 {
        let dt = current_temp_c - tnom_c;
        let authored = resolved;
        resolved *= 1.0 + tc1 * dt + tc2 * dt * dt;
        // An authored negative inductance is honored; one its temperature
        // coefficients carry through zero is a model extrapolated past its
        // range and is refused, as for capacitors.
        if authored * resolved < 0.0 {
            return Err(SimulationError::ParameterDomain(format!(
                "Inductor '{element_name}' resolved to {} inductance {resolved:e} at {current_temp_c} C: \
                 its temperature coefficients (TC1={tc1}, TC2={tc2}, TNOM={tnom_c} C) carry the authored {authored:e} through zero",
                if resolved < 0.0 {
                    "negative"
                } else {
                    "positive"
                }
            )));
        }
    }

    let scale = instance_param(instance_params, &["SCALE"]);
    if let Some(scale) = scale
        && (!scale.is_finite() || scale <= 0.0)
    {
        return Err(SimulationError::Circuit(format!(
            "Inductor '{}' has invalid SCALE={} (must be finite and > 0)",
            element_name, scale
        )));
    }

    let mult = instance_param(instance_params, &["M", "MULT"]);
    if let Some(mult) = mult
        && (!mult.is_finite() || mult <= 0.0)
    {
        return Err(SimulationError::Circuit(format!(
            "Inductor '{}' has invalid multiplicity M={} (must be finite and > 0)",
            element_name, mult
        )));
    }
    resolved = crate::netlist::PassiveScaleDirections::scaled_value(resolved, scale, mult, false);

    // A zero produced from a nonzero base may be arithmetic underflow. It
    // cannot establish a physical boundary for one-sided sensitivity trials.
    if !resolved.is_finite() || (resolved == 0.0 && inductance != Some(0.0)) {
        return Err(SimulationError::Circuit(format!(
            "Inductor '{}' resolved to invalid inductance {}",
            element_name, resolved
        )));
    }
    // A negative inductance is a valid circuit element, as in ngspice
    // (indsetup.c/indtemp.c check no sign). An authored zero is a short: the
    // branch equation V = L dI/dt becomes V = 0 with its current still an
    // unknown, which is what ngspice 46 computes in DC, AC and transient and
    // what Spectre does with l=0. The builder says so when it adds one.
    Ok(resolved)
}

fn first_model_param_name<'a>(
    model_def: &'a crate::netlist::ModelDef,
    names: &[&str],
) -> Option<&'a str> {
    model_def
        .params
        .iter()
        .map(|(name, _)| name.as_str())
        .chain(model_def.expr_params.iter().map(|(name, _)| name.as_str()))
        .chain(
            model_def
                .string_params
                .iter()
                .map(|(name, _)| name.as_str()),
        )
        .chain(
            model_def
                .string_vector_params
                .iter()
                .map(|(name, _)| name.as_str()),
        )
        .chain(
            model_def
                .real_vector_params
                .iter()
                .map(|(name, _)| name.as_str()),
        )
        .chain(
            model_def
                .real_vector_expr_params
                .iter()
                .map(|(name, _)| name.as_str()),
        )
        .chain(
            model_def
                .integer_vector_params
                .iter()
                .map(|(name, _)| name.as_str()),
        )
        .find(|name| {
            names
                .iter()
                .any(|candidate| name.eq_ignore_ascii_case(candidate))
        })
}

/// Ngspice 46 section 3.3.11 geometry synthesis for a linear inductor.
///
/// The model owns magnetic geometry. `NT` is the one geometry parameter that
/// may be overridden on the instance. `DIA` takes precedence over `CSECT`, and
/// the long-solenoid value is multiplied by the same Lundin/Nagaoka correction
/// used by ngspice for finite-length coils.
fn synthesize_ngspice_geometry_inductance(
    element_name: &str,
    model_def: &crate::netlist::ModelDef,
    instance_params: &[(String, f64)],
    eval_ctx: &ModelEvaluationContext<'_>,
) -> Result<Option<f64>, SimulationError> {
    let model_turns = resolve_model_param(model_def, &["NT"], eval_ctx)?;
    let length = resolve_model_param(model_def, &["LENGTH"], eval_ctx)?;
    let diameter = resolve_model_param(model_def, &["DIA"], eval_ctx)?;
    // DIA has semantic precedence, so an unused lower-precedence CSECT
    // expression must not make an otherwise valid model fail resolution.
    let cross_section = if diameter.is_none() {
        resolve_model_param(model_def, &["CSECT"], eval_ctx)?
    } else {
        None
    };
    let permeability = resolve_model_param(model_def, &["MU"], eval_ctx)?;
    let turns = instance_param(instance_params, &["NT"]).or(model_turns);

    let any_geometry = turns.is_some()
        || length.is_some()
        || diameter.is_some()
        || cross_section.is_some()
        || permeability.is_some();
    if !any_geometry {
        return Ok(None);
    }

    let require_positive = |name: &str, value: Option<f64>| {
        let value = value.ok_or_else(|| {
            SimulationError::Circuit(format!(
                "Inductor '{element_name}' geometry model '{}' is missing {name}",
                model_def.name
            ))
        })?;
        if !value.is_finite() || value <= 0.0 {
            return Err(SimulationError::Circuit(format!(
                "Inductor '{element_name}' geometry parameter {name} must be finite and positive, got {value}"
            )));
        }
        Ok(value)
    };

    let turns = require_positive("NT", turns)?;
    let length = require_positive("LENGTH", length)?;
    let permeability = require_positive("MU", Some(permeability.unwrap_or(1.0)))?;
    let area = if let Some(diameter) = diameter {
        let diameter = require_positive("DIA", Some(diameter))?;
        std::f64::consts::PI * diameter * diameter / 4.0
    } else {
        require_positive("CSECT", cross_section)?
    };
    if !area.is_finite() || area <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "Inductor '{element_name}' geometry produced invalid cross-sectional area {area}"
        )));
    }

    const VACUUM_PERMEABILITY: f64 = 4.0e-7 * std::f64::consts::PI;
    let correction = ngspice_lundin_correction(length, area);
    let inductance =
        permeability * VACUUM_PERMEABILITY * turns * turns * (area / length) * correction;
    if !inductance.is_finite() || inductance <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "Inductor '{element_name}' geometry produced invalid inductance {inductance}"
        )));
    }
    Ok(Some(inductance))
}

/// Nagaoka coefficient using the Lundin approximation implemented by ngspice.
/// Ngspice deliberately disables the correction for
/// sub-micrometre length or sub-square-micrometre area.
fn ngspice_lundin_correction(length: f64, cross_section: f64) -> f64 {
    if cross_section < 1.0e-12 || length < 1.0e-6 {
        return 1.0;
    }
    let aspect = 2.0 * (cross_section / std::f64::consts::PI).sqrt() / length;
    let aspect_squared = aspect * aspect;
    let aspect_fourth = aspect_squared * aspect_squared;
    if aspect < 1.0 {
        let numerator = 1.0 + 0.383_901 * aspect_squared + 0.017_108 * aspect_fourth;
        let denominator = 1.0 + 0.258_952 * aspect_squared;
        numerator / denominator - 4.0 * aspect / (3.0 * std::f64::consts::PI)
    } else {
        let inverse_squared = 1.0 / aspect_squared;
        let inverse_fourth = 1.0 / aspect_fourth;
        let numerator = (2.0 * std::f64::consts::LN_2 + aspect.ln() - 0.5)
            * (1.0 + 0.383_901 * inverse_squared + 0.017_108 * inverse_fourth);
        let denominator = 1.0 + 0.258_952 * inverse_squared;
        let correction = 0.093_842 * inverse_squared + 0.002_029 * inverse_fourth
            - 0.000_801 * inverse_squared * inverse_fourth;
        2.0 * (numerator / denominator + correction) / (std::f64::consts::PI * aspect)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve_inductor_from_source(source: &str, name: &str) -> f64 {
        let netlist = crate::netlist::Netlist::parse(source).expect("test netlist parses");
        let element = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case(name))
            .expect("test inductor exists");

        let crate::netlist::ElementKind::Inductor {
            value,
            model,
            instance_params,
            ..
        } = &element.kind
        else {
            panic!("test element is not an inductor");
        };

        resolve_inductor_instance_value(
            &ModelResolution::new(&netlist, &NoAbort),
            &element.name,
            *value,
            model.as_deref(),
            instance_params,
            crate::constants::TEMP_REFERENCE,
            SpiceDialect::Ngspice,
        )
        .expect("inductor resolves")
    }

    fn resolve_inductor_from_source_with_dialect(
        source: &str,
        name: &str,
        spice_dialect: SpiceDialect,
    ) -> Result<f64, SimulationError> {
        let netlist = crate::netlist::Netlist::parse(source).expect("test netlist parses");
        let element = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case(name))
            .expect("test inductor exists");

        let crate::netlist::ElementKind::Inductor {
            value,
            model,
            instance_params,
            ..
        } = &element.kind
        else {
            panic!("test element is not an inductor");
        };

        resolve_inductor_instance_value(
            &ModelResolution::new(&netlist, &NoAbort),
            &element.name,
            *value,
            model.as_deref(),
            instance_params,
            crate::constants::TEMP_REFERENCE,
            spice_dialect,
        )
    }

    /// As for capacitors: an authored negative inductance is honored, and a
    /// positive one that TC1 carries through zero (1m with TC1=-0.01 is
    /// -0.73m at 200 C) is refused.
    #[test]
    fn temperature_scaling_through_zero_is_refused_but_authored_negatives_are_kept() {
        let error = resolve_inductor_from_source_with_dialect(
            "tc flip\nL1 a 0 lmod temp=200\n.model lmod L L=1m TC1=-0.01 TNOM=27\n.end\n",
            "L1",
            SpiceDialect::Ngspice,
        )
        .expect_err("a TC that flips the sign is refused");
        let SimulationError::ParameterDomain(message) = &error else {
            panic!("{error:?}");
        };
        assert!(message.contains("negative inductance"), "{message}");

        let kept = resolve_inductor_from_source(
            "authored negative\nL1 a 0 lmod temp=127\n.model lmod L L=-1m TC1=1e-3 TNOM=27\n.end\n",
            "L1",
        );
        assert!((kept - -1.1e-3).abs() < 1e-15, "resolved {kept}");
    }

    #[test]
    fn plain_value_passes_through() {
        let l = resolve_inductor_from_source("plain ind\nL1 a 0 10m\n.end\n", "L1");
        assert!((l - 10e-3).abs() < 1e-15, "resolved {l}");
    }

    #[test]
    fn multiplicity_divides_inductance() {
        let l = resolve_inductor_from_source("m ind\nL1 a 0 10m m=5\n.end\n", "L1");
        assert!((l - 2e-3).abs() < 1e-15, "resolved {l}");
    }

    #[test]
    fn model_card_value_and_tc_apply() {
        let l = resolve_inductor_from_source(
            "model ind\nL1 a 0 lmod temp=77\n.model lmod L L=1m TC1=2e-4\n.end\n",
            "L1",
        );
        let expected = 1e-3 * (1.0 + 2e-4 * 50.0);
        assert!(
            ((l - expected) / expected).abs() < 1e-12,
            "resolved {l}, expected {expected}"
        );
    }

    #[test]
    fn ngspice_and_best_available_cross_section_geometry_match_the_lundin_oracle() {
        let source = "ngspice finite solenoid\n\
                      L1 a 0 imod\n\
                      .model imod L CSECT=126.7u LENGTH=1.69m NT=17 MU=1\n\
                      .end\n";

        // Independent evaluation of ngspice 46 equation 3.17 plus the
        // source-published Lundin coefficient for this geometry.
        const ORACLE_HENRIES: f64 = 6.714_481_731_512_433e-6;
        for dialect in [SpiceDialect::Ngspice, SpiceDialect::BestAvailable] {
            let inductance = resolve_inductor_from_source_with_dialect(source, "L1", dialect)
                .expect("geometry inductor resolves");
            assert!(
                ((inductance - ORACLE_HENRIES) / ORACLE_HENRIES).abs() < 2.0e-15,
                "dialect {dialect:?}: resolved {inductance:.17e}, oracle {ORACLE_HENRIES:.17e}"
            );
        }
    }

    #[test]
    fn ngspice_diameter_geometry_honors_precedence_turns_scaling_and_temperature() {
        let inductance = resolve_inductor_from_source(
            "ngspice diameter solenoid\n\
             L1 a 0 imod NT=34 SCALE=2 M=4 TEMP=77\n\
             .model imod L DIA=12.7m CSECT=1p LENGTH=1.27m NT=17 MU=1 TC1=1m TNOM=27\n\
             .end\n",
            "L1",
        );

        // DIA wins over CSECT. Doubling turns multiplies L by four, SCALE/M
        // contributes one half, and the 50 C temperature delta contributes
        // 1.05, for a net factor of 2.1 over the ngspice diameter oracle.
        const ORACLE_HENRIES: f64 = 7.365_272_776_620_191_5e-6 * 2.1;
        assert!(
            ((inductance - ORACLE_HENRIES) / ORACLE_HENRIES).abs() < 2.0e-15,
            "resolved {inductance:.17e}, oracle {ORACLE_HENRIES:.17e}"
        );
    }

    #[test]
    fn ngspice_long_coil_uses_the_small_aspect_lundin_branch() {
        let inductance = resolve_inductor_from_source(
            "ngspice long solenoid\n\
             L1 a 0 imod\n\
             .model imod L DIA=1m LENGTH=10m NT=10\n\
             .end\n",
            "L1",
        );
        const ORACLE_HENRIES: f64 = 9.463_042_342_513_863e-9;
        assert!(
            ((inductance - ORACLE_HENRIES) / ORACLE_HENRIES).abs() < 2.0e-15,
            "resolved {inductance:.17e}, oracle {ORACLE_HENRIES:.17e}"
        );
    }

    #[test]
    fn incomplete_or_invalid_geometry_fails_closed() {
        for (label, model, expected) in [
            ("missing length", "NT=10 CSECT=1u", "missing LENGTH"),
            ("missing area", "NT=10 LENGTH=1m", "missing CSECT"),
            (
                "invalid turns",
                "NT=0 LENGTH=1m CSECT=1u",
                "NT must be finite and positive",
            ),
            (
                "invalid permeability",
                "NT=10 LENGTH=1m CSECT=1u MU=-1",
                "MU must be finite and positive",
            ),
        ] {
            let source = format!("{label}\nL1 a 0 imod\n.model imod L {model}\n.end\n");
            let error =
                resolve_inductor_from_source_with_dialect(&source, "L1", SpiceDialect::Ngspice)
                    .expect_err("malformed geometry must be rejected");
            assert!(
                error.to_string().contains(expected),
                "{label}: expected '{expected}' in {error}"
            );
        }
    }

    #[test]
    fn xyce_model_l_multiplies_explicit_inductance() {
        let l = resolve_inductor_from_source_with_dialect(
            "xyce ind\nL1 a 0 lmod 10m temp=90 m=4\n.model lmod L L=2 TC1=0.010 TC2=0.926e-4\n.end\n",
            "L1",
            SpiceDialect::Xyce,
        )
        .expect("inductor resolves");
        let expected = 10e-3 * 2.0 * (1.0 + 0.010 * 63.0 + 0.926e-4 * 63.0 * 63.0) / 4.0;
        assert!(
            ((l - expected) / expected).abs() < 1e-12,
            "resolved {l}, expected {expected}"
        );
    }

    #[test]
    fn xyce_geometry_model_without_instance_value_is_rejected() {
        assert_xyce_geometry_model_params_are_rejected(false);
    }

    #[test]
    fn xyce_geometry_model_with_instance_value_is_rejected() {
        assert_xyce_geometry_model_params_are_rejected(true);
    }

    fn assert_xyce_geometry_model_params_are_rejected(with_instance_value: bool) {
        for (name, assignment) in [
            ("NT", "NT={10}"),
            ("LENGTH", "LENGTH=1m"),
            ("DIA", "DIA=1m"),
            ("CSECT", "CSECT=1u"),
            ("MU", "MU=2"),
        ] {
            let instance_value = if with_instance_value { " 1m" } else { "" };
            let source = format!(
                "xyce geometry rejection\nL1 a 0 lmod{instance_value}\n.model lmod L L=2 {assignment}\n.end\n"
            );
            let error =
                resolve_inductor_from_source_with_dialect(&source, "L1", SpiceDialect::Xyce)
                    .expect_err("Xyce linear inductors do not support ngspice geometry parameters");
            let message = error.to_string();
            assert!(
                message.contains(name)
                    && message.contains("not supported by Xyce linear-inductor models"),
                "unexpected {name} error: {message}"
            );
        }
    }

    #[test]
    fn xyce_model_l_without_instance_value_stays_invalid() {
        let error = resolve_inductor_from_source_with_dialect(
            "xyce missing ind\nL1 a 0 lmod\n.model lmod L L=2\n.end\n",
            "L1",
            SpiceDialect::Xyce,
        )
        .expect_err("Xyce inductor model L is a multiplier, not a replacement value");

        assert!(
            error
                .to_string()
                .contains("requires an instance L/IND value"),
            "unexpected error: {error}"
        );
    }
}
