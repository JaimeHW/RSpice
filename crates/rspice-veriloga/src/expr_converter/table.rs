//! Column selection and isoline validation for $table_model (LRM §9.21).

use super::*;
use crate::codegen::grid::{MAX_DIMENSIONS, TableGrid};

const MAX_ROWS: usize = 1 << 20;
const MAX_CELLS: usize = 1 << 23;

struct Layout {
    inputs: Vec<usize>,
    controls: Vec<TableControl>,
    output: usize,
}

pub(crate) fn is_control(text: &str) -> bool {
    text.chars().all(|c| {
        matches!(c, 'D' | 'I' | 'C' | 'L' | 'E' | ',' | ';' | '0'..='9') || c.is_whitespace()
    })
}

pub(crate) fn looks_inline(text: &str) -> bool {
    let text = text.trim();
    text.contains(['\n', ';'])
        || text.starts_with(['#', '!'])
        || (text
            .split([',', ' ', '\t'])
            .next()
            .is_some_and(|s| s.parse::<f64>().is_ok())
            && text.contains([',', ' ', '\t']))
}

impl Layout {
    fn parse(text: &str, n: usize) -> Result<Self, String> {
        if !(1..=MAX_DIMENSIONS).contains(&n) {
            return Err(format!("expected 1 to {MAX_DIMENSIONS} inputs, found {n}"));
        }
        let (spec, selector) = text.split_once(';').unwrap_or((text, "1"));
        let selector = selector
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|&s| s > 0)
            .ok_or_else(|| format!("dependent selector '{selector}' must be a positive integer"))?;
        let mut inputs = Vec::with_capacity(n);
        let mut controls = Vec::with_capacity(n);
        let mut columns = 0;
        if spec.trim().is_empty() {
            inputs.extend(0..n);
            controls.resize(n, TableControl::default());
            columns = n;
        } else {
            for (i, field) in spec.split(',').enumerate() {
                columns += 1;
                let mut chars = field.trim().chars().peekable();
                let interpolation = match chars.peek().copied() {
                    Some('I') => {
                        if chars.nth(1).is_some() {
                            return Err("an ignored column (I) takes no extrapolation".into());
                        }
                        continue;
                    }
                    None | Some('L' | 'C' | 'E') => TableInterpolation::Linear,
                    _ => match chars.next().unwrap() {
                        '1' => TableInterpolation::Linear,
                        '2' => TableInterpolation::Quadratic,
                        '3' => TableInterpolation::Cubic,
                        'D' => TableInterpolation::Discrete,
                        other => {
                            return Err(format!(
                                "unknown interpolation '{other}' in column {}",
                                i + 1
                            ));
                        }
                    },
                };
                let mut end = || {
                    chars
                        .next()
                        .map(|ch| match ch {
                            'C' => Ok(TableExtrapolation::Clamp),
                            'L' => Ok(TableExtrapolation::Linear),
                            'E' => Ok(TableExtrapolation::Error),
                            other => Err(format!(
                                "unknown extrapolation '{other}' in column {}",
                                i + 1
                            )),
                        })
                        .transpose()
                };
                let below = end()?.unwrap_or_default();
                let above = end()?.unwrap_or(below);
                if chars.next().is_some() {
                    return Err("a field takes at most two extrapolation characters".into());
                }
                if controls.len() >= MAX_DIMENSIONS {
                    return Err(format!("more than {MAX_DIMENSIONS} active columns"));
                }
                controls.push(TableControl {
                    interpolation,
                    below,
                    above,
                });
                inputs.push(i);
            }
        }
        if inputs.is_empty() {
            return Err("control string ignores every input column".into());
        }
        if inputs.len() != n {
            return Err(format!(
                "control string has {} active columns for {n} input(s)",
                inputs.len()
            ));
        }
        let output = columns
            .checked_add(selector - 1)
            .filter(|&i| i < MAX_CELLS)
            .ok_or("dependent selector exceeds the table size limit")?;
        Ok(Self {
            inputs,
            controls,
            output,
        })
    }

    fn check_width(&self, width: usize) -> Result<(), String> {
        if width <= self.output {
            return Err(format!(
                "selected output column {} is missing, found {width} columns",
                self.output + 1
            ));
        }
        Ok(())
    }

    fn read(&self, text: &str, inline: bool) -> Result<Vec<Vec<f64>>, String> {
        let mut rows = Vec::new();
        let mut width = None;
        let mut cells = 0;
        for (line, src) in text.lines().enumerate() {
            let src = src.split(['#', '!']).next().unwrap_or("");
            for segment in src.split(';') {
                let row_number = if inline { rows.len() + 1 } else { line + 1 };
                if segment.contains(',')
                    && let Some(column) =
                        segment.split(',').position(|field| field.trim().is_empty())
                {
                    return Err(format!("row {row_number}, column {} is empty", column + 1));
                }
                let mut row = Vec::new();
                for (j, token) in segment
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .filter(|s| !s.is_empty())
                    .enumerate()
                {
                    cells += 1;
                    if cells > MAX_CELLS {
                        return Err(format!("more than {MAX_CELLS} numeric cells"));
                    }
                    let number=token.parse::<f64>().ok().filter(|n|n.is_finite()).ok_or_else(||
                        format!("row {row_number}, column {} requires a finite number, found '{token}'",j+1))?;
                    row.push(number);
                }
                if row.is_empty() {
                    continue;
                }
                let expected = *width.get_or_insert(row.len());
                if row.len() != expected {
                    return Err(format!(
                        "row {row_number} has {} columns, expected {expected}",
                        row.len()
                    ));
                }
                if rows.len() == MAX_ROWS {
                    return Err(format!("more than {MAX_ROWS} rows"));
                }
                self.check_width(row.len())?;
                rows.push(row);
            }
        }
        // RSpice's single-line x/y extension cannot steal extra output
        // columns from a legal one-dimensional table with multiple rows.
        if inline
            && self.output == 1
            && rows.len() == 1
            && rows[0].len() >= 4
            && rows[0].len().is_multiple_of(2)
        {
            let flat = rows.pop().unwrap();
            if flat.len() / 2 > MAX_ROWS {
                return Err(format!("more than {MAX_ROWS} rows"));
            }
            rows.extend(flat.chunks_exact(2).map(|pair| pair.to_vec()));
        }
        Ok(rows)
    }

    fn build(self, mut rows: Vec<Vec<f64>>) -> Result<TableData, String> {
        if rows.len() < 2 {
            return Err("requires at least two table points".into());
        }
        if rows.len() > MAX_ROWS || rows.len().saturating_mul(rows[0].len()) > MAX_CELLS {
            return Err(format!(
                "table exceeds {MAX_ROWS} rows or {MAX_CELLS} numeric cells"
            ));
        }
        self.check_width(rows[0].len())?;
        let n = self.inputs.len();
        for (i, row) in rows.iter_mut().enumerate() {
            if let Some(col) = row.iter().position(|v| !v.is_finite()) {
                return Err(format!("row {}, column {} must be finite", i + 1, col + 1));
            }
            for (axis, &column) in self.inputs.iter().enumerate() {
                row[axis] = row[column];
            }
            row[n] = row[self.output];
            row.truncate(n + 1);
        }
        // Exact ties (including signed zero) belong to the same isoline.
        rows.sort_unstable_by(|a, b| a[..n].partial_cmp(&b[..n]).unwrap());
        rows.dedup();
        for adjacent in rows.windows(2) {
            if adjacent[0][..n] == adjacent[1][..n] {
                return Err(format!(
                    "conflicting outputs at duplicate coordinates {:?}",
                    &adjacent[0][..n]
                ));
            }
        }
        if rows.len() < 2 {
            return Err("requires at least two distinct table points".into());
        }
        if n == 1 {
            let (x, y) = rows.into_iter().map(|row| (row[0], row[1])).unzip();
            return Ok(TableData::new(x, y, self.controls[0]));
        }
        let mut table = TableData::linear(Vec::new(), Vec::new());
        table.grid = Some(TableGrid::new(&rows, self.controls)?.into());
        Ok(table)
    }
}

impl ExprConverter<'_> {
    pub(super) fn convert_table(
        &self,
        arena: &mut ExprArena,
        func: &SystemFunction,
    ) -> CompileResult<NodeId> {
        let args = &func.args;
        let invalid = |message: String| {
            crate::CompileError::from(CodeGenError::with_span(
                CodeGenErrorKind::InvalidExpression(format!("$table_model {message}")),
                func.span,
            ))
        };
        let data=args.iter().position(|arg|matches!(arg,Expression::StringLit(_)|Expression::ArrayLiteral(_))
            || matches!(arg, Expression::Identifier(id) if self.array_layout(&id.name).is_some())).unwrap_or(args.len());
        if data == 0 {
            return Err(invalid("requires a numeric input before the data".into()));
        }
        let control = |i: usize| match args.get(i) {
            None => Ok(""),
            Some(Expression::StringLit(s)) if i + 1 == args.len() => Ok(s.value.as_str()),
            Some(Expression::StringLit(_)) => {
                Err(invalid("takes nothing after its control string".into()))
            }
            _ => Err(invalid("control string must be a string literal".into())),
        };
        let source = args.get(data);
        // Only a complete numeric sequence followed by nothing or a
        // control string is an inline list. Literal inputs before a
        // filename or table string are coordinates, not data pairs.
        let pairs = data >= 5
            && data % 2 == 1
            && args[1..data]
                .iter()
                .all(|a| matches!(a, Expression::Number(_)))
            && (source.is_none()
                || matches!(source,Some(Expression::StringLit(s)) if data+1==args.len() && is_control(&s.value)));
        let (n, mut table) = if pairs {
            let layout = Layout::parse(control(data)?, 1).map_err(invalid)?;
            let rows = args[1..data]
                .chunks_exact(2)
                .map(|pair| {
                    pair.iter()
                        .map(|a| match a {
                            Expression::Number(v) => v.value,
                            _ => unreachable!(),
                        })
                        .collect()
                })
                .collect();
            (1, layout.build(rows).map_err(invalid)?)
        } else if let Some(Expression::StringLit(spec)) = source {
            let layout = Layout::parse(control(data + 1)?, data).map_err(invalid)?;
            let name = &spec.value;
            let resource = self
                .ctx
                .table_resources
                .as_ref()
                .and_then(|r| r.get(&func.span.start))
                .and_then(|m| m.get(name));
            let (text, inline) = if let Some(file) = resource {
                (file.as_ref(), false)
            } else if looks_inline(name) {
                (name.as_str(), true)
            } else {
                return Err(invalid(format!(
                    "file '{name}' was not supplied by the source provider"
                )));
            };
            let result = layout
                .read(text, inline)
                .and_then(|rows| layout.build(rows))
                .map_err(|e| {
                    invalid(if inline {
                        e
                    } else {
                        format!("file '{name}': {e}")
                    })
                })?;
            (data, result)
        } else if source.is_some() {
            let end = args
                .iter()
                .position(|a| matches!(a, Expression::StringLit(_)))
                .unwrap_or(args.len());
            let layout = Layout::parse(control(end)?, data).map_err(invalid)?;
            let arrays = &args[data..end];
            let mut read = |expr: &Expression| {
                if !matches!(expr, Expression::ArrayLiteral(_)) {
                    return Err(invalid("table columns must be constant arrays".into()));
                }
                self.const_real_array(arena, expr).map_err(|_| {
                    invalid("table array elements must be constant at specialization".into())
                })
            };
            let rows = if let [Expression::ArrayLiteral(matrix)] = arrays {
                let mut rows = Vec::new();
                for item in &matrix.elements {
                    let ArrayLiteralElement::Value(row) = item else {
                        return Err(invalid("expected an array of table rows".into()));
                    };
                    let values = read(row)?;
                    if rows
                        .first()
                        .is_some_and(|first: &Vec<f64>| first.len() != values.len())
                    {
                        return Err(invalid(format!(
                            "inconsistent array width at row {}",
                            rows.len() + 1
                        )));
                    }
                    rows.push(values);
                }
                rows
            } else {
                let columns = arrays
                    .iter()
                    .map(&mut read)
                    .collect::<CompileResult<Vec<_>>>()?;
                let len = columns[0].len();
                if let Some(index) = columns.iter().position(|column| column.len() != len) {
                    return Err(invalid(format!(
                        "array column {} has {} entries, expected {len}",
                        index + 1,
                        columns[index].len()
                    )));
                }
                if len > MAX_ROWS || len.saturating_mul(columns.len()) > MAX_CELLS {
                    return Err(invalid("array table exceeds the row or cell limit".into()));
                }
                (0..len)
                    .map(|row| columns.iter().map(|c| c[row]).collect())
                    .collect()
            };
            (data, layout.build(rows).map_err(invalid)?)
        } else {
            return Err(invalid(
                "expected a filename, array columns or complete numeric x/y pairs".into(),
            ));
        };
        let inputs = args[..n]
            .iter()
            .map(|arg| self.convert(arena, arg))
            .collect::<CompileResult<Vec<_>>>()?;
        table.site = (func.span.source.raw(), func.span.start, func.span.end);
        let table = arena.push_table(table);
        Ok(if n == 1 {
            arena.push(Node::TableLookup {
                input: inputs[0],
                table,
            })
        } else {
            arena.push_grid(table, inputs, 0)
        })
    }
}
