//! Resolve a user-defined net type separately from its local resolver slot.
//! An alias keeps the defining declaration even when different modules use
//! different names or install the same functions in a different order.

use super::*;

impl BoundNettype {
    pub(crate) fn apply(
        &self,
        net: &mut DigitalNetDecl,
        rows: &mut HashMap<SmolStr, Vec<VectorRange>>,
    ) {
        net.kind = self.kind;
        if let Some(data) = &self.packed {
            if data.record.is_some()
                && let Some(first) = net.items.first()
            {
                // The storage range is private. Record patterns are sized by
                // member, even for a net with a user-defined resolver.
                rows.remove(&first.name);
            }
            net.range = data.range.clone();
            net.signedness = data.signedness;
        }
    }
}

impl SvTypes {
    pub(super) fn attach_record(&mut self, ty: &SvPackedType, name: &SmolStr) {
        let Some(layout) = &ty.record else { return };
        let rspice_veriloga_runtime::packed_word::PackedKind::Record(origin) = layout.kind else {
            return;
        };
        let key: SmolStr = format!("\0record:{origin}").into();
        self.aliases
            .entry(key.clone())
            .or_insert_with(|| ty.clone());
        self.objects.insert(name.clone(), key);
    }
}

pub(super) struct Definition<'u> {
    declaration: u32,
    packed: Option<Box<SvPackedType>>,
    scope: Option<Scope<'u>>,
    resolver: Option<NettypeResolver>,
}

impl<'u> Definition<'u> {
    fn real(nettype: &NettypeDecl, resolver: Option<NettypeResolver>) -> Self {
        Self {
            declaration: nettype.span.start,
            packed: None,
            scope: None,
            resolver,
        }
    }

    fn integral(
        nettype: &NettypeDecl,
        data: &SvPackedType,
        scope: Option<Scope<'u>>,
        resolver: Option<NettypeResolver>,
    ) -> Result<Self, SemanticError> {
        if !data.unpacked.is_empty() {
            return Err(nettype_error(
                "an unpacked array nettype is not supported".into(),
                nettype.span,
            ));
        }
        if !data.inner.is_empty() {
            return Err(nettype_error(
                "a multidimensional packed nettype is not supported".into(),
                nettype.span,
            ));
        }
        if data.aggregate.is_some() || data.enumeration.is_some() {
            return Err(nettype_error(
                "a user-defined net of packed aggregate or enum data is not supported".into(),
                nettype.span,
            ));
        }
        Ok(Self {
            declaration: nettype.span.start,
            packed: Some(Box::new(data.clone())),
            scope,
            resolver,
        })
    }

    pub(super) fn bind(
        mut self,
        parameters: &mut Parameters<'u>,
        resolvers: &mut Resolvers,
    ) -> Result<BoundNettype, SemanticError> {
        if let Some(scope) = self.scope
            && let Some(data) = self.packed.take()
        {
            self.packed = Some(Box::new(parameters.import_packed(scope, *data)?));
        }
        let kind = DigitalNetKind::Nettype {
            declaration: self.declaration,
            integral: self.packed.as_ref().map(|data| data.integral),
            resolution: resolvers.add(self.resolver),
        };
        Ok(BoundNettype {
            kind,
            packed: self.packed,
        })
    }
}

fn check_alias(nettype: &NettypeDecl, depth: usize) -> Result<(), SemanticError> {
    if let Some(target) = &nettype.resolution {
        return Err(nettype_error("an alias of another nettype takes no resolution function of its own (IEEE 1800-2017 section 6.6.7)".into(), target.span));
    }
    if depth >= MAX_ALIAS_DEPTH {
        return Err(nettype_error(
            format!(
                "nettype `{}` is an alias of itself or exceeds the alias depth limit",
                nettype.name
            ),
            nettype.span,
        ));
    }
    Ok(())
}

impl Unit {
    pub(super) fn nettype_data<'u>(
        &'u self,
        scope: Scope<'u>,
        nettype: &NettypeDecl,
        depth: usize,
    ) -> Result<Definition<'u>, SemanticError> {
        let target = match &nettype.data {
            NettypeData::Real => {
                return Ok(Definition::real(
                    nettype,
                    self.nettype_resolver(scope, nettype, None)?,
                ));
            }
            NettypeData::Integral(ty) => {
                return Definition::integral(
                    nettype,
                    ty,
                    Some(scope),
                    self.nettype_resolver(scope, nettype, Some(ty))?,
                );
            }
            NettypeData::Alias(target) => target,
        };
        let (owner, declared) = match &target.package {
            Some(package) => self.scoped(package, &target.name, target.span)?,
            None => self
                .lookup(scope, &target.name, target.span)?
                .ok_or_else(|| unknown_nettype(target, None))?,
        };
        match declared {
            Declared::Nettype(found) => {
                check_alias(nettype, depth)?;
                self.nettype_data(owner, found, depth + 1)
            }
            Declared::Typedef(alias) => {
                if scope == owner && alias.span.start > target.span.start {
                    return Err(nettype_error(
                        format!("typedef `{}` must be declared before use", alias.name),
                        target.span,
                    ));
                }
                let (owner, ty) = self.type_source(owner, alias)?;
                Definition::integral(
                    nettype,
                    ty,
                    Some(owner),
                    self.nettype_resolver(scope, nettype, Some(ty))?,
                )
            }
            other => Err(not_a_nettype(target, other)),
        }
    }
}

impl<'u> ModuleScope<'_, 'u> {
    pub(super) fn definition(
        &self,
        nettype: &NettypeDecl,
        types: Option<&SvTypes>,
        depth: usize,
    ) -> Result<Definition<'u>, SemanticError> {
        match &nettype.data {
            NettypeData::Real => Ok(Definition::real(
                nettype,
                self.module_resolver(nettype, None, types)?,
            )),
            NettypeData::Integral(data) => Definition::integral(
                nettype,
                data,
                None,
                self.module_resolver(nettype, Some(data), types)?,
            ),
            NettypeData::Alias(target) => {
                if let Some(ty) = types.and_then(|t| t.aliases.get(target.written().as_str())) {
                    if target.package.is_none()
                        && self
                            .declared
                            .get(target.name.as_str())
                            .is_some_and(|&start| start > target.span.start)
                    {
                        return Err(nettype_error(
                            format!("typedef `{}` must be declared before use", target.name),
                            target.span,
                        ));
                    }
                    return Definition::integral(
                        nettype,
                        ty,
                        None,
                        self.module_resolver(nettype, Some(ty), types)?,
                    );
                }
                check_alias(nettype, depth)?;
                self.nettype(target, types, depth + 1)
            }
        }
    }

    pub(super) fn check_order(&self, target: &TypeRef) -> Result<(), SemanticError> {
        if target.package.is_none()
            && let Some(found) = self.nettypes.get(target.name.as_str())
            && found.span.start > target.span.start
        {
            return Err(nettype_error(
                format!(
                    "nettype `{}` is used before its declaration in module `{}`",
                    target.name, self.module.name
                ),
                target.span,
            ));
        }
        Ok(())
    }

    pub(super) fn nettype(
        &self,
        target: &TypeRef,
        types: Option<&SvTypes>,
        depth: usize,
    ) -> Result<Definition<'u>, SemanticError> {
        if let Some(package) = &target.package {
            return match self.unit.scoped(package, &target.name, target.span)? {
                (scope, Declared::Nettype(found)) => self.unit.nettype_data(scope, found, 0),
                (_, other) => Err(not_a_nettype(target, other)),
            };
        }
        if let Some(found) = self.nettypes.get(target.name.as_str()) {
            self.check_order(target)?;
            return self.definition(found, types, depth);
        }
        if self.declared.contains_key(target.name.as_str()) {
            return Err(nettype_error(
                format!(
                    "`{}` is declared in module `{}` and is not a nettype, so it cannot type a net (IEEE 1800-2017 section 6.6.7)",
                    target.written(),
                    self.module.name
                ),
                target.span,
            ));
        }
        match self.bound.get(target.name.as_str()) {
            Some(&(scope, Declared::Nettype(found))) => self.unit.nettype_data(scope, found, 0),
            Some(&(_, other)) => Err(not_a_nettype(target, other)),
            None => Err(unknown_nettype(target, Some(&self.module.name))),
        }
    }
}
