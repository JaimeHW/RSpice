//! Resolve interface formals to existing occurrence frames. The ordinary
//! terminal binder never sees the scope arguments or allocates proxy nets.
use super::*;

#[derive(Clone)]
pub(super) struct Binding {
    // Every element of an instance array has the same interface and view.
    // Use the leftmost occurrence for declaration-level checks.
    target: usize,
    modport: Option<SmolStr>,
    array: Option<Box<Array>>,
}

pub(super) type ArrayRanges = HashMap<SmolStr, std::ops::Range<usize>>;

#[derive(Clone)]
struct Array {
    left: i64,
    right: i64,
    targets: Arc<[usize]>,
}

impl Binding {
    pub(super) fn element(&self, index: Option<i64>, span: Span) -> CompileResult<usize> {
        match (&self.array, index) {
            (None, None) => Ok(self.target),
            (Some(array), Some(i))
                if (array.left.min(array.right)..=array.left.max(array.right)).contains(&i) =>
            {
                Ok(array.targets[array.left.abs_diff(i) as usize])
            }
            (Some(array), Some(i)) => Err(invalid(
                format!(
                    "interface port index {i} is outside [{}:{}]",
                    array.left, array.right
                ),
                span,
            )),
            (None, Some(_)) => Err(invalid("a scalar interface port cannot be indexed", span)),
            (Some(_), None) => Err(invalid(
                "select one element of the interface port array",
                span,
            )),
        }
    }
}

impl Frame {
    fn array_range(&self, name: &str) -> Option<std::ops::Range<usize>> {
        let ranges = self.instance_arrays.get_or_init(|| {
            let mut ranges = HashMap::new();
            for (start, instance) in self.source.instances.iter().enumerate() {
                if let Some(InstanceArray::Element { position: 0, count }) = &instance.array
                    && *count > 0
                    && (*count as usize) <= self.source.instances.len() - start
                    && let Some((base, _)) = instance.name.rsplit_once('[')
                {
                    ranges.insert(SmolStr::new(base), start..start + *count as usize);
                }
            }
            Arc::new(ranges)
        });
        ranges.get(name).cloned()
    }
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
    fn interface_array(
        &mut self,
        parent: usize,
        name: &str,
        left: i64,
        right: i64,
        span: Span,
    ) -> CompileResult<Binding> {
        let count = u128::from(left.abs_diff(right)) + 1;
        let check = |len: usize| {
            if count == len as u128 {
                Ok(())
            } else {
                Err(invalid(
                    format!(
                        "interface port [{left}:{right}] requires {count} elements, `{name}` has {len}"
                    ),
                    span,
                ))
            }
        };
        let (targets, modport) =
            if let Some(parent_port) = self.frames[parent].interface_target(name) {
                let Some(array) = &parent_port.array else {
                    return Err(invalid(
                        format!("`{name}` is a scalar interface port"),
                        span,
                    ));
                };
                check(array.targets.len())?;
                (array.targets.clone(), parent_port.modport.clone())
            } else {
                let Some(range) = self.frames[parent].array_range(name) else {
                    return Err(invalid(
                        format!("`{name}` is not an interface instance array"),
                        span,
                    ));
                };
                check(range.len())?;
                let mut targets = Vec::with_capacity(range.len());
                for slot in range {
                    targets.push(self.child(parent, slot, span)?);
                }
                (Arc::from(targets), None)
            };
        Ok(Binding {
            target: targets[0],
            modport,
            array: Some(Box::new(Array {
                left,
                right,
                targets,
            })),
        })
    }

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
                Some(Expression::Identifier(id)) => (id.name.clone(), None),
                Some(Expression::ArrayAccess(access))
                    if !access.normalized && access.packed.is_none() =>
                {
                    let index = self.constant_index(parent, &access.index).ok_or_else(|| {
                        invalid(
                            "interface instance index must be a constant integer",
                            access.index.span(),
                        )
                    })?;
                    (access.array.clone(), Some(index))
                }
                None if matches!(
                    connection,
                    Connection::Named {
                        syntax: NamedPortSyntax::Implicit,
                        ..
                    }
                ) =>
                {
                    (name.clone(), None)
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
        let constants = std::cell::OnceCell::new();
        for (port, arg) in ports.iter().zip(args) {
            let ((name, index), span) = match arg {
                Some(arg) => arg,
                None if wildcard && port.interface.is_none() => {
                    return Err(invalid(
                        format!(
                            "generic interface port `{}` requires an explicit connection",
                            port.name
                        ),
                        port.span,
                    ));
                }
                None if wildcard => ((port.name.clone(), None), port.span),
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
            let (name, index, actual_view) = if let Some(reference) = selected {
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
                let selected = reference.scopes.first().and_then(|s| s.index);
                if selected.is_some() != base.index.is_some() || index.is_some() {
                    return Err(invalid("interface instance index must be constant", span));
                }
                (base.name.clone(), selected, Some(view.name.clone()))
            } else {
                (name, index, None)
            };
            let mut binding = if let Some(dim) = &port.dimension {
                if index.is_some() {
                    return Err(invalid(
                        "an interface array port requires a whole array",
                        span,
                    ));
                }
                let constants = constants.get_or_init(|| DigitalConstants::from_module(child));
                let bound =
                    |expr| super::super::node_vectors::integer(expr, constants, child.time_scale);
                let right = bound(&dim.end)?;
                let (left, right) = if dim.by_size {
                    crate::ast::ArrayDimension::size_bounds(right).ok_or_else(|| {
                        invalid("interface port array size must be positive", dim.span)
                    })?
                } else {
                    (bound(&dim.start)?, right)
                };
                self.interface_array(parent, &name, left, right, span)?
            } else if let Some(bound) = self.frames[parent].interface_target(&name) {
                Binding {
                    target: bound.element(index, span)?,
                    modport: bound.modport.clone(),
                    array: None,
                }
            } else {
                let key = if let Some(i) = index {
                    self.interface_element(parent, &name, i, span)?
                } else {
                    name.clone()
                };
                let Some(&slot) = self.frames[parent].instances.get(&key) else {
                    return Err(invalid(
                        format!("`{key}` is not an interface instance"),
                        span,
                    ));
                };
                Binding {
                    target: self.child(parent, slot, span)?,
                    modport: None,
                    array: None,
                }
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
