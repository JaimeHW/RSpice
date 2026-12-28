use super::*;

/// Xyce's default capacitor age-degradation coefficient.
///
/// Applied when a Xyce-dialect capacitor model omits the parameter. Public
/// because it is part of the documented dialect contract: a caller comparing
/// against Xyce needs the same constant rather than a transcribed copy that
/// can silently drift.
pub const XYCE_DEFAULT_CAPACITOR_AGE_DEGRADATION: f64 = 0.0233;

/// Resolve the effective capacitance of a capacitor instance.
///
/// Resolution order mirrors ngspice's CAP model (`capsetup.c`/`captemp.c`):
/// 1. Explicit instance value (`C1 a b 1u`, or `C=`/`VALUE=` named form)
/// 2. Model-card `C`/`CAP` value
/// 3. Geometric form from sheet capacitance:
///    `C = CJ*(W-NARROW)*(L-SHORT) + 2*CJSW*((W-NARROW)+(L-SHORT))`
///
/// followed, for Xyce, by instance AGE/D degradation; TC1/TC2 temperature
/// scaling about the model's TNOM; and
/// instance scaling: `SCALE` multiplies the value, `M`/`MULT` parallel
/// multiplicity multiplies the value (m parallel capacitors add).
pub(in crate::engine::builder) fn resolve_capacitor_instance_value(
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
                "Capacitor '{}' references unknown model '{}'",
                element_name, model_name
            ))
        })?;
        ensure_model_type(
            "Capacitor",
            element_name,
            model_name,
            model_def,
            &["C", "CAP", "CAPACITOR"],
        )?;
        Some(model_def)
    } else {
        None
    };

    let (eval_ctx, current_temp_c, tnom_c) =
        resolve_passive_eval_context(netlist, model_def, instance_params, temperature_kelvin)?;

    let mut capacitance = instance_param(instance_params, &["C", "CAP", "VALUE"]);
    // NaN is the parser's omitted-value sentinel. Other invalid explicit
    // values must reach validation instead of selecting a model fallback.
    let explicit_capacitance_given = capacitance.is_some() || !value.is_nan();
    if capacitance.is_none() && !value.is_nan() {
        capacitance = Some(value);
    }

    let mut xyce_model_multiplier = 1.0;
    if let Some(model_def) = model_def {
        if spice_dialect == SpiceDialect::Xyce {
            xyce_model_multiplier =
                resolve_model_param(model_def, &["C"], &eval_ctx)?.unwrap_or(1.0);
            if capacitance.is_none() {
                let cj = resolve_model_param(model_def, &["CJ"], &eval_ctx)?.unwrap_or(0.0);
                let cjsw = resolve_model_param(model_def, &["CJSW"], &eval_ctx)?.unwrap_or(0.0);

                let length = instance_param(instance_params, &["L"]).ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Capacitor '{}' model '{}' requires L when using Xyce semiconductor capacitor geometry",
                        element_name,
                        model_name.unwrap_or_default()
                    ))
                })?;
                let width = resolve_instance_or_model_param(
                    instance_params,
                    &["W"],
                    Some(model_def),
                    &["DEFW"],
                    &eval_ctx,
                )?
                .unwrap_or(1.0e-6);
                let narrow = resolve_model_param(model_def, &["NARROW"], &eval_ctx)?.unwrap_or(0.0);

                let w_eff = width - narrow;
                let l_eff = length - narrow;
                if !w_eff.is_finite() || !l_eff.is_finite() || w_eff <= 0.0 || l_eff <= 0.0 {
                    return Err(SimulationError::Circuit(format!(
                        "Capacitor '{}' has invalid Xyce effective geometry (W={}, L={}, NARROW={})",
                        element_name, width, length, narrow
                    )));
                }

                capacitance = Some(cj * l_eff * w_eff + 2.0 * cjsw * (l_eff + w_eff));
            }
        } else {
            if capacitance.is_none() {
                capacitance = resolve_model_param(
                    model_def,
                    &["C", "CAP", "VALUE", "CAPACITANCE"],
                    &eval_ctx,
                )?;
            }

            if capacitance.is_none() {
                let cj = resolve_model_param(model_def, &["CJ", "CJA"], &eval_ctx)?.ok_or_else(
                    || {
                        SimulationError::Circuit(format!(
                            "Capacitor '{}' model '{}' requires C/CAP or CJ with geometry",
                            element_name,
                            model_name.unwrap_or_default()
                        ))
                    },
                )?;
                let cjsw =
                    resolve_model_param(model_def, &["CJSW", "CJP"], &eval_ctx)?.unwrap_or(0.0);

                let width = resolve_instance_or_model_param(
                    instance_params,
                    &["W", "WIDTH"],
                    Some(model_def),
                    &["W", "WIDTH", "DEFW"],
                    &eval_ctx,
                )?
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Capacitor '{}' model '{}' requires W/WIDTH (or DEFW) when using CJ",
                        element_name,
                        model_name.unwrap_or_default()
                    ))
                })?;
                let length = resolve_instance_or_model_param(
                    instance_params,
                    &["L", "LENGTH"],
                    Some(model_def),
                    &["L", "LENGTH", "DEFL"],
                    &eval_ctx,
                )?
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Capacitor '{}' model '{}' requires L/LENGTH (or DEFL) when using CJ",
                        element_name,
                        model_name.unwrap_or_default()
                    ))
                })?;
                let narrow = resolve_model_param(model_def, &["NARROW"], &eval_ctx)?.unwrap_or(0.0);
                let short = resolve_model_param(model_def, &["SHORT"], &eval_ctx)?.unwrap_or(0.0);

                let w_eff = width - narrow;
                let l_eff = length - short;
                if !w_eff.is_finite() || !l_eff.is_finite() || w_eff <= 0.0 || l_eff <= 0.0 {
                    return Err(SimulationError::Circuit(format!(
                        "Capacitor '{}' has invalid effective geometry (W={}, L={}, NARROW={}, SHORT={})",
                        element_name, width, length, narrow, short
                    )));
                }

                capacitance = Some(cj * w_eff * l_eff + 2.0 * cjsw * (w_eff + l_eff));
            }
        }
    }

    let mut resolved = capacitance.ok_or_else(|| {
        if model_name.is_some() {
            SimulationError::Circuit(format!(
                "Capacitor '{}' model-based value could not be resolved",
                element_name
            ))
        } else {
            SimulationError::Circuit(format!(
                "Capacitor '{}' has no valid capacitance value",
                element_name
            ))
        }
    })?;
    let unscaled = resolved;

    if spice_dialect == SpiceDialect::Xyce {
        let age = instance_param(instance_params, &["AGE"]);
        let degradation = instance_param(instance_params, &["D"])
            .unwrap_or(XYCE_DEFAULT_CAPACITOR_AGE_DEGRADATION);
        if !degradation.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Capacitor '{}' has non-finite Xyce aging coefficient D={}",
                element_name, degradation
            )));
        }
        if let Some(age) = age {
            if !explicit_capacitance_given {
                return Err(SimulationError::Circuit(format!(
                    "Capacitor '{}' specifies AGE but has no explicit C instance value",
                    element_name
                )));
            }
            if !age.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "Capacitor '{}' has non-finite Xyce AGE={}",
                    element_name, age
                )));
            }
            if age >= 1.0 {
                resolved *= 1.0 - degradation * age.log10();
            }
        }
    }

    resolved *= xyce_model_multiplier;

    let tc1 =
        resolve_instance_or_model_param(instance_params, &["TC1"], model_def, &["TC1"], &eval_ctx)?
            .unwrap_or(0.0);
    let tc2 =
        resolve_instance_or_model_param(instance_params, &["TC2"], model_def, &["TC2"], &eval_ctx)?
            .unwrap_or(0.0);
    if tc1 != 0.0 || tc2 != 0.0 {
        let temp_ctx = crate::analysis::TemperatureContext::from_celsius(current_temp_c, tnom_c);
        let coeffs = crate::analysis::temperature::CapacitorTempCoeffs { tc1, tc2 };
        resolved = coeffs.scale_capacitance(resolved, &temp_ctx);
    }
    // An authored negative capacitance is honored (below). A capacitor that
    // its temperature or aging coefficients carry through zero is a model
    // extrapolated past its range, not a design choice: refuse it here
    // rather than let it put a right-half-plane pole into the circuit.
    let authored = unscaled * xyce_model_multiplier;
    if authored * resolved < 0.0 {
        return Err(SimulationError::ParameterDomain(format!(
            "Capacitor '{element_name}' resolved to {} capacitance {resolved:e} at {current_temp_c} C: \
             its temperature or aging coefficients (TC1={tc1}, TC2={tc2}, TNOM={tnom_c} C) carry the authored {authored:e} through zero",
            if resolved < 0.0 {
                "negative"
            } else {
                "positive"
            }
        )));
    }

    let scale = instance_param(instance_params, &["SCALE"]);
    if let Some(scale) = scale
        && (!scale.is_finite() || scale <= 0.0)
    {
        return Err(SimulationError::Circuit(format!(
            "Capacitor '{}' has invalid SCALE={} (must be finite and > 0)",
            element_name, scale
        )));
    }

    let mult = instance_param(instance_params, &["M", "MULT"]);
    if let Some(mult) = mult
        && (!mult.is_finite() || mult <= 0.0)
    {
        return Err(SimulationError::Circuit(format!(
            "Capacitor '{}' has invalid multiplicity M={} (must be finite and > 0)",
            element_name, mult
        )));
    }
    resolved = crate::netlist::PassiveScaleDirections::scaled_value(resolved, scale, mult, true);

    // A negative capacitance is a valid circuit element: ngspice, HSPICE and
    // Spectre all stamp it (capsetup.c/captemp.c check no sign), and fitted
    // macromodels and vector-fitted RLC networks depend on it.
    if !resolved.is_finite() {
        return Err(SimulationError::Circuit(format!(
            "Capacitor '{}' resolved to invalid capacitance {}",
            element_name, resolved
        )));
    }

    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve_capacitor_from_source(source: &str, name: &str) -> f64 {
        resolve_capacitor_from_source_with_dialect(source, name, SpiceDialect::Ngspice)
    }

    fn resolve_capacitor_from_source_with_dialect(
        source: &str,
        name: &str,
        spice_dialect: SpiceDialect,
    ) -> f64 {
        try_resolve_capacitor_from_source(source, name, spice_dialect).expect("capacitor resolves")
    }

    fn try_resolve_capacitor_from_source(
        source: &str,
        name: &str,
        spice_dialect: SpiceDialect,
    ) -> Result<f64, SimulationError> {
        let netlist = crate::netlist::Netlist::parse(source).expect("test netlist parses");
        let element = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case(name))
            .expect("test capacitor exists");

        let crate::netlist::ElementKind::Capacitor {
            value,
            model,
            instance_params,
            ..
        } = &element.kind
        else {
            panic!("test element is not a capacitor");
        };

        resolve_capacitor_instance_value(
            &ModelResolution::new(&netlist, &NoAbort),
            &element.name,
            *value,
            model.as_deref(),
            instance_params,
            crate::constants::TEMP_REFERENCE,
            spice_dialect,
        )
    }

    /// An authored negative capacitance is honored, with or without
    /// temperature coefficients that keep its sign; a positive one that
    /// TC1 carries through zero at the run temperature is refused (1p with
    /// TC1=-0.01 is -0.73p at 200 C).
    #[test]
    fn temperature_scaling_through_zero_is_refused_but_authored_negatives_are_kept() {
        let error = try_resolve_capacitor_from_source(
            "tc flip\nC1 a 0 cmod temp=200\n.model cmod C C=1p TC1=-0.01 TNOM=27\n.end\n",
            "C1",
            SpiceDialect::Ngspice,
        )
        .expect_err("a TC that flips the sign is refused");
        let SimulationError::ParameterDomain(message) = &error else {
            panic!("{error:?}");
        };
        assert!(message.contains("negative capacitance"), "{message}");
        assert!(message.contains("TC1=-0.01"), "{message}");

        let kept = resolve_capacitor_from_source(
            "authored negative\nC1 a 0 cmod temp=127\n.model cmod C C=-1p TC1=1e-3 TNOM=27\n.end\n",
            "C1",
        );
        assert!((kept - -1.1e-12).abs() < 1e-24, "resolved {kept}");
    }

    #[test]
    fn plain_value_passes_through() {
        let c = resolve_capacitor_from_source("plain cap\nC1 a 0 2.2u\n.end\n", "C1");
        assert!((c - 2.2e-6).abs() < 1e-18, "resolved {c}");
    }

    #[test]
    fn multiplicity_multiplies_capacitance() {
        let c = resolve_capacitor_from_source("m cap\nC1 a 0 1u m=4\n.end\n", "C1");
        assert!((c - 4.0e-6).abs() < 1e-18, "resolved {c}");
    }

    #[test]
    fn model_geometry_matches_ngspice_cap_formula() {
        // C = CJ*(W-NARROW)*(L-SHORT) + 2*CJSW*((W-NARROW)+(L-SHORT))
        //   = 1e-3*(9u)*(19u) + 2*1e-9*(9u+19u) = 171e-12 + 56e-15
        let c = resolve_capacitor_from_source(
            "geom cap\nC1 a 0 cmod W=10u L=20u\n.model cmod C CJ=1e-3 CJSW=1e-9 NARROW=1u SHORT=1u\n.end\n",
            "C1",
        );
        let expected = 1e-3 * 9e-6 * 19e-6 + 2.0 * 1e-9 * (9e-6 + 19e-6);
        assert!(
            ((c - expected) / expected).abs() < 1e-12,
            "resolved {c}, expected {expected}"
        );
    }

    #[test]
    fn tc_scaling_applies_about_tnom() {
        // 27C nominal run temperature equals TNOM here, so pick an explicit
        // instance temperature to exercise the polynomial.
        let c = resolve_capacitor_from_source(
            "tc cap\nC1 a 0 cmod temp=127\n.model cmod C C=1u TC1=1e-3 TC2=1e-6\n.end\n",
            "C1",
        );
        let dt = 100.0;
        let expected = 1e-6 * (1.0 + 1e-3 * dt + 1e-6 * dt * dt);
        assert!(
            ((c - expected) / expected).abs() < 1e-12,
            "resolved {c}, expected {expected}"
        );
    }

    #[test]
    fn high_instance_temp_is_celsius_not_kelvin() {
        let c = resolve_capacitor_from_source(
            "hot cap\nC1 a 0 cmod 1u temp=727\n.model cmod C TC1=1.77m TC2=-0.63u\n.end\n",
            "C1",
        );
        let dt = 700.0;
        let expected = 1e-6 * (1.0 + 1.77e-3 * dt - 0.63e-6 * dt * dt);
        assert!(
            ((c - expected) / expected).abs() < 1e-12,
            "resolved {c}, expected {expected}"
        );
    }

    #[test]
    fn xyce_capacitor_dtemp_grid_matches_absolute_temp_and_temp_outranks_dtemp() {
        for (dtemp, temp, expected) in [
            (600.0, 627.0, 1.8352e-6),
            (700.0, 727.0, 1.9303e-6),
            (800.0, 827.0, 2.0128e-6),
        ] {
            let owner = format!(
                "owner\nC1 a 0 CAP1 1u DTEMP={dtemp}\n.model CAP1 C (TC1=1.77m TC2=-0.63u)\n.options temp=27\n.end\n"
            );
            let reference = format!(
                "reference\nC1 a 0 CAP1 1u TEMP={temp}\n.model CAP1 C (TC1=1.77m TC2=-0.63u)\n.end\n"
            );
            let conflicting = format!(
                "precedence\nC1 a 0 CAP1 1u TEMP={temp} DTEMP=100\n.model CAP1 C (TC1=1.77m TC2=-0.63u)\n.end\n"
            );
            let owner_value =
                resolve_capacitor_from_source_with_dialect(&owner, "C1", SpiceDialect::Xyce);
            let reference_value =
                resolve_capacitor_from_source_with_dialect(&reference, "C1", SpiceDialect::Xyce);
            let conflicting_value =
                resolve_capacitor_from_source_with_dialect(&conflicting, "C1", SpiceDialect::Xyce);
            assert_eq!(owner_value.to_bits(), reference_value.to_bits());
            assert_eq!(reference_value.to_bits(), conflicting_value.to_bits());
            assert!(
                (owner_value - expected).abs() < 1e-18,
                "DTEMP={dtemp}: resolved {owner_value}, expected {expected}"
            );
        }
    }

    #[test]
    fn xyce_semiconductor_geometry_uses_model_c_as_multiplier() {
        let netlist = crate::netlist::Netlist::parse(
            "xyce geom cap\nC1 a 0 cmod L=20u W=1u\n.model cmod C CJ=1 C=2\n.end\n",
        )
        .expect("test netlist parses");
        let element = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("C1"))
            .expect("test capacitor exists");
        let crate::netlist::ElementKind::Capacitor {
            value,
            model,
            instance_params,
            ..
        } = &element.kind
        else {
            panic!("test element is not a capacitor");
        };

        let c = resolve_capacitor_instance_value(
            &ModelResolution::new(&netlist, &NoAbort),
            &element.name,
            *value,
            model.as_deref(),
            instance_params,
            crate::constants::TEMP_REFERENCE,
            SpiceDialect::Xyce,
        )
        .expect("capacitor resolves");
        let expected = 1.0 * 20.0e-6 * 1.0e-6 * 2.0;
        assert!((c - expected).abs() < 1e-18, "resolved {c}");
    }

    #[test]
    fn xyce_age_degradation_precedes_model_temperature_and_multiplicity_scaling() {
        let netlist = crate::netlist::Netlist::parse(
            "aged cap\n\
             C1 a 0 cmod 4u AGE=87600 D=0.0233 TC1=0.01 TEMP=37 M=2\n\
             .model cmod C C=3 TNOM=27\n\
             .end\n",
        )
        .expect("aged capacitor parses");
        let element = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("C1"))
            .expect("aged capacitor exists");
        let crate::netlist::ElementKind::Capacitor {
            value,
            model,
            instance_params,
            ..
        } = &element.kind
        else {
            panic!("test element is not a capacitor");
        };

        let resolved = resolve_capacitor_instance_value(
            &ModelResolution::new(&netlist, &NoAbort),
            &element.name,
            *value,
            model.as_deref(),
            instance_params,
            crate::constants::TEMP_REFERENCE,
            SpiceDialect::Xyce,
        )
        .expect("aged capacitor resolves");
        let age_factor = 1.0 - 0.0233 * 87600.0_f64.log10();
        let expected = 4e-6 * age_factor * 3.0 * (1.0 + 0.01 * 10.0) * 2.0;
        assert!(
            ((resolved - expected) / expected).abs() < 1e-12,
            "resolved {resolved}, expected {expected}"
        );

        let circuit = Engine::new(crate::engine::SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..crate::engine::SimulationConfig::default()
        })
        .build_circuit(&netlist)
        .expect("aged capacitor circuit builds");
        let capacitors = circuit.capacitor_storage();
        let index = capacitors
            .names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("C1"))
            .expect("aged capacitor reaches circuit storage");
        assert_eq!(
            capacitors.capacitances[index].to_bits(),
            expected.to_bits(),
            "the Xyce-resolved aged capacitance must be the value stamped at runtime"
        );
    }

    #[test]
    fn xyce_age_requires_an_explicit_capacitance() {
        let netlist = crate::netlist::Netlist::parse(
            "invalid aged geometry cap\n\
             C1 a 0 cmod L=2u W=3u AGE=100\n\
             .model cmod C CJ=1\n\
             .end\n",
        )
        .expect("aged geometry capacitor parses");
        let element = &netlist.elements[0];
        let crate::netlist::ElementKind::Capacitor {
            value,
            model,
            instance_params,
            ..
        } = &element.kind
        else {
            panic!("test element is not a capacitor");
        };

        let error = resolve_capacitor_instance_value(
            &ModelResolution::new(&netlist, &NoAbort),
            &element.name,
            *value,
            model.as_deref(),
            instance_params,
            crate::constants::TEMP_REFERENCE,
            SpiceDialect::Xyce,
        )
        .expect_err("AGE without explicit C must fail");
        assert!(error.to_string().contains("no explicit C"), "{error}");
    }
}
