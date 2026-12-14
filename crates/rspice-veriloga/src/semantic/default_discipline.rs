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
//! discipline, and a typed net resolves its own domain.

use super::*;

/// `module` with `discipline` declared for each port that has none, or
/// `None` when every port declares its own.
pub(super) fn with_default_discipline(module: &Module, discipline: &SmolStr) -> Option<Module> {
    let typed = |name: &SmolStr| {
        module.nets.iter().any(|net| net.names.contains(name))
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
    let undeclared: Vec<SmolStr> = module
        .ports
        .iter()
        .map(|port| port.name.clone())
        .filter(|name| !typed(name))
        .collect();
    if undeclared.is_empty() {
        return None;
    }
    let mut module = module.clone();
    module.nets.push(NetDecl {
        dimensions: Vec::new(),
        range: None,
        discipline: Some(discipline.clone()),
        names: undeclared,
        is_ground: false,
        is_internal: false,
        attributes: Vec::new(),
        span: module.span,
    });
    Some(module)
}
