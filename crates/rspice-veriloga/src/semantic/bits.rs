//! Static object declarations visible to `$bits` during specialization.
//! This scope has no initial values, drivers or runtime storage.
use crate::ast::*;
use smol_str::SmolStr;
use std::{collections::HashMap, sync::Arc};

#[derive(Debug, Clone, Default)]
pub(crate) struct ObjectTypes(Option<Arc<HashMap<SmolStr, Object>>>);

#[derive(Debug)]
pub(crate) struct Object {
    pub width: u32,
    pub signed: bool,
    pub real: bool,
    pub packed: Vec<VectorRange>,
    pub unpacked: Vec<ArrayDimension>,
    pub span: crate::source::Span,
}

impl ObjectTypes {
    pub fn get(&self, name: &str) -> Option<&Object> {
        self.0.as_ref()?.get(name)
    }

    pub fn of(module: &Module) -> Self {
        if !module.queries_bits {
            return Self::default();
        }
        let mut types = HashMap::new();
        let mut add = |name: &SmolStr,
                       range: Option<&VectorRange>,
                       dims: &[ArrayDimension],
                       width,
                       signed,
                       real,
                       span| {
            let packed = range
                .into_iter()
                .chain(module.packed_rows.get(name))
                .cloned()
                .collect();
            types.insert(
                name.clone(),
                Object {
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
                    port.span,
                );
            }
        }
        for net in &module.digital_nets {
            for item in &net.items {
                add(
                    &item.name,
                    net.range.as_ref(),
                    &item.dimensions,
                    1,
                    net.signedness.is_signed(),
                    net.kind.is_real(),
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
                        item.span,
                    );
                }
            }
        }
        Self(Some(Arc::new(types)))
    }
}
