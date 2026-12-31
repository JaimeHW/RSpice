//! IEEE 1800-2017 13.5.2–13.5.3. Resolve each actual to a formal once,
//! before constant folding, effect analysis and entry into the process IR.
use super::*;
use crate::error::{SemanticError, SemanticErrorKind};
use std::cell::{Cell, RefCell};

pub(in crate::parser) fn default_read(expr: &Expression) -> Option<&SmolStr> {
    match expr {
        Expression::Identifier(id) => Some(&id.name),
        Expression::ArrayAccess(a) => Some(&a.array),
        Expression::Digital(DigitalExpr::PartSelect(s)) => Some(&s.name),
        Expression::Digital(DigitalExpr::IndexedPartSelect(s)) => Some(&s.name),
        Expression::Digital(DigitalExpr::ArraySelect(s)) => Some(&s.name),
        _ => None,
    }
}

/// Generate controls and array sizes can call module functions before the
/// package pass. Consume only the labels that this local pass resolved.
/// The template and all copies then carry the same formal-order arguments.
pub(in crate::parser) fn bind_before_generate(
    module: &mut Module,
    names: &mut NamedArguments,
) -> Result<(), ParseError> {
    let consumed = RefCell::new(Vec::new());
    bind(module, names, Some(&consumed))
        .map_err(|e| ParseError::new(ParseErrorKind::SvRefused(e.to_string()), e.span))?;
    for site in consumed.into_inner() {
        names.remove(&site);
    }
    Ok(())
}

pub(crate) fn bind_routine_calls(
    module: &mut Module,
    names: &NamedArguments,
) -> Result<(), SemanticError> {
    bind(module, names, None)
}

fn bind(
    module: &mut Module,
    names: &NamedArguments,
    consumed: Option<&RefCell<Vec<u32>>>,
) -> Result<(), SemanticError> {
    if consumed.is_none()
        && !module
            .digital_routines
            .iter()
            .any(|f| f.arguments.iter().any(|a| a.default.is_some()))
        && (names.is_empty()
            || (names
                .range(module.span.start..module.span.end)
                .next()
                .is_none()
                && !module
                    .digital_routines
                    .iter()
                    .any(|f| f.package_origin.is_some())))
    {
        return Ok(());
    }
    let reserved = module.reserved_identifiers.clone();
    let calls = Bindings {
        names,
        consumed,
        reserved: &reserved,
        stack: Default::default(),
        expanded: Cell::new(0),
        scopes: Default::default(),
        error: Default::default(),
    };
    let mut id = 0;
    let mut visitor = Unroller::for_bindings(&mut id);
    visitor.calls = Some(&calls);
    calls.rewrite(&mut visitor, module, &mut [], None);
    if let Some(error) = calls.error.into_inner() {
        return Err(error);
    }
    Ok(())
}

#[derive(Default)]
struct Scope {
    names: std::collections::HashSet<SmolStr>,
    formals: HashMap<SmolStr, Vec<DigitalRoutineArgument>>,
    helpers: RefCell<Vec<(Span, DigitalRoutine)>>,
}

pub(super) struct Bindings<'a> {
    names: &'a NamedArguments,
    consumed: Option<&'a RefCell<Vec<u32>>>,
    reserved: &'a std::collections::HashSet<SmolStr>,
    stack: RefCell<Vec<(Span, usize)>>,
    expanded: Cell<usize>,
    scopes: RefCell<Vec<Scope>>,
    error: RefCell<Option<SemanticError>>,
}

fn invalid(span: Span, message: String) -> SemanticError {
    SemanticError::new(SemanticErrorKind::InvalidExpression(message), span)
}

impl Bindings<'_> {
    fn rewrite(
        &self,
        visitor: &mut Unroller<'_>,
        module: &mut Module,
        nested: &mut [GenerateConstruct],
        genvar: Option<&SmolStr>,
    ) {
        // Generate declarations are still unqualified on this pass.
        // Track intervening scopes so an omitted actual cannot acquire
        // the caller's localparam or implicit per-iteration constant.
        let mut scope = Scope::default();
        if !self.scopes.borrow().is_empty() {
            scope.names = module.declared_names();
            scope.names.extend(genvar.cloned());
        }
        for routine in &module.digital_routines {
            scope
                .formals
                .insert(routine.name.clone(), routine.arguments.clone());
        }
        self.scopes.borrow_mut().push(scope);
        visitor.rewrite_items(module);
        for construct in module.generates.iter_mut().chain(nested) {
            let block = |visitor: &mut Unroller<'_>, block: &mut GenerateBlock| {
                self.rewrite(visitor, &mut block.items, &mut block.nested, None);
            };
            match construct {
                GenerateConstruct::Block(b) => block(visitor, b),
                GenerateConstruct::Conditional(c) => {
                    visitor.substitute(&mut c.condition);
                    block(visitor, &mut c.then_block);
                    if let Some(b) = &mut c.else_block {
                        block(visitor, b);
                    }
                }
                GenerateConstruct::Loop(l) => {
                    visitor.substitute(&mut l.init);
                    let hidden = visitor.hide(vec![l.genvar.clone()]);
                    visitor.substitute(&mut l.condition);
                    visitor.substitute(&mut l.update);
                    visitor.restore(hidden);
                    self.rewrite(
                        visitor,
                        &mut l.body.items,
                        &mut l.body.nested,
                        Some(&l.genvar),
                    );
                }
                GenerateConstruct::Case(c) => {
                    visitor.substitute(&mut c.selector);
                    for item in &mut c.items {
                        for label in &mut item.labels {
                            visitor.substitute(label);
                        }
                        block(visitor, &mut item.block);
                    }
                    if let Some(b) = &mut c.default {
                        block(visitor, b);
                    }
                }
            }
        }
        let scope = self.scopes.borrow_mut().pop().unwrap();
        module
            .digital_routines
            .extend(scope.helpers.into_inner().into_iter().map(|(_, r)| r));
    }

    pub(super) fn bind(
        &self,
        visitor: &Unroller<'_>,
        name: &SmolStr,
        args: &mut Vec<Expression>,
        site: Span,
    ) {
        if self.error.borrow().is_none()
            && let Err(err) = self.bind_one(visitor, name, args, site)
        {
            self.error.replace(Some(err));
        }
    }

    fn bind_one(
        &self,
        visitor: &Unroller<'_>,
        name: &SmolStr,
        args: &mut Vec<Expression>,
        site: Span,
    ) -> Result<(), SemanticError> {
        let names = self
            .names
            .get(&site.start)
            .map(Box::as_ref)
            .unwrap_or_default();
        let scopes = self.scopes.borrow();
        // A call within a default also resolves its signature in the
        // declaring scope, even before we protect the expanded expression.
        let visible = self
            .stack
            .borrow()
            .last()
            .map_or(scopes.len(), |&(_, owner)| owner + 1);
        let Some((owner, formals)) = scopes[..visible]
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, scope)| scope.formals.get(name).map(|args| (i, args)))
        else {
            if !names.is_empty() && self.consumed.is_none() {
                return Err(invalid(
                    site,
                    format!(
                        "named arguments require a declared SystemVerilog task or function, found `{name}`"
                    ),
                ));
            }
            return Ok(());
        };
        if let Some(consumed) = self.consumed
            && self.names.contains_key(&site.start)
        {
            consumed.borrow_mut().push(site.start);
        }
        if names.is_empty()
            && args.len() == formals.len()
            && !args
                .iter()
                .any(|e| matches!(e, Expression::NullArgument(_)))
        {
            return Ok(());
        }
        let Some(positional) = args.len().checked_sub(names.len()) else {
            return Err(invalid(
                site,
                format!("argument list no longer matches `{name}`"),
            ));
        };
        if positional > formals.len() {
            return Err(invalid(
                site,
                format!(
                    "`{name}` takes {} arguments and is given {}",
                    formals.len(),
                    args.len()
                ),
            ));
        }
        let mut slots: Vec<_> = (0..formals.len()).map(|_| None).collect();
        for (i, arg) in args.drain(..).enumerate() {
            let (index, at) = if i < positional {
                (i, arg.span())
            } else {
                let (label, at) = &names[i - positional];
                let Some(index) = formals.iter().position(|f| f.name == *label) else {
                    return Err(invalid(
                        *at,
                        format!("`{name}` has no argument named `{label}`"),
                    ));
                };
                (index, *at)
            };
            if slots[index].replace(arg).is_some() {
                return Err(invalid(
                    at,
                    format!(
                        "argument `{}` of `{name}` is supplied twice",
                        formals[index].name
                    ),
                ));
            }
        }
        for (formal, value) in formals.iter().zip(slots) {
            let at = match value {
                Some(Expression::NullArgument(span)) => span,
                Some(value) => {
                    args.push(value);
                    continue;
                }
                None => site,
            };
            let Some(template) = &formal.default else {
                return Err(invalid(
                    at,
                    format!(
                        "missing argument `{}` of `{name}`, which has no default",
                        formal.name
                    ),
                ));
            };
            if self.stack.borrow().contains(&(formal.span, owner))
                || self.stack.borrow().len() >= 64
            {
                return Err(invalid(
                    at,
                    format!("recursive default argument expansion in `{name}`"),
                ));
            }
            // Keep nested omitted calls from multiplying the syntax tree
            // without bound. Count nodes before materializing another copy.
            let mut shadowed = false;
            let mut count = 0usize;
            {
                let inner = &scopes[owner + 1..];
                crate::ast::visit_expression(template, &mut |expr| {
                    count += 1;
                    let name = match expr {
                        Expression::Call(call) => Some(&call.name),
                        _ => default_read(expr),
                    };
                    if let Some(id) = name {
                        shadowed |= visitor.scoped_names.contains_key(id)
                            || inner.iter().any(|scope| {
                                scope.names.contains(id) || scope.formals.contains_key(id)
                            });
                    }
                });
            }
            self.expanded.set(self.expanded.get().saturating_add(count));
            if self.expanded.get() > 1 << 20 {
                return Err(invalid(
                    at,
                    format!(
                        "default argument expansion in `{name}` exceeds 1048576 expression nodes"
                    ),
                ));
            }
            let mut expression = template.as_ref().clone();
            self.stack.borrow_mut().push((formal.span, owner));
            visitor.substitute(&mut expression);
            self.stack.borrow_mut().pop();
            if self.error.borrow().is_some() {
                return Ok(());
            }
            if shadowed {
                expression = self.protect_default(owner, formal, expression);
            }
            args.push(expression);
        }
        Ok(())
    }

    /// Only a shadowing caller needs a separate lexical scope. A zero-argument
    /// automatic function takes the default in its declaring environment and
    /// captures no caller storage. Reuse it across calls to the same formal.
    fn protect_default(
        &self,
        owner: usize,
        formal: &DigitalRoutineArgument,
        value: Expression,
    ) -> Expression {
        let span = formal.span;
        let scopes = self.scopes.borrow();
        let mut helpers = scopes[owner].helpers.borrow_mut();
        let name = if let Some((_, existing)) = helpers.iter().find(|(key, _)| *key == span) {
            existing.name.clone()
        } else {
            let mut salt = 0;
            let name = loop {
                let name: SmolStr = format!("__rspice_default_{}_{}", span.start, salt).into();
                if !self.reserved.contains(&name)
                    && !scopes.iter().any(|scope| scope.formals.contains_key(&name))
                {
                    break name;
                }
                salt += 1;
            };
            helpers.push((
                span,
                DigitalRoutine {
                    enums: None,
                    pattern_targets: None,
                    typed: None,
                    name: name.clone(),
                    language: crate::ast::SourceLanguage::SystemVerilog,
                    kind: DigitalRoutineKind::Function(Box::new(formal.ty.clone())),
                    package_origin: None,
                    generated_path: None,
                    automatic: true,
                    arguments: vec![],
                    variables: vec![],
                    digital_variables: vec![],
                    body: DigitalStatement::Jump(DigitalJump::Return(Some(Box::new(value))), span),
                    span,
                },
            ));
            name
        };
        Expression::Call(CallExpr {
            resolved_builtin: false,
            name,
            args: vec![],
            span,
        })
    }
}
