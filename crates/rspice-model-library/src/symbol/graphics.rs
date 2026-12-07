//! Reading an LTspice symbol, and checking a retained one against its source.

use super::*;

pub(super) fn validate_imported_graphic(
    imported: &ImportedGraphicSource,
) -> Result<(), SymbolDefinitionError> {
    if imported.source.len() > MAX_IMPORTED_GRAPHIC_BYTES {
        return Err(SymbolDefinitionError::Import(
            "retained graphic source exceeds the supported limit".to_owned(),
        ));
    }
    let ImportedGraphicFormat::LtspiceAsy = imported.format;
    let observed = parse_ltspice_asy(&imported.source_name, &imported.source)?;
    if observed.shapes != imported.shapes
        || observed.pin_anchors != imported.pin_anchors
        || observed.attributes != imported.attributes
        || observed.shapes.len() != imported.primitive_count
    {
        return Err(SymbolDefinitionError::Import(
            "retained typed graphic does not match its source".to_owned(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedImportedGraphic {
    shapes: Vec<SymbolShape>,
    pin_anchors: Vec<ImportedPinAnchor>,
    attributes: BTreeMap<String, String>,
}

fn parse_ltspice_asy(
    source_name: &str,
    source: &str,
) -> Result<ParsedImportedGraphic, SymbolDefinitionError> {
    let mut shapes = Vec::new();
    let mut anchors = Vec::new();
    let mut attributes = BTreeMap::new();
    let mut pending: Option<(Point, Option<String>, Option<usize>)> = None;
    let mut version_seen = false;
    let mut symbol_type_seen = false;
    let flush_pin = |pending: &mut Option<(Point, Option<String>, Option<usize>)>,
                     anchors: &mut Vec<ImportedPinAnchor>|
     -> Result<(), SymbolDefinitionError> {
        if let Some((position, name, order)) = pending.take() {
            anchors.push(ImportedPinAnchor {
                position,
                name: name.ok_or_else(|| {
                    SymbolDefinitionError::Import(format!(
                        "{source_name}: PIN is missing PINATTR PinName"
                    ))
                })?,
                spice_order: order.ok_or_else(|| {
                    SymbolDefinitionError::Import(format!(
                        "{source_name}: PIN is missing PINATTR SpiceOrder"
                    ))
                })?,
            });
        }
        Ok(())
    };
    for (line_number, raw) in source.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let words = line.split_ascii_whitespace().collect::<Vec<_>>();
        match words[0] {
            "Version" if words == ["Version", "4"] => {
                if version_seen {
                    return Err(SymbolDefinitionError::Import(format!(
                        "{source_name}: duplicate Version"
                    )));
                }
                version_seen = true;
            }
            "SymbolType" if words.len() == 2 && matches!(words[1], "CELL" | "BLOCK") => {
                if symbol_type_seen {
                    return Err(SymbolDefinitionError::Import(format!(
                        "{source_name}: duplicate SymbolType"
                    )));
                }
                symbol_type_seen = true;
            }
            "WINDOW" => {}
            "SYMATTR" if words.len() >= 3 => {
                if attributes
                    .insert(words[1].to_owned(), words[2..].join(" "))
                    .is_some()
                {
                    return Err(SymbolDefinitionError::Import(format!(
                        "{source_name}:{} duplicate SYMATTR {}",
                        line_number + 1,
                        words[1]
                    )));
                }
            }
            "LINE" if words.len() == 6 => shapes.push(SymbolShape::Polyline {
                points: vec![
                    Point::new(
                        parse_asy_i32(source_name, line_number, words[2])?,
                        parse_asy_i32(source_name, line_number, words[3])?,
                    ),
                    Point::new(
                        parse_asy_i32(source_name, line_number, words[4])?,
                        parse_asy_i32(source_name, line_number, words[5])?,
                    ),
                ],

                closed: false,
                style: Default::default(),
            }),
            "RECTANGLE" | "CIRCLE" if words.len() == 6 => {
                let a = Point::new(
                    parse_asy_i32(source_name, line_number, words[2])?,
                    parse_asy_i32(source_name, line_number, words[3])?,
                );
                let b = Point::new(
                    parse_asy_i32(source_name, line_number, words[4])?,
                    parse_asy_i32(source_name, line_number, words[5])?,
                );
                let width = b.x - a.x;
                let height = b.y - a.y;
                if width <= 0 || height <= 0 {
                    return Err(SymbolDefinitionError::Import(format!(
                        "{source_name}:{} primitive bounds must have positive width and height",
                        line_number + 1
                    )));
                }
                if words[0] == "RECTANGLE" {
                    shapes.push(SymbolShape::Polyline {
                        points: vec![a, Point::new(b.x, a.y), b, Point::new(a.x, b.y)],
                        closed: true,
                        style: Default::default(),
                    });
                } else {
                    if width != height {
                        return Err(SymbolDefinitionError::Import(format!(
                            "{source_name}:{} elliptical CIRCLE cannot be represented losslessly",
                            line_number + 1
                        )));
                    }
                    shapes.push(SymbolShape::Circle {
                        center: Point::new((a.x + b.x) / 2, (a.y + b.y) / 2),
                        radius: ((b.x - a.x).abs().min((b.y - a.y).abs()) / 2).max(1),
                        style: Default::default(),
                    });
                }
            }
            "ARC" if words.len() == 10 => {
                let a = Point::new(
                    parse_asy_i32(source_name, line_number, words[2])?,
                    parse_asy_i32(source_name, line_number, words[3])?,
                );
                let b = Point::new(
                    parse_asy_i32(source_name, line_number, words[4])?,
                    parse_asy_i32(source_name, line_number, words[5])?,
                );
                let start = Point::new(
                    parse_asy_i32(source_name, line_number, words[6])?,
                    parse_asy_i32(source_name, line_number, words[7])?,
                );
                let end = Point::new(
                    parse_asy_i32(source_name, line_number, words[8])?,
                    parse_asy_i32(source_name, line_number, words[9])?,
                );
                let center = Point::new((a.x + b.x) / 2, (a.y + b.y) / 2);
                let width = b.x - a.x;
                let height = b.y - a.y;
                if width <= 0 || height <= 0 || width != height {
                    return Err(SymbolDefinitionError::Import(format!(
                        "{source_name}:{} ARC bounds must be a positive square",
                        line_number + 1
                    )));
                }
                let angle = |point: Point| {
                    ((f64::from(point.y - center.y))
                        .atan2(f64::from(point.x - center.x))
                        .to_degrees()
                        .round() as i32)
                        .rem_euclid(360)
                };
                let start_degrees = angle(start);
                let sweep_degrees = (angle(end) - start_degrees).rem_euclid(360);
                shapes.push(SymbolShape::Arc {
                    center,
                    radius: ((b.x - a.x).abs().min((b.y - a.y).abs()) / 2).max(1),
                    start_degrees,
                    sweep_degrees,
                    style: Default::default(),
                });
            }
            "PIN" if words.len() >= 3 => {
                flush_pin(&mut pending, &mut anchors)?;
                pending = Some((
                    Point::new(
                        parse_asy_i32(source_name, line_number, words[1])?,
                        parse_asy_i32(source_name, line_number, words[2])?,
                    ),
                    None,
                    None,
                ));
            }
            "PINATTR" if words.len() >= 3 => {
                let pin = pending.as_mut().ok_or_else(|| {
                    SymbolDefinitionError::Import(format!(
                        "{source_name}:{} PINATTR has no PIN",
                        line_number + 1
                    ))
                })?;
                match words[1] {
                    "PinName" if pin.1.is_none() => pin.1 = Some(words[2..].join(" ")),
                    "PinName" => {
                        return Err(SymbolDefinitionError::Import(format!(
                            "{source_name}:{} duplicate PINATTR PinName",
                            line_number + 1
                        )));
                    }
                    "SpiceOrder" => {
                        if pin.2.is_some() {
                            return Err(SymbolDefinitionError::Import(format!(
                                "{source_name}:{} duplicate PINATTR SpiceOrder",
                                line_number + 1
                            )));
                        }
                        pin.2 = Some(words[2].parse().map_err(|_| {
                            SymbolDefinitionError::Import(format!(
                                "{source_name}:{} invalid SpiceOrder",
                                line_number + 1
                            ))
                        })?)
                    }
                    _ => {
                        return Err(SymbolDefinitionError::Import(format!(
                            "{source_name}:{} unsupported PINATTR {}",
                            line_number + 1,
                            words[1]
                        )));
                    }
                }
            }
            _ => {
                return Err(SymbolDefinitionError::Import(format!(
                    "{source_name}:{} unsupported or malformed ASY statement `{}`",
                    line_number + 1,
                    words[0]
                )));
            }
        }
    }
    flush_pin(&mut pending, &mut anchors)?;
    if !version_seen || !symbol_type_seen {
        return Err(SymbolDefinitionError::Import(format!(
            "{source_name}: ASY requires `Version 4` and a supported SymbolType"
        )));
    }
    if shapes.is_empty() {
        return Err(SymbolDefinitionError::Import(format!(
            "{source_name}: ASY contains no supported geometry"
        )));
    }
    anchors.sort_by_key(|anchor| anchor.spice_order);
    Ok(ParsedImportedGraphic {
        shapes,
        pin_anchors: anchors,
        attributes,
    })
}

fn parse_asy_i32(
    source_name: &str,
    line: usize,
    value: &str,
) -> Result<i32, SymbolDefinitionError> {
    let value = value.parse::<i32>().map_err(|_| {
        SymbolDefinitionError::Import(format!(
            "{source_name}:{} invalid ASY coordinate `{value}`",
            line + 1
        ))
    })?;
    if value.abs() > 1_000_000 {
        return Err(SymbolDefinitionError::Import(format!(
            "{source_name}:{} ASY coordinate is out of bounds",
            line + 1
        )));
    }
    Ok(value)
}

pub fn validate_import_pin_anchors(
    definition: &ModelBoundSymbolDefinition,
) -> Result<(), SymbolDefinitionError> {
    let Some(imported) = &definition.imported_graphic else {
        return Ok(());
    };
    if imported.pin_anchors.is_empty() {
        return Ok(());
    }
    let mut names = HashSet::new();
    for (index, anchor) in imported.pin_anchors.iter().enumerate() {
        if anchor.spice_order != index + 1 || !names.insert(anchor.name.to_ascii_lowercase()) {
            return Err(SymbolDefinitionError::Import(
                "the symbol's pins must have different names, in a SpiceOrder of 1, 2, 3 \
                 and on without a gap"
                    .to_owned(),
            ));
        }
    }
    if definition.source.is_explicitly_unbound_for_review() && definition.pins.is_empty() {
        return Ok(());
    }
    let mut pins = definition.pins.iter().collect::<Vec<_>>();
    pins.sort_by_key(|pin| pin.order);
    if pins.len() != imported.pin_anchors.len()
        || pins.iter().zip(&imported.pin_anchors).any(|(pin, anchor)| {
            pin.order != anchor.spice_order
                || !pin
                    .name
                    .eq_ignore_ascii_case(&portable_terminal_name(&anchor.name))
        })
    {
        return Err(SymbolDefinitionError::Import(
            "the symbol's pins, in their SpiceOrder, are not the subcircuit's".to_owned(),
        ));
    }
    Ok(())
}

/// The portable spelling of a terminal an imported symbol names. A name a
/// terminal can hold is itself; otherwise `+` reads `p` and `-` reads `n`
/// as their own words (`In+` is `In_p`, `+IN` is `p_IN`, `V-` is `V_n`), any
/// other character is a word break, and a leading digit gains a `p`.
pub fn portable_terminal_name(name: &str) -> String {
    let name = name.trim();
    if validate_key(name).is_ok() {
        return name.to_owned();
    }
    let mut spelled = String::with_capacity(name.len() + 4);
    for character in name.chars() {
        match character {
            '+' => spelled.push_str("_p_"),
            '-' => spelled.push_str("_n_"),
            character if character.is_ascii_alphanumeric() => spelled.push(character),
            _ => spelled.push('_'),
        }
    }
    let mut portable = spelled
        .split('_')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    if portable.is_empty() || portable.starts_with(|character: char| character.is_ascii_digit()) {
        portable.insert(0, 'p');
    }
    portable
}

impl ImportedGraphicSource {
    /// Read an LTspice symbol's drawing, pins and attributes.
    pub fn from_bytes(
        format: ImportedGraphicFormat,
        source_name: &str,
        bytes: &[u8],
    ) -> Result<Self, SymbolDefinitionError> {
        if bytes.len() > MAX_IMPORTED_GRAPHIC_BYTES {
            return Err(SymbolDefinitionError::Import(format!(
                "{source_name}: graphic source exceeds the {MAX_IMPORTED_GRAPHIC_BYTES}-byte limit"
            )));
        }
        let source = std::str::from_utf8(bytes).map_err(|_| {
            SymbolDefinitionError::Import(format!("{source_name}: source is not UTF-8"))
        })?;
        let ImportedGraphicFormat::LtspiceAsy = format;
        if !source.lines().any(|line| line.starts_with("SymbolType ")) {
            return Err(SymbolDefinitionError::Import(format!(
                "{source_name} is not an LTspice symbol"
            )));
        }
        let parsed = parse_ltspice_asy(source_name, source)?;
        Ok(Self {
            format,
            source_name: source_name.to_owned(),
            source: source.to_owned(),
            primitive_count: parsed.shapes.len(),
            shapes: parsed.shapes,
            pin_anchors: parsed.pin_anchors,
            attributes: parsed.attributes,
        })
    }
}
