//! Resolve aliases in their declaring scope, before deciding which objects
//! are ordinary nets or variables. Nettypes keep their separate resolver path.
use super::*;
use std::sync::Arc;

fn duplicate(name: &str, prior: Span, span: Span) -> SemanticError {
    error(
        format!(
            "duplicate declaration of `{name}` (first declaration at byte {})",
            prior.start
        ),
        span,
    )
}

pub(super) fn check_module_types(module: &Module) -> Result<(), SemanticError> {
    if module.typedefs.is_empty() {
        return Ok(());
    }
    let mut names = HashMap::new();
    for decl in &module.typedefs {
        if let Some(first) = names.insert(&decl.name, decl.span) {
            return Err(duplicate(&decl.name, first, decl.span));
        }
    }
    for (name, span) in declaration_names(module) {
        if let Some(&first) = names.get(name)
            && first != span
        {
            return Err(duplicate(name, first, span));
        }
    }
    Ok(())
}

fn missing(target: &TypeRef) -> SemanticError {
    error(
        format!("`{}` does not name a visible data type", target.written()),
        target.span,
    )
}

impl Unit {
    pub(super) fn check_types(
        &self,
        scope: Scope<'_>,
        d: &Declarations,
    ) -> Result<(), SemanticError> {
        let mut names = HashMap::new();
        for (name, span) in d
            .typedefs
            .iter()
            .map(|x| (&x.name, x.span))
            .chain(d.nettypes.iter().map(|x| (&x.name, x.span)))
            .chain(d.parameters.iter().map(|x| (&x.name, x.span)))
            .chain(d.functions.iter().map(|x| (&x.name, x.span)))
        {
            if let Some(prior) = names.insert(name, span) {
                return Err(duplicate(name, prior, span));
            }
        }
        for decl in &d.typedefs {
            self.type_source(scope, decl)?;
        }
        Ok(())
    }

    /// A package using an imported alias keeps that alias's declaring scope.
    fn type_source<'a>(
        &'a self,
        mut scope: Scope<'a>,
        mut decl: &'a SvTypedef,
    ) -> Result<(Scope<'a>, &'a SvPackedType), SemanticError> {
        for _ in 0..=MAX_ALIAS_DEPTH {
            match &decl.data {
                SvTypeSpec::Integral(data) => return Ok((scope, data)),
                SvTypeSpec::Alias(target) => {
                    let found = match &target.package {
                        Some(p) => Some(self.scoped(p, &target.name, target.span)?),
                        None => self.lookup(scope, &target.name, target.span)?,
                    };
                    let Some((next, Declared::Typedef(alias))) = found else {
                        return Err(missing(target));
                    };
                    if next == scope && alias.span.start >= decl.span.start {
                        return Err(error(
                            format!("typedef `{}` must be declared before use", alias.name),
                            target.span,
                        ));
                    }
                    scope = next;
                    decl = alias;
                }
            }
        }
        Err(error(
            format!("cyclic or excessive typedef chain at `{}`", decl.name),
            decl.span,
        ))
    }
}

impl<'u> Parameters<'u> {
    fn import_type(
        &mut self,
        scope: Scope<'u>,
        alias: &'u SvTypedef,
    ) -> Result<SvPackedType, SemanticError> {
        let (scope, ty) = self.unit.type_source(scope, alias)?;
        let mut data = ty.clone();
        if let Some(range) = &mut data.range {
            for expr in [&mut range.msb, &mut range.lsb] {
                let mut result = Ok(());
                rewrite(expr, &mut |id| {
                    if result.is_err() {
                        return;
                    }
                    result = (|| {
                        let Some((qualified, declaring, parameter)) = self.qualified(scope, id)?
                        else {
                            return Err(error(
                                format!(
                                    "unknown size constant `{}` in {}",
                                    id.name,
                                    scope.describe()
                                ),
                                id.span,
                            ));
                        };
                        self.add(qualified.clone(), declaring, parameter)?;
                        id.name = qualified;
                        Ok(())
                    })();
                });
                result?;
            }
        }
        Ok(data)
    }
}

impl<'u> ModuleScope<'_, 'u> {
    pub(super) fn bind_types(
        &self,
        parameters: &mut Parameters<'u>,
        scoped: &[((Scope<'u>, Declared<'u>), Span)],
    ) -> Result<Option<Arc<SvTypes>>, SemanticError> {
        let mut types = SvTypes::default();
        for (&name, &(scope, found)) in self.bound {
            if let Declared::Typedef(ty) = found {
                types
                    .aliases
                    .insert(name.into(), parameters.import_type(scope, ty)?);
            }
        }
        for &((scope, found), _) in scoped {
            if let Declared::Typedef(ty) = found {
                let name = scope.qualify(&ty.name);
                if let std::collections::btree_map::Entry::Vacant(entry) = types.aliases.entry(name)
                {
                    entry.insert(parameters.import_type(scope, ty)?);
                }
            }
        }
        // Resolve local aliases in declaration order, including local
        // aliases of imported aliases. Keep parameter-dependent bounds.
        for decl in &self.module.typedefs {
            let data = match &decl.data {
                SvTypeSpec::Integral(ty) => (**ty).clone(),
                SvTypeSpec::Alias(target) => types
                    .aliases
                    .get(target.written().as_str())
                    .ok_or_else(|| missing(target))?
                    .clone(),
            };
            types.aliases.insert(decl.name.clone(), data);
        }
        if types.aliases.is_empty() {
            return Ok(None);
        }
        for net in &self.module.digital_nets {
            let Some(target) = &net.nettype else { continue };
            let name: SmolStr = target.written().into();
            if !types.aliases.contains_key(&name) {
                continue;
            }
            if let Some(decl) = self.module.typedefs.iter().find(|ty| ty.name == name)
                && target.span.start < decl.span.start
            {
                return Err(error(
                    format!("typedef `{name}` must be declared before use"),
                    target.span,
                ));
            }
            for item in &net.items {
                types.objects.insert(item.name.clone(), name.clone());
            }
        }
        Ok(Some(Arc::new(types)))
    }
}

impl SvTypes {
    pub(super) fn apply(&self, module: &mut Module) -> Result<(), SemanticError> {
        let mut wires = BTreeSet::new();
        for port in &mut module.port_declarations {
            let Some(target) = &port.nettype else {
                continue;
            };
            let Some(data) = self.aliases.get(target.written().as_str()) else {
                continue;
            };
            let variable = port.direction == PortDirection::Output || data.integral.is_two_state();
            if variable && port.direction == PortDirection::Inout {
                return Err(error(
                    format!(
                        "inout port requires a four-state net, found `{}`",
                        target.written()
                    ),
                    target.span,
                ));
            }
            port.net_type = Some(if variable {
                PortNetType::Variable(data.integral)
            } else {
                wires.extend(port.names.iter().cloned());
                PortNetType::Wire(DigitalNetKind::Wire)
            });
            port.nettype = None;
            port.range = data.range.clone();
            port.signedness = data.signedness;
        }
        module.digital_nets.retain_mut(|net| {
            let Some(target) = &net.nettype else {
                return true;
            };
            let Some(data) = self.aliases.get(target.written().as_str()) else {
                return true;
            };
            if net
                .items
                .first()
                .is_some_and(|item| wires.contains(&item.name))
            {
                net.kind = DigitalNetKind::Wire;
                net.nettype = None;
                net.range = data.range.clone();
                net.signedness = data.signedness;
                true
            } else {
                module.digital_variables.push(DigitalVariableDecl {
                    kind: DigitalVariableKind::Integral(data.integral),
                    signedness: data.signedness,
                    range: data.range.clone(),
                    items: std::mem::take(&mut net.items),
                    span: net.span,
                });
                false
            }
        });
        Ok(())
    }
}
