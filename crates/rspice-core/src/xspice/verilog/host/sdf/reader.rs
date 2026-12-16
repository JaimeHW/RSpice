//! Delay and timing records of the SDF 2.1, 3.0 and 4.0 exchange formats.
//! Unknown timing constructs fail the entire transaction at their source line.

use super::numbers::Selection;
use super::syntax::{self, Form, Item};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum Edge {
    Rise,
    Fall,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Pin<'a> {
    pub name: &'a str,
    pub edge: Option<Edge>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Guard<'a> {
    All,
    If(&'a str),
    Else,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Target<'a> {
    Path {
        input: Pin<'a>,
        output: &'a str,
        guard: Guard<'a>,
    },
    Wire {
        source: Option<&'a str>,
        receiver: &'a str,
    },
    Pulse {
        path: Option<(&'a str, &'a str)>,
    },
    Check {
        kind: &'a str,
        first: Pin<'a>,
        second: Option<Pin<'a>>,
    },
}

#[derive(Debug)]
pub(super) struct Record<'a> {
    pub line: usize,
    pub target: Target<'a>,
    pub incremental: bool,
    /// Selected design ticks. An empty field leaves the existing value intact.
    pub ticks: Vec<Option<i64>>,
}

#[derive(Debug)]
pub(super) struct Cell<'a> {
    pub line: usize,
    pub kind: &'a str,
    pub instance: &'a str,
    pub divider: char,
    pub records: Vec<Record<'a>>,
}

fn quoted<'a>(form: &Form<'a>, args: &[Form<'a>]) -> Result<&'a str, String> {
    match args {
        [
            Form {
                item: Item::Quoted(s),
                ..
            },
        ] => Ok(s),
        _ => Err(form.error("expected one quoted string")),
    }
}

fn timescale(form: &Form<'_>, args: &[Form<'_>]) -> Result<i8, String> {
    let invalid = || {
        form.error(
            "invalid SDF TIMESCALE, expected 1, 10 or 100 followed by s, ms, us, ns, ps or fs",
        )
    };
    let (number, unit) = match args {
        [scale] => {
            let text = scale.word()?;
            text.split_at(
                text.find(|c: char| c.is_ascii_alphabetic())
                    .ok_or_else(invalid)?,
            )
        }
        [number, unit] => (number.word()?, unit.word()?),
        _ => return Err(invalid()),
    };
    let power = match number {
        "1" | "1.0" => 0,
        "10" | "10.0" => 1,
        "100" | "100.0" => 2,
        _ => return Err(invalid()),
    };
    Ok(power
        + match unit.to_ascii_lowercase().as_str() {
            "s" => 0,
            "ms" => -3,
            "us" => -6,
            "ns" => -9,
            "ps" => -12,
            "fs" => -15,
            _ => return Err(invalid()),
        })
}

/// IEEE 1497 §§5.2.7 and 5.2.11 give an omitted divider and scale their
/// defaults. Header data without timing semantics is descriptive only.
pub(super) fn read<'a>(
    source: &'a str,
    selection: Selection,
    mut bind: impl FnMut(Cell<'a>) -> Result<(), String>,
) -> Result<(), String> {
    let mut divider = None;
    let mut scale = None;
    let mut version = None;
    let mut cells = 0;
    syntax::records(source, |form| {
        let (kind, args) = form.parts()?;
        if version.is_none() && !kind.eq_ignore_ascii_case("SDFVERSION") {
            return Err(form.error("expected SDFVERSION first"));
        }
        if cells > 0 && !kind.eq_ignore_ascii_case("CELL") {
            return Err(form.error("only CELL records may follow the SDF header"));
        }
        match kind.to_ascii_uppercase().as_str() {
            "SDFVERSION" if version.is_none() => {
                let value = quoted(&form, args)?;
                if !matches!(value, "2.1" | "3.0" | "4.0") {
                    return Err(form.error(&format!("unsupported SDFVERSION '{value}'")));
                }
                version = Some(value);
            }
            "DIVIDER" if divider.is_none() => {
                divider = Some(match args {
                    [one] if one.word()? == "/" => '/',
                    [one] if one.word()? == "." => '.',
                    _ => return Err(form.error("SDF DIVIDER must be / or .")),
                });
            }
            "TIMESCALE" if scale.is_none() => scale = Some(timescale(&form, args)?),
            "DESIGN" | "DATE" | "VENDOR" | "PROGRAM" | "VERSION" | "PROCESS" => {
                quoted(&form, args)?;
            }
            "VOLTAGE" | "TEMPERATURE" if args.iter().all(|f| matches!(f.item, Item::Word(_))) => {}
            "CELL" => {
                let [ty, scope, specs @ ..] = args else {
                    return Err(form.error("CELL needs CELLTYPE and INSTANCE"));
                };
                let (key, names) = ty.parts()?;
                if !key.eq_ignore_ascii_case("CELLTYPE") {
                    return Err(ty.error("expected CELLTYPE"));
                }
                let (key, instances) = scope.parts()?;
                if !key.eq_ignore_ascii_case("INSTANCE") || instances.len() > 1 {
                    return Err(scope.error("expected INSTANCE with an optional hierarchical path"));
                }
                let mut cell = Cell {
                    line: form.line,
                    kind: quoted(ty, names)?,
                    instance: instances.first().map(Form::word).transpose()?.unwrap_or(""),
                    divider: divider.unwrap_or('.'),
                    records: Vec::new(),
                };
                for spec in specs {
                    records(spec, selection, scale.unwrap_or(-9), &mut cell.records)?;
                }
                bind(cell)?;
                cells += 1;
            }
            _ => return Err(form.error(&format!("unknown or repeated SDF header '{kind}'"))),
        }
        Ok(())
    })?;
    if cells == 0 {
        return Err("line 1: DELAYFILE has no CELL".into());
    }
    Ok(())
}

fn pin<'a>(form: &Form<'a>) -> Result<Pin<'a>, String> {
    if let Item::Word(name) = form.item {
        return Ok(Pin { name, edge: None });
    }
    let (edge, pins) = form.parts()?;
    let [terminal] = pins else {
        return Err(form.error("expected one SDF edge terminal"));
    };
    let edge = match edge.to_ascii_lowercase().as_str() {
        "posedge" => Edge::Rise,
        "negedge" => Edge::Fall,
        _ => return Err(form.error(&format!("unsupported SDF edge '{edge}'"))),
    };
    Ok(Pin {
        name: terminal.word()?,
        edge: Some(edge),
    })
}

fn delay<'a, 'b>(
    form: &'b Form<'a>,
    guard: Guard<'a>,
) -> Result<(Target<'a>, &'b [Form<'a>]), String> {
    let (name, args) = form.parts()?;
    match (name.to_ascii_uppercase().as_str(), args) {
        ("IOPATH", [a, b, values @ ..]) => Ok((
            Target::Path {
                input: pin(a)?,
                output: b.word()?,
                guard,
            },
            values,
        )),
        _ if guard != Guard::All => Err(form.error("COND or CONDELSE requires an IOPATH")),
        ("COND", [terms @ .., path]) => {
            let terms = match terms {
                [label, rest @ ..] if matches!(label.item, Item::Quoted(_)) => rest,
                terms => terms,
            };
            let invalid = || {
                form.error("unsupported SDF COND expression, expected a scalar pin or PIN == 1'b1")
            };
            let pin = match terms {
                [one] => {
                    let text = one.word()?;
                    if let Some((pin, value)) = text.split_once("==") {
                        if !matches!(value, "1" | "1'b1" | "1'B1") {
                            return Err(invalid());
                        }
                        pin
                    } else {
                        text
                    }
                }
                [pin, op, one]
                    if op.word()? == "==" && matches!(one.word()?, "1" | "1'b1" | "1'B1") =>
                {
                    pin.word()?
                }
                _ => return Err(invalid()),
            };
            if pin.is_empty() || pin.contains(['!', '~', '&', '|', '=']) {
                return Err(invalid());
            }
            delay(path, Guard::If(pin))
        }
        ("CONDELSE", [path]) => delay(path, Guard::Else),
        ("INTERCONNECT", [a, b, values @ ..]) => Ok((
            Target::Wire {
                source: Some(a.word()?),
                receiver: b.word()?,
            },
            values,
        )),
        ("PORT", [b, values @ ..]) => Ok((
            Target::Wire {
                source: None,
                receiver: b.word()?,
            },
            values,
        )),
        _ => Err(form.error(&format!("unsupported or malformed SDF delay '{name}'"))),
    }
}

fn check<'a, 'b>(form: &'b Form<'a>) -> Result<(Target<'a>, &'b [Form<'a>]), String> {
    let (kind, args) = form.parts()?;
    let (pins, count) = match kind.to_ascii_uppercase().as_str() {
        "SETUP" | "HOLD" | "RECOVERY" | "REMOVAL" | "SKEW" => (2, 1),
        "SETUPHOLD" | "RECREM" | "NOCHANGE" => (2, 2),
        "WIDTH" | "PERIOD" => (1, 1),
        _ => return Err(form.error(&format!("unsupported SDF timing check '{kind}'"))),
    };
    if args.len() != pins + count {
        return Err(form.error(&format!(
            "malformed SDF {kind} or unsupported check condition"
        )));
    }
    Ok((
        Target::Check {
            kind,
            first: pin(&args[0])?,
            second: (pins == 2).then(|| pin(&args[1])).transpose()?,
        },
        &args[pins..],
    ))
}

fn records<'a>(
    spec: &Form<'a>,
    selection: Selection,
    scale: i8,
    out: &mut Vec<Record<'a>>,
) -> Result<(), String> {
    let (kind, groups) = spec.parts()?;
    let mut push = |form: &Form<'a>, target: Target<'a>, incremental, values: &[Form<'a>]| {
        let mut ticks = Vec::with_capacity(values.len());
        for value in values {
            let parts = value.list()?;
            let delay = match parts {
                [] => None,
                [one] => selection
                    .delay(one.word()?, scale)
                    .map_err(|e| value.error(&e))?,
                _ => {
                    let mut number = String::new();
                    for part in parts {
                        number.push_str(part.word()?);
                    }
                    if !number.contains(':') {
                        return Err(value.error("malformed SDF value"));
                    }
                    selection
                        .delay(&number, scale)
                        .map_err(|e| value.error(&e))?
                }
            };
            ticks.push(delay);
        }
        if matches!(target, Target::Path { .. } | Target::Wire { .. })
            && !matches!(ticks.len(), 1 | 2 | 3 | 6 | 12)
        {
            return Err(form.error("expected 1, 2, 3, 6 or 12 SDF transition delays"));
        }
        out.push(Record {
            line: form.line,
            target,
            incremental,
            ticks,
        });
        Ok(())
    };
    if kind.eq_ignore_ascii_case("TIMINGCHECK") {
        for item in groups {
            let (target, values) = check(item)?;
            push(item, target, false, values)?;
        }
    } else if kind.eq_ignore_ascii_case("DELAY") {
        for group in groups {
            let (op, items) = group.parts()?;
            match op.to_ascii_uppercase().as_str() {
                "ABSOLUTE" | "INCREMENT" => {
                    for item in items {
                        let (target, values) = delay(item, Guard::All)?;
                        push(item, target, op.eq_ignore_ascii_case("INCREMENT"), values)?;
                    }
                }
                "PATHPULSE" => {
                    let (path, values) = match items {
                        [a, b, values @ ..] if matches!(a.item, Item::Word(_)) => {
                            (Some((a.word()?, b.word()?)), values)
                        }
                        _ => (None, items),
                    };
                    if !matches!(values.len(), 1 | 2) {
                        return Err(group.error("PATHPULSE needs one or two pulse limits"));
                    }
                    push(group, Target::Pulse { path }, false, values)?;
                }
                _ => return Err(group.error(&format!("unsupported SDF delay group '{op}'"))),
            }
        }
    } else {
        return Err(spec.error(&format!("unsupported SDF timing record '{kind}'")));
    }
    Ok(())
}
