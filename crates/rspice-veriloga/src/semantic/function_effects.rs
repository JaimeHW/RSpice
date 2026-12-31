//! Decide once per module which analog functions require ordered execution.
//! Follow callers transitively so a pure-looking wrapper cannot erase a task
//! in its callee. Names are case-sensitive, as required by the language.

use super::*;

/// The functions a call must run as statements.
#[derive(Default)]
pub(super) struct OrderedFunctions {
    /// Functions with effects, whose calls an expression cannot hold.
    pub effectful: HashSet<SmolStr>,
    /// Calls whose symbolic substitution could copy or discard an operand
    /// or an executed check. They can still appear in constant expressions.
    pub materialize: HashSet<SmolStr>,
    /// Report after the initializer checks, which can give a more specific
    /// diagnostic for an operator reached before the simulation starts.
    pub placement_error: Option<Box<SemanticError>>,
}

pub(super) fn ordered_functions(module: &Module, limexp: crate::LimexpMode) -> OrderedFunctions {
    let functions = &module.functions;
    let mut callers: HashMap<SmolStr, Vec<SmolStr>> = HashMap::new();
    let mut found = OrderedFunctions::default();
    let forbidden = |callee: &str, span| {
        let operator = stateful_analog_operator_call_name(callee).or_else(|| {
            (limexp == crate::LimexpMode::Strict && callee == "limexp").then_some("limexp")
        });
        if (operator.is_none() && !matches!(callee, "cross" | "above" | "timer" | "absdelta"))
            || functions.iter().any(|user| user.name == callee)
            || module
                .digital_routines
                .iter()
                .any(|user| user.is_function() && user.name == callee)
        {
            return None;
        }
        Some(Box::new(match operator {
            Some(operator) => {
                stateful_placement_error(operator, "inside a user-defined analog function", span)
            }
            None => SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(format!(
                    "{callee}() used as a value inside a user-defined analog function. Event functions require @(...) outside the function body (VAMS 2.4 sections 4.7.1 and 5.10.3)"
                )),
                span,
            ),
        }))
    };
    // Reuse the declaration walk, in source order. Inlining alone would
    // miss unused functions and calls folded out of the Newton body.
    for function in functions {
        let name = &function.name;
        let mut effects = Effects::default();
        for parameter in &function.localparams {
            // Constant declarations do not add executable function effects.
            if let Some(value) = &parameter.default {
                crate::ast::visit_expression_while(value, &mut |node| {
                    if found.placement_error.is_none()
                        && let Expression::Call(call) = node
                    {
                        found.placement_error = forbidden(&call.name, call.span);
                    }
                    found.placement_error.is_none()
                });
            }
        }
        effects.declarations(&function.locals);
        for statement in &function.body.statements {
            effects.statement(statement);
        }
        if let Some(span) = effects.analog_statement {
            found.placement_error.get_or_insert_with(|| {
                Box::new(SemanticError::new(
                    SemanticErrorKind::InvalidAnalogOperator(
                        "an analog function cannot contribute to a branch or wait on an event"
                            .into(),
                    ),
                    span,
                ))
            });
        }
        for (callee, span) in effects.calls {
            if found.placement_error.is_none() {
                found.placement_error = forbidden(&callee, span);
            }
            callers.entry(callee).or_default().push(name.clone());
        }
        if effects.ordered
            || function
                .params
                .iter()
                .any(|param| param.direction != ParamDirection::Input)
        {
            found.effectful.insert(name.clone());
        }
        if effects.materialize
            || function.return_type == VarType::Integer
            || function
                .params
                .iter()
                .any(|param| param.param_type == VarType::Integer || !param.dimensions.is_empty())
        {
            found.materialize.insert(name.clone());
        }
    }
    for reached in [&mut found.effectful, &mut found.materialize] {
        let mut pending: Vec<SmolStr> = reached.iter().cloned().collect();
        while let Some(callee) = pending.pop() {
            for caller in callers.get(&callee).into_iter().flatten() {
                if reached.insert(caller.clone()) {
                    pending.push(caller.clone());
                }
            }
        }
    }
    found
}

/// Operators are still untyped here. Division, remainder and power may
/// resolve to checked integer arithmetic, even in a real assignment.
fn may_check(expression: &Expression) -> bool {
    match expression {
        Expression::Binary(binary) => matches!(
            binary.op,
            BinaryOp::Div
                | BinaryOp::Mod
                | BinaryOp::Pow
                | BinaryOp::IntDiv
                | BinaryOp::IntMod
                | BinaryOp::IntPow
        ),
        Expression::Unary(unary) => {
            matches!(unary.op, UnaryOp::ToInteger | UnaryOp::ArrayIndex { .. })
        }
        Expression::ArrayAccess(_) => true,
        Expression::SystemFunction(call) => matches!(call.name.as_str(), "$rtoi" | "$itor"),
        _ => false,
    }
}

pub(super) fn argument_may_check(argument: &Expression) -> bool {
    let mut checked = false;
    crate::ast::visit_expression_while(argument, &mut |node| {
        checked |= may_check(node);
        !checked
    });
    checked
}

#[derive(Default)]
struct Effects {
    analog_statement: Option<Span>,
    initialization_error: Option<(Span, &'static str)>,
    ordered: bool,
    materialize: bool,
    calls: std::collections::BTreeMap<SmolStr, Span>,
    declared: HashSet<SmolStr>,
    /// Targets of assignments and loops.
    assigned: HashSet<SmolStr>,
    /// Variables passed by name: the callee, the argument's position and
    /// the variable.
    passed: Vec<(SmolStr, usize, SmolStr)>,
}

impl Effects {
    fn declarations(&mut self, declarations: &[VariableDecl]) {
        for declaration in declarations {
            // Integer assignments can insert checked real-to-int conversions.
            self.materialize |= declaration.var_type == VarType::Integer;
            for item in &declaration.items {
                self.declared.insert(item.name.clone());
                // An array takes its storage and its writes in statement
                // order wherever the call can be lowered as statements.
                self.materialize |= !item.dimensions.is_empty();
                if let Some(initializer) = &item.init {
                    self.expression(initializer);
                }
            }
        }
    }

    fn pass(&mut self, callee: &SmolStr, arguments: &[Expression]) {
        for (position, argument) in arguments.iter().enumerate() {
            visit_targets(argument, &mut |name| {
                self.passed.push((callee.clone(), position, name.clone()));
            });
            self.expression(argument);
        }
    }

    fn assignment(&mut self, assignment: &AssignmentStmt) {
        self.assigned.insert(assignment.target_name().clone());
        self.expression(&assignment.value);
        if let LValue::ArrayAccess {
            index,
            additional_indices,
            ..
        } = &assignment.target
        {
            self.expression(index);
            for index in additional_indices {
                self.expression(index);
            }
        }
    }

    fn statement(&mut self, statement: &AnalogStatement) {
        match statement {
            AnalogStatement::Call(call) => {
                self.ordered |= call.name.starts_with('$');
                if call.name == "$stop" {
                    self.initialization_error
                        .get_or_insert((call.span, "$stop"));
                }
                self.calls.entry(call.name.clone()).or_insert(call.span);
                self.pass(&call.name, &call.args);
            }
            AnalogStatement::Assignment(assignment) => self.assignment(assignment),
            AnalogStatement::Block(block) => {
                self.declarations(&block.variables);
                for statement in &block.statements {
                    self.statement(statement);
                }
            }
            AnalogStatement::Conditional(conditional) => {
                self.expression(&conditional.condition);
                self.statement(&conditional.then_branch);
                if let Some(otherwise) = &conditional.else_branch {
                    self.statement(otherwise);
                }
            }
            AnalogStatement::Case(case) => {
                self.expression(&case.expr);
                for item in &case.items {
                    for value in &item.matches {
                        self.expression(value);
                    }
                    self.statement(&item.statement);
                }
                if let Some(default) = &case.default {
                    self.statement(default);
                }
            }
            AnalogStatement::For(loop_) => {
                self.assigned.insert(loop_.var.clone());
                self.expression(&loop_.init);
                self.expression(&loop_.condition);
                self.assignment(&loop_.update);
                self.statement(&loop_.body);
            }
            AnalogStatement::While(loop_) => {
                self.expression(&loop_.condition);
                self.statement(&loop_.body);
            }
            AnalogStatement::Repeat(loop_) => {
                self.expression(&loop_.count);
                self.statement(&loop_.body);
            }
            // These statements need the statement analyzer's legality checks;
            // they cannot be replaced by a symbolic function return value.
            AnalogStatement::Contribution(_)
            | AnalogStatement::IndirectContribution(_)
            | AnalogStatement::EventControl(_) => {
                self.ordered = true;
                let span = match statement {
                    AnalogStatement::Contribution(statement) => statement.span,
                    AnalogStatement::IndirectContribution(statement) => statement.span,
                    AnalogStatement::EventControl(statement) => statement.span,
                    _ => unreachable!(),
                };
                self.analog_statement.get_or_insert(span);
                self.initialization_error
                    .get_or_insert((span, "Contributions and analog events"));
                match statement {
                    AnalogStatement::Contribution(statement) => self.expression(&statement.value),
                    AnalogStatement::IndirectContribution(statement) => {
                        self.expression(&statement.lhs);
                        self.expression(&statement.rhs);
                    }
                    AnalogStatement::EventControl(statement) => {
                        self.event(&statement.event);
                        self.statement(&statement.statement);
                    }
                    _ => unreachable!(),
                }
            }
            AnalogStatement::Disable(_) => self.ordered = true,
            AnalogStatement::Null(_) => {}
        }
    }

    fn event(&mut self, event: &EventExpr) {
        match event {
            EventExpr::Posedge { signal, .. }
            | EventExpr::Negedge { signal, .. }
            | EventExpr::Change { signal, .. } => {
                self.expression(signal);
            }
            EventExpr::Cross {
                signal,
                direction,
                time_tol,
                expr_tol,
                enable,
                ..
            } => {
                self.expression(signal);
                for operand in [direction, time_tol, expr_tol, enable]
                    .into_iter()
                    .flatten()
                {
                    self.expression(operand);
                }
            }
            EventExpr::Above {
                signal,
                time_tol,
                expr_tol,
                enable,
                ..
            } => {
                self.expression(signal);
                for operand in [time_tol, expr_tol, enable].into_iter().flatten() {
                    self.expression(operand);
                }
            }
            EventExpr::Timer {
                start,
                period,
                time_tol,
                enable,
                ..
            } => {
                self.expression(start);
                for operand in [period, time_tol, enable].into_iter().flatten() {
                    self.expression(operand);
                }
            }
            EventExpr::Or { left, right, .. } => {
                self.event(left);
                self.event(right);
            }
            EventExpr::InitialStep { .. } | EventExpr::FinalStep { .. } => {}
        }
    }

    fn expression(&mut self, expression: &Expression) {
        self.materialize |= may_check(expression);
        match expression {
            Expression::Call(call) => {
                if !call.resolved_builtin {
                    self.calls.entry(call.name.clone()).or_insert(call.span);
                }
                self.pass(&call.name, &call.args);
            }
            Expression::SystemFunction(call) => {
                self.calls.entry(call.name.clone()).or_insert(call.span);
                self.pass(&call.name, &call.args);
            }
            Expression::Binary(binary) => {
                self.expression(&binary.left);
                self.expression(&binary.right);
            }
            Expression::Unary(unary) => self.expression(&unary.operand),
            Expression::Conditional(conditional) => {
                for operand in conditional.operands() {
                    self.expression(operand);
                }
            }
            Expression::ArrayAccess(access) => {
                for child in access.children() {
                    self.expression(child);
                }
            }
            Expression::ArrayLiteral(array) => self.elements(&array.elements),
            Expression::Digital(digital) => {
                self.materialize |= analog_bitwise::copies_operands(digital);
                for child in digital.children() {
                    self.expression(child);
                }
            }
            Expression::AnalogOperator(_) | Expression::NoiseSource(_) => {
                self.ordered = true;
                self.initialization_error
                    .get_or_insert((expression.span(), "Analog operators and noise sources"));
            }
            Expression::BranchAccess(_) => {
                self.initialization_error
                    .get_or_insert((expression.span(), "Analog access functions"));
            }
            Expression::Number(_)
            | Expression::StringLit(_)
            | Expression::NullArgument(_)
            | Expression::Identifier(_) => {}
        }
    }

    fn elements(&mut self, elements: &[ArrayLiteralElement]) {
        for element in elements {
            match element {
                ArrayLiteralElement::Value(value) => self.expression(value),
                ArrayLiteralElement::Replication(replication) => {
                    self.expression(&replication.count);
                    self.elements(&replication.elements);
                }
            }
        }
    }
}

/// Retain the file-monitor check from the existing transitive call walk so
/// ordinary file I/O needs no per-instance monitor storage.
#[derive(Default)]
pub(super) struct TaskUsage {
    pub file_monitor: bool,
}

/// Validate authored initializer syntax, including unreachable branches and
/// transitive function calls, before constant folding can erase an illegal use.
pub(super) fn validate_initialization(
    statements: &[AnalogStatement],
    functions: &HashMap<SmolStr, FunctionDef>,
) -> CompileResult<TaskUsage> {
    let mut effects = Effects::default();
    for statement in statements {
        effects.statement(statement);
    }
    validate_effects(effects, functions, true)
}

pub(super) fn validate_initializer_expression(
    expression: &Expression,
    functions: &HashMap<SmolStr, FunctionDef>,
) -> CompileResult<TaskUsage> {
    let mut effects = Effects::default();
    effects.expression(expression);
    validate_effects(effects, functions, true)
}

/// Do not let constant folding or function inlining erase an unsupported
/// simulation-control task. Discrete processes have their own task semantics.
pub(super) fn validate_control_tasks(
    statements: &[AnalogStatement],
    functions: &HashMap<SmolStr, FunctionDef>,
) -> CompileResult<TaskUsage> {
    let mut effects = Effects::default();
    for statement in statements {
        effects.statement(statement);
    }
    validate_effects(effects, functions, false)
}

fn validate_effects(
    mut effects: Effects,
    functions: &HashMap<SmolStr, FunctionDef>,
    initialization: bool,
) -> CompileResult<TaskUsage> {
    let mut usage = TaskUsage::default();
    let mut visited = HashSet::new();
    let builtins = initialization.then(FunctionRegistry::new);
    loop {
        if initialization && let Some((span, construct)) = effects.initialization_error {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(if construct == "$stop" {
                    "'$stop' in `analog initial` must stop the run before simulation starts, \
                     which RSpice cannot do yet; call it from the analog block instead"
                        .to_string()
                } else {
                    format!(
                        "{construct} cannot be used before simulation starts, in `analog \
                         initial` or in a declaration's initial value; use them in the analog \
                         block"
                    )
                }),
                span,
            )));
        }
        let pending = std::mem::take(&mut effects.calls);
        if pending.is_empty() {
            return Ok(usage);
        }
        for (name, span) in pending {
            usage.file_monitor |= name == "$fmonitor";
            // `$fatal` ends the run wherever it runs; `$stop` suspends a
            // simulation that initialization has not started (LRM 2.4 section
            // 9.7.2), and `$error` there must stop the run past it (9.7.3).
            if initialization && matches!(name.as_str(), "$error" | "$stop") {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "'{name}' in `analog initial` must stop the run before simulation \
                         starts, which RSpice cannot do yet; call it from the analog block instead"
                    )),
                    span,
                )));
            }
            if initialization
                && !functions.contains_key(&name)
                && (builtins.as_ref().is_some_and(|registry| {
                    registry
                        .get(&name)
                        .is_some_and(|function| function.is_analog_operator)
                }) || matches!(
                    name.as_str(),
                    "limexp"
                        | "transition"
                        | "last_crossing"
                        | "cross"
                        | "above"
                        | "timer"
                        | "zi_nd"
                        | "zi_np"
                        | "zi_zd"
                        | "zi_zp"
                        | "noise_table"
                        | "$limit"
                ))
            {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidAnalogOperator(format!(
                        "Analog operator '{name}' cannot be used before simulation starts, in \
                         `analog initial` or in a declaration's initial value; use it in the \
                         analog block"
                    )),
                    span,
                )));
            }
            if visited.insert(name.clone())
                && let Some(function) = functions.get(&name)
            {
                effects.declarations(&function.locals);
                for statement in &function.body.statements {
                    effects.statement(statement);
                }
            }
        }
    }
}

/// The variables an actual argument names as a place to store a value: a
/// variable, an array or its element, or each variable of a list.
pub(super) fn visit_targets(argument: &Expression, visit: &mut impl FnMut(&SmolStr)) {
    match argument {
        Expression::Identifier(id) => visit(&id.name),
        Expression::ArrayAccess(access) => visit(&access.array),
        Expression::Digital(digital) => {
            if let Some(name) = digital.base_name() {
                visit(name);
            }
        }
        Expression::ArrayLiteral(list) => {
            for element in &list.elements {
                if let ArrayLiteralElement::Value(value) = element {
                    visit_targets(value, visit);
                }
            }
        }
        _ => {}
    }
}

/// Whether a call of `function` may write its argument or variable `name`.
pub(super) fn function_may_write(
    function: &FunctionDef,
    name: &SmolStr,
    functions: &HashMap<SmolStr, FunctionDef>,
) -> bool {
    function
        .locals
        .iter()
        .flat_map(|declaration| &declaration.items)
        .filter_map(|item| item.init.as_ref())
        .any(|initializer| expression_may_write_variable(initializer, name, functions))
        || function
            .body
            .statements
            .iter()
            .any(|statement| may_write_variable(statement, name, functions))
}

/// Whether a call of `function`, or of a function it calls, may write a
/// variable of the module other than through an argument.
pub(super) fn writes_module_variable(
    function: &FunctionDef,
    functions: &HashMap<SmolStr, FunctionDef>,
) -> bool {
    let mut visited = HashSet::new();
    let mut pending = vec![function];
    while let Some(function) = pending.pop() {
        if !visited.insert(&function.name) {
            continue;
        }
        let mut effects = Effects::default();
        effects.declarations(&function.locals);
        for statement in &function.body.statements {
            effects.statement(statement);
        }
        let owned = |name: &SmolStr| {
            effects.declared.contains(name)
                || *name == function.name
                || function
                    .params
                    .iter()
                    .any(|argument| argument.name == *name)
        };
        let stores = |callee: &SmolStr, position: usize| match functions.get(callee) {
            Some(callee) => callee
                .params
                .get(position)
                .is_some_and(|formal| formal.direction != ParamDirection::Input),
            None => callee.starts_with('$'),
        };
        if effects.assigned.iter().any(|name| !owned(name))
            || effects
                .passed
                .iter()
                .any(|(callee, position, name)| stores(callee, *position) && !owned(name))
        {
            return true;
        }
        pending.extend(effects.calls.keys().filter_map(|name| functions.get(name)));
    }
    false
}

/// Constant substitution for a loop counter is sound only while its body
/// cannot write that storage. Include output/inout copy-outs in expression
/// operands and respect declarations that shadow the counter inside a block.
pub(super) fn may_write_variable(
    statement: &AnalogStatement,
    name: &SmolStr,
    functions: &HashMap<SmolStr, FunctionDef>,
) -> bool {
    let expression =
        |expression: &Expression| expression_may_write_variable(expression, name, functions);
    let assignment = |assignment: &AssignmentStmt| {
        assignment.target_name() == name
            || expression(&assignment.value)
            || matches!(&assignment.target, LValue::ArrayAccess { index, additional_indices, .. } if expression(index) || additional_indices.iter().any(expression))
    };
    let body = |statement: &AnalogStatement| may_write_variable(statement, name, functions);
    match statement {
        AnalogStatement::Assignment(assign) => assignment(assign),
        AnalogStatement::Block(block) => {
            if block
                .variables
                .iter()
                .flat_map(|decl| &decl.items)
                .any(|item| item.name == *name)
            {
                return false;
            }
            block
                .variables
                .iter()
                .flat_map(|decl| &decl.items)
                .filter_map(|item| item.init.as_ref())
                .any(expression)
                || block.statements.iter().any(body)
        }
        AnalogStatement::Conditional(branch) => {
            expression(&branch.condition)
                || body(&branch.then_branch)
                || branch.else_branch.as_deref().is_some_and(body)
        }
        AnalogStatement::Case(case) => {
            expression(&case.expr)
                || case
                    .items
                    .iter()
                    .any(|item| item.matches.iter().any(expression) || body(&item.statement))
                || case.default.as_deref().is_some_and(body)
        }
        AnalogStatement::For(loop_) => {
            loop_.var == *name
                || expression(&loop_.init)
                || expression(&loop_.condition)
                || assignment(&loop_.update)
                || body(&loop_.body)
        }
        AnalogStatement::While(loop_) => expression(&loop_.condition) || body(&loop_.body),
        AnalogStatement::Repeat(loop_) => expression(&loop_.count) || body(&loop_.body),
        AnalogStatement::Contribution(contribution) => expression(&contribution.value),
        AnalogStatement::IndirectContribution(contribution) => {
            expression(&contribution.lhs) || expression(&contribution.rhs)
        }
        AnalogStatement::EventControl(control) => {
            event_may_write_variable(&control.event, name, functions) || body(&control.statement)
        }
        AnalogStatement::Call(call) => call.args.iter().any(expression),
        AnalogStatement::Disable(_) | AnalogStatement::Null(_) => false,
    }
}

fn expression_may_write_variable(
    expression: &Expression,
    name: &SmolStr,
    functions: &HashMap<SmolStr, FunctionDef>,
) -> bool {
    let mut writes = false;
    let stores = |actual: &Expression| {
        let mut found = false;
        visit_targets(actual, &mut |target| found |= target == name);
        found
    };
    flow_probes::visit_expression(expression, &mut |expression| match expression {
        Expression::Call(call) => {
            if !call.resolved_builtin
                && let Some(function) = functions.get(&call.name)
            {
                writes |= function
                    .params
                    .iter()
                    .zip(&call.args)
                    .any(|(formal, actual)| {
                        formal.direction != ParamDirection::Input && stores(actual)
                    });
            }
        }
        Expression::SystemFunction(call) => {
            // System functions may update caller storage (for example a random
            // seed). Runtime lowering is safe if such an argument is present.
            writes |= call.args.iter().any(stores);
        }
        _ => {}
    });
    writes
}

fn event_may_write_variable(
    event: &EventExpr,
    name: &SmolStr,
    functions: &HashMap<SmolStr, FunctionDef>,
) -> bool {
    let mut expressions = Vec::new();
    match event {
        EventExpr::InitialStep { .. } | EventExpr::FinalStep { .. } => return false,
        EventExpr::Posedge { signal, .. }
        | EventExpr::Negedge { signal, .. }
        | EventExpr::Change { signal, .. } => expressions.push(signal),
        EventExpr::Cross {
            signal,
            direction,
            time_tol,
            expr_tol,
            enable,
            ..
        } => {
            expressions.push(signal);
            expressions.extend(
                [direction, time_tol, expr_tol, enable]
                    .into_iter()
                    .filter_map(|e| e.as_deref()),
            );
        }
        EventExpr::Above {
            signal,
            time_tol,
            expr_tol,
            enable,
            ..
        } => {
            expressions.push(signal);
            expressions.extend(
                [time_tol, expr_tol, enable]
                    .into_iter()
                    .filter_map(|e| e.as_deref()),
            );
        }
        EventExpr::Timer {
            start,
            period,
            time_tol,
            enable,
            ..
        } => {
            expressions.push(start);
            expressions.extend(
                [period, time_tol, enable]
                    .into_iter()
                    .filter_map(|e| e.as_deref()),
            );
        }
        EventExpr::Or { left, right, .. } => {
            return event_may_write_variable(left, name, functions)
                || event_may_write_variable(right, name, functions);
        }
    }
    expressions
        .into_iter()
        .any(|expression| expression_may_write_variable(expression, name, functions))
}
