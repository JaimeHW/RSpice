//! SystemVerilog 12.7.3. Each named dimension introduces a loop in
//! declaration order. The existing query machinery resolves fixed bounds
//! during elaboration, including parameter overrides and negative indices.
use super::Parser;
use crate::ast::*;
use crate::error::{ParseError, ParseErrorKind};
use crate::lexer::TokenKind;
use smol_str::SmolStr;

impl Parser<'_> {
    pub(super) fn parse_digital_foreach(&mut self) -> Result<DigitalStatement, ParseError> {
        let start = self.current_span();
        self.advance();
        self.expect(TokenKind::LParen)?;
        let array_span = self.current_span();
        let array: SmolStr = self
            .expect_identifier("the array a `foreach` loop reads")?
            .into();
        let dynamic = self.dynamic_arrays.contains(&array);
        self.expect(TokenKind::LBracket)?;
        self.parameter_scopes
            .enter(&format!("$foreach@{}", start.start).into());
        let mut indices = Vec::new();
        let mut rank = 0;
        loop {
            rank += 1;
            let span = self.current_span();
            if rank > 32 || (dynamic && rank > 1) {
                return Err(ParseError::new(
                    ParseErrorKind::UnsupportedConstruct {
                        context: "foreach".into(),
                        found: if dynamic {
                            format!("the driver array `{array}` has only one dimension")
                        } else {
                            "more than 32 dimensions in a `foreach` loop".into()
                        },
                    },
                    span,
                ));
            }
            if !matches!(self.current().kind, TokenKind::Comma | TokenKind::RBracket) {
                let name: SmolStr = self.expect_identifier("a `foreach` index")?.into();
                if name == array || indices.iter().any(|(_, other, _)| other == &name) {
                    return Err(ParseError::new(
                        ParseErrorKind::UnexpectedToken(format!(
                            "`foreach` index `{name}` conflicts with the array or another index"
                        )),
                        span,
                    ));
                }
                self.parameter_scopes.hide_loop_variable(&name, span)?;
                indices.push((rank, name, span));
            }
            if !self.check(TokenKind::Comma) {
                break;
            }
            self.advance();
        }
        self.expect(TokenKind::RBracket)?;
        self.expect(TokenKind::RParen)?;
        let mut body = self.parse_digital_statement()?;
        self.parameter_scopes.leave();
        let span = start.extend(self.previous_span());
        // With all dimensions omitted there are no iterations, but the
        // array, rank and body still need checking in their normal scopes.
        let empty = indices.is_empty();
        if empty {
            indices.push((
                1,
                format!("$rspice foreach {}", start.start).into(),
                array_span,
            ));
        }
        let items = indices
            .iter()
            .map(|(_, name, span)| DigitalDeclItem {
                name: name.clone(),
                dimensions: Vec::new(),
                init: None,
                span: *span,
            })
            .collect();
        for (depth, (dimension, name, index_span)) in indices.into_iter().enumerate().rev() {
            let counter = || {
                Expression::Identifier(Identifier {
                    name: name.clone(),
                    span: index_span,
                })
            };
            let number = |value: u32| {
                Expression::Number(NumberLit {
                    value: f64::from(value),
                    raw: value.to_string().into(),
                    span: index_span,
                })
            };
            let query = |function: &str| {
                let mut args = vec![Expression::Identifier(Identifier {
                    name: array.clone(),
                    span: array_span,
                })];
                if !dynamic {
                    args.push(number(dimension));
                }
                Expression::SystemFunction(SystemFunction {
                    name: function.into(),
                    args,
                    span: array_span,
                })
            };
            let binary = |op, left, right| {
                Expression::Binary(BinaryExpr {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                    span: index_span,
                })
            };
            let assign = |value| DigitalAssign {
                read_modify_write: false,
                target: DigitalLValue::Identifier {
                    name: name.clone(),
                    span: index_span,
                },
                timing: None,
                value,
                span: index_span,
            };
            let (initial, condition, step) = if dynamic {
                // Resolution drivers are indexed from zero. Their count is
                // known only when the resolver runs.
                (
                    number(0),
                    binary(BinaryOp::Lt, counter(), query("$size")),
                    binary(BinaryOp::Add, counter(), number(1)),
                )
            } else {
                // Test the first excluded index, allowing the int counter
                // to wrap at either end of its representable range.
                let past = binary(BinaryOp::Sub, query("$right"), query("$increment"));
                (
                    query("$left"),
                    binary(BinaryOp::Ne, counter(), past),
                    binary(BinaryOp::Sub, counter(), query("$increment")),
                )
            };
            body = DigitalStatement::For(DigitalFor {
                kind: if depth == 0 {
                    DigitalForKind::Foreach { rank }
                } else {
                    DigitalForKind::ForeachInner
                },
                init: Box::new([assign(initial)]),
                condition: if empty { number(0) } else { condition },
                update: Box::new([assign(step)]),
                body: Box::new(body),
                span,
            });
        }
        Ok(DigitalStatement::Block(DigitalBlock {
            name: None,
            variables: Vec::new(),
            digital_variables: vec![DigitalVariableDecl {
                local_packed: None,
                const_lifetime: None,
                kind: DigitalVariableKind::Integral(SvIntegralType::Int),
                signedness: Signedness::Signed,
                range: Some(super::digital_routines::fixed_range(31, start)),
                items,
                span: start,
            }],
            statements: vec![body],
            span,
        }))
    }
}
