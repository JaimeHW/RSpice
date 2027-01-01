//! Resolve interface formals to existing occurrence frames. The ordinary
//! terminal binder never sees the scope arguments or allocates proxy nets.
use super::*;

#[derive(Clone)]
pub(super) struct Binding {
    pub(super) target: usize,
    modport: Option<SmolStr>,
}

impl Frame {
    pub(super) fn interface_target(&self, name: &str) -> Option<&Binding> {
        let slot = self
            .source
            .interface_ports
            .iter()
            .position(|p| p.name == name)?;
        self.interfaces.get(slot)
    }
}

impl Resolver {
    fn interface_element(
        &self,
        parent: usize,
        name: &SmolStr,
        index: i64,
        span: Span,
    ) -> CompileResult<SmolStr> {
        self.frames[parent]
            .instance_element(name, index)
            .ok_or_else(|| {
                invalid(
                    format!("`{name}[{index}]` is not an interface instance"),
                    span,
                )
            })
    }

    pub(super) fn check_modport_access(
        &mut self,
        owner: usize,
        symbol: &SmolStr,
        path: &crate::ast::HierarchicalName,
    ) -> CompileResult<()> {
        if path.absolute || self.frames[owner].interfaces.is_empty() {
            return Ok(());
        }
        let Some(first) = path.segments.first() else {
            return Ok(());
        };
        let Some(binding) = self.frames[owner].interface_target(&first.name) else {
            return Ok(());
        };
        let Some(view) = &binding.modport else {
            return Ok(());
        };
        let [port, member, tail @ ..] = path.segments.as_slice() else {
            return Err(error(
                "only direct signal members are supported through modports",
                path.span,
            ));
        };
        let views = self.frames[binding.target]
            .source
            .modports
            .as_ref()
            .expect("validated modport");
        let Some(&(direction, _)) = views[view].get(&member.name) else {
            return Err(invalid(
                format!("modport `{view}` does not expose `{}`", member.name),
                member.span,
            ));
        };
        if direction == ModportMember::Clocking {
            if tail.len() > 1 || member.index.is_some() {
                return Err(invalid(
                    "expected a clocking event or clocking signal",
                    path.span,
                ));
            }
            return Ok(());
        }
        if !tail.is_empty() {
            return Err(invalid("expected a direct modport signal", path.span));
        }
        if direction == ModportMember::Signal(PortDirection::Input) {
            let inputs = self.frames[owner]
                .source
                .modport_inputs
                .get_or_insert_with(Default::default);
            Arc::make_mut(inputs).insert(
                symbol.clone(),
                format!("{}.{}", port.name, member.name).into(),
            );
        }
        Ok(())
    }

    pub(super) fn connect_interfaces(
        &mut self,
        parent: usize,
        ordinal: usize,
        child: &Module,
    ) -> CompileResult<Vec<Binding>> {
        let ports = &child.interface_ports;
        let connections =
            std::mem::take(&mut self.frames[parent].source.instances[ordinal].connections);
        let mut args = vec![None; ports.len()];
        let mut wildcard = false;
        let mut named = false;
        let mut ordered = false;
        for (position, connection) in connections.into_iter().enumerate() {
            let (slot, value, span) = match &connection {
                Connection::Ordered { signal, span } => {
                    ordered = true;
                    (
                        ports.binary_search_by_key(&position, |p| p.position).ok(),
                        signal,
                        *span,
                    )
                }
                Connection::Named {
                    port,
                    signal,
                    syntax,
                    span,
                } => {
                    named = true;
                    wildcard |= *syntax == NamedPortSyntax::Wildcard;
                    (ports.iter().position(|p| p.name == *port), signal, *span)
                }
            };
            if named && ordered {
                return Err(invalid(
                    "cannot mix ordered and named port connections",
                    span,
                ));
            }
            let Some(slot) = slot else {
                self.frames[parent].source.instances[ordinal]
                    .connections
                    .push(connection);
                continue;
            };
            let name = &ports[slot].name;
            let actual = match value {
                Some(Expression::Identifier(id)) => id.name.clone(),
                Some(Expression::ArrayAccess(access))
                    if !access.normalized && access.packed.is_none() =>
                {
                    let index = self.constant_index(parent, &access.index).ok_or_else(|| {
                        invalid(
                            "interface instance index must be a constant integer",
                            access.index.span(),
                        )
                    })?;
                    self.interface_element(parent, &access.array, index, span)?
                }
                None if matches!(
                    connection,
                    Connection::Named {
                        syntax: NamedPortSyntax::Implicit,
                        ..
                    }
                ) =>
                {
                    name.clone()
                }
                _ => {
                    return Err(invalid(
                        format!("interface port `{name}` requires an interface instance"),
                        span,
                    ));
                }
            };
            if args[slot].replace((actual, span)).is_some() {
                return Err(invalid(format!("duplicate interface port `{name}`"), span));
            }
        }
        let mut bindings = Vec::with_capacity(ports.len());
        for (port, arg) in ports.iter().zip(args) {
            let (name, span) = match arg {
                Some(arg) => arg,
                None if wildcard => (port.name.clone(), port.span),
                None => {
                    return Err(invalid(
                        format!("interface port `{}` is not connected", port.name),
                        port.span,
                    ));
                }
            };
            let selected = self.frames[parent]
                .source
                .pending_hierarchical_references
                .remove(&name);
            let (name, actual_view) = if let Some(reference) = selected {
                let path = reference.source;
                let [base, view] = path.segments.as_slice() else {
                    return Err(error(
                        "expected a direct interface or instance.modport connection",
                        span,
                    ));
                };
                if path.absolute || view.index.is_some() || path.branch.is_some() {
                    return Err(error("expected a direct instance.modport connection", span));
                }
                let name = match reference.scopes.first().and_then(|s| s.index) {
                    Some(index) => self.interface_element(parent, &base.name, index, span)?,
                    None if base.index.is_none() => base.name.clone(),
                    None => return Err(invalid("interface instance index must be constant", span)),
                };
                (name, Some(view.name.clone()))
            } else {
                (name, None)
            };
            let mut binding = if let Some(frame) = self.frames[parent].interface_target(&name) {
                frame.clone()
            } else if let Some(&index) = self.frames[parent].instances.get(&name) {
                Binding {
                    target: self.child(parent, index, span)?,
                    modport: None,
                }
            } else {
                return Err(invalid(
                    format!("`{name}` is not an interface instance"),
                    span,
                ));
            };
            let actual = &self.frames[binding.target].source;
            if !actual.is_interface {
                return Err(invalid(
                    format!("`{name}` is not an interface instance"),
                    span,
                ));
            }
            if let Some(expected) = &port.interface
                && expected != &actual.name
            {
                return Err(invalid(
                    format!(
                        "port `{}` requires interface `{expected}`, found `{}`",
                        port.name, actual.name
                    ),
                    span,
                ));
            }
            for view in actual_view.iter().chain(port.modport.iter()) {
                if !actual
                    .modports
                    .as_ref()
                    .is_some_and(|views| views.contains_key(view))
                {
                    return Err(invalid(
                        format!("interface `{}` has no modport `{view}`", actual.name),
                        span,
                    ));
                }
                if let Some(previous) = &binding.modport
                    && previous != view
                {
                    return Err(invalid(
                        format!("cannot connect modport `{previous}` to `{view}`"),
                        span,
                    ));
                }
                binding.modport = Some(view.clone());
            }
            bindings.push(binding);
        }
        Ok(bindings)
    }
}
