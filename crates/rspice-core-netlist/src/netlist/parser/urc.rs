//! ngspice's uniform distributed RC line, `Uxxx n1 n2 n3 mname L=len
//! [N=lumps]` with a `URC` model card, read as the lumped ladder ngspice
//! builds from it (`urcsetup.c`): resistors along both halves of the line,
//! each section's shunt a capacitor, or a diode when the card gives `ISPERL`.
//!
//! ngspice builds the ladder once every card of the deck is read, so a line
//! binds its card wherever either sits, and a card inside a subcircuit serves
//! that subcircuit's lines ahead of a root card of the same name. A line is
//! read where it stands into a placeholder that keeps its place, which the
//! subcircuit's `.ends` points at the card its scope sees, and becomes its
//! ladder once the deck is read ([`expand_held_lines`]). A line of a
//! subcircuit whose length or section count each instance sets becomes the
//! ladder of each instance as the hierarchy is flattened
//! ([`realize_urc_line`]).

use super::*;
use crate::netlist::{ElementOrigins, ElementProvenance, UrcCard, UrcLine, element_origin_key};
use std::sync::Arc;

/// The model type that makes a `U` card a distributed RC line rather than a
/// PSpice digital primitive.
const URC_MODEL_TYPE: &str = "URC";

/// The URC lines a parse holds in place until every card of the deck is read.
#[derive(Debug, Default)]
pub(super) struct UrcLines {
    /// What the root's lines declare, which names every URC card of the deck.
    declared: Arc<forward_params::ForwardParameterNames>,
    /// The element-origin key, scope and name, of each held line.
    held: rustc_hash::FxHashSet<String>,
}

impl UrcLines {
    /// Holds the lines that name one of the URC cards `declared` names.
    pub(super) fn new(declared: Arc<forward_params::ForwardParameterNames>) -> Self {
        Self {
            declared,
            held: Default::default(),
        }
    }

    /// Whether a `U` card names a URC model card: one the deck declares
    /// anywhere, or one already read.
    pub(super) fn names_urc_model(&self, line: &str, models: &[ModelDef]) -> bool {
        model_field(line).is_some_and(|name| {
            self.declared.declares_urc_model(name) || urc_model(models, name).is_some()
        })
    }

    /// Whether `element`, a card of `scope`, is a line held for its model card.
    pub(super) fn holds(&self, element: &Element, scope: Option<&str>) -> bool {
        is_held(&self.held, element, scope)
    }

    /// Whether an `S` card names an N-port model card (type `S` or `LIN`):
    /// one the deck declares anywhere, or one already read. The model is the
    /// last field before the first `name=value`.
    pub(super) fn names_nport_model(&self, line: &str, models: &[ModelDef]) -> bool {
        let model = line
            .split_whitespace()
            .skip(1)
            .take_while(|field| !field.contains('='))
            .last();
        model.is_some_and(|name| {
            self.declared.declares_nport_model(name)
                || models.iter().rev().any(|model| {
                    model.name.eq_ignore_ascii_case(name)
                        && super::nport::is_nport_model_type(&model.model_type)
                })
        })
    }
}

/// The name a `U` card gives in its model field.
fn model_field(line: &str) -> Option<&str> {
    line.split_whitespace().nth(4)
}

/// The name a `.model` card declares when its type is URC.
pub(super) fn is_urc_model_card(card: &str) -> Option<String> {
    let mut words = card.split_whitespace();
    if !words.next()?.eq_ignore_ascii_case(".model") {
        return None;
    }
    let name = words.next()?;
    let model_type = words.next()?.split('(').next()?;
    model_type
        .eq_ignore_ascii_case(URC_MODEL_TYPE)
        .then(|| name.to_ascii_uppercase())
}

fn urc_model<'a>(models: &'a [ModelDef], name: &str) -> Option<&'a ModelDef> {
    models.iter().rev().find(|model| {
        model.name.eq_ignore_ascii_case(name)
            && model.model_type.eq_ignore_ascii_case(URC_MODEL_TYPE)
    })
}

/// The error for a card shaped like a URC line, `Uxxx n1 n2 n3 mname
/// [L=len] [N=lumps]`, whose model no card of the deck defines as URC.
pub(super) fn unbound_line(fields: &[String], line_num: usize) -> Option<ParseError> {
    let urc_shaped = fields.len() >= 5
        && fields[5..].iter().all(|field| {
            field.split_once('=').is_some_and(|(key, value)| {
                !value.is_empty()
                    && (key.eq_ignore_ascii_case("L") || key.eq_ignore_ascii_case("N"))
            })
        });
    urc_shaped.then(|| ParseError::Syntax {
        line: line_num,
        message: format!(
            "'{}' reads as a URC line, but no .model card defines '{}' as URC",
            fields[0], fields[4]
        ),
    })
}

/// Read a URC line where it stands, in the subcircuit `scope` or the root,
/// into a placeholder that holds its place, its nodes, its instance
/// parameters and its model name until [`expand_held_lines`] builds its
/// ladder.
pub(super) fn read_line(
    stream: &mut TokenStream,
    line_num: usize,
    scope: Option<&str>,
    elements: &mut Vec<Element>,
    lines: &mut UrcLines,
    params: &ParamContext,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let left = expect_node(stream, line_num)?;
    let right = expect_node(stream, line_num)?;
    let ground = expect_node(stream, line_num)?;
    let model_name = expect_model_name(stream, line_num)?;
    let invalid = |message: String| ParseError::Syntax {
        line: line_num,
        message,
    };

    let mut length = None;
    let mut lumps = None;
    loop {
        skip_commas(stream);
        if matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            break;
        }
        let key = expect_ident(stream, line_num)?;
        if !stream.consume(&TokenKind::Equals) {
            return Err(invalid(format!("URC line '{name}': expected {key}=value")));
        }
        let value = match take_deferrable_value(stream, params, scope.is_some()) {
            Some(DeferrableValue::Resolved(value)) => ParametricValue::Resolved(value),
            Some(DeferrableValue::Deferred(text)) if scope.is_some() => {
                ParametricValue::Expression(text)
            }
            _ => {
                return Err(invalid(format!(
                    "URC line '{name}': {key} must be a number"
                )));
            }
        };
        match key.to_ascii_uppercase().as_str() {
            "L" => length = Some(value),
            "N" => lumps = Some(value),
            _ => {
                return Err(invalid(format!(
                    "URC line '{name}' has no instance parameter '{key}'; it takes L and N"
                )));
            }
        }
    }

    let mut numbers = Vec::new();
    let mut expressions = Vec::new();
    match length {
        Some(ParametricValue::Expression(text)) => expressions.push(("L".to_owned(), text)),
        Some(ParametricValue::Resolved(length)) => {
            numbers.push((
                "L".to_owned(),
                checked_length(&name, length).map_err(invalid)?,
            ));
        }
        _ => return Err(invalid(needs_length(&name))),
    }
    match lumps {
        Some(ParametricValue::Expression(text)) => expressions.push(("N".to_owned(), text)),
        Some(ParametricValue::Resolved(lumps)) => {
            checked_lumps(&name, lumps).map_err(invalid)?;
            numbers.push(("N".to_owned(), lumps));
        }
        _ => {}
    }

    lines.held.insert(element_origin_key(scope, &name));
    elements.push(Element {
        name,
        kind: ElementKind::Xspice {
            model: model_name,
            pspice_u_timing: None,
            ports: Vec::new(),
            params: numbers,
            expr_params: expressions,
            string_params: Vec::new(),
            string_expr_params: Vec::new(),
            string_vector_params: Vec::new(),
            string_vector_expr_params: Vec::new(),
            real_vector_params: Vec::new(),
            real_vector_expr_params: Vec::new(),
        },
        nodes: vec![left, right, ground],
        provenance: ElementProvenance::Authored,
    });
    Ok(())
}

fn needs_length(name: &str) -> String {
    format!("URC line '{name}' needs a positive length L")
}

fn checked_length(name: &str, length: Value) -> Result<Value, String> {
    if length.is_finite() && length > 0.0 {
        Ok(length)
    } else {
        Err(needs_length(name))
    }
}

fn checked_lumps(name: &str, lumps: Value) -> Result<i32, String> {
    if lumps >= 1.0 && lumps.fract() == 0.0 && lumps <= f64::from(i32::MAX) {
        Ok(lumps as i32)
    } else {
        Err(format!(
            "URC line '{name}' needs a whole number of lumps N of at least 1"
        ))
    }
}

/// Replace every held URC line, in the root and in every copy of its
/// subcircuit, by the ladder its card makes, now that every card of the deck
/// is read.
pub(super) fn expand_held_lines(
    state: &mut ParseState,
    abort: &dyn AbortSignal,
) -> Result<(), ParseWithAbortError> {
    let held = std::mem::take(&mut state.urc_lines.held);
    if held.is_empty() {
        return Ok(());
    }
    let mut ladders = Ladders {
        held: &held,
        models: &state.models,
        origins: &mut state.element_origins,
        diode_models: Vec::new(),
        per_instance: Default::default(),
        refusals: Vec::new(),
    };
    ladders.expand(&mut state.elements, None, abort)?;
    ladders.expand_subcircuits(&mut state.subcircuits, abort)?;
    let (diode_models, per_instance) = (ladders.diode_models, ladders.per_instance);
    leave_late_refusals(&mut state.subcircuits, ladders.refusals)?;
    state.models.extend(diode_models);
    // Each ladder element carries its line's origin; the line itself is gone.
    for key in held.difference(&per_instance) {
        state.element_origins.remove(key);
    }
    Ok(())
}

fn is_held(held: &rustc_hash::FxHashSet<String>, element: &Element, scope: Option<&str>) -> bool {
    matches!(element.kind, ElementKind::Xspice { .. })
        && held.contains(&element_origin_key(scope, &element.name))
}

struct Ladders<'a> {
    held: &'a rustc_hash::FxHashSet<String>,
    models: &'a [ModelDef],
    origins: &'a mut ElementOrigins,
    /// The diode model each `ISPERL` line's sections share, one per line
    /// however many copies of its subcircuit the deck keeps.
    diode_models: Vec<ModelDef>,
    /// The origin keys of the lines each instance builds for itself.
    per_instance: rustc_hash::FxHashSet<String>,
    refusals: Vec<LateRefusal>,
}

impl Ladders<'_> {
    fn expand_subcircuits(
        &mut self,
        subcircuits: &mut [SubcircuitDef],
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        for (index, subcircuit) in subcircuits.iter_mut().enumerate() {
            poll_parse_abort(abort, index)?;
            for (scope, cards) in subcircuit.scoped_cards_mut() {
                self.expand(&mut cards.elements, Some(scope), abort)?;
            }
            self.expand_subcircuits(&mut subcircuit.nested_subcircuits, abort)?;
        }
        Ok(())
    }

    fn is_held(&self, element: &Element, scope: Option<&str>) -> bool {
        is_held(self.held, element, scope)
    }

    fn expand(
        &mut self,
        elements: &mut Vec<Element>,
        scope: Option<&str>,
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        if !elements.iter().any(|element| self.is_held(element, scope)) {
            return Ok(());
        }
        let mut expanded = Vec::with_capacity(elements.len());
        for (index, element) in std::mem::take(elements).into_iter().enumerate() {
            poll_parse_abort(abort, index)?;
            if self.is_held(&element, scope) {
                let origin = self
                    .origins
                    .get(&element_origin_key(scope, &element.name))
                    .cloned();
                match self.ladder(element, scope, &mut expanded) {
                    Err(ParseWithAbortError::Parse(error)) => self.refusals.push(LateRefusal {
                        scope: scope.map(str::to_owned),
                        element: None,
                        origin,
                        error,
                    }),
                    built => built?,
                }
            } else {
                expanded.push(element);
            }
        }
        *elements = expanded;
        Ok(())
    }

    /// Write the ladder ngspice builds for the held line `line`, or the line
    /// itself where each instance builds its own.
    fn ladder(
        &mut self,
        line: Element,
        scope: Option<&str>,
        elements: &mut Vec<Element>,
    ) -> Result<(), ParseWithAbortError> {
        let key = element_origin_key(scope, &line.name);
        let origin = self.origins.get(&key).cloned();
        let invalid = |message: String| -> ParseWithAbortError {
            match &origin {
                Some(origin) => ParseError::Syntax {
                    line: origin.line,
                    message: format!("{origin}: {message}"),
                },
                None => ParseError::InvalidValue(message),
            }
            .into()
        };
        let ElementKind::Xspice {
            model,
            params,
            expr_params,
            ..
        } = &line.kind
        else {
            return Err(invalid(format!("URC line '{}' was not held", line.name)));
        };
        let card = read_card(self.models, &line.name, model).map_err(invalid)?;
        if !expr_params.is_empty() {
            let given = |key: &str| {
                let number = params.iter().find(|(param, _)| param == key);
                let text = expr_params.iter().find(|(param, _)| param == key);
                number
                    .map(|(_, value)| ParametricValue::Resolved(*value))
                    .or_else(|| text.map(|(_, text)| ParametricValue::Expression(text.clone())))
            };
            let deferred = UrcLine {
                card,
                length: given("L").ok_or_else(|| invalid(needs_length(&line.name)))?,
                lumps: given("N"),
                multiplicity: 1.0,
            };
            self.per_instance.insert(key);
            elements.push(Element {
                kind: ElementKind::UrcLine(Box::new(deferred)),
                ..line
            });
            return Ok(());
        }
        let number = |key: &str| {
            params
                .iter()
                .find(|(param, _)| param == key)
                .map(|(_, value)| *value)
        };
        let diode_model = match scope {
            Some(scope) => qualify_local_model_name(scope, &diode_model_name(&line.name)),
            None => diode_model_name(&line.name),
        };
        let (sections, diode) = build_ladder(
            &line,
            &card,
            number("L").unwrap_or_default(),
            number("N"),
            diode_model,
        )
        .map_err(invalid)?;
        if let Some(diode) = diode
            && !self
                .diode_models
                .iter()
                .any(|model| model.name == diode.name)
        {
            self.diode_models.push(diode);
        }
        if let Some(origin) = origin {
            for section in &sections {
                self.origins
                    .insert(element_origin_key(scope, &section.name), origin.clone());
            }
        }
        elements.extend(sections);
        Ok(())
    }
}

/// The values of the URC card `model` that the line `name` names, with
/// ngspice's defaults (`urcsetup.c`).
fn read_card(models: &[ModelDef], name: &str, model: &str) -> Result<UrcCard, String> {
    let card = urc_model(models, model)
        .ok_or_else(|| format!("URC line '{name}' names no URC model '{model}'"))?;
    let given = |key: &str| -> Result<Option<Value>, String> {
        if card
            .expr_params
            .iter()
            .any(|(param, _)| param.eq_ignore_ascii_case(key))
        {
            return Err(format!(
                "URC model '{model}' parameter {key} must be a number"
            ));
        }
        Ok(card
            .params
            .iter()
            .rev()
            .find(|(param, _)| param.eq_ignore_ascii_case(key))
            .map(|(_, value)| *value))
    };
    let values = UrcCard {
        k: given("K")?.unwrap_or(1.5),
        fmax: given("FMAX")?.unwrap_or(1e9),
        rperl: given("RPERL")?.unwrap_or(1000.0),
        cperl: given("CPERL")?.unwrap_or(1e-12),
        isperl: given("ISPERL")?,
        rsperl: given("RSPERL")?.unwrap_or(0.0),
    };
    let positive = |value: f64| value.is_finite() && value > 0.0;
    let nonnegative = |value: f64| value.is_finite() && value >= 0.0;
    for (key, valid) in [
        ("K", values.k.is_finite() && values.k > 1.0),
        ("FMAX", positive(values.fmax)),
        ("RPERL", positive(values.rperl)),
        ("CPERL", nonnegative(values.cperl)),
        ("ISPERL", values.isperl.is_none_or(nonnegative)),
        ("RSPERL", nonnegative(values.rsperl)),
    ] {
        if !valid {
            return Err(format!(
                "URC model '{model}' has an invalid {key}; K must exceed 1, FMAX and \
                 RPERL must be positive, CPERL, ISPERL and RSPERL nonnegative"
            ));
        }
    }
    Ok(values)
}

/// The diode model the sections of the line `name` share, in its own scope.
pub(in crate::netlist) fn diode_model_name(name: &str) -> String {
    format!("{}#URC", name.to_ascii_uppercase())
}

/// The ladder of `element`, a line of a subcircuit, in an instance that gives
/// it `length` and `lumps`, with the diode model its sections share, named
/// `diode_model`, when its card gives `ISPERL`.
pub(in crate::netlist) fn realize_urc_line(
    element: &Element,
    line: &UrcLine,
    length: Value,
    lumps: Option<Value>,
    diode_model: String,
) -> Result<(Vec<Element>, Option<ModelDef>), ParseError> {
    build_ladder(element, &line.card, length, lumps, diode_model)
        .map_err(|message| ParseError::Syntax { line: 0, message })
}

/// The ladder ngspice builds (`urcsetup.c`).
fn build_ladder(
    line: &Element,
    card: &UrcCard,
    length: Value,
    lumps: Option<Value>,
    diode_model: String,
) -> Result<(Vec<Element>, Option<ModelDef>), String> {
    let name = &line.name;
    let [left, right, ground] = line.nodes.as_slice() else {
        return Err(format!("URC line '{name}' needs three nodes"));
    };
    let length = checked_length(name, length)?;
    let k = card.k;
    let r0 = length * card.rperl;
    let c0 = length * card.cperl;
    let lumps = match lumps {
        Some(lumps) => checked_lumps(name, lumps)?,
        None => {
            let wnorm = card.fmax * r0 * c0 * 2.0 * std::f64::consts::PI;
            if wnorm < 35.0 {
                3
            } else {
                let ratio = (k - 1.0) / k;
                ((wnorm * ratio * ratio).ln() / k.ln()).max(3.0) as i32
            }
        }
    };

    let r1 = r0 * (k - 1.0) / (2.0 * k.powi(lumps) - 2.0);
    let shunt_denominator = k.powi(lumps - 1) * (k + 1.0) - 2.0;
    let c1 = c0 * (k - 1.0) / shunt_denominator;
    let tag = name.to_ascii_uppercase();
    let diode = card.isperl.map(|isperl| ModelDef {
        name: diode_model,
        model_type: "D".to_owned(),
        params: vec![
            ("CJO".to_owned(), c1),
            ("RS".to_owned(), length * f64::from(lumps) * card.rsperl),
            (
                "IS".to_owned(),
                length * isperl * (k - 1.0) / shunt_denominator,
            ),
        ],
        expr_params: Vec::new(),
        string_params: Vec::new(),
        string_vector_params: Vec::new(),
        real_vector_params: Vec::new(),
        real_vector_expr_params: Vec::new(),
        integer_vector_params: Vec::new(),
        tolerances: Vec::new(),
    });

    let element = |name: String, kind: ElementKind, nodes: Vec<String>| Element {
        name,
        kind,
        nodes,
        provenance: ElementProvenance::Authored,
    };
    let resistor = |value: f64| ElementKind::Resistor {
        value,
        value_expr: None,
        model: None,
        instance_params: Vec::new(),
        deferred_params: Vec::new(),
    };
    let shunt = |side: &str, index: i32, node: &str, scale: f64| match &diode {
        Some(model) => element(
            format!("D{tag}#{side}{index}"),
            ElementKind::Diode {
                model: model.name.clone(),
                instance_params: vec![("AREA".to_owned(), scale)],
                deferred_params: Vec::new(),
            },
            vec![node.to_owned(), ground.clone()],
        ),
        None => element(
            format!("C{tag}#{side}{index}"),
            ElementKind::Capacitor {
                value: scale * c1,
                value_expr: None,
                initial_voltage: None,
                model: None,
                instance_params: Vec::new(),
                deferred_params: Vec::new(),
            },
            vec![node.to_owned(), ground.clone()],
        ),
    };

    // Sections grow by K from both ends toward the middle node, where the
    // two halves meet.
    let mut elements = Vec::new();
    let mut low_left = left.clone();
    let mut high_right = right.clone();
    let mut scale = 1.0;
    for index in 1..=lumps {
        let high_left = format!("{tag}#HI{index}");
        let low_right = if index == lumps {
            high_left.clone()
        } else {
            format!("{tag}#LO{index}")
        };
        elements.push(element(
            format!("R{tag}#LO{index}"),
            resistor(scale * r1),
            vec![low_left, low_right.clone()],
        ));
        elements.push(element(
            format!("R{tag}#HI{index}"),
            resistor(scale * r1),
            vec![high_left.clone(), high_right],
        ));
        elements.push(shunt("LO", index, &low_right, scale));
        if index != lumps {
            elements.push(shunt("HI", index, &high_left, scale));
        }
        scale *= k;
        low_left = low_right;
        high_right = high_left;
    }
    Ok((elements, diode))
}
