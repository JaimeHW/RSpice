//! Two packed dimensions are contiguous, with the rightmost dimension
//! varying fastest. Rewrite a row to an unsigned indexed part-select on
//! one flat vector. This preserves one driver, one event identity and the
//! existing four-state arithmetic, including X/Z rows and dynamic writes.

use super::*;
use crate::semantic::{DigitalConstants, MAX_DIGITAL_VECTOR_WIDTH, VectorBounds};

#[derive(Clone, Copy)]
pub(super) struct Shape {
    pub(super) rows: VectorBounds,
    pub(super) columns: VectorBounds,
}

fn integer(value: i64, span: Span) -> Expression {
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

fn error(span: Span, found: &str) -> ParseError {
    ParseError::new(
        ParseErrorKind::UnsupportedConstruct {
            context: "two-dimensional packed data".into(),
            found: found.into(),
        },
        span,
    )
}

fn bound(
    value: &Expression,
    constants: &DigitalConstants,
    time: crate::time_scale::ModuleTimeScale,
) -> Result<i64, ParseError> {
    match crate::canonical_ir::digital_lower::elaboration_constant(value, constants, time) {
        Some(crate::numeric_literal::NumericLiteralValue::Integer(n)) => Ok(n),
        _ => Err(error(
            value.span(),
            "expected a constant integer coordinate or width",
        )),
    }
}

pub(super) fn flatten(
    module: &mut Module,
    constants: &DigitalConstants,
) -> Result<HashMap<SmolStr, Shape>, ParseError> {
    let packed = std::mem::take(&mut module.packed_rows);
    let mut shapes = HashMap::new();
    let bounds = |range: &VectorRange| -> Result<_, ParseError> {
        let msb = bound(&range.msb, constants, module.time_scale)?;
        let lsb = bound(&range.lsb, constants, module.time_scale)?;
        if msb.abs_diff(lsb) >= u64::from(MAX_DIGITAL_VECTOR_WIDTH) {
            return Err(error(
                range.span,
                "packed dimension exceeds the vector width limit",
            ));
        }
        Ok(VectorBounds { msb, lsb })
    };
    let nets = module
        .digital_nets
        .iter_mut()
        .map(|decl| (&decl.items, &mut decl.range));
    let vars = module
        .digital_variables
        .iter_mut()
        .map(|decl| (&decl.items, &mut decl.range));
    for (items, range) in nets.chain(vars) {
        let Some(inner) = items.first().and_then(|item| packed.get(&item.name)) else {
            continue;
        };
        let Some(outer) = range else {
            return Err(error(inner.span, "missing outer packed range"));
        };
        let shape = Shape {
            rows: bounds(outer)?,
            columns: bounds(inner)?,
        };
        let Some(width) = shape
            .rows
            .width()
            .checked_mul(shape.columns.width())
            .filter(|n| *n <= MAX_DIGITAL_VECTOR_WIDTH)
        else {
            return Err(error(
                outer.span,
                "packed dimensions exceed the vector width limit",
            ));
        };
        outer.msb = integer(i64::from(width) - 1, outer.span);
        outer.lsb = integer(0, outer.span);
        for item in items {
            shapes.insert(item.name.clone(), shape);
        }
    }
    Ok(shapes)
}

enum Selection<'a> {
    Row(&'a Expression),
    Part(&'a Expression, &'a Expression),
    Indexed(&'a IndexedPartSelectExpr),
    Column(&'a ArraySelectExpr),
}

impl Unroller<'_> {
    pub(super) fn flatten_read(&self, expression: &mut Expression) {
        let span = expression.span();
        let (name, selection) = match expression {
            Expression::ArrayAccess(access) => (&access.array, Selection::Row(&access.index)),
            Expression::Digital(DigitalExpr::PartSelect(select)) => {
                (&select.name, Selection::Part(&select.msb, &select.lsb))
            }
            Expression::Digital(DigitalExpr::IndexedPartSelect(select)) => {
                (&select.name, Selection::Indexed(select))
            }
            Expression::Digital(DigitalExpr::ArraySelect(select)) => {
                (&select.name, Selection::Column(select))
            }
            _ => return,
        };
        if let Some(target) = self.flatten_selection(name, selection, span) {
            *expression = Parser::lvalue_as_expression(&target);
        }
    }

    pub(super) fn flatten_write(&self, target: &mut DigitalLValue) {
        let span = target.span();
        let (name, selection) = match target {
            DigitalLValue::BitSelect { name, index, .. } => (&*name, Selection::Row(index)),
            DigitalLValue::PartSelect { name, msb, lsb, .. } => (&*name, Selection::Part(msb, lsb)),
            DigitalLValue::IndexedPartSelect(select) => (&select.name, Selection::Indexed(select)),
            DigitalLValue::ArraySelect(select) => (&select.name, Selection::Column(select)),
            _ => return,
        };
        if let Some(flat) = self.flatten_selection(name, selection, span) {
            *target = flat;
        }
    }

    fn flatten_selection(
        &self,
        name: &SmolStr,
        selection: Selection<'_>,
        span: Span,
    ) -> Option<DigitalLValue> {
        let shape = self.packed.get(name)?;
        let bound = |value: &Expression| bound(value, &self.constants, self.time_scale);
        match shape.selection(name, selection, span, bound) {
            Ok(value) => Some(value),
            Err(error) => {
                self.packed_error.borrow_mut().get_or_insert(error);
                None
            }
        }
    }
}

// A reversed constant part select is invalid in either dimension. Check
// it before flattening erases the declaration's original orientation.
fn check_direction(
    name: &str,
    range: VectorBounds,
    first: i64,
    last: i64,
    span: Span,
) -> Result<(), ParseError> {
    if first != last && (first > last) != (range.msb >= range.lsb) {
        return Err(ParseError::expected(
            format!(
                "a part select of '{name}' in the declared direction [{}:{}]",
                range.msb, range.lsb
            ),
            format!("[{first}:{last}]"),
            span,
        ));
    }
    Ok(())
}

impl Shape {
    fn selection(
        &self,
        name: &SmolStr,
        selection: Selection<'_>,
        span: Span,
        bound: impl Fn(&Expression) -> Result<i64, ParseError>,
    ) -> Result<DigitalLValue, ParseError> {
        let stride = i64::from(self.columns.width());
        let descending = self.rows.msb >= self.rows.lsb;
        let (index, offset, width) = match selection {
            Selection::Row(index) => (index, 0, stride),
            Selection::Part(msb, lsb) => {
                let first = bound(msb)?;
                let last = bound(lsb)?;
                check_direction(name, self.rows, first, last, span)?;
                let count = first.abs_diff(last);
                if count >= u64::from(MAX_DIGITAL_VECTOR_WIDTH) {
                    return Err(error(span, "row selection exceeds the vector width limit"));
                }
                (lsb, 0, (count as i64 + 1) * stride)
            }
            Selection::Indexed(select) if select.indices.is_empty() => {
                let n = bound(&select.width)?;
                if !(1..=i64::from(MAX_DIGITAL_VECTOR_WIDTH)).contains(&n) {
                    return Err(error(span, "invalid number of rows in indexed part-select"));
                }
                let offset = if select.ascending == descending {
                    0
                } else {
                    (1 - n) * stride
                };
                (&*select.base, offset, n * stride)
            }
            Selection::Column(select) if select.additional_indices.is_empty() => {
                let (first, last) = match &select.select {
                    PackedSelect::Bit(bit) => {
                        let bit = bound(bit)?;
                        (bit, bit)
                    }
                    PackedSelect::Part { msb, lsb } => (bound(msb)?, bound(lsb)?),
                };
                check_direction(name, self.columns, first, last, span)?;
                if !self.columns.contains(first) || !self.columns.contains(last) {
                    return Err(error(
                        span,
                        "column selection must lie within the declared range",
                    ));
                }
                (
                    &*select.index,
                    self.columns.position_of(last),
                    first.abs_diff(last) as i64 + 1,
                )
            }
            _ => {
                return Err(error(
                    span,
                    "expected a row, row slice, or constant column in one row",
                ));
            }
        };
        if width > i64::from(MAX_DIGITAL_VECTOR_WIDTH) {
            return Err(error(span, "row selection exceeds the vector width limit"));
        }
        // Static selectors stay constants for the net-driver planner.
        // A dynamic index must retain its original arithmetic context
        // and signedness, before the stride calculation gets a wider one.
        if let Ok(index) = bound(index) {
            let row = if descending {
                i128::from(index) - i128::from(self.rows.lsb)
            } else {
                i128::from(self.rows.lsb) - i128::from(index)
            };
            let base = row * i128::from(stride) + i128::from(offset);
            // Saturate a wholly out-of-range select, keeping partial ones
            // intact so each individual bit follows the usual X/Z rules.
            let limit = i128::from(MAX_DIGITAL_VECTOR_WIDTH);
            let base = base.clamp(-limit, limit) as i64;
            return Ok(DigitalLValue::PartSelect {
                name: name.clone(),
                msb: Box::new(integer(base + width - 1, span)),
                lsb: Box::new(integer(base, span)),
                span,
            });
        }
        let origin = integer(self.rows.lsb, span);
        let index = Expression::SystemFunction(SystemFunction {
            name: PACKED_ROW_INDEX.into(),
            args: vec![index.clone()],
            span,
        });
        let row = if descending {
            binary(BinaryOp::Sub, index, origin, span)
        } else {
            binary(BinaryOp::Sub, origin, index, span)
        };
        let mut base = binary(BinaryOp::Mul, row, integer(stride, span), span);
        if offset != 0 {
            base = binary(BinaryOp::Add, base, integer(offset, span), span)
        }
        Ok(DigitalLValue::IndexedPartSelect(IndexedPartSelectExpr {
            member: None,
            name: name.clone(),
            indices: Vec::new(),
            base: Box::new(base),
            width: Box::new(integer(width, span)),
            ascending: true,
            span,
        }))
    }
}
