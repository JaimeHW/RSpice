//! IEEE 1800-2017 6.19.5. Only next and prev depend on the current value.
//! Share their lookup table across call sites of the same specialization.
use super::*;
use crate::canonical_ir::{FourStateValue, digital_value::EnumTable};

#[derive(Default)]
pub(super) struct Methods {
    pub sites: BTreeMap<SmolStr, Method>,
    pub aliases: BTreeMap<SmolStr, SvPackedType>,
}

pub(super) struct Method {
    pub(super) object: SmolStr,
    value: Value,
}

enum Value {
    Static(Expression),
    Step {
        target: IntegralCastTarget,
        step: Box<EnumStepExpr>,
    },
}

impl Method {
    pub(super) fn receiver_mut(&mut self) -> Option<&mut Expression> {
        match &mut self.value {
            Value::Step { step, .. } => Some(&mut step.current),
            Value::Static(_) => None,
        }
    }

    pub(super) fn read(
        &self,
        scope: &HashMap<SmolStr, SmolStr>,
        args: &[Expression],
        span: Span,
    ) -> Result<Expression, SemanticError> {
        if scope.contains_key(&self.object) {
            return Err(error(
                format!("local declaration hides enum object `{}`", self.object),
                span,
            ));
        }
        match &self.value {
            Value::Static(value) => {
                if !args.is_empty() {
                    return Err(error(
                        "enum first, last and num methods take no arguments".into(),
                        span,
                    ));
                }
                Ok(value.clone())
            }
            Value::Step { target, step } => {
                let mut step = step.clone();
                match args {
                    [] => (),
                    [count] => {
                        // The formal is int unsigned. Only the resulting 32
                        // bits are consumed, including for negative counts.
                        step.count =
                            IntegralCastTarget::Integral(SvIntegralType::Int).apply(count.clone());
                    }
                    _ => {
                        return Err(error(
                            "enum next and prev take at most one argument".into(),
                            span,
                        ));
                    }
                }
                Ok(target
                    .clone()
                    .apply(Expression::Digital(DigitalExpr::EnumStep(step))))
            }
        }
    }
}

// Resolve a single receiver in its generated scope before considering the
// module declaration. A closer non-enum hides the outer enum too.
fn receiver<'a>(
    module: &'a Module,
    path: &'a ScopedHierarchicalReference,
) -> Option<(&'a SmolStr, &'a str)> {
    let [object, .., method] = path.source.segments.as_slice() else {
        return None;
    };
    if path.source.absolute
        || path.source.branch.is_some()
        || !matches!(
            method.name.as_str(),
            "first" | "last" | "num" | "next" | "prev"
        )
        || path.source.segments[1..].iter().any(|s| s.index.is_some())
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
    let mut tables = HashMap::new();
    'sites: for (symbol, path) in &module.pending_hierarchical_references {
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
        let Some(mut ty) = types.aliases.get(key) else {
            continue;
        };
        let segments = &path.source.segments;
        let indexed = segments[0].index.is_some();
        let root_dimensions = ty.unpacked.len();
        for segment in &segments[1..segments.len() - 1] {
            let Some(field) = ty
                .aggregate
                .as_ref()
                .and_then(|a| a.fields.iter().find(|f| f.name == segment.name))
            else {
                continue 'sites;
            };
            let SvTypeSpec::Integral(inner) = &field.ty else {
                continue 'sites;
            };
            if !field.packed.is_empty() || !ty.inner.is_empty() {
                continue 'sites;
            }
            ty = inner;
        }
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
                .map(|item| (&item.name, item.dimensions.len()))
                .collect::<HashMap<_, _>>()
        });
        let span = path.source.span;
        let dimensions = unpacked.get(object).copied().unwrap_or(root_dimensions);
        if dimensions != usize::from(indexed) || !ty.inner.is_empty() {
            return Err(error(
                format!("enum method `{method}` requires an individual enum value"),
                span,
            ));
        }
        let value = if method == "num" {
            Value::Static(number(data.members.len() as i64, span))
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
            // Distinct enum fields on the same object must keep their own
            // nominal identity even if both types have the same width.
            let name: SmolStr = format!(
                "$rspice enum method {} {} {}",
                data.span.source.raw(),
                data.span.start,
                data.span.end
            )
            .into();
            methods.aliases.entry(name.clone()).or_insert_with(|| {
                let mut element = ty.clone();
                element.unpacked.clear();
                element
            });
            let target = IntegralCastTarget::Width(Box::new(Expression::Identifier(Identifier {
                name,
                span,
            })));
            let decode = |bits: &str| {
                crate::four_state::decode(&format!("{}'b{bits}", bits.len()))
                    .map_err(|message| error(message, span))
            };
            if matches!(method, "first" | "last") {
                let label = if method == "first" {
                    labels.first()
                } else {
                    labels.last()
                }
                .ok_or_else(|| error("an enumeration must contain a member".into(), span))?;
                let lit = FourStateLit {
                    value: decode(&label.bits)?,
                    span,
                };
                Value::Static(target.apply(Expression::Digital(DigitalExpr::FourState(lit))))
            } else {
                let table = match tables.entry(data.span) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        let values = labels
                            .iter()
                            .map(|v| decode(&v.bits).map(|lit| FourStateValue::from_literal(&lit)))
                            .collect::<Result<Box<[_]>, _>>()?;
                        let table = EnumTable::new(values, ty.integral.is_two_state())
                            .ok_or_else(|| error("invalid enum table size".into(), span))?;
                        entry.insert(Arc::new(table))
                    }
                };
                // Hierarchy binding has already substituted generate indices.
                // An indexed struct field is sliced separately after layout.
                let current = if indexed && segments.len() == 2 {
                    let [index] = path.index_dependencies.as_slice() else {
                        return Err(error("missing enum array index".into(), span));
                    };
                    Expression::ArrayAccess(ArrayAccessExpr {
                        normalized: false,
                        packed: None,
                        discrete_validity: None,
                        array: object.clone(),
                        index: Box::new(index.clone()),
                        span,
                    })
                } else {
                    Expression::Identifier(Identifier {
                        name: object.clone(),
                        span,
                    })
                };
                let step = EnumStepExpr {
                    current,
                    count: number(1, span),
                    previous: method == "prev",
                    table: table.clone(),
                    span,
                };
                Value::Step {
                    target,
                    step: Box::new(step),
                }
            }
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
