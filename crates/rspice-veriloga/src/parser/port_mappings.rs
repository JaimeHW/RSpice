//! IEEE 1364-2005 section 12.3 non-ANSI ports. A header slot has its
//! own external name and may refer to several internal terminals. Lower
//! directional connections to assignments, bidirectional ones to switches.

use super::*;
use std::collections::{HashMap, HashSet};

pub(super) struct Mapping {
    external: SmolStr,
    target: Option<DigitalLValue>,
    span: Span,
}

fn unsupported(span: Span, message: impl Into<String>) -> ParseError {
    ParseError::new(
        ParseErrorKind::UnsupportedConstruct {
            context: "non-ANSI module port mapping".into(),
            found: message.into(),
        },
        span,
    )
}

impl Parser<'_> {
    pub(super) fn parse_non_ansi_port(
        &mut self,
        module: &mut Module,
        mappings: &mut Vec<Mapping>,
        seen: &mut HashSet<SmolStr>,
    ) -> Result<(), ParseError> {
        let span = self.current_span();
        let alias = if self.match_token(TokenKind::Dot) {
            let name: SmolStr = self.expect_identifier("external port name")?.into();
            self.expect(TokenKind::LParen)?;
            Some(name)
        } else {
            None
        };
        let target =
            if self.check(TokenKind::RParen) || (alias.is_none() && self.check(TokenKind::Comma)) {
                None
            } else if alias.is_none()
                && !self.check(TokenKind::LBrace)
                && !self.peek_is(TokenKind::LBracket)
            {
                let name: SmolStr = self.expect_identifier("port name")?.into();
                if seen.insert(name.clone()) {
                    module.ports.push(Port { name, span });
                    return Ok(());
                }
                Some(DigitalLValue::Identifier { name, span })
            } else {
                Some(self.parse_digital_lvalue()?)
            };
        let external = if let Some(name) = alias {
            self.expect(TokenKind::RParen)?;
            if !seen.insert(name.clone()) {
                return Err(unsupported(
                    span,
                    format!("repeated external name '{name}'"),
                ));
            }
            if matches!(&target, Some(DigitalLValue::Identifier{name:internal,..}) if *internal==name)
            {
                module.ports.push(Port { name, span });
                return Ok(());
            }
            name
        } else {
            let mut name: SmolStr = format!("__rspice$port_{}", module.ports.len()).into();
            while self.authored_identifiers.contains(&name) {
                name = format!("{name}_").into()
            }
            std::sync::Arc::make_mut(module.unnamed_ports.get_or_insert_with(Default::default))
                .insert(name.clone());
            name
        };
        module.ports.push(Port {
            name: external.clone(),
            span,
        });
        mappings.push(Mapping {
            external,
            target,
            span,
        });
        Ok(())
    }
}

pub(super) fn lower(module: &mut Module, mappings: Vec<Mapping>) -> Result<(), ParseError> {
    if mappings.is_empty() {
        return Ok(());
    }
    let declarations: HashMap<_, _> = module
        .port_declarations
        .iter()
        .flat_map(|decl| decl.names.iter().map(move |name| (name.clone(), decl)))
        .collect();
    let mut mapped = HashSet::new();
    for m in &mappings {
        if declarations.contains_key(&m.external) {
            return Err(unsupported(
                m.span,
                format!(
                    "external alias '{}' conflicts with an internal port",
                    m.external
                ),
            ));
        }
        mapped.insert(m.external.clone());
    }
    let mut direct = HashSet::new();
    for port in &module.ports {
        if !mapped.contains(&port.name) {
            if !declarations.contains_key(&port.name) {
                return Err(missing(&port.name, port.span));
            }
            direct.insert(port.name.clone());
        }
    }
    let mut explicit = HashSet::new();
    for decl in &module.digital_nets {
        explicit.extend(decl.items.iter().map(|item| item.name.clone()))
    }
    for decl in &module.digital_variables {
        explicit.extend(decl.items.iter().map(|item| item.name.clone()))
    }
    let mut removed = HashSet::new();
    let mut added = Vec::new();
    for Mapping {
        external,
        mut target,
        span,
    } in mappings
    {
        let mut direction = None;
        let mut signedness = Signedness::Unsigned;
        let mut widths = Vec::new();
        if let Some(target) = &mut target {
            let whole = matches!(target, DigitalLValue::Identifier { .. });
            let elements = match target {
                DigitalLValue::Concat { elements, .. } => elements.as_mut_slice(),
                target => std::slice::from_mut(target),
            };
            for part in elements {
                let original = part.span();
                let (name, reference) = match part {
                    DigitalLValue::Identifier { name, span }
                    | DigitalLValue::BitSelect { name, span, .. }
                    | DigitalLValue::PartSelect { name, span, .. } => (name, span),
                    _ => {
                        return Err(unsupported(
                            part.span(),
                            "expected a port name, bit or constant range",
                        ));
                    }
                };
                let decl = declarations
                    .get(name)
                    .ok_or_else(|| missing(name, original))?;
                // This generated connection is made at the declaration.
                // The internal name is legal earlier in the module header.
                *reference = decl.span;
                if decl.discipline.is_some()
                    || module.nets.iter().any(|net| net.names.contains(name))
                    || !matches!(
                        decl.net_type,
                        None | Some(PortNetType::Wire(_) | PortNetType::Reg)
                    )
                {
                    return Err(unsupported(
                        part.span(),
                        "a port expression requires four-state digital terminals",
                    ));
                }
                if direction
                    .replace(decl.direction)
                    .is_some_and(|d| d != decl.direction)
                {
                    return Err(unsupported(
                        part.span(),
                        "a port concatenation with different terminal directions",
                    ));
                }
                if !direct.contains(name)
                    && removed.insert(name.clone())
                    && !explicit.contains(name)
                {
                    module.digital_nets.push(DigitalNetDecl {
                        kind: DigitalNetKind::Wire,
                        nettype: None,
                        signedness: decl.signedness,
                        range: decl.range.clone(),
                        items: vec![DigitalDeclItem {
                            name: name.clone(),
                            dimensions: Vec::new(),
                            init: None,
                            span: decl.span,
                        }],
                        span: decl.span,
                    });
                }
                widths.push(match part {
                    DigitalLValue::Identifier { .. } => {
                        if whole {
                            signedness = decl.signedness
                        }
                        decl.range.clone()
                    }
                    DigitalLValue::PartSelect { msb, lsb, .. } => Some(VectorRange {
                        msb: (**msb).clone(),
                        lsb: (**lsb).clone(),
                        span,
                    }),
                    _ => None,
                });
            }
        }

        if target.is_none() {
            module.empty_ports.push(external.clone())
        }
        let direction = direction.unwrap_or(PortDirection::Input);
        let range = match widths.len() {
            0 => None,
            1 => widths.pop().unwrap(),
            _ => Some(concatenated_range(&widths, span)),
        };
        added.push(PortDeclaration {
            direction,
            discipline: None,
            signedness,
            range: range.clone(),
            net_type: None,
            nettype: None,
            names: vec![external.clone()],
            initializers: Vec::new(),
            attributes: Vec::new(),
            span,
        });
        let port = DigitalLValue::Identifier {
            name: external,
            span,
        };
        let Some(internal) = target else { continue };
        if direction == PortDirection::Inout {
            let terminals = vec![
                Parser::lvalue_as_expression(&port),
                Parser::lvalue_as_expression(&internal),
            ];
            if let Some(range) = range {
                module.gate_arrays.push(GateInstanceArray {
                    primitive: "tran".into(),
                    left: range.msb,
                    right: range.lsb,
                    terminals,
                    delay: None,
                    strength: None,
                    span,
                });
            } else {
                module.continuous_assigns.extend(Parser::gate_assignments(
                    digital::GatePrimitive::Tran,
                    terminals,
                    None,
                    span,
                )?);
            }
        } else {
            let (target, source) = if direction == PortDirection::Input {
                (internal, port)
            } else {
                (port, internal)
            };
            module.continuous_assigns.push(ContinuousAssign {
                target,
                value: Parser::lvalue_as_expression(&source),
                delay: None,
                strength: None,
                gate: None,
                span,
            });
        }
    }
    for decl in &mut module.port_declarations {
        decl.names.retain(|name| !removed.contains(name));
        decl.initializers
            .retain(|(name, _)| !removed.contains(name));
    }
    module
        .port_declarations
        .retain(|decl| !decl.names.is_empty());
    module.port_declarations.extend(added);
    Ok(())
}
fn missing(name: &str, span: Span) -> ParseError {
    unsupported(
        span,
        format!("internal terminal '{name}' has no port declaration"),
    )
}

/// Keep widths symbolic for instance parameters. A balanced sum keeps the
/// generated expression depth logarithmic in the number of terminals.
fn concatenated_range(parts: &[Option<VectorRange>], span: Span) -> VectorRange {
    fn number(value: i32, span: Span) -> Expression {
        Expression::Number(NumberLit {
            value: value as f64,
            raw: value.to_string().into(),
            span,
        })
    }
    fn binary(op: BinaryOp, left: Expression, right: Expression, span: Span) -> Expression {
        Expression::Binary(BinaryExpr {
            op,
            left: Box::new(left),
            right: Box::new(right),
            span,
        })
    }
    fn width(parts: &[Option<VectorRange>], span: Span) -> Expression {
        if parts.len() > 1 {
            let (a, b) = parts.split_at(parts.len() / 2);
            return binary(BinaryOp::Add, width(a, span), width(b, span), span);
        }
        let Some(v) = &parts[0] else {
            return number(1, span);
        };
        let diff = Expression::Conditional(ConditionalExpr {
            condition: Box::new(binary(BinaryOp::Ge, v.msb.clone(), v.lsb.clone(), span)),
            then_expr: Box::new(binary(BinaryOp::Sub, v.msb.clone(), v.lsb.clone(), span)),
            else_expr: Box::new(binary(BinaryOp::Sub, v.lsb.clone(), v.msb.clone(), span)),
            span,
        });
        binary(BinaryOp::Add, diff, number(1, span), span)
    }
    VectorRange {
        msb: binary(BinaryOp::Sub, width(parts, span), number(1, span), span),
        lsb: number(0, span),
        span,
    }
}
