//! Materialize structural implicit nets before generate expansion and analysis.
use crate::ast::*;
use crate::error::{ParseError, ParseErrorKind};
use crate::source::Span;
use smol_str::SmolStr;
use std::collections::{HashMap, HashSet};

type Defaults = [(u32, Option<DigitalNetKind>)];

pub(super) fn default_type(name: &str, span: Span) -> Result<Option<DigitalNetKind>, ParseError> {
    if name == "none" {
        return Ok(None);
    }
    DigitalNetKind::implicit_type(name)
        .map(Some)
        .ok_or_else(|| {
            ParseError::new(
                ParseErrorKind::UnsupportedConstruct {
                    context: "default_nettype".into(),
                    found: format!("`{name}`; expected a net type or none"),
                },
                span,
            )
        })
}

pub(super) fn kind_at(defaults: &Defaults, span: Span) -> Option<DigitalNetKind> {
    let index = defaults.partition_point(|(offset, _)| *offset <= span.start);
    defaults[..index]
        .last()
        .map_or(Some(DigitalNetKind::Wire), |(_, kind)| *kind)
}

fn refused(name: &str, span: Span) -> ParseError {
    ParseError::new(
        ParseErrorKind::Expected {
            expected: "an explicit net declaration".into(),
            found: format!(
                "implicit net `{name}` requires a net declaration under `default_nettype none`"
            ),
        },
        span,
    )
}

/// Only names that could otherwise turn into implicit wires are needed here.
/// Full import resolution, including conflicts, remains in semantic analysis.
#[derive(Default)]
pub(super) struct ExternalValues {
    unit: HashMap<SmolStr, u32>,
    imports: Vec<ImportDecl>,
    packages: HashMap<SmolStr, HashSet<SmolStr>>,
}

impl ExternalValues {
    pub(super) fn collect(items: &[Item]) -> Self {
        let mut values = Self::default();
        for item in items {
            match item {
                Item::UnitItem(UnitItem::Import(import)) => values.imports.push(import.clone()),
                Item::UnitItem(UnitItem::Parameter(p)) => {
                    values.unit.insert(p.name.clone(), p.span.start);
                }
                Item::UnitItem(UnitItem::Const(decl)) => {
                    for item in &decl.items {
                        values.unit.insert(item.name.clone(), item.span.start);
                    }
                }
                Item::Package(pkg) => {
                    let names = pkg
                        .parameters
                        .iter()
                        .map(|p| p.name.clone())
                        .chain(
                            pkg.constants
                                .iter()
                                .flat_map(|decl| &decl.items)
                                .map(|item| item.name.clone()),
                        )
                        .collect();
                    values.packages.insert(pkg.name.clone(), names);
                }
                _ => {}
            }
        }
        values
    }

    fn visible(&self, name: &SmolStr, span: Span, imports: &[ImportDecl]) -> bool {
        self.unit.get(name).is_some_and(|start| *start < span.start)
            || imports.iter().chain(&self.imports).any(|import| {
                import.span.start < span.start
                    && import.name.as_ref().is_none_or(|member| member == name)
                    && self
                        .packages
                        .get(&import.package)
                        .is_some_and(|names| names.contains(name))
            })
    }
}

struct Rules<'a> {
    defaults: &'a Defaults,
    sv: bool,
    values: Option<&'a ExternalValues>,
    imports: &'a [ImportDecl],
}

pub(super) fn declare(
    module: &mut Module,
    defaults: &Defaults,
    values: Option<&ExternalValues>,
) -> Result<(), ParseError> {
    let references = module.hierarchical_names.keys().cloned().collect();
    let imports = std::mem::take(&mut module.imports);
    let rules = Rules {
        defaults,
        sv: module.language == SourceLanguage::SystemVerilog,
        values,
        imports: &imports,
    };
    let result = scope(module, &references, &rules, None);
    module.imports = imports;
    result.map(|_| ())
}

fn scope(
    module: &mut Module,
    parents: &HashSet<SmolStr>,
    rules: &Rules<'_>,
    genvar: Option<&SmolStr>,
) -> Result<HashSet<SmolStr>, ParseError> {
    let mut known = parents.clone();
    known.extend(module.declared_names());
    // Each iteration declares a localparam with the genvar's name. It
    // already binds in instance actuals before unrolling materializes it.
    known.extend(genvar.cloned());
    known.insert("inf".into());
    // Direction and range alone ordinarily imply a wire port. `none` requires
    // an explicit type or discipline, including a separate body declaration.
    for port in &module.port_declarations {
        let kind = kind_at(rules.defaults, port.span);
        if port.net_type.is_some()
            || port.discipline.is_some()
            || kind == Some(DigitalNetKind::Wire)
        {
            continue;
        }
        for name in &port.names {
            let declared = module.nets.iter().any(|net| net.names.contains(name))
                || module
                    .digital_nets
                    .iter()
                    .any(|net| net.items.iter().any(|item| item.name == *name))
                || module
                    .digital_variables
                    .iter()
                    .any(|net| net.items.iter().any(|item| item.name == *name))
                || module
                    .variables
                    .iter()
                    .any(|net| net.items.iter().any(|item| item.name == *name));
            if !declared {
                let kind = kind.ok_or_else(|| refused(name, port.span))?;
                module.digital_nets.push(DigitalNetDecl {
                    nettype: None,
                    kind,
                    signedness: port.signedness,
                    range: port.range.clone(),
                    items: vec![DigitalDeclItem {
                        name: name.clone(),
                        dimensions: Vec::new(),
                        init: None,
                        span: port.span,
                    }],
                    span: port.span,
                });
            }
        }
    }
    let mut candidates = Vec::new();
    let mut connected = |actual: &Expression| {
        visit_expression(actual, &mut |expression| {
            let (name, span) = match expression {
                Expression::Identifier(id) => (&id.name, id.span),
                Expression::ArrayAccess(access) => (&access.array, access.span),
                Expression::Digital(DigitalExpr::PartSelect(select)) => (&select.name, select.span),
                Expression::Digital(DigitalExpr::ArraySelect(select)) => {
                    (&select.name, select.span)
                }
                Expression::Digital(DigitalExpr::IndexedPartSelect(select)) => {
                    (&select.name, select.span)
                }
                _ => return,
            };
            candidates.push((name.clone(), span));
        });
    };
    for instance in &module.instances {
        for connection in &instance.connections {
            let actual = match connection {
                Connection::Named { signal, .. } | Connection::Ordered { signal, .. } => {
                    signal.as_ref()
                }
            };
            if let Some(actual) = actual {
                connected(actual);
            }
        }
    }
    // IEEE 1364-2005 section 6.5: so does an identifier in a gate's terminal
    // list, an array of gate instances' (section 7.1.5) included, whose
    // one-bit terminal section 7.1.6 then shares with every instance.
    for terminal in &std::mem::take(&mut module.gate_terminals) {
        connected(terminal);
    }
    // Continuous-assignment targets can declare implicit nets. Reads in an
    // arbitrary behavioral expression do not create declarations.
    for assignment in &module.continuous_assigns {
        candidates.extend(
            assignment
                .target
                .written_names()
                .into_iter()
                .map(|(name, span)| (name.clone(), span)),
        );
    }
    candidates.sort_by_key(|(_, span)| span.start);
    for (name, span) in candidates {
        if known.contains(&name)
            || rules.sv && name.contains("::")
            || rules
                .values
                .is_some_and(|values| values.visible(&name, span, rules.imports))
        {
            continue;
        }
        let kind = kind_at(rules.defaults, span).ok_or_else(|| refused(&name, span))?;
        known.insert(name.clone());
        module.digital_nets.push(DigitalNetDecl {
            nettype: None,
            kind,
            signedness: Signedness::Unsigned,
            range: None,
            items: vec![DigitalDeclItem {
                name,
                dimensions: Vec::new(),
                init: None,
                span,
            }],
            span,
        });
    }
    let reserved = module.declared_names();
    constructs(&mut module.generates, &known, &reserved, rules)?;
    Ok(known)
}

fn constructs(
    constructs: &mut [GenerateConstruct],
    known: &HashSet<SmolStr>,
    reserved: &HashSet<SmolStr>,
    rules: &Rules<'_>,
) -> Result<(), ParseError> {
    let mut reserved = reserved.clone();
    for construct in constructs.iter() {
        let mut declared = Vec::new();
        block_names(construct, &mut declared);
        // Alternatives of one conditional may have the same name. Names from
        // separate constructs conflict even when their branches are inactive.
        let mut alternatives = HashSet::new();
        for (name, span) in declared {
            if !alternatives.insert(name.clone()) {
                continue;
            }
            if !reserved.insert(name.clone()) {
                return Err(ParseError::new(
                    ParseErrorKind::Expected {
                        expected: "a unique generate scope name".into(),
                        found: format!(
                            "block name '{name}' conflicts with another declaration in this scope (VAMS-2023 6.6.2, 6.8)"
                        ),
                    },
                    span,
                ));
            }
        }
    }
    for (index, construct) in constructs.iter_mut().enumerate() {
        name_construct(construct, index + 1, known, &reserved, rules)?;
    }
    Ok(())
}

fn block_names<'a>(construct: &'a GenerateConstruct, names: &mut Vec<(&'a SmolStr, Span)>) {
    let blocks: Vec<_> = match construct {
        GenerateConstruct::Block(block) => vec![block],
        GenerateConstruct::Loop(value) => vec![&value.body],
        GenerateConstruct::Conditional(value) => std::iter::once(&value.then_block)
            .chain(value.else_block.as_ref())
            .collect(),
        GenerateConstruct::Case(value) => value
            .items
            .iter()
            .map(|item| &item.block)
            .chain(value.default.as_ref())
            .collect(),
    };
    for block in blocks {
        if block.directly_nested {
            for nested in &block.nested {
                block_names(nested, names);
            }
        } else if let Some(name) = &block.name {
            names.push((name, block.span));
        }
    }
}

fn name_construct(
    construct: &mut GenerateConstruct,
    ordinal: usize,
    known: &HashSet<SmolStr>,
    reserved: &HashSet<SmolStr>,
    rules: &Rules<'_>,
) -> Result<(), ParseError> {
    let mut genvar = None;
    let blocks: Vec<_> = match construct {
        GenerateConstruct::Block(block) => vec![block],
        GenerateConstruct::Loop(value) => {
            genvar = Some(&value.genvar);
            vec![&mut value.body]
        }
        GenerateConstruct::Conditional(value) => std::iter::once(&mut value.then_block)
            .chain(value.else_block.as_mut())
            .collect(),
        GenerateConstruct::Case(value) => value
            .items
            .iter_mut()
            .map(|item| &mut item.block)
            .chain(value.default.as_mut())
            .collect(),
    };
    for block in blocks {
        if block.directly_nested {
            // Direct nesting adds neither a scope nor another construct number.
            for nested in &mut block.nested {
                name_construct(nested, ordinal, known, reserved, rules)?;
            }
            continue;
        }
        if block.name.is_none() {
            let mut number = ordinal.to_string();
            while reserved.contains(format!("genblk{number}").as_str()) {
                number.insert(0, '0');
            }
            block.name = Some(format!("genblk{number}").into());
        }
        let locals = scope(&mut block.items, known, rules, genvar)?;
        let reserved = block.items.declared_names();
        constructs(&mut block.nested, &locals, &reserved, rules)?;
    }
    Ok(())
}
