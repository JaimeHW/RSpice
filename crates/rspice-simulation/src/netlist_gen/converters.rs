//! The cards of a multi-bit converter placement: an `adc` or `dac` A-card
//! and its `.MODEL`, plus the resistor a DAC's output resistance is.

use rspice_design::schematic::converter_catalog::{
    ConverterKind, ConverterShape, choice, converter_settings, setting, setting_value,
    validate_converter_binding,
};

use super::*;

impl NetlistGenerator<'_> {
    /// Whether anything meets the terminal of `component_id` at `point`: a
    /// wire, a label, or another part's terminal.
    pub(super) fn catalog_terminal_is_connected(&self, component_id: u64, point: Point) -> bool {
        let Some(net_id) = self.connectivity.point_to_net.get(&point).copied() else {
            return false;
        };
        if self
            .connectivity
            .nets
            .iter()
            .find(|net| net.id == net_id)
            .is_some_and(|net| net.points.len() > 1 || net.label.is_some())
        {
            return true;
        }
        self.schematic.components.iter().any(|candidate| {
            candidate.id != component_id
                && self
                    .component_terminal_positions(candidate)
                    .iter()
                    .any(|(_, candidate_point)| *candidate_point == point)
        })
    }

    /// Emit a converter's A-card, its model card, and a DAC's output
    /// resistor. A bit with nothing on it gets a net of its own, so the
    /// word is always whole; an open OVR or RDY is `null`.
    pub(super) fn generate_converter_instance(
        &mut self,
        component: &Component,
        binding: &rspice_design::schematic::component::LibraryCellInstance,
        node_names: &[String],
        terminal_points: &[Point],
        instance_name: &str,
    ) -> Option<String> {
        let (descriptor, shape) = match validate_converter_binding(binding) {
            Ok(found) => found,
            Err(error) => {
                self.refuse(
                    component,
                    format!("Converter '{}' is not executable: {error}", component.name),
                );
                return None;
            }
        };
        if node_names.len() != binding.terminal_order.len()
            || terminal_points.len() != node_names.len()
        {
            self.refuse(
                component,
                format!(
                    "Converter '{}' has {} nodes for its {} pins",
                    component.name,
                    node_names.len(),
                    binding.terminal_order.len()
                ),
            );
            return None;
        }
        // Each pin's node and whether a wire reaches it, read once so the
        // card below is free to record its model.
        let connected = terminal_points
            .iter()
            .map(|point| self.catalog_terminal_is_connected(component.id, *point))
            .collect::<Vec<_>>();
        let pin = |name: &str| -> Option<(String, bool)> {
            let index = binding.terminal_order.iter().position(|pin| pin == name)?;
            Some((node_names[index].clone(), connected[index]))
        };
        let node = |name: &str| pin(name).map(|(node, _)| node);
        let optional = |name: &str| match pin(name) {
            Some((node, true)) => node,
            _ => "null".to_owned(),
        };
        let word = (0..shape.bits)
            .map(|bit| {
                let name = format!("D{bit}");
                match pin(&name) {
                    Some((node, true)) => node,
                    _ => format!("{instance_name}#{name}"),
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        let references = if shape.reference_pins {
            format!(
                "{} {}",
                node("REF+").unwrap_or_default(),
                node("REF-").unwrap_or_default()
            )
        } else {
            "null null".to_owned()
        };
        let clock = if shape.clocked {
            node("CLK").unwrap_or_default()
        } else {
            "null".to_owned()
        };
        let params = rspice_design::parameters::parse_params_string(&component.params);
        let model_name = format!("{}_model", instance_name.to_ascii_lowercase());
        let card = match converter_model_parameters(descriptor.kind, shape, &params) {
            Ok(parameters) if parameters.is_empty() => {
                format!(".MODEL {model_name} {}", descriptor.model_type)
            }
            Ok(parameters) => format!(
                ".MODEL {model_name} {} ({})",
                descriptor.model_type,
                parameters.join(" ")
            ),
            Err(error) => {
                self.refuse(
                    component,
                    format!("Converter '{}': {error}", component.name),
                );
                return None;
            }
        };
        self.models.insert(model_name.clone(), card);

        let lines = match descriptor.kind {
            ConverterKind::Adc => {
                let input = if shape.differential {
                    format!(
                        "%vd({} {})",
                        node("IN+").unwrap_or_default(),
                        node("IN-").unwrap_or_default()
                    )
                } else {
                    node("IN").unwrap_or_default()
                };
                vec![format!(
                    "{instance_name} {input} {references} {clock} [{word}] {} {} {model_name}",
                    optional("OVR"),
                    optional("RDY")
                )]
            }
            ConverterKind::Dac => {
                let out = node("OUT").unwrap_or_default();
                let resistance =
                    setting_value(descriptor.kind, &params, setting::OUTPUT_RESISTANCE);
                let resistor = format!("R{instance_name}_ROUT");
                let (drive, resistor) = match (shape.current, resistance.is_empty()) {
                    // A current flows out of OUT into the circuit: the
                    // source drives from ground into OUT.
                    (true, true) => (format!("%id(0 {out})"), None),
                    (true, false) => (
                        format!("%id(0 {out})"),
                        Some(format!("{resistor} {out} 0 {resistance}")),
                    ),
                    (false, true) => (out, None),
                    (false, false) => {
                        let inner = format!("{instance_name}#OUT");
                        (
                            inner.clone(),
                            Some(format!("{resistor} {inner} {out} {resistance}")),
                        )
                    }
                };
                std::iter::once(format!(
                    "{instance_name} [{word}] {clock} {references} {drive} {model_name}"
                ))
                .chain(resistor)
                .collect()
            }
        };
        Some(lines.join("\n"))
    }
}

/// A converter's model parameters, each written only where it differs from
/// the code model's default, as the other XSPICE parts write theirs.
fn converter_model_parameters(
    kind: ConverterKind,
    shape: ConverterShape,
    params: &std::collections::HashMap<String, String>,
) -> Result<Vec<String>, String> {
    let value = |name: &str| setting_value(kind, params, name);
    let mut written = Vec::new();
    let mut number = |key: &str, name: &str, default: &str| {
        let text = value(name);
        if text.trim() != default {
            written.push(format!("{key}={text}"));
        }
    };
    match kind {
        ConverterKind::Adc => {
            if !shape.reference_pins {
                number("vmin", setting::RANGE_LOW, "0");
                number("vmax", setting::RANGE_HIGH, "1");
            }
            number("delay", setting::CONVERSION_TIME, "0");
            if shape.clocked {
                number("rdy_delay", setting::READY_DELAY, "0");
            }
        }
        ConverterKind::Dac => {
            if shape.current {
                number("vmin", setting::CURRENT_LOW, "0");
                number("vmax", setting::CURRENT_HIGH, "1");
            } else if !shape.reference_pins {
                number("vmin", setting::RANGE_LOW, "0");
                number("vmax", setting::RANGE_HIGH, "1");
            }
            number("settle", setting::SETTLING_TIME, "10n");
        }
    }
    number("offset", setting::OFFSET, "0");
    number("gain_error", setting::GAIN_ERROR, "0");
    if value(setting::CODING) == choice::TWOS_COMPLEMENT {
        written.push("coding=\"twos_complement\"".to_owned());
    }
    if kind == ConverterKind::Adc && value(setting::QUANTIZE) == choice::WHOLE_LSB {
        written.push("quantize=\"floor\"".to_owned());
    }
    if shape.clocked && value(setting::EDGE) == choice::FALLING {
        written.push("edge=\"falling\"".to_owned());
    }
    // A setting the sheet does not have is a stale or hand-written one.
    if let Some(unknown) = params.keys().find(|key| {
        !converter_settings(kind)
            .iter()
            .any(|setting| setting.name.eq_ignore_ascii_case(key))
    }) {
        return Err(format!("it has no setting called '{unknown}'"));
    }
    Ok(written)
}
