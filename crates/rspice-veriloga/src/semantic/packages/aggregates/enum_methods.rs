//! IEEE 1800-2017 6.19.5. These queries depend on the enum declaration.
//! They read no signals and introduce no runtime subscriptions.
use super::*;

#[derive(Default)]
pub(super) struct Methods {
    pub sites: BTreeMap<SmolStr, Method>,
    pub aliases: BTreeMap<SmolStr, SvPackedType>,
}

pub(super) struct Method {
    object: SmolStr,
    value: Expression,
}

impl Method {
    pub(super) fn read(
        &self,
        scope: &HashMap<SmolStr, SmolStr>,
        no_args: bool,
        span: Span,
    ) -> Result<Expression, SemanticError> {
        if scope.contains_key(&self.object) {
            return Err(error(
                format!("local declaration hides enum object `{}`", self.object),
                span,
            ));
        }
        if !no_args {
            return Err(error(
                "enum first, last and num methods take no arguments".into(),
                span,
            ));
        }
        Ok(self.value.clone())
    }
}

// Resolve a single receiver in its generated scope before considering the
// module declaration. A closer non-enum hides the outer enum too.
fn receiver<'a>(
    module: &'a Module,
    path: &'a ScopedHierarchicalReference,
) -> Option<(&'a SmolStr, &'a str)> {
    let [object, method] = path.source.segments.as_slice() else {
        return None;
    };
    if path.source.absolute
        || path.source.branch.is_some()
        || object.index.is_some()
        || method.index.is_some()
        || !matches!(method.name.as_str(), "first" | "last" | "num")
    {
        return None;
    }
    for level in (1..=path.origin.len()).rev() {
        if let Some(scope) = module.hierarchical_scopes.get(&path.origin[..level]) {
            if let Some(name) = scope.members.get(&object.name) {
                return Some((name, &method.name));
            }
            if scope.children.contains(&object.name) {
                return None;
            }
        }
    }
    Some((&object.name, &method.name))
}

pub(super) fn bind(module: &Module) -> Result<Methods, SemanticError> {
    let mut methods = Methods::default();
    let Some(types) = &module.sv_types else {
        return Ok(methods);
    };
    let mut locals = None;
    let mut arrays = None;
    let mut params = None;
    let mut members = None;
    for (symbol, path) in &module.pending_hierarchical_references {
        let Some((object, method)) = receiver(module, path) else {
            continue;
        };
        let key = if let Some(key) = types.objects.get(object) {
            key
        } else if let Some(span) = types.enumerators.get(object) {
            let names = members.get_or_insert_with(|| {
                types
                    .aliases
                    .iter()
                    .filter_map(|(key, ty)| {
                        ty.unpacked
                            .is_empty()
                            .then_some((ty.enumeration.as_ref()?.span, key))
                    })
                    .collect::<HashMap<_, _>>()
            });
            let Some(&key) = names.get(span) else {
                continue;
            };
            key
        } else {
            // Value parameters are specialized just after this pass.
            let params = params.get_or_insert_with(|| {
                module
                    .parameters
                    .iter()
                    .chain(&module.localparams)
                    .filter_map(|p| Some((&p.name, SmolStr::from(p.sv_type.as_ref()?.written()))))
                    .collect::<HashMap<_, _>>()
            });
            let Some(key) = params.get(object) else {
                continue;
            };
            key
        };
        let Some(ty) = types.aliases.get(key) else {
            continue;
        };
        let Some(data) = &ty.enumeration else {
            continue;
        };
        let unpacked = arrays.get_or_insert_with(|| {
            module
                .digital_variables
                .iter()
                .flat_map(|d| &d.items)
                .chain(module.digital_nets.iter().flat_map(|d| &d.items))
                .filter(|item| !item.dimensions.is_empty())
                .map(|item| &item.name)
                .collect::<BTreeSet<_>>()
        });
        let span = path.source.span;
        if unpacked.contains(object) || !ty.unpacked.is_empty() {
            return Err(error(
                format!("enum method `{method}` requires an individual enum value"),
                span,
            ));
        }
        let value = if method == "num" {
            number(data.members.len() as i64, span)
        } else {
            // Use the actual encoding. A local can hide a member, and importing
            // an enum type does not bring the labels into scope.
            let labels = if let Some(labels) = types.imported_enums.get(&data.span) {
                labels
            } else {
                if locals.is_none() {
                    locals = Some(crate::canonical_ir::digital_lower::validate_enums(module)?);
                }
                locals
                    .as_ref()
                    .and_then(|map| map.get(&data.span))
                    .ok_or_else(|| error("unresolved enum encoding".into(), span))?
            };
            let member = if method == "first" {
                labels.first()
            } else {
                labels.last()
            }
            .ok_or_else(|| error("an enumeration must contain a member".into(), span))?;
            let bits = &member.bits;
            let value = crate::four_state::decode(&format!("{}'b{bits}", bits.len()))
                .map_err(|message| error(message, span))?;
            // Preserve nominal identity even when the type name is hidden.
            let name: SmolStr = format!("$rspice enum method {key}").into();
            methods
                .aliases
                .entry(name.clone())
                .or_insert_with(|| ty.clone());
            let target = Expression::Identifier(Identifier { name, span });
            Expression::Digital(DigitalExpr::IntegralCast(IntegralCastExpr {
                target: IntegralCastTarget::Width(Box::new(target)),
                signing: None,
                operand: Box::new(Expression::Digital(DigitalExpr::FourState(FourStateLit {
                    value,
                    span,
                }))),
                span,
            }))
        };
        methods.sites.insert(
            symbol.clone(),
            Method {
                object: object.clone(),
                value,
            },
        );
    }
    Ok(methods)
}
