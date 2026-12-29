//! Resolve section 12.2.1 targets containing generated scopes. Each path
//! is reduced to the concrete instance names the usual defparam pass reads.

use super::*;
use crate::ast::{HierarchicalScopeKey as Key, ModuleInstance};
use crate::semantic::{DigitalConstants, instance_parameters};

#[derive(Clone, Debug)]
pub(crate) struct GeneratedOverride {
    pub(super) instance: SmolStr,
    pub(super) module: SmolStr,
    pub(super) parameter: SmolStr,
    pub(super) declared: Vec<SmolStr>,
    pub(super) aliases: Vec<(SmolStr, SmolStr)>,
    pub(super) value: Expression,
    pub(super) span: Span,
}

impl GeneratedOverride {
    pub(super) fn install(&self, body: &mut Module) -> CompileResult<bool> {
        let Some(instance) = body
            .instances
            .iter_mut()
            .find(|instance| instance.name == self.instance)
        else {
            return Ok(false);
        };
        if instance.module != self.module {
            return Err(invalid(
                format!(
                    "defparam target '{}' changed module type during specialization",
                    self.instance
                ),
                self.span,
            ));
        }
        name_ordered_overrides(&mut instance.parameters, &self.declared, instance.span)?;
        instance.parameters.retain(|existing| {
            existing
                .name
                .as_ref()
                .is_none_or(|name| canonical(name, &self.aliases) != self.parameter.as_str())
        });
        instance.parameters.push(ParameterOverride {
            data_type: None,
            name: Some(self.parameter.clone()),
            value: self.value.clone(),
            span: self.span,
        });
        Ok(true)
    }
}

pub(crate) fn apply_generated(
    body: &mut Module,
    overrides: &[GeneratedOverride],
) -> CompileResult<()> {
    for entry in overrides {
        // The default shape is analyzed too and may be smaller than
        // the concrete occurrence that owns this assignment.
        if !entry.install(body)? && body.parameters.iter().any(|p| p.is_given) {
            return Err(invalid(
                format!(
                    "defparam target '{}' is absent after specialization",
                    entry.instance
                ),
                entry.span,
            ));
        }
    }
    Ok(())
}

fn specialize(parent: &Module, instance: &ModuleInstance, child: &Module) -> CompileResult<Module> {
    let names: Vec<_> = child
        .parameters
        .iter()
        .map(|param| param.name.clone())
        .collect();
    let aliases = child
        .aliasparams
        .iter()
        .filter_map(|alias| {
            names
                .iter()
                .position(|name| *name == alias.target)
                .map(|index| (alias.alias.clone(), index))
        })
        .collect();
    let values = instance_parameters::bind_overrides(instance, &names, &aliases, &instance.name)?;
    let constants = DigitalConstants::from_module(parent);
    let types = crate::semantic::packages::type_parameters::close(
        instance,
        Some(parent),
        &constants,
        child,
        &mut Vec::new(),
    )?;
    let mut result = crate::semantic::packages::type_parameters::instantiate(child, types)?;
    let mut values: Vec<_> = values.into_iter().collect();
    values.sort_by_key(|(index, _)| *index);
    for (index, value) in values {
        let value = instance_parameters::close_instance_override(
            &result,
            index,
            &[],
            value,
            &constants,
            parent.time_scale,
        )
        .map_err(|detail| invalid(detail, instance.span))?;
        let parameter = &mut result.parameters[index];
        parameter.default = Some(value);
        parameter.is_given = true;
    }
    crate::semantic::packages::type_parameters::expand(&mut result)?;
    Ok(result)
}

fn label(key: &Key) -> SmolStr {
    key.index.map_or_else(
        || key.name.clone(),
        |index| format!("{}[{index}]", key.name).into(),
    )
}

pub(super) fn normalize(
    writer: &Module,
    assignment: &DefparamAssignment,
    modules: &HashMap<SmolStr, &Module>,
    count: &impl Fn(&str) -> usize,
    specialized: &mut HashMap<SmolStr, Module>,
) -> CompileResult<DefparamAssignment> {
    let last = assignment.path.len() - 1;
    let mut keys: Vec<_> = assignment.path[..last]
        .iter()
        .map(|(name, _)| Key {
            name: name.clone(),
            index: None,
        })
        .collect();
    if !assignment.indices.is_empty() {
        let constants = DigitalConstants::from_module(writer);
        for (offset, expression) in &assignment.indices {
            let Some(key) = keys.get_mut(*offset) else {
                return Err(invalid(
                    "defparam must name a whole parameter".into(),
                    expression.span(),
                ));
            };
            let Some(crate::numeric_literal::NumericLiteralValue::Integer(index)) =
                crate::canonical_ir::digital_lower::elaboration_constant(
                    expression,
                    &constants,
                    writer.time_scale,
                )
            else {
                return Err(invalid(
                    "defparam scope index must be an integer constant".into(),
                    expression.span(),
                ));
            };
            key.index = Some(index);
        }
    }

    let mut result = assignment.clone();
    result.path.clear();
    let mut position = 0;
    let mut current = writer.name.clone();
    if let Some(origin) = &assignment.origin {
        // IEEE 1364 restricts a defparam in a generate block to the
        // block's own descendants, even for a module-qualified name.
        if keys
            .first()
            .is_some_and(|first| first.name == writer.name && first.index.is_none())
        {
            keys.remove(0);
        }
        if !keys.starts_with(origin) {
            let local = keys
                .first()
                .zip(writer.hierarchical_scopes.get(origin))
                .is_some_and(|(key, scope)| {
                    scope.members.contains_key(&key.name) || scope.children.contains(&key.name)
                });
            if !local {
                return Err(invalid(
                    "a defparam written in a generate block must target its own hierarchy".into(),
                    assignment.span,
                ));
            }
            keys.splice(0..0, origin.iter().cloned());
        }
    } else if let Some(first) = keys.first()
        && first.index.is_none()
        && modules.contains_key(&first.name)
        && count(&first.name) == 0
        && !writer
            .instances
            .iter()
            .any(|instance| instance.name == first.name)
    {
        current = first.name.clone();
        result.path.push(assignment.path[0].clone());
        position = 1;
    }

    while position < keys.len() {
        let span = assignment
            .path
            .get(position)
            .map_or(assignment.span, |part| part.1);
        let Some(body) = specialized
            .get(&current)
            .or_else(|| modules.get(&current).copied())
        else {
            break;
        };
        // Named blocks and routines own parameters in this module, not
        // child instances. Require declaration provenance so an escaped
        // identifier containing periods cannot masquerade as a scope.
        if !body.scoped_parameters.is_empty()
            && keys[position..].iter().all(|key| key.index.is_none())
        {
            let mut qualified = keys[position..]
                .iter()
                .map(|key| key.name.as_str())
                .collect::<Vec<_>>()
                .join(".");
            qualified.push('.');
            qualified.push_str(&assignment.path[last].0);
            if crate::parser::scoped_parameter(body, &qualified) {
                result
                    .path
                    .push((qualified.into(), assignment.path[last].1));
                return Ok(result);
            }
        }
        let start = position;
        while position < keys.len()
            && body
                .hierarchical_scopes
                .contains_key(&keys[start..=position])
        {
            position += 1;
        }
        let Some(key) = keys.get(position) else {
            return Err(invalid("defparam scope must name an instance".into(), span));
        };
        let mut key = key.clone();
        if position > start {
            let scope = &body.hierarchical_scopes[&keys[start..position]];
            let Some(member) = scope.members.get(&key.name) else {
                return Err(invalid(
                    format!(
                        "defparam names no instance '{}' in generate block",
                        key.name
                    ),
                    span,
                ));
            };
            key.name = member.clone();
        }
        position += 1;
        let name = label(&key);
        result.path.push((name.clone(), span));
        let Some(instance) = body.instances.iter().find(|instance| instance.name == name) else {
            // Let the common resolver distinguish an undeclared name
            // from an upward name or unsupported hierarchy.
            break;
        };
        if key.index.is_some()
            && !matches!(
                instance.array,
                Some(crate::ast::InstanceArray::Element { .. })
            )
        {
            return Err(invalid(
                format!("defparam target '{name}' is not an instance array element"),
                span,
            ));
        }
        current = instance.module.clone();
        if position < keys.len()
            && count(&current) == 1
            && (!instance.parameters.is_empty() || !instance.type_arguments.is_empty())
            && !specialized.contains_key(&current)
            && let Some(child) = modules.get(&current)
            && child.generate_template.is_some()
        {
            let concrete = specialize(body, instance, child)?;
            specialized.insert(current.clone(), concrete);
        }
    }
    result.path.push(assignment.path[last].clone());
    Ok(result)
}
