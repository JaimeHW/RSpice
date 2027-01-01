//! Close each imported function over its own declarations. Only functions
//! reached by this module become executable routines. They then go through
//! the ordinary constant evaluator, effect analysis and compiled call path.
use super::*;

impl<'u> Parameters<'u> {
    pub(super) fn import(
        &mut self,
        name: SmolStr,
        scope: Scope<'u>,
        declaration: Declared<'u>,
    ) -> Result<(), SemanticError> {
        let span = match declaration {
            Declared::Parameter(p) if !self.added.contains_key(&name) => p.span,
            Declared::Variable(_, item) if !self.bound_variables.contains(&name) => item.span,
            // A resolver receives the driver's open array through its
            // dedicated ABI. It cannot be called as a scalar function.
            Declared::Routine(f)
                if !self.functions.contains_key(&name)
                    && !f.arguments.iter().any(|a| a.dynamic_array) =>
            {
                f.span
            }
            _ => return Ok(()),
        };
        if self.binding_depth >= 128 {
            return Err(error(
                format!("package dependency chain exceeds 128 at `{name}`"),
                span,
            ));
        }
        self.binding_depth += 1;
        let result = match declaration {
            Declared::Parameter(p) => self.add(name, scope, p),
            Declared::Variable(decl, item) => self.import_variable(name, scope, decl, item),
            Declared::Routine(f) => self.import_function(name, scope, f),
            _ => unreachable!(),
        };
        self.binding_depth -= 1;
        result
    }

    fn import_variable(
        &mut self,
        name: SmolStr,
        scope: Scope<'u>,
        decl: &DigitalVariableDecl,
        item: &DigitalDeclItem,
    ) -> Result<(), SemanticError> {
        let mutable = decl.const_lifetime.is_none();
        if mutable {
            std::sync::Arc::make_mut(self.package_variables.get_or_insert_with(Default::default))
                .insert(name.clone(), scope.qualify(&item.name));
        }
        if !self.pending_variables.insert(name.clone()) {
            // A function called from a static initializer may read or
            // assign the variable's already allocated default storage.
            if mutable {
                return Ok(());
            }
            return Err(error(
                format!("cyclic const initializer for `{name}`"),
                item.span,
            ));
        }
        let mut range = decl.range.clone();
        if let Some(bounds) = &mut range {
            self.bind_constant(scope, &mut bounds.msb)?;
            self.bind_constant(scope, &mut bounds.lsb)?;
        }
        let mut item = item.clone();
        item.name = name.clone();
        for dim in &mut item.dimensions {
            self.bind_constant(scope, &mut dim.start)?;
            self.bind_constant(scope, &mut dim.end)?;
        }
        if let Some(init) = &mut item.init {
            self.bind_constant(scope, init)?;
        }
        // The initializer dependencies now precede the object in storage order.
        self.pending_variables.remove(&name);
        self.bound_variables.insert(name);
        self.variables.push(DigitalVariableDecl {
            range,
            local_packed: decl.local_packed.clone(),
            items: vec![item],
            ..*decl
        });
        Ok(())
    }

    fn import_function(
        &mut self,
        name: SmolStr,
        scope: Scope<'u>,
        original: &DigitalRoutine,
    ) -> Result<(), SemanticError> {
        let mut function = original.clone();
        function.name = name.clone();
        function.package_origin = Some(scope.qualify(&original.name));
        // Reserve the name before visiting mutual dependencies.
        self.functions.insert(name.clone(), function.clone());
        if let Some(targets) = &mut function.pattern_targets
            && !targets.locals.is_empty()
        {
            for target in std::sync::Arc::make_mut(targets).locals.values_mut() {
                self.bind_parameter_type(scope, target)?;
            }
        }
        let mut result = Ok(());
        crate::parser::bind_package_routine(&mut function, |symbol, cast| {
            if *symbol == original.name {
                // Both a recursive call and a write to the function result
                // must use the same name by which this copy was imported.
                *symbol = name.clone();
            } else if result.is_ok() {
                result = self.bind_name(scope, symbol, original.span, cast);
            }
        });
        result?;
        self.functions.insert(name, function);
        Ok(())
    }

    fn bind_name(
        &mut self,
        scope: Scope<'u>,
        name: &mut SmolStr,
        span: Span,
        cast: bool,
    ) -> Result<(), SemanticError> {
        // Field casts and dimension queries use the synthetic alias
        // "<record> <field>" introduced by the aggregate pass.
        if let Some((prefix, field)) = name.split_once(' ') {
            let mut base = SmolStr::from(prefix);
            self.bind_name(scope, &mut base, span, true)?;
            *name = format!("{base} {field}").into();
            return Ok(());
        }
        let resolved = match name.split_once("::") {
            Some((package, member)) => Some(self.unit.scoped(package, member, span)?),
            None => match self.unit.lookup(scope, name, span)? {
                None if scope != Scope::Unit => self.unit.lookup(Scope::Unit, name, span)?,
                found => found,
            },
        };
        let Some((owner, declaration)) = resolved else {
            return Err(error(
                format!("no declaration of `{name}` visible in {}", scope.describe()),
                span,
            ));
        };
        let base = match declaration {
            Declared::Typedef(ty) if cast => {
                *name = self.register_type(owner, ty)?;
                return Ok(());
            }
            Declared::Routine(f) => &f.name,
            Declared::Parameter(p) => &p.name,
            Declared::Variable(_, item) => {
                if owner == Scope::Unit && scope != Scope::Unit {
                    return Err(error(
                        format!(
                            "{} cannot reference compilation-unit variable `{name}`",
                            scope.describe()
                        ),
                        span,
                    ));
                }
                &item.name
            }
            _ => {
                return Err(error(
                    format!("`{name}` is {} rather than a value", declaration.describe()),
                    span,
                ));
            }
        };
        *name = owner.qualify(base);
        self.import(name.clone(), owner, declaration)
    }

    pub(super) fn bind_constant(
        &mut self,
        scope: Scope<'u>,
        expression: &mut Expression,
    ) -> Result<(), SemanticError> {
        let mut pending = vec![expression];
        while let Some(expr) = pending.pop() {
            let span = expr.span();
            if let Expression::Digital(DigitalExpr::IntegralCast(cast)) = expr {
                if let IntegralCastTarget::Width(size) = &mut cast.target {
                    match size.as_mut() {
                        Expression::Identifier(id) => {
                            self.bind_name(scope, &mut id.name, id.span, true)?
                        }
                        other => pending.push(other),
                    }
                }
                pending.push(cast.operand.as_mut());
                continue;
            }
            let name = match expr {
                Expression::Identifier(id) => Some(&mut id.name),
                Expression::Call(call) if !call.resolved_builtin => Some(&mut call.name),
                Expression::ArrayAccess(access) => Some(&mut access.array),
                Expression::Digital(DigitalExpr::PartSelect(sel)) => Some(&mut sel.name),
                Expression::Digital(DigitalExpr::IndexedPartSelect(sel)) => Some(&mut sel.name),
                Expression::Digital(DigitalExpr::ArraySelect(sel)) => Some(&mut sel.name),
                _ => None,
            };
            if let Some(name) = name {
                self.bind_name(scope, name, span, false)?;
            }
            crate::semantic::flow_probes::for_child_mut(expr, &mut |child| pending.push(child));
        }
        Ok(())
    }
}
