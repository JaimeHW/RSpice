//! Resolve interface formals to existing occurrence frames. The ordinary
//! terminal binder never sees the scope arguments or allocates proxy nets.
use super::*;

impl Frame {
    pub(super) fn interface_target(&self, name: &str) -> Option<usize> {
        let slot = self
            .source
            .interface_ports
            .iter()
            .position(|p| p.name == name)?;
        self.interfaces.get(slot).copied()
    }
}

impl Resolver {
    pub(super) fn connect_interfaces(
        &mut self,
        parent: usize,
        ordinal: usize,
        child: &Module,
    ) -> CompileResult<Vec<usize>> {
        let ports = &child.interface_ports;
        let instance = &mut self.frames[parent].source.instances[ordinal];
        let mut args = vec![None; ports.len()];
        let mut wildcard = false;
        let mut named = false;
        let mut ordered = false;
        for (position, connection) in std::mem::take(&mut instance.connections)
            .into_iter()
            .enumerate()
        {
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
                instance.connections.push(connection);
                continue;
            };
            let name = &ports[slot].name;
            let actual = match value {
                Some(Expression::Identifier(id)) => id.name.clone(),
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
            let target = if let Some(frame) = self.frames[parent].interface_target(&name) {
                frame
            } else if let Some(&index) = self.frames[parent].instances.get(&name) {
                self.child(parent, index, span)?
            } else {
                return Err(invalid(
                    format!("`{name}` is not an interface instance"),
                    span,
                ));
            };
            let actual = &self.frames[target].source;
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
            bindings.push(target);
        }
        Ok(bindings)
    }
}
