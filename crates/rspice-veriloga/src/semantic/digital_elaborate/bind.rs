//! Insert passive module checkers at concrete occurrences (IEEE 1800-2017
//! 23.11). Reuse ordinary port binding and specialization in the target scope.
use super::*;
use crate::ast::BindDirective;
use std::collections::BTreeMap;

fn error(span: Span, message: impl AsRef<str>) -> CompileError {
    semantic_error(
        SemanticErrorKind::UnsupportedFeature(format!("bind: {}", message.as_ref())),
        span,
    )
}

#[derive(Default)]
pub(super) struct Bindings<'a> {
    all: HashMap<&'a str, Vec<&'a BindDirective>>,
    selected: BTreeMap<&'a str, Vec<&'a BindDirective>>,
    sites: HashSet<Span>,
}

impl<'a> Bindings<'a> {
    pub(super) fn new(
        analyzed: &'a AnalyzedFile,
        sources: &HashMap<SmolStr, &Module>,
        root: &Module,
    ) -> CompileResult<Option<Box<Self>>> {
        if analyzed.source.binds.is_empty() {
            return Ok(None);
        }
        let mut binds = Box::<Self>::default();
        for bind in &analyzed.source.binds {
            if bind.owner.as_ref().is_some_and(|name| name != &root.name) {
                return Err(error(
                    bind.span,
                    "place the directive in the compilation unit or selected top module",
                ));
            }
            let checker = &bind.checker.module;
            if !sources
                .get(checker)
                .is_some_and(|m| !m.properties.is_empty() && !m.is_interface)
            {
                return Err(error(
                    bind.span,
                    format!("expected an assertion module, found `{checker}`"),
                ));
            }
            binds.sites.insert(bind.checker.span);

            let target = bind.target.as_str();
            let scope = sources.get(target);
            if scope.is_some_and(|m| m.is_interface) {
                return Err(error(bind.span, "interface targets are unsupported"));
            }
            if bind.instances.is_empty() {
                if scope.is_some() {
                    binds.all.entry(target).or_default().push(bind);
                } else {
                    binds.select(root, target, bind, bind.span)?;
                }
            } else {
                if scope.is_none() {
                    return Err(error(
                        bind.span,
                        format!("unknown target module `{target}`"),
                    ));
                }
                for (instance, span) in &bind.instances {
                    binds.select(root, instance, bind, *span)?;
                }
            }
        }
        Ok(Some(binds))
    }

    fn select(
        &mut self,
        root: &Module,
        path: &'a str,
        bind: &'a BindDirective,
        span: Span,
    ) -> CompileResult<()> {
        let relative = if path == root.name.as_str() {
            ""
        } else if let Some(rest) = path
            .strip_prefix(root.name.as_str())
            .and_then(|s| s.strip_prefix('.'))
        {
            rest
        } else if bind.owner.is_some() {
            path
        } else {
            return Err(error(
                span,
                format!(
                    "target `{path}` must start with the selected top `{}`",
                    root.name
                ),
            ));
        };
        self.selected.entry(relative).or_default().push(bind);
        Ok(())
    }

    pub(super) fn is_checker(&self, instance: &ModuleInstance, path: &str) -> CompileResult<bool> {
        if !self.sites.contains(&instance.span) {
            return Ok(false);
        }
        if let Some(checks) = self
            .all
            .get(instance.module.as_str())
            .or_else(|| self.selected.get(path))
        {
            return Err(error(
                checks[0].span,
                format!("cannot attach another checker below bound instance `{path}`"),
            ));
        }
        Ok(true)
    }

    pub(super) fn check_targets(&self) -> CompileResult<()> {
        if let Some((path, checks)) = self.selected.first_key_value() {
            return Err(error(
                checks[0].span,
                format!("target instance `{path}` not found in the digital hierarchy"),
            ));
        }
        Ok(())
    }
}

pub(super) fn pending(
    binds: Option<&mut Bindings<'_>>,
    source: &Module,
    path: &str,
) -> CompileResult<std::vec::IntoIter<ModuleInstance>> {
    let mut instances = source.instances.clone();
    if let Some(binds) = binds {
        let mut checks = binds.selected.remove(path).unwrap_or_default();
        if let Some(all) = binds.all.get(source.name.as_str()) {
            checks.extend_from_slice(all);
            checks.sort_by_key(|b| b.span.start);
        }
        if !checks.is_empty() {
            let mut occupied = source.declared_names();
            occupied.extend(
                source
                    .properties
                    .iter()
                    .filter(|p| p.generate_scope.is_none())
                    .filter_map(|p| p.label.clone()),
            );
            for bind in checks {
                if !bind.instances.is_empty() && bind.target != source.name {
                    return Err(error(
                        bind.span,
                        format!(
                            "target `{path}` has module `{}`, expected `{}`",
                            source.name, bind.target
                        ),
                    ));
                }
                if !occupied.insert(bind.checker.name.clone()) {
                    return Err(error(
                        bind.span,
                        format!(
                            "duplicate name `{}` in target `{}`",
                            bind.checker.name, source.name
                        ),
                    ));
                }
                instances.push(bind.checker.clone());
            }
        }
    }
    Ok(instances.into_iter())
}

pub(super) fn check_inputs(
    source: &Module,
    checker: &AnalyzedModule,
    connections: &[Option<Expression>],
    path: &str,
    span: Span,
) -> CompileResult<()> {
    if source.is_interface
        || !source.interface_ports.is_empty()
        || !source.instances.is_empty()
        || !source.external_leaves.is_empty()
        || source.analog_block.is_some()
        || source.analog_initial.is_some()
        || source.analog_final.is_some()
        || !source.digital_processes.is_empty()
        || !source.clocking.is_empty()
        || !source.digital_routines.is_empty()
        || !source.pending_hierarchical_references.is_empty()
        || source.properties.is_empty()
        || checker.ports.iter().any(|p| {
            p.direction != PortDirection::Input
                || !checker.digital.signals.iter().any(|s| s.name == p.name)
        })
    {
        return Err(error(
            span,
            format!("`{path}` must be a leaf assertion module with digital inputs only"),
        ));
    }
    if connections.iter().any(Option::is_none) {
        return Err(error(
            span,
            format!("`{path}` requires every checker input to be connected"),
        ));
    }
    Ok(())
}
