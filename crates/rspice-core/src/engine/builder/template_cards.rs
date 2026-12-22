//! The cards auto-bridge templates write, when one of them translates.
//!
//! An auto-bridge template writes A-cards, and passives beside them, that the
//! build adds after the deck's own elements are built: only then is it known
//! which nodes need a bridge. A card whose code model has a native equivalent
//! must become those elements all the same, and only the build's one pass
//! over the deck's elements makes them. So where a template writes such a
//! card, all it wrote is kept here and the deck is built once more with it
//! after the deck's own elements, as if the deck had written it there. Every
//! check and translation a card of the deck gets, it gets.
//!
//! What a kept card reads is settled first, in the scope the template wrote
//! it in: its model card is kept for it alone, with every parameter a number.
//! A template that writes no such card inserts its bridge in the one build.

use super::*;
use crate::circuit::ConverterInsertion;
use crate::netlist::ModelDef;

/// What earlier elaborations of a deck settled for the next one.
#[derive(Default)]
pub(super) struct Settled {
    /// The net aliased to node 0 before any node exists.
    pub(super) reference: Option<String>,
    /// The template cards built with the deck's own.
    pub(super) template_cards: TemplateCards,
}

/// How one elaboration of a deck ends.
pub(super) enum Elaborated {
    Circuit(Box<BuiltRfCircuit>),
    /// The deck connects node 0 nowhere: build it again with this net as
    /// node 0.
    Reference(String),
    /// Templates wrote cards that translate: build the deck again with them.
    TemplateCards(TemplateCards),
}

/// A bridge a kept card makes, by the names its nodes have in every build.
#[derive(PartialEq, Eq)]
struct ServedBridge {
    node: String,
    event_node: Option<String>,
    kind: XspiceAutoBridgeKind,
}

impl ServedBridge {
    fn of(node_names: &[String], bridge: &PlannedXspiceAutoBridge) -> Self {
        let name =
            |node| xspice_auto_bridge_node_label(Some(node_names), node).to_ascii_uppercase();
        Self {
            node: name(bridge.node),
            event_node: bridge.event_node.map(name),
            kind: bridge.kind,
        }
    }
}

/// The template a card came from, and the temperature its scope is read at.
#[derive(Clone, Copy)]
pub(super) struct TemplateScope<'a> {
    pub(super) key: &'a str,
    pub(super) temperature: crate::Value,
    pub(super) abort: &'a dyn AbortSignal,
}

/// The kept cards, with the bridges they make.
#[derive(Default)]
pub(super) struct TemplateCards {
    elements: Vec<Element>,
    models: Vec<ModelDef>,
    served: Vec<ServedBridge>,
    /// One card's converters each, for the run's converter report.
    converters: Vec<Vec<ConverterInsertion>>,
}

impl TemplateCards {
    pub(super) fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    pub(super) fn append(&mut self, mut later: Self) {
        self.elements.append(&mut later.elements);
        self.models.append(&mut later.models);
        self.served.append(&mut later.served);
        self.converters.append(&mut later.converters);
    }

    /// Put the cards after the deck's own elements and models.
    pub(super) fn join(
        &self,
        elements: &mut Vec<Element>,
        models: &mut Vec<ModelDef>,
        limits: &ResourceLimits,
    ) -> Result<(), SimulationError> {
        if self.is_empty() {
            return Ok(());
        }
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::FlattenedElements,
            elements.len() + self.elements.len(),
            limits.max_flattened_elements,
        )
        .map_err(SimulationError::ResourceLimit)?;
        elements.extend(self.elements.iter().cloned());
        models.extend(self.models.iter().cloned());
        Ok(())
    }

    /// Whether a template wrote the element named `name`.
    pub(super) fn wrote(&self, name: &str) -> bool {
        self.elements
            .iter()
            .any(|element| element.name.eq_ignore_ascii_case(name))
    }

    /// The deck's own elements among `elements`, which the supplies of its
    /// boundaries are read from: a bridge is no supply.
    pub(super) fn deck_elements<'e>(
        &self,
        elements: &'e [Element],
    ) -> std::borrow::Cow<'e, [Element]> {
        if self.is_empty() {
            return elements.into();
        }
        elements
            .iter()
            .filter(|element| {
                let name = match &element.provenance {
                    crate::netlist::ElementProvenance::TranslatedCodeModel { owner, .. } => owner,
                    _ => &element.name,
                };
                !self.wrote(name)
            })
            .cloned()
            .collect::<Vec<_>>()
            .into()
    }

    /// The event nodes the cards already connect, uppercase.
    #[cfg(feature = "veriloga")]
    pub(super) fn event_nodes(&self) -> HashSet<String> {
        self.served
            .iter()
            .filter_map(|bridge| bridge.event_node.clone())
            .collect()
    }

    /// Leave in `bridges` the ones no card makes.
    pub(super) fn leave_unserved(
        &self,
        circuit: &CircuitData,
        bridges: &mut Vec<PlannedXspiceAutoBridge>,
    ) {
        if self.is_empty() || bridges.is_empty() {
            return;
        }
        let node_names = circuit.node_names_sorted();
        bridges.retain(|bridge| !self.served.contains(&ServedBridge::of(&node_names, bridge)));
    }

    /// Record the converters the cards are, on the circuit they are built in.
    pub(super) fn record_converters(&self, circuit: &mut CircuitData) {
        for records in &self.converters {
            record_template_converters(circuit, records.clone());
        }
    }

    /// Keep the cards `elements` a template wrote for `bridges`, each settled
    /// in the scope of `generated`, the deck the template made.
    pub(super) fn keep(
        &mut self,
        circuit: &CircuitData,
        generated: &ModelResolution<'_>,
        elements: Vec<Element>,
        template: TemplateScope<'_>,
        bridges: &[&PlannedXspiceAutoBridge],
        converters: Vec<ConverterInsertion>,
    ) -> Result<(), SimulationError> {
        let node_names = circuit.node_names_sorted();
        self.served.extend(
            bridges
                .iter()
                .map(|bridge| ServedBridge::of(&node_names, bridge)),
        );
        self.converters.push(converters);
        for mut element in elements {
            let model = settle(&mut element, circuit, generated, template)?;
            self.models.extend(model);
            self.elements.push(element);
        }
        Ok(())
    }

    /// A name for a card of a template that no element of the deck and no
    /// card kept so far has, as the owner of its own or of others: `name`,
    /// or `name` with the first number that makes it one.
    pub(super) fn free_name(&self, name: &str, deck: &[Element]) -> String {
        let taken = |candidate: &str| {
            deck.iter().chain(&self.elements).any(|element| {
                element
                    .name
                    .get(..candidate.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(candidate))
                    && matches!(
                        element.name.as_bytes().get(candidate.len()),
                        None | Some(b'.')
                    )
            })
        };
        if !taken(name) {
            return name.to_owned();
        }
        (2usize..)
            .map(|number| format!("{name}_{number}"))
            .find(|candidate| !taken(candidate))
            .expect("a deck has fewer elements than there are numbers")
    }
}

/// Settle what `element` reads in the scope of `generated`: give it a model
/// card of its own, returned, whose parameters are all numbers and strings,
/// and a value that is a number.
fn settle(
    element: &mut Element,
    circuit: &CircuitData,
    generated: &ModelResolution<'_>,
    template: TemplateScope<'_>,
) -> Result<Option<ModelDef>, SimulationError> {
    let TemplateScope {
        key,
        temperature,
        abort,
    } = template;
    let own_name = |model: &str| format!("{model}__{}", element.name);
    if let ElementKind::Xspice { model, ports, .. } = &element.kind {
        let resolved = resolve_generated_xspice_model(circuit, generated, element, key)?;
        let card = ModelDef {
            name: own_name(model),
            model_type: resolved.code_model.name().to_owned(),
            params: resolved.numeric_params,
            expr_params: Vec::new(),
            string_params: resolved.string_params,
            string_vector_params: resolved.string_vector_params,
            real_vector_params: resolved.real_vector_params,
            real_vector_expr_params: Vec::new(),
            integer_vector_params: resolved.integer_vector_params,
        };
        element.kind = ElementKind::Xspice {
            model: card.name.clone(),
            pspice_u_timing: None,
            ports: ports.clone(),
            params: Vec::new(),
            expr_params: Vec::new(),
            string_params: Vec::new(),
            string_expr_params: Vec::new(),
            string_vector_params: Vec::new(),
            string_vector_expr_params: Vec::new(),
            real_vector_params: Vec::new(),
            real_vector_expr_params: Vec::new(),
        };
        return Ok(Some(card));
    }
    let name = element.name.clone();
    let (value, value_expr, model) = match &mut element.kind {
        ElementKind::Resistor {
            value,
            value_expr,
            model,
            ..
        }
        | ElementKind::Capacitor {
            value,
            value_expr,
            model,
            ..
        }
        | ElementKind::Inductor {
            value,
            value_expr,
            model,
            ..
        } => (value, value_expr, model),
        _ => return Err(unsupported_template_element(key, &name)),
    };
    if let Some(expression) = value_expr.take() {
        *value = resolved_element_value_expression(generated, temperature, &expression)
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "Generated XSPICE auto-bridge element '{name}' value '{expression}' is not a \
                     number the template settles"
                ))
            })?;
    }
    let Some(definition) = model
        .as_deref()
        .and_then(|model| find_model_def(generated, model))
    else {
        return Ok(None);
    };
    let mut card = definition.clone();
    for (parameter, _) in std::mem::take(&mut card.expr_params) {
        if let Some(settled) =
            model_card_parameter(generated, definition, temperature, &parameter, abort)?
        {
            card.params.push((parameter, settled));
        }
    }
    card.name = format!("{}__{name}", definition.name);
    *model = Some(card.name.clone());
    Ok(Some(card))
}
