//! Transformer and coupled inductor cards.
//!
//! Writes a transformer as its two winding inductors and their coupling, and
//! the mutual-inductance cards the drawing's couplings ask for. Which cards
//! those are and what they are named is decided in
//! `rspice_design::schematic::component`, which the design check reads too.

use super::*;
use rspice_design::properties::card_value::{card_number, with_card_words};
use rspice_design::schematic::component::{
    CardRole, CouplingCard, TransformerCards, coupling_cards,
};
use rspice_design::schematic::magnetic_core::{CoreCard, core_card};

impl<'a> NetlistGenerator<'a> {
    /// Each transformer's cards, with the nets its windings connect.
    pub(super) fn collect_transformer_lines(
        &mut self,
    ) -> Vec<(Component, Vec<String>, Vec<String>)> {
        let mut lines = Vec::new();
        for component in self.schematic.components.clone() {
            if component.kind != ComponentType::Transformer {
                continue;
            }

            if let Some(transformer_lines) = self.transformer_instance_lines(&component) {
                let nets = component
                    .terminal_positions()
                    .iter()
                    .map(|(_, position)| self.get_node_name(*position))
                    .collect();
                lines.push((component, transformer_lines, nets));
            }
        }
        lines
    }

    fn transformer_instance_lines(&mut self, component: &Component) -> Option<Vec<String>> {
        let component = &*with_card_words(component);
        let terminals = component.terminal_positions();
        let node_names: Vec<String> = terminals
            .iter()
            .map(|(_, pos)| self.get_node_name(*pos))
            .collect();
        if node_names.len() != 4 {
            self.refuse(
                component,
                format!(
                    "Transformer '{}' must expose exactly four winding terminals",
                    component.spice_instance_name()
                ),
            );
            return None;
        }

        let primary_inductance = component.value.trim();
        if primary_inductance.is_empty() {
            self.refuse(
                component,
                format!(
                    "Transformer '{}' is missing a primary inductance",
                    component.spice_instance_name()
                ),
            );
            return None;
        }
        if let Some(value) = card_number(primary_inductance)
            && (!value.is_finite() || value <= 0.0)
        {
            self.refuse(
                component,
                format!(
                    "Transformer '{}' has invalid primary inductance {}",
                    component.spice_instance_name(),
                    primary_inductance
                ),
            );
            return None;
        }

        let params = rspice_design::parameters::parse_params_string(&component.params);
        let ratio = params
            .get("turns_ratio")
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .unwrap_or("1");
        if let Some(value) = card_number(ratio)
            && (!value.is_finite() || value <= 0.0)
        {
            self.refuse(
                component,
                format!(
                    "Transformer '{}' has invalid turns ratio {}",
                    component.spice_instance_name(),
                    ratio
                ),
            );
            return None;
        }

        let explicit_secondary = params
            .get("ls")
            .map(|value| value.trim())
            .filter(|value| !value.is_empty());
        if let Some(value) = explicit_secondary {
            if let Some(parsed) = card_number(value)
                && (!parsed.is_finite() || parsed <= 0.0)
            {
                self.refuse(
                    component,
                    format!(
                        "Transformer '{}' has invalid secondary inductance {}",
                        component.spice_instance_name(),
                        value
                    ),
                );
                return None;
            }
            if ratio != "1" {
                self.warnings.push(format!(
                    "Transformer '{}' specifies both turns_ratio and secondary inductance; using explicit secondary inductance",
                    component.spice_instance_name()
                ));
            }
        }

        let coupling = params
            .get("k")
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .unwrap_or("0.999");
        if let Some(value) = card_number(coupling)
            && (!value.is_finite() || !(-1.0..=1.0).contains(&value))
        {
            self.refuse(
                component,
                format!(
                    "Transformer '{}' has invalid coupling factor {} (expected -1 <= k <= 1)",
                    component.spice_instance_name(),
                    coupling
                ),
            );
            return None;
        }

        let secondary_inductance = explicit_secondary
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| Self::derive_secondary_inductance(primary_inductance, ratio));

        let mut primary_params = HashMap::new();
        if let Some(value) = params
            .get("rp")
            .map(|value| value.trim())
            .filter(|value| !value.is_empty() && *value != "0")
        {
            primary_params.insert("rser".to_string(), value.to_string());
        }
        if let Some(value) = params
            .get("icp")
            .map(|value| value.trim())
            .filter(|value| !value.is_empty() && *value != "0")
        {
            primary_params.insert("ic".to_string(), value.to_string());
        }

        let mut secondary_params = HashMap::new();
        if let Some(value) = params
            .get("rs")
            .map(|value| value.trim())
            .filter(|value| !value.is_empty() && *value != "0")
        {
            secondary_params.insert("rser".to_string(), value.to_string());
        }
        if let Some(value) = params
            .get("ics")
            .map(|value| value.trim())
            .filter(|value| !value.is_empty() && *value != "0")
        {
            secondary_params.insert("ic".to_string(), value.to_string());
        }

        let TransformerCards {
            primary: primary_name,
            secondary: secondary_name,
            coupling: coupling_name,
        } = component.transformer_cards()?;

        let primary_nodes = self.format_nodes(&node_names[0..2], 2);
        let secondary_nodes = self.format_nodes(&node_names[2..4], 2);
        let primary_suffix = rspice_design::parameters::format_params_string(&primary_params);
        let secondary_suffix = rspice_design::parameters::format_params_string(&secondary_params);
        let primary_line = if primary_suffix.is_empty() {
            format!("{} {} {}", primary_name, primary_nodes, primary_inductance)
        } else {
            format!(
                "{} {} {} {}",
                primary_name, primary_nodes, primary_inductance, primary_suffix
            )
        };
        let secondary_line = if secondary_suffix.is_empty() {
            format!(
                "{} {} {}",
                secondary_name, secondary_nodes, secondary_inductance
            )
        } else {
            format!(
                "{} {} {} {}",
                secondary_name, secondary_nodes, secondary_inductance, secondary_suffix
            )
        };
        let coupling_line = format!(
            "{} {} {} {}",
            coupling_name, primary_name, secondary_name, coupling
        );

        Some(vec![primary_line, secondary_line, coupling_line])
    }

    fn derive_secondary_inductance(primary_inductance: &str, turns_ratio: &str) -> String {
        format!("{{({primary_inductance})*({turns_ratio})*({turns_ratio})}}")
    }

    /// The mutual-inductance cards the cellview's couplings ask for, as
    /// [`coupling_cards`] decides them; each coupling it refuses is an error.
    /// Each coupling card, with the component it is written for, the
    /// element it writes and its lines: the card, and after a core's card
    /// the model card the core writes.
    pub(super) fn collect_coupling_lines(&mut self) -> Vec<(u64, String, Vec<String>)> {
        let couplings = coupling_cards(&self.schematic.components);
        for (asking, refusal) in &couplings.refusals {
            self.refuse_by_id(*asking, refusal.to_string());
        }
        couplings
            .cards
            .into_iter()
            .map(|card| {
                let mut lines = vec![format!(
                    "{} {} {}",
                    card.name,
                    card.windings.join(" "),
                    card.coefficient
                )];
                if let Some(core) = self.coupling_core(&card) {
                    lines[0].push_str(&format!(" {}", core.model));
                    lines.extend(core.model_card);
                }
                (card.component, card.name.clone(), lines)
            })
            .collect()
    }

    /// The core a drawn coupling's card links its windings through, if any.
    fn coupling_core(&self, card: &CouplingCard) -> Option<CoreCard> {
        if card.role != CardRole::Element {
            return None;
        }
        let component = self.schematic.components.iter().find(|component| {
            component.id == card.component && component.kind == ComponentType::CoupledInductor
        })?;
        core_card(&component.params, &card.name)
    }

    /// Each winding a core couples, by its written name without case, with
    /// its turns on the core, which its card writes in place of its
    /// inductance. A coupling whose turns do not number its windings is an
    /// error.
    pub(super) fn core_winding_turns(&mut self) -> HashMap<String, String> {
        let mut turns = HashMap::new();
        for card in coupling_cards(&self.schematic.components).cards {
            let Some(core) = self.coupling_core(&card) else {
                continue;
            };
            if core.turns.len() != card.windings.len() {
                self.refuse_by_id(
                    card.component,
                    format!(
                        "Coupling '{}' gives {} turns for {} windings; its Turns needs one number for each winding, in the order Windings lists them",
                        card.name,
                        core.turns.len(),
                        card.windings.len()
                    ),
                );
                continue;
            }
            for (winding, count) in card.windings.iter().zip(core.turns) {
                turns.insert(winding.to_ascii_uppercase(), count);
            }
        }
        turns
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use num_complex::Complex64;
    use rspice_core::{Engine, Netlist};
    use rspice_design::schematic::net_label::NetLabel;

    fn circuit(kind: ComponentType, coefficient: &str, reversed: bool) -> Schematic {
        let mut schematic = Schematic::default();
        let mut source = Component::new(1, ComponentType::VoltageSource, Point::origin())
            .with_name_value("V1", "0.5");
        source.params = "ac=1".to_owned();
        let resistor = Component::new(2, ComponentType::Resistor, Point::new(200, 0))
            .with_name_value("R1", "50");
        let mut add = |component: Component, nodes: &[&str]| {
            let document = schematic.document_mut_for_test();
            for ((_, point), node) in component.terminal_positions().iter().zip(nodes) {
                document.net_labels.push(NetLabel::new(
                    document.net_labels.len() as u64 + 1,
                    *point,
                    *node,
                ));
            }
            document.components.push(component);
        };
        add(source, &["in", "0"]);
        add(resistor, &["in", "p"]);
        let secondary = if reversed { ["0", "s"] } else { ["s", "0"] };
        if kind == ComponentType::Transformer {
            let mut transformer =
                Component::new(3, kind, Point::new(400, 0)).with_name_value("T1", "10m");
            transformer.params = format!("ls=40m k={coefficient}");
            add(transformer, &["p", "0", secondary[0], secondary[1]]);
        } else {
            let mut primary = Component::new(3, ComponentType::Inductor, Point::new(400, 0))
                .with_name_value("L1", "10m");
            if kind == ComponentType::Inductor {
                primary.params = format!("coupled_to=L2 coupling_factor={coefficient}");
            }
            add(primary, &["p", "0"]);
            add(
                Component::new(4, ComponentType::Inductor, Point::new(600, 0))
                    .with_name_value("L2", "40m"),
                &secondary,
            );
            if kind == ComponentType::CoupledInductor {
                let mut coupling =
                    Component::new(5, kind, Point::new(800, 0)).with_name_value("K1", coefficient);
                coupling.params = "inductors=\"L1 L2\"".to_owned();
                add(coupling, &[]);
            }
        }
        schematic
    }

    fn generated(schematic: &Schematic) -> super::super::NetlistResult {
        let buffers: HashMap<String, SchematicDocument> = HashMap::new();
        let hierarchy = HierarchySource::from_buffers(&buffers);
        generate_netlist_hierarchical(
            schematic,
            &[],
            &hierarchy,
            &crate::netlist_gen::NetlistSourceData::fixture(),
        )
    }

    #[test]
    fn signed_schematic_coupling_preserves_observable_secondary_polarity() {
        for kind in [
            ComponentType::CoupledInductor,
            ComponentType::Inductor,
            ComponentType::Transformer,
        ] {
            for coefficient in [-1.0, -0.75, 0.0, 0.75, 1.0] {
                for reversed in [false, true] {
                    let schematic = circuit(kind, &coefficient.to_string(), reversed);
                    let generated = generated(&schematic);
                    assert!(
                        generated.errors.is_empty(),
                        "{kind:?}, {coefficient}: {:?}",
                        generated.errors
                    );
                    let deck = Netlist::parse(&generated.netlist).unwrap();
                    let engine = Engine::default();
                    for point in engine.run_ac(&deck, &[100.0, 1000.0, 10000.0]).unwrap() {
                        let omega = std::f64::consts::TAU * point.frequency;
                        let orientation = if reversed { -1.0 } else { 1.0 };
                        let mutual = coefficient * orientation * 0.02;
                        let expected = Complex64::new(0.0, omega * mutual)
                            / Complex64::new(50.0, omega * 0.01);
                        let secondary = point
                            .node_names
                            .iter()
                            .position(|node| node.eq_ignore_ascii_case("s"))
                            .unwrap_or_else(|| {
                                panic!(
                                    "Secondary node missing from {:?}:\n{}",
                                    point.node_names, generated.netlist
                                )
                            });
                        assert!(
                            (point.voltages[secondary] - expected).norm() < 2e-12,
                            "{kind:?}, k={coefficient}, reversed={reversed}: {} vs {expected}\n{}",
                            point.voltages[secondary],
                            generated.netlist
                        );
                    }
                }
            }
        }
    }

    /// A Jiles-Atherton core writes each winding's turns as its value and
    /// the core in the model's centimetres, so the drawing, its secondary
    /// loaded by 4 Ohm, answers AC as the same core written by hand does.
    #[test]
    fn a_core_coupling_writes_its_turns_and_its_core_in_centimetres() {
        let mut schematic = circuit(ComponentType::CoupledInductor, "1", false);
        let load = Component::new(6, ComponentType::Resistor, Point::new(1000, 0))
            .with_name_value("R2", "4");
        let document = schematic.document_mut_for_test();
        for ((_, point), node) in load.terminal_positions().iter().zip(["s", "0"]) {
            document.net_labels.push(NetLabel::new(
                document.net_labels.len() as u64 + 1,
                *point,
                node,
            ));
        }
        document.components.push(load);
        schematic.document_mut_for_test().components[4].params = "inductors=\"L1 L2\" \
             core=Jiles-Atherton core_turns=\"40 10\" core_ms=1.6e6 core_area=25 \
             core_path=50 core_gap=0.5"
            .to_owned();
        let result = generated(&schematic);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let deck = &result.netlist;
        let card = |head: &str| {
            deck.lines()
                .find(|line| line.starts_with(head))
                .unwrap_or_else(|| panic!("no {head} card in\n{deck}"))
        };
        assert_eq!(card("L1 "), "L1 p 0 40");
        assert_eq!(card("L2 "), "L2 s 0 10");
        assert_eq!(card("K1 "), "K1 L1 L2 1 K1_core");
        assert_eq!(
            card(".model K1_core"),
            ".model K1_core CORE(LEVEL=2 MS=1600000 AREA=0.25 PATH=5 GAP=0.05)"
        );
        let by_hand = Netlist::parse(
            "core by hand\nV1 in 0 0.5 AC 1\nR1 in p 50\nL1 p 0 40\nL2 s 0 10\nR2 s 0 4\n\
             K1 L1 L2 1 core\n.model core CORE(LEVEL=2 MS=1.6e6 AREA=0.25 PATH=5 GAP=0.05)\n.end\n",
        )
        .unwrap();
        let frequencies = [10.0, 1e3, 1e5];
        let engine = Engine::default();
        let drawn = engine
            .run_ac(&Netlist::parse(deck).unwrap(), &frequencies)
            .unwrap();
        let written = engine.run_ac(&by_hand, &frequencies).unwrap();
        for (drawn, written) in drawn.iter().zip(&written) {
            let node = |point: &rspice_core::analysis::AcResult, name: &str| {
                let index = point
                    .node_names
                    .iter()
                    .position(|node| node.eq_ignore_ascii_case(name))
                    .unwrap_or_else(|| panic!("no node {name}"));
                point.voltages[index]
            };
            for name in ["p", "s"] {
                let (actual, expected) = (node(drawn, name), node(written, name));
                assert!(
                    (actual - expected).norm() <= 1e-12 * expected.norm().max(1e-300),
                    "{name} at {} Hz: {actual} vs {expected}",
                    drawn.frequency
                );
            }
            assert!(node(drawn, "s").norm() > 0.0);
        }

        // Turns that do not number the windings are refused by name.
        schematic.document_mut_for_test().components[4].params =
            "inductors=\"L1 L2\" core=Jiles-Atherton core_turns=40".to_owned();
        assert!(
            generated(&schematic)
                .errors
                .iter()
                .any(|error| error.contains("Coupling 'K1' gives 1 turns for 2 windings")),
        );
    }

    #[test]
    fn invalid_schematic_coupling_is_refused_without_clamping() {
        for kind in [
            ComponentType::CoupledInductor,
            ComponentType::Inductor,
            ComponentType::Transformer,
        ] {
            for coefficient in [
                "-1.01", "1.01", "NaN", "inf", "-inf", "+inf", "1010m", "-1.1k",
            ] {
                let schematic = circuit(kind, coefficient, false);
                let before = schematic.document().components.clone();
                let result = generated(&schematic);
                assert!(
                    result
                        .errors
                        .iter()
                        .any(|error| error.contains("invalid coupling")),
                    "{kind:?}, k={coefficient}: {:?}",
                    result.errors
                );
                assert_eq!(schematic.document().components, before);
            }
        }
    }

    #[test]
    fn inductor_coupling_property_accepts_signed_values_and_keeps_absence_distinct() {
        use rspice_design::properties::PropertyCatalog;
        use rspice_design::properties::PropertyValue;

        let registry = PropertyCatalog::new();
        let definition = registry
            .get(ComponentType::Inductor)
            .unwrap()
            .get("coupling_factor")
            .unwrap();
        for value in [-1.0, -0.75, -0.0, 0.0, 0.75, 1.0] {
            definition.validate(&PropertyValue::number(value)).unwrap();
        }
        for value in [-1.01, 1.01, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(definition.validate(&PropertyValue::number(value)).is_err());
        }

        for params in ["", "coupling_factor=0", "coupling_factor=-0"] {
            let mut schematic = circuit(ComponentType::Inductor, "0", false);
            schematic.document_mut_for_test().components[2].params = params.to_owned();
            let result = generated(&schematic);
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            let deck = Netlist::parse(&result.netlist).unwrap();
            assert!(!deck.elements.iter().any(|element| matches!(
                element.kind,
                rspice_core::netlist::ElementKind::Coupling { .. }
            )));
        }
        let mut schematic = circuit(ComponentType::Inductor, "-0.75", false);
        schematic.document_mut_for_test().components[2].params = "coupling_factor=-0.75".to_owned();
        assert!(
            generated(&schematic)
                .errors
                .iter()
                .any(|error| error.contains("no target winding"))
        );
        schematic.document_mut_for_test().components[2].params = "coupled_to=L2".to_owned();
        assert!(
            generated(&schematic)
                .errors
                .iter()
                .any(|error| error.contains("missing a coupling factor"))
        );
    }

    #[test]
    fn reciprocal_coupling_definitions_must_agree_in_polarity() {
        let mut schematic = circuit(ComponentType::Inductor, "-0.75", false);
        schematic.document_mut_for_test().components[3].params =
            "coupled_to=L1 coupling_factor=-0.75".to_owned();
        let result = generated(&schematic);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let deck = Netlist::parse(&result.netlist).unwrap();
        assert_eq!(
            deck.elements
                .iter()
                .filter(|element| matches!(
                    element.kind,
                    rspice_core::netlist::ElementKind::Coupling { .. }
                ))
                .count(),
            1
        );

        schematic.document_mut_for_test().components[3].params =
            "coupled_to=L1 coupling_factor=0.75".to_owned();
        assert!(
            generated(&schematic)
                .errors
                .iter()
                .any(|error| error.contains("Conflicting coupling definitions"))
        );
    }
}
