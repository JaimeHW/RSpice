//! Static object declarations visible to type queries during specialization.
//! This scope has no initial values, drivers or runtime storage.
use crate::ast::*;
use smol_str::SmolStr;
use std::{collections::HashMap, sync::Arc};

#[derive(Debug, Clone, Default)]
pub(crate) struct ObjectTypes {
    values: Option<Arc<HashMap<SmolStr, Object>>>,
    pub enums: EnumOrigins,
}

// Enum aliases and their members share the declaration span used by
// assignment checks. Keep nominal identity out of ordinary layouts.
pub(crate) type EnumOrigins = Option<Arc<HashMap<SmolStr, crate::source::Span>>>;

fn inherit_enum(enums: &mut EnumOrigins, name: &SmolStr, source: &str) {
    if let Some(map) = enums
        && let Some(&identity) = map.get(source)
    {
        Arc::make_mut(map).insert(name.clone(), identity);
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Object {
    pub named: Option<SvIntegralType>,
    pub writable: bool,
    pub two_state: bool,
    pub width: u32,
    pub signed: bool,
    pub real: bool,
    pub packed: PackedRanges,
    pub unpacked: Vec<ArrayDimension>,
    pub span: crate::source::Span,
}

#[derive(Debug, Clone)]
pub(crate) enum PackedRanges {
    Declared(Vec<VectorRange>),
    Resolved(Arc<[(i64, i64)]>),
    Aggregate(Arc<SvPackedType>),
}

impl ObjectTypes {
    pub fn get(&self, name: &str) -> Option<&Object> {
        self.values.as_ref()?.get(name)
    }

    pub fn of(module: &Module) -> Self {
        let mut types = HashMap::new();
        let mut enums = HashMap::new();
        // A cast of the form T'(expr) can name a typedef even in a module
        // with no explicit type queries. Its width is resolved in exactly
        // the same dependency graph as any other constant dimension.
        if let Some(table) = &module.sv_types {
            if module.queries_bits {
                enums.extend(
                    table
                        .enumerators
                        .iter()
                        .map(|(name, &span)| (name.clone(), span)),
                );
            }
            for (name, data) in &table.aliases {
                if module.queries_bits
                    && let Some(identity) = &data.enumeration
                {
                    enums.insert(name.clone(), identity.span);
                }
                types.insert(
                    name.clone(),
                    Object {
                        named: Some(data.integral),
                        two_state: data.integral.is_two_state(),
                        writable: false,
                        width: 1,
                        signed: data.signedness.is_signed(),
                        real: false,
                        packed: if data.aggregate.is_some() && data.range.is_none() {
                            PackedRanges::Aggregate(Arc::new(data.clone()))
                        } else {
                            PackedRanges::Declared(
                                data.range.iter().chain(&data.inner).cloned().collect(),
                            )
                        },
                        unpacked: data.unpacked.clone(),
                        span: module.span,
                    },
                );
            }
        }
        if !module.queries_bits && types.is_empty() {
            return Self::default();
        }
        let mut scope = Self {
            values: Some(Arc::new(types)),
            enums: (!enums.is_empty()).then(|| Arc::new(enums)),
        };
        if module.queries_bits {
            scope.add_objects(module, false);
        }
        scope
    }

    pub(crate) fn add_objects(&mut self, module: &Module, generated: bool) {
        let Some(types) = &mut self.values else {
            return;
        };
        let types = Arc::make_mut(types);
        // Packed rows are a single vector in signal storage. Preserve each
        // declared range for dimension queries, including after specialization.
        let mut rows = HashMap::new();
        let original = module
            .generate_template
            .as_ref()
            .map_or(module, |t| &t.module);
        if module.packed_query_axes.is_none() && !original.packed_rows.is_empty() {
            let nets = original.digital_nets.iter().map(|d| (&d.items, &d.range));
            let vars = original
                .digital_variables
                .iter()
                .map(|d| (&d.items, &d.range));
            for (items, outer) in nets.chain(vars) {
                for item in items {
                    if let (Some(outer), Some(inner)) =
                        (outer, original.packed_rows.get(&item.name))
                    {
                        rows.insert(&item.name, (outer, inner));
                    }
                }
            }
        }
        let mut aggregates = HashMap::new();
        // Generated variables have no entry in the unexpanded template.
        if let Some(table) = &module.sv_types {
            for (name, key) in &table.objects {
                inherit_enum(&mut self.enums, name, key);
                if let Some(Object {
                    packed: PackedRanges::Aggregate(data),
                    ..
                }) = types.get(key)
                {
                    aggregates.insert(name, Arc::clone(data));
                } else if let Some(data) = table.aliases.get(key)
                    && !data.inner.is_empty()
                    && let Some(outer) = &data.range
                {
                    rows.insert(name, (outer, &data.inner));
                }
            }
        }
        let mut add = |name: &SmolStr,
                       range: Option<&VectorRange>,
                       dims: &[ArrayDimension],
                       width,
                       signed,
                       real,
                       two_state,
                       writable,
                       span| {
            let packed = if let Some(data) = aggregates.get(name) {
                PackedRanges::Aggregate(Arc::clone(data))
            } else if let Some(axes) = module
                .packed_query_axes
                .as_ref()
                .and_then(|rows| rows.get(name))
            {
                PackedRanges::Resolved(Arc::clone(axes))
            } else {
                PackedRanges::Declared(match rows.get(name) {
                    Some((outer, inner)) => std::iter::once(*outer)
                        .chain(inner.iter())
                        .cloned()
                        .collect(),
                    None => range.into_iter().cloned().collect(),
                })
            };
            types.insert(
                name.clone(),
                Object {
                    named: None,
                    two_state,
                    writable,
                    width,
                    signed,
                    real,
                    packed,
                    unpacked: dims.to_vec(),
                    span,
                },
            );
        };
        for port in &module.port_declarations {
            let real = matches!(
                port.net_type,
                Some(PortNetType::Real | PortNetType::Wreal(_))
            );
            let width = match port.net_type {
                Some(PortNetType::Integer) => 32,
                Some(PortNetType::Time) => 64,
                _ => 1,
            };
            for name in &port.names {
                add(
                    name,
                    port.range.as_ref(),
                    &[],
                    width,
                    port.signedness.is_signed(),
                    real,
                    matches!(port.net_type, Some(PortNetType::Variable(ty)) if ty.is_two_state()),
                    false,
                    port.span,
                );
            }
        }
        for net in &module.digital_nets {
            // Named objects take their full shape from the alias below.
            if generated && net.nettype.is_some() && !net.kind.bound_nettype() {
                continue;
            }
            for item in &net.items {
                add(
                    &item.name,
                    net.range.as_ref(),
                    &item.dimensions,
                    1,
                    net.signedness.is_signed(),
                    net.kind.is_real(),
                    matches!(net.kind,
                        DigitalNetKind::Nettype { integral: Some(ty), .. } if ty.is_two_state()),
                    false,
                    item.span,
                );
            }
        }
        for var in &module.digital_variables {
            if var.kind == DigitalVariableKind::Event {
                continue;
            }
            let width = if var.kind == DigitalVariableKind::Integer {
                32
            } else {
                1
            };
            for item in &var.items {
                add(
                    &item.name,
                    var.range.as_ref(),
                    &item.dimensions,
                    width,
                    var.signedness.is_signed(),
                    var.kind.is_real(),
                    var.kind.is_two_state(),
                    var.const_lifetime.is_none(),
                    item.span,
                );
            }
        }
        for var in &module.variables {
            if var.var_type != VarType::String {
                for item in &var.items {
                    add(
                        &item.name,
                        None,
                        &item.dimensions,
                        32,
                        true,
                        var.var_type == VarType::Real,
                        false,
                        true,
                        item.span,
                    );
                }
            }
        }
        if generated {
            for net in &module.digital_nets {
                let Some(target) = &net.nettype else { continue };
                let key = target.written();
                for item in &net.items {
                    let Some(mut object) = types
                        .get(key.as_str())
                        .filter(|t| t.named.is_some())
                        .cloned()
                    else {
                        continue;
                    };
                    inherit_enum(&mut self.enums, &item.name, &key);
                    object.named = None;
                    object.span = item.span;
                    object.writable = net.kind == DigitalNetKind::UNBOUND_NETTYPE;
                    object.unpacked.splice(..0, item.dimensions.iter().cloned());
                    types.insert(item.name.clone(), object);
                }
            }
        }
        for name in module.signed_implicit_ports() {
            if let Some(object) = types.get_mut(name) {
                object.signed = true;
            }
        }
        // An input variable has an implicit driver, including when its
        // variable declaration was supplied separately from the port.
        for port in &module.port_declarations {
            if port.direction == PortDirection::Input {
                for name in &port.names {
                    if let Some(object) = types.get_mut(name) {
                        object.writable = false;
                    }
                }
            }
        }
        // Type queries are folded before storage is sized. Use the
        // declaration so parameterized dimensions survive specialization.
        for input in module.clocking.iter().flat_map(|block| &block.signals) {
            if let Some(object) = types.get(&input.source.name).cloned() {
                inherit_enum(&mut self.enums, &input.storage, &input.source.name);
                types.insert(input.storage.clone(), object);
            }
        }
    }

    // register_scope allocates unique concrete names, even in the presence
    // of escaped identifiers. Removing them restores the outer object table.
    pub(crate) fn remove_generated<'a>(&mut self, names: impl Iterator<Item = &'a SmolStr>) {
        if let Some(types) = &mut self.values {
            let types = Arc::make_mut(types);
            for name in names {
                types.remove(name);
                if let Some(enums) = &mut self.enums
                    && enums.contains_key(name)
                {
                    Arc::make_mut(enums).remove(name);
                }
            }
        }
    }
}
