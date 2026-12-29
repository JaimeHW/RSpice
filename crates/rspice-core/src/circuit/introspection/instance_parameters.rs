//! Static instance parameters read by name, the way Xyce's `R1:R` and
//! ngspice's `@m1[w]` read them: the value installed in this circuit, not one
//! reconstructed from the card. Only parameters that cannot move during a
//! solve are answered, so one value stands for every point of an analysis.
//! A temperature coefficient and a model card's parameter, which no installed
//! device keeps, are read from the deck.

use super::*;
use crate::netlist::{
    Element, ElementKind, FlattenedNetlist, ModelDef, OutputAnalysisKind, OutputOperandKind,
    SaveSignal, canonical_symbol,
};

impl CircuitData {
    /// The installed value of one static instance parameter, with the
    /// device's name as this circuit spells it. `None` when no device has the
    /// name, the family has no such parameter, or the value moves during the
    /// solve (a thermal resistor, an expression-valued capacitor).
    pub(crate) fn static_instance_parameter(
        &self,
        device: &str,
        parameter: &str,
    ) -> Option<(String, Value)> {
        let parameter = parameter.trim().to_ascii_uppercase();
        let is = |names: &[&str]| names.contains(&parameter.as_str());
        // Current and power have their own columns. A probe of every
        // branch should not scan all the passive banks for each one.
        if is(&["I", "P"]) {
            return None;
        }
        let key = canonical_symbol(device);
        let matches = |name: &str| {
            name.trim()
                .bytes()
                .map(|b| {
                    if b == b':' {
                        b'.'
                    } else {
                        b.to_ascii_uppercase()
                    }
                })
                .eq(key.bytes())
        };
        let position = |names: &[String]| names.iter().position(|name| matches(name));
        let named =
            |names: &[String], index: usize, value: Value| Some((names[index].clone(), value));

        if let Some(index) = position(&self.resistors.names) {
            let moving = self
                .resistors
                .thermal
                .get(index)
                .is_some_and(Option::is_some);
            return (is(&["R", "RESISTANCE", "VALUE"]) && !moving)
                .then(|| {
                    named(
                        &self.resistors.names,
                        index,
                        self.resistors.reported_resistances[index],
                    )
                })
                .flatten();
        }
        if let Some(index) = position(&self.resistor_branches.names) {
            return is(&["R", "RESISTANCE", "VALUE"])
                .then(|| {
                    named(
                        &self.resistor_branches.names,
                        index,
                        self.resistor_branches.reported_resistances[index],
                    )
                })
                .flatten();
        }
        if let Some(index) = self
            .capacitors
            .names
            .iter()
            .zip(&self.capacitors.internal)
            .position(|(name, internal)| !internal && matches(name))
        {
            let moving = self
                .capacitors
                .value_expressions
                .get(index)
                .is_some_and(Option::is_some);
            return (is(&["C", "CAP", "CAPACITANCE", "VALUE"]) && !moving)
                .then(|| {
                    named(
                        &self.capacitors.names,
                        index,
                        self.capacitors.capacitances[index],
                    )
                })
                .flatten();
        }
        if let Some(index) = position(&self.inductors.names) {
            return is(&["L", "IND", "INDUCTANCE", "VALUE"])
                .then(|| {
                    named(
                        &self.inductors.names,
                        index,
                        self.inductors.inductances[index],
                    )
                })
                .flatten();
        }
        if let Some(index) = position(&self.voltage_sources.names) {
            return is(&["DCV0", "DC"])
                .then(|| {
                    named(
                        &self.voltage_sources.names,
                        index,
                        self.voltage_sources.dc_values[index],
                    )
                })
                .flatten();
        }
        if let Some(index) = position(&self.current_sources.names) {
            return is(&["DCV0", "DC"])
                .then(|| {
                    named(
                        &self.current_sources.names,
                        index,
                        self.current_sources.dc_values[index],
                    )
                })
                .flatten();
        }
        let geometry = |name: &String, l: Value, w: Value| {
            matches(name)
                .then(|| match parameter.as_str() {
                    "L" => Some((name.clone(), l)),
                    "W" => Some((name.clone(), w)),
                    _ => None,
                })
                .flatten()
        };
        self.mosfets
            .devices
            .iter()
            .find_map(|device| geometry(&device.name, device.l, device.w))
            .or_else(|| {
                self.bsim3v3.devices.iter().find_map(|device| {
                    geometry(&device.name, device.core.geom.l, device.core.geom.w)
                })
            })
            .or_else(|| {
                self.bsim4v8.devices.iter().find_map(|device| {
                    geometry(&device.name, device.core.geom.l, device.core.geom.w)
                })
            })
    }

    /// The value of one static instance parameter, read from the installed
    /// device or, when none answers, from the deck
    /// ([`authored_static_parameter`]).
    #[cfg(feature = "veriloga")]
    pub(crate) fn named_static_parameter(
        &self,
        netlist: &crate::netlist::Netlist,
        device: &str,
        parameter: &str,
    ) -> Option<Value> {
        self.static_instance_parameter(device, parameter)
            .or_else(|| authored_static_parameter(netlist, &mut None, device, parameter))
            .map(|(_, value)| value)
    }

    /// The installed values of every static instance parameter a save,
    /// output or measurement names, as `(device, parameter, value)` with
    /// the parameter spelled as authored. A pair no installed device answers is read from the deck
    /// ([`authored_static_parameter`]).
    pub(crate) fn requested_static_instance_parameters(
        &self,
        netlist: &crate::netlist::Netlist,
    ) -> Vec<(String, String, Value)> {
        let mut flattened = None;
        requested_instance_parameters(netlist)
            .into_iter()
            .filter_map(|(device, parameter)| {
                self.static_instance_parameter(&device, &parameter)
                    .or_else(|| {
                        authored_static_parameter(netlist, &mut flattened, &device, &parameter)
                    })
                    .map(|(device, value)| (device, parameter, value))
            })
            .collect()
    }
}

/// A `device:param` no installed device answers, read from the deck the way
/// Xyce's `DeviceEntity::getParam` reads a value that cannot move during a
/// solve, in every analysis: the `TC1` or `TC2` of a resistor, capacitor or
/// inductor (the instance's, else its model card's, else 0), and a parameter
/// a top-level model card authors (`DMOD:IS`, `NMOD:VTO`, `RMOD:TC1`). A model parameter
/// left at its family default is not answered, nor is a model scoped inside a
/// subcircuit, which Xyce refuses too. `flattened` caches the hierarchy, which
/// is expanded only for a coefficient of an element no top-level card names.
fn authored_static_parameter(
    netlist: &crate::netlist::Netlist,
    flattened: &mut Option<Option<FlattenedNetlist>>,
    device: &str,
    parameter: &str,
) -> Option<(String, Value)> {
    let key = canonical_symbol(device);
    if ["TC1", "TC2"]
        .iter()
        .any(|name| parameter.trim().eq_ignore_ascii_case(name))
    {
        let coefficient = |elements: &[Element], scoped: &[ModelDef]| {
            elements
                .iter()
                .find(|element| canonical_symbol(&element.name) == key)
                .and_then(|element| {
                    temperature_coefficient(element, netlist.models.iter().chain(scoped), parameter)
                })
        };
        let element = coefficient(&netlist.elements, &[]).or_else(|| {
            flattened
                .get_or_insert_with(|| crate::netlist::flatten_netlist_with_models(netlist).ok())
                .as_ref()
                .and_then(|hierarchy| coefficient(&hierarchy.elements, &hierarchy.scoped_models))
        });
        if element.is_some() {
            return element;
        }
    }
    let model = netlist
        .models
        .iter()
        .find(|model| canonical_symbol(&model.name) == key)?;
    authored(&model.params, parameter).map(|value| (model.name.clone(), value))
}

/// The `TC1` or `TC2` a resistor, capacitor or inductor is built with: the
/// instance's, else its model card's, else 0, as the builder resolves it.
fn temperature_coefficient<'a>(
    element: &Element,
    mut models: impl Iterator<Item = &'a ModelDef>,
    parameter: &str,
) -> Option<(String, Value)> {
    let (ElementKind::Resistor {
        model,
        instance_params,
        ..
    }
    | ElementKind::Capacitor {
        model,
        instance_params,
        ..
    }
    | ElementKind::Inductor {
        model,
        instance_params,
        ..
    }) = &element.kind
    else {
        return None;
    };
    let value = authored(instance_params, parameter)
        .or_else(|| {
            let model = model.as_deref()?;
            let card = models.find(|card| card.name.eq_ignore_ascii_case(model))?;
            authored(&card.params, parameter)
        })
        .unwrap_or(0.0);
    Some((element.name.clone(), value))
}

/// The value a card authors for `parameter`, by name in any case.
fn authored(params: &[(String, Value)], parameter: &str) -> Option<Value> {
    params
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(parameter.trim()))
        .map(|(_, value)| *value)
}

/// The `(device, parameter)` pairs the deck's output cards name, in Xyce's
/// `device:param` or ngspice's `@device[param]` spelling, directly or inside a
/// braced expression. A pair no device answers is simply never published.
pub(crate) fn requested_instance_parameters(
    netlist: &crate::netlist::Netlist,
) -> Vec<(String, String)> {
    let mut seen = rustc_hash::FxHashSet::default();
    let mut pairs = Vec::new();
    visit_instance_parameters(netlist, None, |device, parameter| {
        let (device, parameter) = (device.trim(), parameter.trim());
        if !device.is_empty()
            && !parameter.is_empty()
            && !device.contains(['*', '?'])
            && !parameter.contains(['*', '?'])
            && seen.insert((canonical_symbol(device), parameter.to_ascii_uppercase()))
        {
            pairs.push((device.to_owned(), parameter.to_owned()));
        }
    });
    pairs
}

/// Visit the authored parameter operands without retaining a duplicate
/// collection for the static and time-varying capture plans.
pub(crate) fn visit_instance_parameters(
    netlist: &crate::netlist::Netlist,
    analysis: Option<OutputAnalysisKind>,
    mut push: impl FnMut(&str, &str),
) {
    let selected =
        |kind: Option<OutputAnalysisKind>| analysis.is_none() || kind.is_none() || kind == analysis;
    let mut probe = |signal: &SaveSignal| match signal {
        SaveSignal::DeviceParam { device, param } => push(device, param),
        SaveSignal::Raw(raw) => {
            if let Some((device, parameter)) = raw.rsplit_once(':') {
                push(device, parameter);
            }
        }
        _ => {}
    };
    // Save and measurement cards do not carry a print operand list.
    for signal in &netlist.saves.signals {
        probe(signal);
    }
    for request in netlist
        .output_requests
        .iter()
        .filter(|r| selected(r.analysis))
    {
        for kind in request.operand_kinds() {
            if let OutputOperandKind::Probe(signal) = kind {
                probe(signal);
            }
        }
    }
    let expressions = netlist
        .output_requests
        .iter()
        .filter(|r| selected(r.analysis))
        .flat_map(|request| request.operand_kinds())
        .filter_map(|kind| match kind {
            OutputOperandKind::Expression { body } => Some(body.as_str()),
            _ => None,
        });
    for body in expressions.chain(
        netlist
            .measurements
            .iter()
            .filter(|m| selected(OutputAnalysisKind::from_keyword(&m.analysis)))
            .flat_map(crate::netlist::measure_texts),
    ) {
        if body.contains(['@', ':']) {
            for (device, parameter) in expression_instance_parameters(body) {
                push(device, parameter);
            }
        }
    }
}

/// The `device:param` and `@device[param]` names inside one expression body.
fn expression_instance_parameters(body: &str) -> Vec<(&str, &str)> {
    let is_name = |character: char| {
        character.is_ascii_alphanumeric()
            || matches!(character, '_' | ':' | '.' | '$' | '!' | '#' | '`')
    };
    let mut found = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find(|character: char| character == '@' || is_name(character)) {
        rest = &rest[start..];
        if let Some(after) = rest.strip_prefix('@') {
            let device_end = after
                .find(|character: char| !is_name(character))
                .unwrap_or(after.len());
            let (device, tail) = after.split_at(device_end);
            if let Some((parameter, remainder)) =
                tail.strip_prefix('[').and_then(|tail| tail.split_once(']'))
            {
                found.push((device, parameter));
                rest = remainder;
            } else {
                rest = tail;
            }
            continue;
        }
        let end = rest
            .find(|character: char| !is_name(character))
            .unwrap_or(rest.len());
        let (name, remainder) = rest.split_at(end);
        if let Some((device, parameter)) = name.rsplit_once(':') {
            found.push((device, parameter));
        }
        rest = remainder;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::expression_instance_parameters;

    #[test]
    fn saves_and_measurements_capture_passive_parameters_without_a_print_card() {
        use crate::{Engine, Netlist, analysis::evaluate_tran_measurements};
        let deck = Netlist::parse(
            "Parameter probes\nV1 in 0 2\nR1 in out 1k\nR2 out 0 1k\nC1 out 0 1p\n\
             .save V(out) @C1[cap]\n.tran 1n 10n\n\
             .meas tran resistance FIND @R1[r] AT=5n\n\
             .meas tran sum AVG {R2:RESISTANCE + @r1[R]}\n.end",
        )
        .unwrap();
        let engine = Engine::default();
        let dc = engine.run_dc_op(&deck).unwrap();
        assert_eq!(dc.try_dc_observable_named("C1:cap"), Some(1e-12));
        let result = engine.run_tran(&deck, 1e-8, 1e-9).unwrap();
        let saved = result.try_device_op_waveform_named("C1", "cap").unwrap();
        assert_eq!(saved.len(), result.time.len());
        assert!(saved.iter().all(|&v| v == 1e-12));
        let values = evaluate_tran_measurements(&deck, &result);
        assert_eq!(values.len(), 2);
        for (item, expected) in values.iter().zip([1000., 2000.]) {
            assert!(
                item.value
                    .is_some_and(|value| (value - expected).abs() < 1e-9),
                "{item:?}"
            );
        }
        assert_eq!(
            result
                .device_op_traces
                .iter()
                .filter(|tr| tr.device_name.eq_ignore_ascii_case("R1")
                    && tr.parameter.eq_ignore_ascii_case("r"))
                .count(),
            1
        );
    }

    #[test]
    fn an_expression_names_its_colon_and_bracket_instance_parameters() {
        assert_eq!(
            expression_instance_parameters(" Xtest1:Xtest:R1:R + 2*@m1[w] - V(out)"),
            [("Xtest1:Xtest:R1", "R"), ("m1", "w")]
        );
        assert!(expression_instance_parameters("V(1)*2+I(V1)").is_empty());
    }
}
