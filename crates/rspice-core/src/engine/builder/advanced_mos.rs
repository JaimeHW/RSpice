//! Advanced native MOS-family builders used by circuit construction.

use super::*;
use crate::numerics::scaled_product::ScaledProduct;

/// Everything a device builder needs about the model card behind an element:
/// which model to look up, its resolved numeric parameters, the instance
/// overrides, the parameters whose expressions are still deferred, the
/// temperature the card is evaluated at, and whether `DEVICE VOLTLIM` leaves
/// the device's voltage limiting on.
#[derive(Clone, Copy)]
pub(super) struct DeviceModelContext<'a> {
    pub model_key: &'a str,
    pub params_map: &'a HashMap<String, f64>,
    pub instance_params: &'a [(String, f64)],
    pub deferred_params: &'a [(String, String)],
    pub temperature: BsimTemperature,
    pub voltage_limiting: bool,
}

#[derive(Clone, Copy)]
pub(super) struct BsimTemperature {
    pub(super) kelvin: Value,
    noise_offset: Option<Value>,
}

impl BsimTemperature {
    fn apply_to_last_resistor(self, circuit: &mut CircuitData) {
        match self.noise_offset {
            Some(0.0) => {}
            Some(offset) => circuit.set_last_resistor_noise_temperature_offset(offset),
            None => circuit.set_last_resistor_absolute_noise_temperature(self.kelvin),
        }
    }

    /// Fixed diffusion resistors share their device's noise temperature.
    /// Zero omits the prime node. An unrepresentable lead must never short it.
    fn diffusion_nodes(
        self,
        circuit: &mut CircuitData,
        name: &str,
        mut nodes: [crate::NodeId; 2],
        resistances: [Option<Value>; 2],
    ) -> Result<[crate::NodeId; 2], SimulationError> {
        for ((node, side), resistance) in nodes.iter_mut().zip(["d", "s"]).zip(resistances) {
            let r = resistance.ok_or_else(|| SimulationError::Circuit(format!(
                "MOSFET '{name}': resolved R{side} series resistance and conductance must be finite and positive"
            )))?;
            if r > 0.0 {
                let prime = circuit.get_or_create_node(&format!("{name}.__{side}int"));
                circuit.resistors.add_device_series(
                    name,
                    format!("{name}.__r{side}"),
                    *node,
                    prime,
                    r,
                );
                self.apply_to_last_resistor(circuit);
                *node = prime;
            }
        }
        Ok(nodes)
    }
}

/// Preserve ordinary model arithmetic. Keep an extended binary exponent
/// if a sheet product overflows or loses precision before division by M.
pub(super) fn scaled_mos_series_resistance(
    resistance: Value,
    scale: Value,
    multiplicity: Value,
) -> Option<Value> {
    if resistance == 0.0 || scale == 0.0 {
        return Some(0.0);
    }
    let product = resistance * scale;
    if product.is_normal() {
        return checked_resistance(product / multiplicity);
    }
    scaled_resistance(
        ScaledProduct::ONE.multiply(resistance).multiply(scale),
        multiplicity,
    )
}

fn checked_resistance(r: Value) -> Option<Value> {
    (r.is_finite() && r > 0.0 && r.recip().is_finite()).then_some(r)
}

fn scaled_resistance(product: ScaledProduct, multiplier: Value) -> Option<Value> {
    checked_resistance(product.without_factor(multiplier).value())
}

fn bsim_sheet_resistance(sheet: Value, squares: Value, multiplier: Value) -> Option<Value> {
    if sheet <= 0.0 || squares <= 0.0 {
        return Some(0.0);
    }
    scaled_mos_series_resistance(sheet, squares, multiplier)
}

fn bsim_fixed_resistance(conductance: Value, multiplier: Value) -> Option<Value> {
    if conductance == 0.0 {
        return Some(0.0);
    }
    let g = conductance * multiplier;
    (g > 0.0 && g.is_finite() && g.recip().is_finite()).then(|| g.recip())
}

impl Engine {
    // Xyce honors instance TEMP ahead of DTEMP. Keep the other dialects'
    // circuit-temperature behavior (ngspice BSIM4 reads DTEMP but ignores it).
    pub(super) fn bsim_temperature(
        &self,
        name: &str,
        level: i32,
        params: &[(String, Value)],
    ) -> Result<BsimTemperature, SimulationError> {
        let mut kelvin = self.config.temperature;
        let mut noise_offset = Some(0.0);
        if self.config.spice_dialect == SpiceDialect::Xyce && matches!(level, 9 | 10 | 14 | 49 | 54)
        {
            let offset = instance_param(params, &["DTEMP"]).unwrap_or(0.0);
            if let Some(temp) = instance_param(params, &["TEMP"]) {
                kelvin = crate::constants::celsius_to_kelvin(temp);
                noise_offset = None;
            } else {
                kelvin += offset;
                noise_offset = Some(offset);
            }
            if !kelvin.is_finite() || kelvin <= 0.0 {
                return Err(SimulationError::Circuit(format!(
                    "MOSFET '{name}' TEMP/DTEMP gives an invalid temperature {kelvin} K"
                )));
            }
        }
        Ok(BsimTemperature {
            kelvin,
            noise_offset,
        })
    }

    /// Build and register a BSIMSOI dynamic-depletion (level 56) instance.
    ///
    /// Node topology (b3soiddset.c:975-1037):
    /// - 4-terminal `m d g s e`: floating body. An internal body node
    ///   `<name>.__body.internal` is allocated; `bodyMod = 0`, `float = 1`.
    /// - 5-terminal `m d g s e p`: body tie. With `rbody == rbsh == 0`, the
    ///   external `p` node *is* the body node (`bodyMod = 2`). Otherwise, an
    ///   internal body node sits behind the body-contact resistor (`bodyMod = 1`).
    ///
    /// Positive `RSH * NRD/NRS` allocates drain/source prime nodes connected by
    /// ordinary linear resistors. Positive `RTH0` with `SHMOD=1` allocates the
    /// BSIMSOI self-heating temperature-rise node.
    pub(super) fn build_b3soi_dd(
        circuit: &mut CircuitData,
        element: &crate::netlist::Element,
        mos_type: crate::netlist::MosType,
        model: DeviceModelContext<'_>,
    ) -> Result<(), SimulationError> {
        let DeviceModelContext {
            model_key,
            params_map,
            instance_params,
            deferred_params,
            temperature,
            voltage_limiting,
        } = model;
        use crate::device::mosfet::b3soi::dd::temp::{B3SoiDdGeometry, B3SoiDdSized};
        use crate::device::{B3SoiDd, B3SoiDdModel, B3SoiDdNodes, BodyMode};

        let is_pmos = matches!(mos_type, crate::netlist::MosType::Pmos);
        let temp_k = temperature.kelvin;
        let multiplier = native_mos_instance_multiplier(&element.name, "B3SOIDD", instance_params)?;

        // ngspice TNOM defaults to 27C; the model card may override it (Celsius).
        let tnom_c = params_map.get("TNOM").copied().unwrap_or(27.0);
        let tnom_k = crate::constants::celsius_to_kelvin(tnom_c);

        let model = std::sync::Arc::new(
            B3SoiDdModel::try_from_params(params_map, is_pmos, tnom_k).map_err(|err| {
                SimulationError::Circuit(format!(
                    "MOSFET '{}': native B3SOIDD model '{model_key}': {err}",
                    element.name
                ))
            })?,
        );

        let node_drain_external = circuit.get_or_create_node(&element.nodes[0]);
        let node_gate_external = circuit.get_or_create_node(&element.nodes[1]);
        let node_source_external = circuit.get_or_create_node(&element.nodes[2]);
        let node_e = circuit.get_or_create_node(&element.nodes[3]);

        let ideal_body_tie = model.rbody == 0.0 && model.rbsh == 0.0;
        let (node_body, node_p, body_mode) = if element.nodes.len() > 4 {
            let p = circuit.get_or_create_node(&element.nodes[4]);
            if ideal_body_tie {
                // Ideal body tie: P is the body node.
                (p, p, BodyMode::TiedIdeal)
            } else {
                // Nonideal body tie: an internal body node sits behind the
                // body-contact resistor; P remains the external contact.
                let body = circuit.get_or_create_node(&format!("{}.__body.internal", element.name));
                (body, p, BodyMode::TiedResistive)
            }
        } else {
            // Floating body: allocate an internal body node.
            let body = circuit.get_or_create_node(&format!("{}.__body.internal", element.name));
            (body, 0, BodyMode::Floating)
        };

        // Instance geometry (W/L plus optional area/perimeter/squares).
        let l = bsimsoi_instance_length(params_map, instance_params);
        let w = bsimsoi_instance_width(params_map, instance_params);
        let geom = B3SoiDdGeometry {
            l,
            w,
            drain_area: instance_param(instance_params, &["AD"]).unwrap_or(0.0),
            source_area: instance_param(instance_params, &["AS"]).unwrap_or(0.0),
            drain_squares: instance_param(instance_params, &["NRD"]).unwrap_or(1.0),
            source_squares: instance_param(instance_params, &["NRS"]).unwrap_or(1.0),
            drain_perimeter: instance_param(instance_params, &["PD"]).unwrap_or(0.0),
            source_perimeter: instance_param(instance_params, &["PS"]).unwrap_or(0.0),
            body_squares: instance_param(instance_params, &["NRB"]).unwrap_or(1.0),
            rth0: instance_param(instance_params, &["RTH0"]).unwrap_or(model.rth0),
            cth0: instance_param(instance_params, &["CTH0"]).unwrap_or(model.cth0),
            nseg: instance_param(instance_params, &["NSEG"]).unwrap_or(1.0),
            frbody: instance_param(instance_params, &["FRBODY"]).unwrap_or(1.0),
        };

        let node_gate = match model.rgate_mod {
            1 => {
                let gate_prime = circuit.get_or_create_node(&format!("{}.__gint", element.name));
                let sized = B3SoiDdSized::new(&model, &geom, temp_k).map_err(|err| {
                    SimulationError::Circuit(format!(
                        "MOSFET '{}': native B3SOIDD gate resistance: {err}",
                        element.name
                    ))
                })?;
                if sized.grgeltd.is_finite() && sized.grgeltd > 0.0 {
                    circuit.resistors.add_device_series(
                        &element.name,
                        format!("{}.__rg", element.name),
                        node_gate_external,
                        gate_prime,
                        1.0 / (sized.grgeltd * multiplier),
                    );
                    temperature.apply_to_last_resistor(circuit);
                }
                gate_prime
            }
            2 => circuit.get_or_create_node(&format!("{}.__gint", element.name)),
            _ => node_gate_external,
        };

        let [node_drain, node_source] = temperature.diffusion_nodes(
            circuit,
            &element.name,
            [node_drain_external, node_source_external],
            [geom.drain_squares, geom.source_squares]
                .map(|n| bsim_sheet_resistance(model.sheet_resistance, n, multiplier)),
        )?;
        let node_temp = if model.sh_mod == 1 && geom.rth0 != 0.0 {
            circuit.get_or_create_node(&format!("{}.__temp.internal", element.name))
        } else {
            0
        };
        let instance_ic = Self::native_b3soi_instance_ic(
            circuit,
            &element.name,
            "B3SOIDD",
            instance_params,
            deferred_params,
            node_drain,
            node_gate_external,
            node_source,
            node_body,
            node_e,
            node_p,
        )?;

        let mut device = B3SoiDd::new(
            element.name.clone(),
            B3SoiDdNodes {
                node_drain,
                node_gate_external,
                node_gate,
                node_source,
                node_e,
                node_body,
                node_p,
                node_temp,
            },
            body_mode,
            model,
            geom,
            temp_k,
        )
        .map_err(SimulationError::Circuit)?;
        device.multiplier = multiplier;
        device.set_instance_ic(instance_ic);
        device.set_initially_off(
            instance_param(instance_params, &["OFF"]).is_some_and(|off| off != 0.0),
        );
        device.set_voltage_limiting_enabled(voltage_limiting);

        // DEBUG=-1 runs the device without dynamic charges (ngspice debugMod).
        if let Some(debug) =
            native_b3soi_debug_mod(&element.name, "B3SOIDD", instance_params, deferred_params)?
        {
            device.set_debug_mod(debug);
        }
        circuit.b3soi.add(device);
        Ok(())
    }

    /// Build and register a BSIMSOI fully-depleted (level 55) instance.
    ///
    /// Node topology (b3soifdset.c): FD never solves the body as a circuit node.
    /// - 4-terminal `m d g s e`: floating body, `bNode = 0` — no internal node is
    ///   created (the body voltage is pinned to `Vbs0eff` in the load).
    /// - 5-terminal `m d g s e b`: body contact present. The external `b` node is
    ///   read for the initial guess but the load still pins `Vbs = Vbs0eff`.
    ///
    /// Positive `RSH * NRD/NRS` allocates drain/source prime nodes connected by
    /// ordinary linear resistors. Self-heating allocates an internal
    /// temperature-rise node when `SHMOD=1` and `RTH0` is nonzero.
    pub(super) fn build_b3soi_fd(
        circuit: &mut CircuitData,
        element: &crate::netlist::Element,
        mos_type: crate::netlist::MosType,
        spice_dialect: crate::config::SpiceDialect,
        model: DeviceModelContext<'_>,
    ) -> Result<(), SimulationError> {
        let DeviceModelContext {
            model_key,
            params_map,
            instance_params,
            deferred_params,
            temperature,
            voltage_limiting,
        } = model;
        use crate::device::B3SoiFd;
        use crate::device::B3SoiFdModel;
        use crate::device::mosfet::b3soi::fd::BodyMode;
        use crate::device::mosfet::b3soi::fd::temp::B3SoiFdGeometry;

        let is_pmos = matches!(mos_type, crate::netlist::MosType::Pmos);
        let temp_k = temperature.kelvin;
        let multiplier = native_mos_instance_multiplier(&element.name, "B3SOIFD", instance_params)?;
        let tnom_c = params_map.get("TNOM").copied().unwrap_or(27.0);
        let tnom_k = crate::constants::celsius_to_kelvin(tnom_c);

        let mut model =
            B3SoiFdModel::try_from_params(params_map, is_pmos, tnom_k).map_err(|err| {
                SimulationError::Circuit(format!(
                    "MOSFET '{}': native B3SOIFD model '{model_key}': {err}",
                    element.name
                ))
            })?;
        model.set_xyce_compatibility(spice_dialect == crate::config::SpiceDialect::Xyce);
        let model = std::sync::Arc::new(model);

        let node_drain_external = circuit.get_or_create_node(&element.nodes[0]);
        let node_gate = circuit.get_or_create_node(&element.nodes[1]);
        let node_source_external = circuit.get_or_create_node(&element.nodes[2]);
        let node_e = circuit.get_or_create_node(&element.nodes[3]);

        let (node_body, body_mode) = if element.nodes.len() > 4 {
            // Body contact: read its node for the initial guess only.
            let b = circuit.get_or_create_node(&element.nodes[4]);
            (b, BodyMode::TiedIdeal)
        } else {
            // Floating body: FD allocates no body node.
            (0, BodyMode::Floating)
        };

        let l = bsimsoi_instance_length(params_map, instance_params);
        let w = bsimsoi_instance_width(params_map, instance_params);
        let geom = B3SoiFdGeometry {
            l,
            w,
            drain_area: instance_param(instance_params, &["AD"]).unwrap_or(0.0),
            source_area: instance_param(instance_params, &["AS"]).unwrap_or(0.0),
            drain_squares: instance_param(instance_params, &["NRD"]).unwrap_or(1.0),
            source_squares: instance_param(instance_params, &["NRS"]).unwrap_or(1.0),
            drain_perimeter: instance_param(instance_params, &["PD"]).unwrap_or(0.0),
            source_perimeter: instance_param(instance_params, &["PS"]).unwrap_or(0.0),
            body_squares: instance_param(instance_params, &["NRB"]).unwrap_or(1.0),
            rth0: instance_param(instance_params, &["RTH0"])
                .or_else(|| params_map.get("RTH0").copied())
                .unwrap_or(0.0),
            cth0: instance_param(instance_params, &["CTH0"])
                .or_else(|| params_map.get("CTH0").copied())
                .unwrap_or(0.0),
        };

        let [node_drain, node_source] = temperature.diffusion_nodes(
            circuit,
            &element.name,
            [node_drain_external, node_source_external],
            [geom.drain_squares, geom.source_squares]
                .map(|n| bsim_sheet_resistance(model.sheet_resistance, n, multiplier)),
        )?;

        let node_temp = if model.sh_mod == 1 && geom.rth0 != 0.0 {
            circuit.get_or_create_node(&format!("{}.__temp.internal", element.name))
        } else {
            0
        };
        let instance_ic = Self::native_b3soi_instance_ic(
            circuit,
            &element.name,
            "B3SOIFD",
            instance_params,
            deferred_params,
            node_drain,
            node_gate,
            node_source,
            node_body,
            node_e,
            0,
        )?;

        let mut device = B3SoiFd::new(
            element.name.clone(),
            node_drain,
            node_gate,
            node_source,
            node_e,
            node_temp,
            node_body,
            body_mode,
            model,
            geom,
            temp_k,
        )
        .map_err(SimulationError::Circuit)?;
        device.multiplier = multiplier;
        device.set_instance_ic(instance_ic);
        device.set_initially_off(
            instance_param(instance_params, &["OFF"]).is_some_and(|off| off != 0.0),
        );
        device.set_voltage_limiting_enabled(voltage_limiting);

        // DEBUG=-1 runs the device without dynamic charges (ngspice debugMod).
        if let Some(debug) =
            native_b3soi_debug_mod(&element.name, "B3SOIFD", instance_params, deferred_params)?
        {
            device.set_debug_mod(debug);
        }
        circuit.b3soi_fd.add(device);
        Ok(())
    }

    /// Build and register a BSIMSOI partially-depleted (level 57) instance.
    ///
    /// Node topology (b3soipdset.c) matches DD: a 4-terminal `m d g s e` device
    /// has a floating body modeled with an internal node
    /// `<name>.__body.internal` (`bodyMod = 0`); a 5-terminal `m d g s e b`
    /// device is a body tie. With `rbody == rbsh == 0` it is an ideal tie
    /// (`bodyMod = 2`, the external `b` *is* the body node); otherwise it is a
    /// nonideal tie (`bodyMod = 1`) whose body resistor is folded into the body
    /// stamping. The supported PD decks use `rbody = 1`, so 5-terminal `t4` is a
    /// nonideal tie.
    ///
    /// `bsimsoi3` marks a card that named BSIMSOI3 (Xyce `LEVEL=10`), whose
    /// body-junction law has the 3.1.1 revision.
    pub(super) fn build_b3soi_pd(
        circuit: &mut CircuitData,
        element: &crate::netlist::Element,
        mos_type: crate::netlist::MosType,
        model: DeviceModelContext<'_>,
        bsimsoi3: bool,
    ) -> Result<(), SimulationError> {
        let DeviceModelContext {
            model_key,
            params_map,
            instance_params,
            deferred_params,
            temperature,
            voltage_limiting,
        } = model;
        use crate::device::B3SoiPdModel;
        use crate::device::mosfet::b3soi::pd::BodyMode;
        use crate::device::mosfet::b3soi::pd::temp::B3SoiPdGeometry;
        use crate::device::{B3SoiPd, B3SoiPdNodes};

        let is_pmos = matches!(mos_type, crate::netlist::MosType::Pmos);
        let temp_k = temperature.kelvin;
        let multiplier = native_mos_instance_multiplier(&element.name, "B3SOIPD", instance_params)?;
        let tnom_c = params_map.get("TNOM").copied().unwrap_or(27.0);
        let tnom_k = crate::constants::celsius_to_kelvin(tnom_c);

        let mut model =
            B3SoiPdModel::try_from_params(params_map, is_pmos, tnom_k).map_err(|err| {
                SimulationError::Circuit(format!(
                    "MOSFET '{}': native B3SOIPD model '{model_key}': {err}",
                    element.name
                ))
            })?;
        model.ibjt_length_continuous = bsimsoi3;
        let model = std::sync::Arc::new(model);

        let node_drain_external = circuit.get_or_create_node(&element.nodes[0]);
        let node_gate = circuit.get_or_create_node(&element.nodes[1]);
        let node_source_external = circuit.get_or_create_node(&element.nodes[2]);
        let node_e = circuit.get_or_create_node(&element.nodes[3]);

        let rbody = params_map.get("RBODY").copied().unwrap_or(0.0);
        let rbsh = params_map.get("RBSH").copied().unwrap_or(0.0);
        let ideal_tie = rbody == 0.0 && rbsh == 0.0;

        let (node_body, node_p, body_mode) = if element.nodes.len() > 4 {
            let b = circuit.get_or_create_node(&element.nodes[4]);
            if ideal_tie {
                // Ideal body tie: the external contact is the body node.
                (b, b, BodyMode::TiedIdeal)
            } else {
                // Nonideal body tie: an internal body node sits behind the body
                // resistor; the external contact is the `p` node.
                let body = circuit.get_or_create_node(&format!("{}.__body.internal", element.name));
                (body, b, BodyMode::TiedResistive)
            }
        } else {
            // Floating body: allocate an internal body node.
            let body = circuit.get_or_create_node(&format!("{}.__body.internal", element.name));
            (body, 0, BodyMode::Floating)
        };

        let l = bsimsoi_instance_length(params_map, instance_params);
        let w = bsimsoi_instance_width(params_map, instance_params);
        let geom = B3SoiPdGeometry {
            l,
            w,
            drain_area: instance_param(instance_params, &["AD"]).unwrap_or(0.0),
            source_area: instance_param(instance_params, &["AS"]).unwrap_or(0.0),
            drain_squares: instance_param(instance_params, &["NRD"]).unwrap_or(1.0),
            source_squares: instance_param(instance_params, &["NRS"]).unwrap_or(1.0),
            drain_perimeter: instance_param(instance_params, &["PD"]).unwrap_or(0.0),
            source_perimeter: instance_param(instance_params, &["PS"]).unwrap_or(0.0),
            body_squares: instance_param(instance_params, &["NRB"]).unwrap_or(1.0),
            rth0: instance_param(instance_params, &["RTH0"])
                .or_else(|| params_map.get("RTH0").copied())
                .unwrap_or(0.0),
            cth0: instance_param(instance_params, &["CTH0"])
                .or_else(|| params_map.get("CTH0").copied())
                .unwrap_or(0.0),
            nseg: instance_param(instance_params, &["NSEG"]).unwrap_or(1.0),
            frbody: instance_param(instance_params, &["FRBODY"]).unwrap_or(1.0),
        };

        // B3SOIPD creates drain/source prime nodes when RSH and NRD/NRS are
        // positive (b3soipdset.c:1118-1159). The intrinsic device below is
        // evaluated at those primes; the fixed sheet resistance is an ordinary
        // linear resistor between the external terminal and its prime.
        let [node_drain, node_source] = temperature.diffusion_nodes(
            circuit,
            &element.name,
            [node_drain_external, node_source_external],
            [geom.drain_squares, geom.source_squares]
                .map(|n| bsim_sheet_resistance(model.sheet_resistance, n, multiplier)),
        )?;
        let node_temp = if model.sh_mod == 1 && geom.rth0 != 0.0 {
            circuit.get_or_create_node(&format!("{}.__temp.internal", element.name))
        } else {
            0
        };
        let instance_ic = Self::native_b3soi_instance_ic(
            circuit,
            &element.name,
            "B3SOIPD",
            instance_params,
            deferred_params,
            node_drain,
            node_gate,
            node_source,
            node_body,
            node_e,
            node_p,
        )?;

        let mut device = B3SoiPd::new(
            element.name.clone(),
            B3SoiPdNodes {
                node_drain,
                node_gate,
                node_source,
                node_e,
                node_body,
                node_p,
                node_temp,
            },
            body_mode,
            model,
            geom,
            temp_k,
        )
        .map_err(SimulationError::Circuit)?;
        device.multiplier = multiplier;
        device.set_instance_ic(instance_ic);
        device.set_initially_off(
            instance_param(instance_params, &["OFF"]).is_some_and(|off| off != 0.0),
        );
        device.set_voltage_limiting_enabled(voltage_limiting);

        // DEBUG=-1 runs the device without dynamic charges (ngspice debugMod).
        if let Some(debug) =
            native_b3soi_debug_mod(&element.name, "B3SOIPD", instance_params, deferred_params)?
        {
            device.set_debug_mod(debug);
        }
        circuit.b3soi_pd.add(device);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn native_b3soi_instance_ic(
        circuit: &mut CircuitData,
        element_name: &str,
        family: &str,
        instance_params: &[(String, f64)],
        deferred_params: &[(String, String)],
        node_drain: crate::NodeId,
        node_gate: crate::NodeId,
        node_source: crate::NodeId,
        node_body: crate::NodeId,
        node_e: crate::NodeId,
        node_p: crate::NodeId,
    ) -> Result<crate::device::mosfet::b3soi::common::B3SoiInstanceIc, SimulationError> {
        for (name, expr) in deferred_params {
            if b3soi_ic_param_name(name) {
                return Err(SimulationError::Circuit(format!(
                    "MOSFET '{element_name}': native {family} instance initial condition {name}={expr} \
                     must resolve to a finite numeric value before circuit construction"
                )));
            }
        }

        let mut instance_ic = crate::device::mosfet::b3soi::common::B3SoiInstanceIc::new();
        if let Some(value) = native_b3soi_ic_value(element_name, family, "IC_VDS", instance_params)?
        {
            let branch = allocate_b3soi_ic_branch(
                circuit,
                element_name,
                family,
                "IC_VDS",
                value,
                node_drain,
                node_source,
            )?;
            if let Some(branch) = branch {
                instance_ic.set_vds(node_drain, node_source, value, branch);
            }
        }
        if let Some(value) = native_b3soi_ic_value(element_name, family, "IC_VGS", instance_params)?
        {
            let branch = allocate_b3soi_ic_branch(
                circuit,
                element_name,
                family,
                "IC_VGS",
                value,
                node_gate,
                node_source,
            )?;
            if let Some(branch) = branch {
                instance_ic.set_vgs(node_gate, node_source, value, branch);
            }
        }
        if let Some(value) = native_b3soi_ic_value(element_name, family, "IC_VBS", instance_params)?
        {
            let branch = allocate_b3soi_ic_branch(
                circuit,
                element_name,
                family,
                "IC_VBS",
                value,
                node_body,
                node_source,
            )?;
            if let Some(branch) = branch {
                instance_ic.set_vbs(node_body, node_source, value, branch);
            }
        }
        if let Some(value) = native_b3soi_ic_value(element_name, family, "IC_VES", instance_params)?
        {
            let branch = allocate_b3soi_ic_branch(
                circuit,
                element_name,
                family,
                "IC_VES",
                value,
                node_e,
                node_source,
            )?;
            if let Some(branch) = branch {
                instance_ic.set_ves(node_e, node_source, value, branch);
            }
        }
        if let Some(value) = native_b3soi_ic_value(element_name, family, "IC_VPS", instance_params)?
        {
            let branch = allocate_b3soi_ic_branch(
                circuit,
                element_name,
                family,
                "IC_VPS",
                value,
                node_p,
                node_source,
            )?;
            if let Some(branch) = branch {
                instance_ic.set_vps(node_p, node_source, value, branch);
            }
        }

        Ok(instance_ic)
    }

    /// Build and register a native BSIM3v3.3 (MOS level 8/9/49) instance.
    ///
    /// Topology is the standard 4-terminal bulk MOSFET `m d g s b`. Series
    /// drain/source resistance follows b3temp.c: a conductance of
    /// `1 / (RSH * NRD)` (resp. NRS) exists only when both factors are
    /// positive; it is lowered to an ordinary linear resistor of
    /// `RSH * NRD / M` ohms at an internal prime node, and the device's
    /// drain/source point at the primes (ngspice stamps `m *
    /// drainConductance` between dNode and dNodePrime, b3ld.c:3050).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_bsim3v3(
        circuit: &mut CircuitData,
        element: &crate::netlist::Element,
        mos_type: crate::netlist::MosType,
        model: DeviceModelContext<'_>,
        tnom_default_k: f64,
        equation_set: crate::device::Bsim3v3EquationSet,
        shared: &mut HashMap<Bsim3v3SharedModelKey, Bsim3v3SharedModel>,
    ) -> Result<(), SimulationError> {
        let DeviceModelContext {
            model_key,
            params_map,
            instance_params,
            deferred_params,
            temperature,
            voltage_limiting,
        } = model;
        use crate::device::Bsim3v3Device;
        use crate::device::mosfet::bsim3v3::{
            Bsim3v3, Bsim3v3Geometry, Bsim3v3Model, Bsim3v3ModelTemp, SizeDepCache,
        };

        let is_pmos = matches!(mos_type, crate::netlist::MosType::Pmos);
        let temp_k = temperature.kelvin;

        let shared_key = Bsim3v3SharedModelKey {
            model_name: model_key.to_string(),
            equation_set,
            temperature_bits: temp_k.to_bits(),
        };
        let entry = match shared.entry(shared_key) {
            std::collections::hash_map::Entry::Occupied(occupied) => occupied.into_mut(),
            std::collections::hash_map::Entry::Vacant(vacant) => {
                let model = std::sync::Arc::new(
                    Bsim3v3Model::try_from_params_with_equation_set(
                        params_map,
                        is_pmos,
                        tnom_default_k,
                        equation_set,
                    )
                    .map_err(|message| {
                        SimulationError::Circuit(format!(
                            "MOSFET '{}': BSIM3 model '{}': {message}",
                            element.name, model_key
                        ))
                    })?,
                );
                if equation_set == crate::device::Bsim3v3EquationSet::XyceV322 {
                    for key in [
                        "ACM", "CALCACM", "XL", "XW", "WMLT", "HDIF", "LD", "LDIF", "RD", "RS",
                        "RDC", "RSC",
                    ] {
                        if params_map.contains_key(key) {
                            let line = format!(
                                "Xyce BSIM3 model '{model_key}': ignoring unsupported parameter {key}"
                            );
                            if crate::log_scope::first_saying(&line) {
                                log::warn!("{line}");
                            }
                        }
                    }
                }
                let model_temp = std::sync::Arc::new(Bsim3v3ModelTemp::new(&model, temp_k));
                vacant.insert(Bsim3v3SharedModel {
                    model,
                    model_temp,
                    size_cache: SizeDepCache::new(),
                })
            }
        };

        let multiplier = native_mos_instance_multiplier(&element.name, "BSIM3", instance_params)?;
        let (nqs_mod, _) = native_mos_instance_integer_selector_reset_to_default(
            &element.name,
            "BSIM3",
            instance_params,
            deferred_params,
            "NQSMOD",
            entry.model.nqs_mod,
            &[0, 1],
        )?;
        let (acnqs_mod, _) = native_mos_instance_integer_selector_reset_to_default(
            &element.name,
            "BSIM3",
            instance_params,
            deferred_params,
            "ACNQSMOD",
            entry.model.acnqs_mod,
            &[0, 1],
        )?;
        let effective_model =
            if nqs_mod != entry.model.nqs_mod || acnqs_mod != entry.model.acnqs_mod {
                let mut model = (*entry.model).clone();
                model.nqs_mod = nqs_mod;
                model.acnqs_mod = acnqs_mod;
                std::sync::Arc::new(model)
            } else {
                std::sync::Arc::clone(&entry.model)
            };
        let mut defaults = Bsim3v3Geometry::default();
        // b3set.c defaults NRD/NRS to one square only for ACM=0.
        if effective_model.acm_mod != 0 {
            defaults.drain_squares = 0.0;
            defaults.source_squares = 0.0;
        }
        let (model_length_default, model_width_default) =
            if equation_set == crate::device::Bsim3v3EquationSet::XyceV322 {
                (
                    effective_model.instance_length_default,
                    effective_model.instance_width_default,
                )
            } else {
                (None, None)
            };
        let geom = Bsim3v3Geometry {
            l: instance_param(instance_params, &["L"])
                .or(model_length_default)
                .unwrap_or(defaults.l),
            w: instance_param(instance_params, &["W"])
                .or(model_width_default)
                .unwrap_or(defaults.w),
            m: multiplier,
            drain_area: instance_param(instance_params, &["AD"]).unwrap_or(0.0),
            source_area: instance_param(instance_params, &["AS"]).unwrap_or(0.0),
            drain_squares: instance_param(instance_params, &["NRD"])
                .unwrap_or(defaults.drain_squares),
            source_squares: instance_param(instance_params, &["NRS"])
                .unwrap_or(defaults.source_squares),
            drain_perimeter: instance_param(instance_params, &["PD"]).unwrap_or(0.0),
            source_perimeter: instance_param(instance_params, &["PS"]).unwrap_or(0.0),
            delvto: instance_param(instance_params, &["DELVTO", "DELVT0"]).unwrap_or(0.0),
            mulu0: instance_param(instance_params, &["MULU0"]).unwrap_or(1.0),
            off: instance_param(instance_params, &["OFF"]).is_some_and(|off| off != 0.0),
        };

        let core = Bsim3v3::new_shared(
            element.name.clone(),
            effective_model,
            std::sync::Arc::clone(&entry.model_temp),
            &mut entry.size_cache,
            geom,
        )
        .map_err(SimulationError::Circuit)?;

        let drain_external = circuit.get_or_create_node(&element.nodes[0]);
        let gate = circuit.get_or_create_node(&element.nodes[1]);
        let source_external = circuit.get_or_create_node(&element.nodes[2]);
        let bulk_external = circuit.get_or_create_node(&element.nodes[3]);

        // Internal prime nodes only when the series conductance exists
        // (drain_conductance = 1/(RSH*NRD) > 0, b3temp.c:811-851).
        let resistances = if core.model.acm_mod == 0 {
            [geom.drain_squares, geom.source_squares]
                .map(|n| bsim_sheet_resistance(core.model.sheet_resistance, n, multiplier))
        } else {
            let m = &core.model;
            let lead = |squares: Value, diffusion: Value, contact: Value, g: Value| {
                let sheet = m.sheet_resistance;
                let has_sheet = sheet > 0.0 && squares > 0.0;
                let has_extension = diffusion > 0.0 && m.ld + m.ldif > 0.0;
                if g == 0.0 && !has_sheet && !has_extension && contact <= 0.0 {
                    return Some(0.0);
                }
                if g.is_normal() && (!has_sheet || (sheet * squares).is_normal()) {
                    return bsim_fixed_resistance(g, multiplier);
                }
                // ACM=1 includes a diffusion term and a contact. If any raw
                // term or sum was unrepresentable, retain all three until / M.
                let width = geom.w * m.wmlt + m.xw;
                let one = ScaledProduct::ONE;
                let channel = one
                    .multiply(m.ld)
                    .add_scaled(one.multiply(m.ldif))
                    .multiply(diffusion)
                    .without_factor(width);
                let total = one
                    .multiply(sheet)
                    .multiply(squares)
                    .add_scaled(channel)
                    .add_scaled(one.multiply(contact));
                if total.value() <= 0.0
                    && (sheet < 0.0 || squares < 0.0 || diffusion < 0.0 || contact < 0.0)
                {
                    return Some(0.0);
                }
                scaled_resistance(total, multiplier)
            };
            [
                lead(geom.drain_squares, m.rd, m.rdc, core.inst.drain_conductance),
                lead(
                    geom.source_squares,
                    m.rs,
                    m.rsc,
                    core.inst.source_conductance,
                ),
            ]
        };
        let [drain, source] = temperature.diffusion_nodes(
            circuit,
            &element.name,
            [drain_external, source_external],
            resistances,
        )?;
        let charge_deficit = if core.model.nqs_mod != 0 {
            circuit.get_or_create_node(&format!("{}.__charge", element.name))
        } else {
            0
        };

        let mut device = Bsim3v3Device::new(
            element.name.clone(),
            drain,
            gate,
            source,
            bulk_external,
            charge_deficit,
            multiplier,
            core,
        );
        device.set_voltage_limiting_enabled(voltage_limiting);
        device.noise_temperature_offset = temperature.noise_offset;
        circuit.bsim3v3.add(device);
        Ok(())
    }

    /// A VDMOS card's parameters with LTspice's `subthres` read as the slope
    /// the evaluator takes. An explicit `ksubthres` wins over it, as it does in
    /// LTspice 26.1.1 whichever comes first on the card.
    pub(super) fn vdmos_params_reading_ltspice_subthres(
        params: &HashMap<String, f64>,
    ) -> HashMap<String, f64> {
        let mut read = params.clone();
        if let Some(current) = read.remove("SUBTHRES")
            && !read.contains_key("KSUBTHRES")
            && let Some(slope) = ltspice_subthres_slope(
                current,
                read.get("KP").copied().unwrap_or(1.0),
                read.get("LAMBDA").copied().unwrap_or(0.0),
            )
        {
            read.insert("KSUBTHRES".to_owned(), slope);
        }
        read
    }

    /// Build either an explicit Xyce MOS LEVEL=18 or a VDMOS model with
    /// the active dialect's defaults and charge law.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_vdmos(
        circuit: &mut CircuitData,
        element: &crate::netlist::Element,
        mos_type: crate::netlist::MosType,
        params_map: &HashMap<String, f64>,
        instance_params: &[(String, f64)],
        circuit_temperature_kelvin: f64,
        default_tnom_kelvin: f64,
        spice_dialect: crate::config::SpiceDialect,
        voltage_limiting: bool,
    ) -> Result<(), SimulationError> {
        if element.nodes.len() < 4 {
            return Err(SimulationError::Circuit(format!(
                "VDMOS '{}' requires drain, gate, source, and model/body syntax",
                element.name
            )));
        }

        let drain = circuit.get_or_create_node(&element.nodes[0]);
        let gate = circuit.get_or_create_node(&element.nodes[1]);
        let source = circuit.get_or_create_node(&element.nodes[2]);
        let _bulk = circuit.get_or_create_node(&element.nodes[3]);

        let mut vdmos = match mos_type {
            crate::netlist::MosType::Nmos => {
                crate::device::Vdmos::new_nvdmos(element.name.clone(), drain, gate, source)
            }
            crate::netlist::MosType::Pmos => {
                crate::device::Vdmos::new_pvdmos(element.name.clone(), drain, gate, source)
            }
        };
        vdmos.d1_tnom_kelvin = default_tnom_kelvin;
        vdmos = vdmos
            .with_params(params_map, spice_dialect)
            .with_instance_params(params_map, instance_params);
        for (name, value) in instance_params {
            let positive = match name.as_str() {
                "M" | "MULT" | "PARALLEL" | "W" | "WIDTH" | "L" | "LENGTH" => true,
                "AD" | "AS" | "PD" | "PS" | "NRD" | "NRS" => false,
                _ => continue,
            };
            if !value.is_finite() || *value < 0.0 || (positive && *value == 0.0) {
                return Err(SimulationError::Circuit(format!(
                    "VDMOS '{}' requires {name}={value} to be finite and {}",
                    element.name,
                    if positive { "positive" } else { "nonnegative" }
                )));
            }
        }
        if vdmos.xyce_level18 {
            if params_map
                .get("RSH")
                .is_some_and(|r| !r.is_finite() || *r < 0.0)
                || !vdmos.rd.is_finite()
                || !vdmos.rs.is_finite()
            {
                return Err(SimulationError::Circuit(format!(
                    "VDMOS '{}' requires nonnegative finite RSH and finite series resistances",
                    element.name
                )));
            }
            if let Some(&js) = params_map.get("JS")
                && (!js.is_finite()
                    || js < 0.0
                    || (vdmos.source_area > 0.0
                        && vdmos.drain_area > 0.0
                        && !(js * vdmos.source_area.max(vdmos.drain_area)).is_finite()))
            {
                return Err(SimulationError::Circuit(format!(
                    "VDMOS '{}' requires nonnegative finite JS and bulk junction currents",
                    element.name
                )));
            }
            for (dimension, value) in [("W*M", vdmos.xyce_width), ("L-2*LD", vdmos.xyce_length)] {
                if !value.is_finite() || value <= 0.0 {
                    return Err(SimulationError::Circuit(format!(
                        "VDMOS '{}' requires finite positive {dimension}, got {value}",
                        element.name
                    )));
                }
            }
        }
        let (family, unsupported): (&str, &[&str]) = if vdmos.xyce_level18 {
            ("Xyce MOS LEVEL=18", &["CGS", "CGS0", "CGD", "CGD0", "CDS"])
        } else {
            ("VDMOS", &["TOX", "VMAX", "VSAT", "UO", "U0"])
        };
        for &key in unsupported {
            if params_map.contains_key(key) {
                log::warn!(
                    "{family} '{}': ignoring unsupported parameter {key}",
                    element.name
                );
            }
        }
        let tnom_kelvin = params_map
            .get("TNOM")
            .copied()
            .map(crate::constants::celsius_to_kelvin)
            .unwrap_or(default_tnom_kelvin);
        let temp_kelvin = if let Some(temp_celsius) = instance_param(instance_params, &["TEMP"]) {
            vdmos.noise_temperature_offset = None;
            crate::constants::celsius_to_kelvin(temp_celsius)
        } else {
            let dtemp = instance_param(instance_params, &["DTEMP"]).unwrap_or(0.0);
            vdmos.noise_temperature_offset = Some(dtemp);
            circuit_temperature_kelvin + dtemp
        };
        if !temp_kelvin.is_finite() || temp_kelvin <= 0.0 {
            return Err(SimulationError::Circuit(format!(
                "VDMOS '{}' TEMP/DTEMP gives an invalid temperature {temp_kelvin} K",
                element.name
            )));
        }
        vdmos.set_temperature(temp_kelvin, tnom_kelvin);
        vdmos.set_bulk_node(_bulk);

        let has_xyce_drift = vdmos.xyce_level18
            && (vdmos.xyce_drift_param_a > 0.0 || vdmos.xyce_drift_param_b > 0.0);
        // Like ngspice vdmosset.c, RQ/VQ modulates the existing RD branch.
        // Neither creates a drain node on its own. Resistances at or below
        // the native series cutoff collapse to a short.
        let has_drain_resistance = vdmos.rd.is_finite() && vdmos.rd > 1e-12;
        let drain_drift = if has_xyce_drift {
            if has_drain_resistance {
                circuit.get_or_create_node(&format!("{}.__ddrift", element.name))
            } else {
                circuit.get_or_create_node(&format!("{}.__dint", element.name))
            }
        } else {
            drain
        };
        let drain_int = if has_drain_resistance {
            circuit.get_or_create_node(&format!("{}.__dint", element.name))
        } else if has_xyce_drift {
            drain_drift
        } else {
            drain
        };
        let source_int = if vdmos.rs.is_finite() && vdmos.rs > 1e-12 {
            circuit.get_or_create_node(&format!("{}.__sint", element.name))
        } else {
            source
        };
        let d1_prime = if vdmos.d1_rs.is_finite() && vdmos.d1_rs > 1e-12 {
            circuit.get_or_create_node(&format!("{}.__d1prime", element.name))
        } else {
            source
        };
        // RG sits between the gate terminal and an internal gate that the
        // channel and the gate capacitances see, as in QSPICE, LTspice,
        // ngspice and Xyce; without RG the gate is the terminal.
        if vdmos.rg.is_finite() && vdmos.rg > 1e-12 {
            let gate_int = circuit.get_or_create_node(&format!("{}.__gint", element.name));
            vdmos.set_gate_internal_node(gate_int);
        }

        if drain_int != drain || source_int != source {
            vdmos.set_internal_nodes(drain_int, source_int);
        }
        if drain_drift != drain {
            vdmos.set_drain_drift_node(drain_drift);
        }
        if d1_prime != source {
            vdmos.set_d1_prime_node(d1_prime);
        }
        vdmos.set_voltage_limiting_enabled(voltage_limiting);

        circuit.vdmoses.add(vdmos);
        Ok(())
    }

    /// Build and register a native BSIM4 v4.8 (MOS level 14/54) instance.
    ///
    /// Topology is the standard 4-terminal bulk MOSFET `m d g s b` (the
    /// canonical mode set collapses every optional internal node of
    /// b4set.c). Fixed series drain/source resistance follows b4temp.c:
    /// explicit `NRD`/`NRS` wins, otherwise `RGEOMOD=1..8` may derive the
    /// resistance from implicit S/D geometry when the square count is not
    /// given. The conductance is lowered to an ordinary linear resistor at
    /// an internal prime node, and the device's drain/source point at the
    /// primes (ngspice stamps `m * drainConductance` between dNode and
    /// dNodePrime). `RDSMOD=1` forces prime nodes and stamps its
    /// bias-dependent external branches in the BSIM4 device. `RGATEMOD=1`
    /// similarly lowers to a linear external-gate resistor and routes the
    /// intrinsic device through a gate-prime node; `RGATEMOD=2` allocates the
    /// same prime node but lets the BSIM4 device stamp the bias-dependent
    /// gate-resistance branch natively. `RGATEMOD=3` additionally allocates a
    /// middle-gate node for the native gate network. `RBODYMOD=1/2` allocates
    /// the body-prime, drain-body, and source-body nodes used by the native DC
    /// substrate network. Unsupported NQS combinations surface the module's
    /// typed construction error.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_bsim4v8(
        circuit: &mut CircuitData,
        element: &crate::netlist::Element,
        mos_type: crate::netlist::MosType,
        model_key: &str,
        params_map: &HashMap<String, f64>,
        instance_params: &[(String, f64)],
        spice_dialect: SpiceDialect,
        temperature: BsimTemperature,
        tnom_default_k: f64,
        voltage_limiting: bool,
        shared: &mut HashMap<(String, u64), Bsim4v8SharedModel>,
    ) -> Result<(), SimulationError> {
        use crate::device::Bsim4v8Device;
        use crate::device::mosfet::bsim4v8::{
            Bsim4v8, Bsim4v8Geometry, Bsim4v8Model, Bsim4v8ModelTemp, SizeDepCache,
        };

        let is_pmos = matches!(mos_type, crate::netlist::MosType::Pmos);
        let temp_k = temperature.kelvin;

        let entry = match shared.entry((model_key.to_string(), temp_k.to_bits())) {
            std::collections::hash_map::Entry::Occupied(occupied) => occupied.into_mut(),
            std::collections::hash_map::Entry::Vacant(vacant) => {
                let model = std::sync::Arc::new(
                    Bsim4v8Model::try_from_params(params_map, is_pmos, tnom_default_k).map_err(
                        |message| {
                            SimulationError::Circuit(format!(
                                "MOSFET '{}': BSIM4 model '{}': {message}",
                                element.name, model_key
                            ))
                        },
                    )?,
                );
                // The charge model implements CAPMOD=0/1/2 (including the
                // BSIM4 default CAPMOD=2) with integer CVCHARGEMOD=0/1/2/3.
                // Reject unknown CVCHARGEMOD selectors up front when intrinsic charge is active;
                // XPART<0 (intrinsic charge suppression) remains honored.
                if !model.cvcharge_mod_supported_for_charges() && model.xpart >= 0.0 {
                    return Err(SimulationError::unsupported_capability(
                        "device.bsim4.cvchargemod",
                        format!(
                            "MOSFET '{}': BSIM4 model '{}' requests CVCHARGEMOD={} which is \
                             not implemented (only integer CVCHARGEMOD=0, 1, 2, or 3)",
                            element.name, model_key, model.cvcharge_mod_value
                        ),
                    ));
                }
                let model_temp = std::sync::Arc::new(Bsim4v8ModelTemp::new(&model, temp_k));
                vacant.insert(Bsim4v8SharedModel {
                    model,
                    model_temp,
                    size_cache: SizeDepCache::new(),
                    overrides: HashMap::new(),
                })
            }
        };

        let multiplier = native_mos_instance_multiplier(&element.name, "BSIM4", instance_params)?;
        let defaults = Bsim4v8Geometry::default();
        let given = |names: &[&str]| instance_param(instance_params, names);
        let (geo_mod, geo_mod_given) = native_bsim4v8_instance_selector(
            &element.name,
            "BSIM4",
            instance_params,
            "GEOMOD",
            defaults.geo_mod,
            &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
        )?;
        let (rgeo_mod, rgeo_mod_given) = native_bsim4v8_instance_selector(
            &element.name,
            "BSIM4",
            instance_params,
            "RGEOMOD",
            defaults.rgeo_mod,
            &[0, 1, 2, 3, 4, 5, 6, 7, 8],
        )?;
        let (min_sd, _) = native_bsim4v8_instance_selector(
            &element.name,
            "BSIM4",
            instance_params,
            "MIN",
            defaults.min_sd,
            &[0, 1],
        )?;
        let model = entry.instance_model(&element.name, instance_params)?;
        let nf = given(&["NF"]).unwrap_or(defaults.nf);
        let xyce = spice_dialect == SpiceDialect::Xyce;
        for (key, value) in [("NF", nf), ("NGCON", model.ngcon)] {
            if !value.is_finite() || value <= 0.0 || (!xyce && value < 1.0) {
                let bound = if xyce { "positive" } else { "at least 1" };
                return Err(SimulationError::Circuit(format!(
                    "MOSFET '{}': BSIM4 {key}={value} must be finite and {bound}",
                    element.name
                )));
            }
        }
        let geom = Bsim4v8Geometry {
            l: given(&["L"]).unwrap_or(defaults.l),
            w: given(&["W"]).unwrap_or(defaults.w),
            nf,
            m: multiplier,
            geo_mod,
            geo_mod_given,
            rgeo_mod,
            rgeo_mod_given,
            min_sd,
            drain_area: given(&["AD"]).unwrap_or(0.0),
            drain_area_given: given(&["AD"]).is_some(),
            source_area: given(&["AS"]).unwrap_or(0.0),
            source_area_given: given(&["AS"]).is_some(),
            drain_perimeter: given(&["PD"]).unwrap_or(0.0),
            drain_perimeter_given: given(&["PD"]).is_some(),
            source_perimeter: given(&["PS"]).unwrap_or(0.0),
            source_perimeter_given: given(&["PS"]).is_some(),
            drain_squares: given(&["NRD"]).unwrap_or(defaults.drain_squares),
            drain_squares_given: given(&["NRD"]).is_some(),
            source_squares: given(&["NRS"]).unwrap_or(defaults.source_squares),
            source_squares_given: given(&["NRS"]).is_some(),
            delvto: given(&["DELVTO", "DELVT0"]).unwrap_or(0.0),
            mulu0: given(&["MULU0"]).unwrap_or(1.0),
            sa: given(&["SA"]).unwrap_or(0.0),
            sb: given(&["SB"]).unwrap_or(0.0),
            // b4set.c uses the drawn spacing, before the DMCGT correction.
            sd: given(&["SD"]).unwrap_or(2.0 * model.dmcg),
            sc: given(&["SC"]).unwrap_or(0.0),
            sc_given: given(&["SC"]).is_some(),
            sca: given(&["SCA"]).unwrap_or(0.0),
            sca_given: given(&["SCA"]).is_some(),
            scb: given(&["SCB"]).unwrap_or(0.0),
            scb_given: given(&["SCB"]).is_some(),
            scc: given(&["SCC"]).unwrap_or(0.0),
            scc_given: given(&["SCC"]).is_some(),
            off: given(&["OFF"]).is_some_and(|v| v != 0.0),
        };

        let core = Bsim4v8::new_shared(
            element.name.clone(),
            model,
            std::sync::Arc::clone(&entry.model_temp),
            &mut entry.size_cache,
            geom,
        )
        .map_err(SimulationError::Circuit)?;

        let drain_external = circuit.get_or_create_node(&element.nodes[0]);
        let gate_external = circuit.get_or_create_node(&element.nodes[1]);
        let source_external = circuit.get_or_create_node(&element.nodes[2]);
        let bulk_external = circuit.get_or_create_node(&element.nodes[3]);

        // RDSMOD=1 forces prime nodes and stamps the nonlinear external
        // branches inside the BSIM4 device. RDSMOD=0 keeps the older lowering
        // of fixed RSH*NRD/NRS conductance to ordinary linear resistors.
        let rds_mod = core.model.rds_mod == 1;
        let [drain, source] = if rds_mod {
            if [core.inst.drain_conductance, core.inst.source_conductance]
                .iter()
                .any(|g| !g.is_finite() || *g <= 0.0)
            {
                return Err(SimulationError::Circuit(format!(
                    "BSIM4 '{}': nonlinear series resistance requires finite positive conductance",
                    element.name
                )));
            }
            [
                circuit.get_or_create_node(&format!("{}.__dint", element.name)),
                circuit.get_or_create_node(&format!("{}.__sint", element.name)),
            ]
        } else {
            let resistance = |given: bool, squares, g| {
                if given {
                    bsim_sheet_resistance(core.model.sheet_resistance, squares, multiplier)
                } else {
                    bsim_fixed_resistance(g, multiplier)
                }
            };
            temperature.diffusion_nodes(
                circuit,
                &element.name,
                [drain_external, source_external],
                [
                    resistance(
                        geom.drain_squares_given,
                        geom.drain_squares,
                        core.inst.drain_conductance,
                    ),
                    resistance(
                        geom.source_squares_given,
                        geom.source_squares,
                        core.inst.source_conductance,
                    ),
                ],
            )?
        };
        let (gate_mid, gate) = match core.model.rgate_mod {
            1 => {
                let gint = circuit.get_or_create_node(&format!("{}.__gint", element.name));
                circuit.resistors.add_device_series(
                    &element.name,
                    format!("{}.__rg", element.name),
                    gate_external,
                    gint,
                    1.0 / (core.inst.gate_conductance * multiplier),
                );
                temperature.apply_to_last_resistor(circuit);
                (gate_external, gint)
            }
            2 => {
                let gint = circuit.get_or_create_node(&format!("{}.__gint", element.name));
                (gate_external, gint)
            }
            3 => {
                let gmid = circuit.get_or_create_node(&format!("{}.__gmid", element.name));
                let gint = circuit.get_or_create_node(&format!("{}.__gint", element.name));
                circuit.resistors.add_device_series(
                    &element.name,
                    format!("{}.__rg", element.name),
                    gate_external,
                    gmid,
                    1.0 / (core.inst.gate_conductance * multiplier),
                );
                temperature.apply_to_last_resistor(circuit);
                (gmid, gint)
            }
            _ => (gate_external, gate_external),
        };
        let rbody_mod = core.model.rbody_mod != 0;
        let bulk = if rbody_mod {
            circuit.get_or_create_node(&format!("{}.__body", element.name))
        } else {
            bulk_external
        };
        let drain_body = if rbody_mod {
            circuit.get_or_create_node(&format!("{}.__dbody", element.name))
        } else {
            bulk
        };
        let source_body = if rbody_mod {
            circuit.get_or_create_node(&format!("{}.__sbody", element.name))
        } else {
            bulk
        };
        let charge_deficit = if core.model.trnqs_mod != 0 {
            circuit.get_or_create_node(&format!("{}.__charge", element.name))
        } else {
            0
        };

        let mut device = Bsim4v8Device::new(
            element.name.clone(),
            drain_external,
            drain,
            gate_external,
            gate_mid,
            gate,
            source_external,
            source,
            bulk_external,
            bulk,
            drain_body,
            source_body,
            charge_deficit,
            multiplier,
            core,
        );
        device.set_voltage_limiting_enabled(voltage_limiting);
        device.noise_temperature_offset = temperature.noise_offset;
        circuit.bsim4v8.add(device);
        Ok(())
    }
}

/// The weak-inversion slope in volts that LTspice 26.1.1 takes from a VDMOS
/// `subthres`, or `None` below the current where the parameter has no effect.
///
/// `subthres` is a current per volt of Vds. `y` is the overdrive at which the
/// square law at Vds = 1 V carries it, and LTspice solves for the slope when
/// it reads the model. The rational form fits its batch output within 3.4e-5
/// for y from .0325 to 1; below that the slope holds at its smallest value,
/// and from y = 1 it holds at the value there.
fn ltspice_subthres_slope(current: f64, kp: f64, lambda: f64) -> Option<f64> {
    const LEAST_EFFECTIVE_RATIO: f64 = 3.75e-6;
    const LEAST_SLOPE: f64 = 0.0272207;
    let ratio = current / (kp * (1.0 + lambda));
    if !ratio.is_finite() || ratio < LEAST_EFFECTIVE_RATIO {
        return None;
    }
    let y = (2.0 * ratio).sqrt().min(1.0);
    let numerator = y * (1.0 + y * (2.13326 + y * (9.62895 + y * 10.73056)));
    let denominator = 1.0 + y * (3.13479 + y * (10.70832 + y * 20.27908));
    Some((numerator / denominator).max(LEAST_SLOPE))
}

fn b3soi_ic_param_name(name: &str) -> bool {
    matches!(
        name.to_ascii_uppercase().as_str(),
        "IC_VDS" | "IC_VGS" | "IC_VBS" | "IC_VES" | "IC_VPS"
    )
}

fn native_b3soi_ic_value(
    element_name: &str,
    family: &str,
    name: &str,
    instance_params: &[(String, f64)],
) -> Result<Option<f64>, SimulationError> {
    let Some(value) = instance_param(instance_params, &[name]) else {
        return Ok(None);
    };
    if value.is_finite() {
        Ok(Some(value))
    } else {
        Err(SimulationError::Circuit(format!(
            "MOSFET '{element_name}': native {family} instance initial condition {name}={value} \
             must be finite"
        )))
    }
}

fn allocate_b3soi_ic_branch(
    circuit: &mut CircuitData,
    element_name: &str,
    family: &str,
    name: &str,
    value: f64,
    node_pos: crate::NodeId,
    node_neg: crate::NodeId,
) -> Result<Option<crate::NodeId>, SimulationError> {
    if node_pos == node_neg {
        if value.abs() <= 1.0e-15 {
            return Ok(None);
        }
        return Err(SimulationError::Circuit(format!(
            "MOSFET '{element_name}': native {family} instance initial condition {name}={value} \
             cannot constrain identical nodes to a nonzero voltage"
        )));
    }

    Ok(Some(circuit.allocate_branch()))
}

/// Per-`.model` shared BSIM3v3.3 state: the parsed card, its temperature
/// block, and the (W, L)-keyed size-dependent parameter knots.
pub(super) struct Bsim3v3SharedModel {
    model: std::sync::Arc<crate::device::Bsim3v3Model>,
    model_temp: std::sync::Arc<crate::device::mosfet::bsim3v3::Bsim3v3ModelTemp>,
    size_cache: crate::device::mosfet::bsim3v3::SizeDepCache,
}

/// Semantic identity of a shared BSIM3 model card. The equation family is
/// part of the key so a compatibility front can never reuse temperature or
/// size-dependent state prepared for another canonical model revision.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct Bsim3v3SharedModelKey {
    pub(super) model_name: String,
    pub(super) equation_set: crate::device::Bsim3v3EquationSet,
    pub(super) temperature_bits: u64,
}

/// Per-`.model` shared BSIM4 v4.8 state: the parsed card, its temperature
/// block, and the (W, L, NF)-keyed size-dependent parameter knots.
pub(super) struct Bsim4v8SharedModel {
    model: std::sync::Arc<crate::device::Bsim4v8Model>,
    model_temp: std::sync::Arc<crate::device::mosfet::bsim4v8::Bsim4v8ModelTemp>,
    size_cache: crate::device::mosfet::bsim4v8::SizeDepCache,
    overrides: HashMap<Bsim4OverrideKey, std::sync::Arc<crate::device::Bsim4v8Model>>,
}

// b4set.c permits these model settings to be overridden on an M card.
// They affect instance preprocessing and topology, never the shared model
// temperature or size knots. Cache one model per distinct set of overrides.
type Bsim4OverrideKey = ([i32; 4], [u64; 7]);

impl Bsim4v8SharedModel {
    fn instance_model(
        &mut self,
        name: &str,
        params: &[(String, f64)],
    ) -> Result<std::sync::Arc<crate::device::Bsim4v8Model>, SimulationError> {
        let m = &self.model;
        let selector = |key, default, allowed: &[i32]| {
            native_bsim4v8_instance_selector(name, "BSIM4", params, key, default, allowed)
                .map(|(value, _)| value)
        };
        let selectors = [
            selector("RGATEMOD", m.rgate_mod, &[0, 1, 2, 3])?,
            selector("RBODYMOD", m.rbody_mod, &[0, 1, 2])?,
            selector("TRNQSMOD", m.trnqs_mod, &[0, 1])?,
            selector("ACNQSMOD", m.acnqs_mod, &[0, 1])?,
        ];
        let defaults = [m.ngcon, m.xgw, m.rbdb, m.rbsb, m.rbpb, m.rbps, m.rbpd];
        let mut values = defaults;
        for (value, key) in values
            .iter_mut()
            .zip(["NGCON", "XGW", "RBDB", "RBSB", "RBPB", "RBPS", "RBPD"])
        {
            if let Some(v) = instance_param(params, &[key]) {
                *value = v;
            }
            if !value.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "BSIM4 '{name}': {key} must be finite"
                )));
            }
        }
        if selectors == [m.rgate_mod, m.rbody_mod, m.trnqs_mod, m.acnqs_mod] && values == defaults {
            return Ok(std::sync::Arc::clone(m));
        }
        let key = (selectors, values.map(f64::to_bits));
        let effective = self.overrides.entry(key).or_insert_with(|| {
            let mut m = (**m).clone();
            [m.rgate_mod, m.rbody_mod, m.trnqs_mod, m.acnqs_mod] = selectors;
            [m.ngcon, m.xgw, m.rbdb, m.rbsb, m.rbpb, m.rbps, m.rbpd] = values;
            std::sync::Arc::new(m)
        });
        Ok(std::sync::Arc::clone(effective))
    }
}
