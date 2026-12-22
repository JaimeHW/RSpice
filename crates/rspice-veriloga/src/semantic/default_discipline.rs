//! A continuous `` `default_discipline `` (`` `default_discipline electrical ``).
//!
//! Verilog-AMS LRM 2.4 section 10.2 makes the directive's discipline a
//! default *discrete* discipline. Earlier editions of the standard (LRM 2.2
//! section 3.8) applied it to any net without a discipline of its own, and
//! Spectre still does, so a library written for those tools declares its
//! ports `inout a;` under `` `default_discipline electrical `` and probes
//! `V(a)`. Here a continuous default discipline is given to every port that
//! declares no discipline and no net or variable type. A `reg` or a `wire`
//! port keeps the discrete default: a variable cannot carry a continuous
//! discipline, and a typed net resolves its own domain. So does a port only
//! digital code uses, directly or through the instances it joins, which
//! Annex F.2.1 resolves discrete before any default applies (`interconnect`).

use super::*;

/// `source` with the continuous default discipline in force declared on each
/// port that takes it, or `None` when no port does. The declaration is made
/// in the source, so a module analyzed again for one instance keeps it.
pub(super) fn declare_default_disciplines(
    source: &SourceFile,
    disciplines: &DisciplineDb,
    discrete_ports: &HashMap<SmolStr, HashSet<SmolStr>>,
) -> Option<SourceFile> {
    let mut in_force: Option<SmolStr> = None;
    let mut declared = Vec::new();
    for (index, item) in source.items.iter().enumerate() {
        match item {
            Item::DefaultDiscipline(directive) => {
                in_force = directive.discipline.clone().filter(|name| {
                    disciplines.get_discipline(name).is_some_and(|discipline| {
                        discipline.domain != crate::disciplines::Domain::Discrete
                    })
                });
            }
            Item::Module(module) => {
                if let Some(discipline) = &in_force
                    && let Some(net) =
                        default_net(module, discipline, discrete_ports.get(&module.name))
                {
                    declared.push((index, net));
                }
            }
            _ => {}
        }
    }
    if declared.is_empty() {
        return None;
    }
    let mut source = source.clone();
    for (index, net) in declared {
        if let Item::Module(module) = &mut source.items[index] {
            module.nets.push(net);
        }
    }
    Some(source)
}

/// `discipline` declared for each port of `module` that has none.
fn default_net(
    module: &Module,
    discipline: &SmolStr,
    discrete_ports: Option<&HashSet<SmolStr>>,
) -> Option<NetDecl> {
    let typed = |name: &SmolStr| {
        discrete_ports.is_some_and(|ports| ports.contains(name))
            || module.nets.iter().any(|net| net.names.contains(name))
            || module.port_declarations.iter().any(|port| {
                port.names.contains(name) && (port.discipline.is_some() || port.net_type.is_some())
            })
            || module
                .variables
                .iter()
                .any(|variable| variable.items.iter().any(|item| &item.name == name))
            || module
                .digital_variables
                .iter()
                .any(|variable| variable.items.iter().any(|item| &item.name == name))
            || module
                .digital_nets
                .iter()
                .any(|net| net.items.iter().any(|item| &item.name == name))
    };
    let names: Vec<SmolStr> = module
        .ports
        .iter()
        .map(|port| port.name.clone())
        .filter(|name| !typed(name))
        .collect();
    (!names.is_empty()).then(|| NetDecl {
        dimensions: Vec::new(),
        range: None,
        discipline: Some(discipline.clone()),
        names,
        is_ground: false,
        is_internal: false,
        attributes: Vec::new(),
        span: module.span,
    })
}
