//! A module's outline: a row per name it declares, grouped by kind, each
//! stating what its declaration says in the source's own words.

use crate::Span;
use crate::ast::Module;

use super::{OutlineGroup, OutlineRow, Reader};

/// The rows of `module`, the reading's module `index`: its own row, a row per
/// port however many declarations name it, then what it and its generate
/// blocks declare.
pub(super) fn module_rows(module: &Module, reader: &Reader<'_>, index: u32) -> Vec<OutlineRow> {
    let mut rows = Vec::new();
    let mut push = |group, name: &str, detail: String, span: Span| {
        // The parser makes up declarations (a port's implied net, a
        // generate loop's copies) with empty spans; those are no rows.
        if span.end <= span.start
            || rows
                .iter()
                .any(|row: &OutlineRow| row.group == group && row.name == name)
        {
            return;
        }
        let Some((place, line)) = reader.map.point(span.start as usize) else {
            return;
        };
        rows.push(OutlineRow {
            group,
            name: name.to_owned(),
            detail,
            place,
            line,
            module: index,
        });
    };
    push(
        OutlineGroup::Module,
        &module.name,
        String::new(),
        module.span,
    );

    let is_port = |name: &str| module.ports.iter().any(|port| port.name == name);
    // A port is one row however many declarations name it: `inout p` gives
    // it a direction and `electrical p` a discipline.
    for port in &module.ports {
        let declaration = module
            .port_declarations
            .iter()
            .find(|declaration| declaration.names.contains(&port.name));
        let mut words = Vec::new();
        if let Some(declaration) = declaration {
            words.push(declaration.direction.label().to_owned());
            // A nettype port reads as the nettype it names (IEEE 1800-2017
            // section 6.6.7), as it was written.
            if let Some(nettype) = &declaration.nettype {
                words.push(nettype.written());
            } else if let Some(net_type) = declaration.net_type {
                words.push(port_net_type(net_type).to_owned());
            }
        }
        let discipline = declaration
            .and_then(|declaration| declaration.discipline.clone())
            .or_else(|| {
                module
                    .nets
                    .iter()
                    .filter(|net| net.names.contains(&port.name))
                    .find_map(|net| net.discipline.clone())
            });
        words.extend(discipline.map(|discipline| discipline.to_string()));
        if let Some(written) = declaration
            .and_then(|declaration| declaration.range.as_ref())
            .map(|range| reader.slice(range.span))
            // `time` implies its [63:0], which the parser spans over the whole
            // declaration; only a range the file writes is shown.
            .filter(|written| written.starts_with('['))
        {
            words.push(written.to_owned());
        }
        let span = declaration.map_or(port.span, |declaration| declaration.span);
        push(OutlineGroup::Ports, &port.name, words.join(" "), span);
    }

    // A generate block's declarations are rows as the block writes them:
    // once, by the names written, whatever its condition or loop makes of it.
    let blocks = module
        .generates
        .iter()
        .flat_map(|construct| construct.written_blocks())
        .map(|block| block.items.as_ref());
    for items in std::iter::once(module).chain(blocks) {
        declaration_rows(items, &is_port, reader, &mut push);
    }
    rows
}

/// The rows of what `module` declares besides its ports, through `push`.
fn declaration_rows(
    module: &Module,
    is_port: &dyn Fn(&str) -> bool,
    reader: &Reader<'_>,
    push: &mut dyn FnMut(OutlineGroup, &str, String, Span),
) {
    let mut parameters = module
        .parameters
        .iter()
        .map(|parameter| (parameter, "parameter"))
        .chain(
            module
                .localparams
                .iter()
                .map(|parameter| (parameter, "localparam")),
        )
        .collect::<Vec<_>>();
    parameters.sort_by_key(|(parameter, _)| parameter.span.start);
    for (parameter, keyword) in parameters {
        let mut words = Vec::new();
        if keyword == "localparam" {
            words.push(keyword.to_owned());
        }
        words.push(super::param_type(parameter.param_type).to_owned());
        if let Some(default) = &parameter.default {
            words.push(format!("= {}", reader.slice(default.span())));
        }
        if let Some(range) = &parameter.range {
            words.push(reader.slice(range.span).to_owned());
        }
        push(
            OutlineGroup::Parameters,
            &parameter.name,
            words.join(" "),
            parameter.span,
        );
    }
    for alias in &module.aliasparams {
        push(
            OutlineGroup::Parameters,
            &alias.alias,
            format!("aliasparam = {}", alias.target),
            alias.span,
        );
    }

    for declaration in &module.variables {
        let kind = super::var_type(declaration.var_type);
        for item in declaration.items.iter().filter(|item| !is_port(&item.name)) {
            push(
                OutlineGroup::Variables,
                &item.name,
                kind.to_owned(),
                item.span,
            );
        }
    }
    for declaration in &module.digital_variables {
        let detail = keyword_with_range(reader, declaration.span, declaration.range.as_ref());
        for item in declaration.items.iter().filter(|item| !is_port(&item.name)) {
            push(
                OutlineGroup::Variables,
                &item.name,
                detail.clone(),
                declaration.span,
            );
        }
    }

    // A net is one row too: `electrical gnd` and `ground gnd` both describe
    // the same node.
    let mut nets: Vec<(&str, Vec<String>, Span)> = Vec::new();
    for declaration in &module.nets {
        let mut words = Vec::new();
        words.extend(
            declaration
                .discipline
                .as_ref()
                .map(|discipline| discipline.to_string()),
        );
        if declaration.is_ground {
            words.push("ground".to_owned());
        }
        if let Some(range) = &declaration.range {
            words.push(reader.slice(range.span).to_owned());
        }
        for name in declaration.names.iter().filter(|name| !is_port(name)) {
            match nets
                .iter_mut()
                .find(|(known, _, _)| *known == name.as_str())
            {
                Some((_, known_words, _)) => {
                    for word in &words {
                        if !known_words.contains(word) {
                            known_words.push(word.clone());
                        }
                    }
                }
                None => nets.push((name, words.clone(), declaration.span)),
            }
        }
    }
    for declaration in &module.digital_nets {
        let detail = keyword_with_range(reader, declaration.span, declaration.range.as_ref());
        for item in declaration.items.iter().filter(|item| !is_port(&item.name)) {
            nets.push((&item.name, vec![detail.clone()], declaration.span));
        }
    }
    for branch in &module.branches {
        let terminals = if branch.neg.is_empty() {
            format!("({})", branch.pos)
        } else {
            format!("({}, {})", branch.pos, branch.neg)
        };
        nets.push((&branch.name, vec![terminals], branch.span));
    }
    nets.sort_by_key(|(_, _, span)| span.start);
    for (name, words, span) in nets {
        push(OutlineGroup::Nets, name, words.join(" "), span);
    }

    for function in &module.functions {
        let kind = super::var_type(function.return_type);
        let arguments = function
            .params
            .iter()
            .map(|parameter| parameter.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        push(
            OutlineGroup::Functions,
            &function.name,
            format!("{kind} ({arguments})"),
            function.span,
        );
    }
}

const fn port_net_type(net_type: crate::ast::PortNetType) -> &'static str {
    use crate::ast::PortNetType;
    match net_type {
        PortNetType::Wire(kind) => kind.keyword(),
        PortNetType::Reg => "reg",
        PortNetType::Variable(ty) => ty.keyword(),
        PortNetType::Integer => "integer",
        PortNetType::Time => "time",
        PortNetType::Wreal(resolution) => crate::ast::DigitalNetKind::Wreal(resolution).keyword(),
        PortNetType::Real => "real",
        // A port names its nettype by the keyword alone; how that nettype's
        // nets resolve is the declaration's business, not a port's.
        PortNetType::Nettype => crate::ast::DigitalNetKind::Nettype { resolution: None }.keyword(),
    }
}

/// A discrete declaration's keyword as written, with its vector range.
fn keyword_with_range(
    reader: &Reader<'_>,
    span: Span,
    range: Option<&crate::ast::VectorRange>,
) -> String {
    let keyword = reader
        .slice(span)
        .split_whitespace()
        .next()
        .unwrap_or_default();
    range.map_or_else(
        || keyword.to_owned(),
        |range| format!("{keyword} {}", reader.slice(range.span)),
    )
}
