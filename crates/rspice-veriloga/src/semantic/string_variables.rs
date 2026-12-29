//! Strings where analog code reads them as values: a string variable, and
//! the file name `$fopen` takes or the format `$fscanf` takes.
//!
//! A string variable's slot holds the index of its string in the module's
//! string table, so assigning one and passing one to `$fopen` or `$fscanf`
//! are numeric operations every executable lowering runs as it runs any
//! other. The table holds every string an assignment can store: each string
//! literal and each string parameter's value assigned to a string variable.
//! A variable never assigned holds index 0, the empty string, which is a
//! string variable's initial value. A call that reads a string variable
//! carries the table, and reads the index the variable holds when the call
//! runs (LRM 2.4 section 9.5.1 takes a string expression for the name).
//!
//! A text only the run knows, such as a line `$fgets` reads, takes an index
//! after the table's when the run first meets it (the runtime's
//! `analog_strings`), so the variable's slot, its comparisons and the calls
//! that read it stay the same numeric operations.
//!
//! A string parameter has no slot: its value is fixed when the module is
//! elaborated (`string_parameters`), so where a call takes a string it reads
//! as the literal it closed to.

use super::source_warnings::{each_statement, statement_expressions};
use super::system_calls::is_internal_system_name;
use super::{
    AnalyzedModule, AnalyzedRegion, AnalyzedStatement, SemanticAnalyzer, SymbolKind,
    visit_expression,
};
use crate::analog_tasks::{AnalogSystemCall, AnalogTaskCall, AnalogTaskOperand};
use crate::ast::{
    AnalogStatement, ConditionalExpr, Expression, Identifier, LValue, Module, NumberLit, VarType,
    VariableDecl,
};
use crate::error::{CompileError, CompileResult, SemanticError, SemanticErrorKind};
use crate::source::Span;
use crate::types::ValueType;
use rspice_veriloga_runtime::AnalogSystemFunction;
use smol_str::SmolStr;
use std::collections::BTreeSet;

/// What a string argument of a call names.
pub(super) enum StringArgument {
    /// Text fixed when the module is elaborated: a string literal or a
    /// string parameter's value.
    Fixed(String),
    /// A string variable, read when the call runs.
    Variable,
}

fn refuse(detail: String, span: Span) -> CompileError {
    CompileError::Semantic(SemanticError::new(
        SemanticErrorKind::UnsupportedFeature(detail),
        span,
    ))
}

pub(super) fn instance_query(expression: &Expression) -> bool {
    matches!(expression, Expression::SystemFunction(function)
        if function.name == "$simparam$str"
        && matches!(function.args.as_slice(), [Expression::StringLit(query)] if query.value == "instance"))
}

/// Call `assigned` with each variable a call of the system function `name`
/// may read text into.
fn call_targets(name: &str, args: &[Expression], assigned: &mut impl FnMut(&SmolStr)) {
    let targets = match AnalogSystemFunction::from_name(name) {
        Some(AnalogSystemFunction::Fgets) => args.get(..1),
        Some(AnalogSystemFunction::Ferror) => args.get(1..),
        Some(AnalogSystemFunction::Fscanf | AnalogSystemFunction::Sscanf) => args.get(2..),
        _ => None,
    };
    for target in targets.unwrap_or_default() {
        if let Expression::Identifier(identifier) = target {
            assigned(&identifier.name);
        }
    }
}

/// [`call_targets`] of every call `expression` makes.
fn assigned_by_calls(expression: &Expression, assigned: &mut impl FnMut(&SmolStr)) {
    visit_expression(expression, &mut |expression| {
        if let Expression::SystemFunction(call) = expression {
            call_targets(&call.name, &call.args, assigned);
        }
    });
}

impl SemanticAnalyzer {
    /// The string parameter or string variable `identifier` names.
    fn string_symbol(&self, identifier: &Identifier) -> Option<(SymbolKind, SmolStr)> {
        let resolved = self.resolve_substituted_name(&identifier.name);
        let symbol = self.symbols.lookup(&resolved)?;
        (symbol.value_type == ValueType::String
            && matches!(symbol.kind, SymbolKind::Parameter | SymbolKind::Variable))
        .then_some((symbol.kind, resolved))
    }

    /// The index of `string` in the module's string table, added if new.
    pub(super) fn intern_string(&mut self, string: &str, span: Span) -> Expression {
        let index = match self.string_table.iter().position(|held| held == string) {
            Some(index) => index,
            None => {
                self.string_table.push(string.into());
                self.string_table.len() - 1
            }
        };
        Expression::Number(NumberLit {
            value: index as f64,
            raw: index.to_string().into(),
            span,
        })
    }

    /// What a string variable is assigned, as the index its slot holds: a
    /// string literal, a string parameter, another string variable, or a
    /// condition choosing between them.
    pub(super) fn string_variable_value(
        &mut self,
        expression: &Expression,
    ) -> CompileResult<Expression> {
        match expression {
            Expression::StringLit(literal) => Ok(self.intern_string(&literal.value, literal.span)),
            Expression::SystemFunction(function) if instance_query(expression) => {
                let Some((name, used)) = &mut self.instance_string_slot else {
                    return Err(refuse(
                        "no instance binding for $simparam$str".into(),
                        function.span,
                    ));
                };
                *used = true;
                Ok(Expression::Identifier(Identifier {
                    name: name.clone(),
                    span: function.span,
                }))
            }
            Expression::Identifier(identifier) => match self.string_symbol(identifier) {
                Some((SymbolKind::Parameter, name)) => {
                    let value = self
                        .string_parameter_values
                        .get(&name)
                        .cloned()
                        .unwrap_or_default();
                    Ok(self.intern_string(&value, identifier.span))
                }
                Some(_) => Ok(expression.clone()),
                None => Err(refuse(
                    format!(
                        "a string variable is assigned a string literal, a string parameter or \
                         another string variable, not `{}`",
                        identifier.name
                    ),
                    identifier.span,
                )),
            },
            Expression::Conditional(conditional) => Ok(Expression::Conditional(ConditionalExpr {
                condition: conditional.condition.clone(),
                then_expr: Box::new(self.string_variable_value(&conditional.then_expr)?),
                else_expr: Box::new(self.string_variable_value(&conditional.else_expr)?),
                span: conditional.span,
            })),
            // The index a system-function call gave.
            Expression::SystemFunction(call) if is_internal_system_name(&call.name) => {
                Ok(expression.clone())
            }
            other if self.is_built_string(other) => self.built_string_index(other, true),
            other => Err(refuse(
                "a string variable is assigned a string literal, a string parameter or another \
                 string variable"
                    .into(),
                other.span(),
            )),
        }
    }

    /// Whether `expression` is a string: a string literal, a string parameter
    /// or variable, or a condition choosing between strings.
    pub(super) fn is_string_operand(&self, expression: &Expression) -> bool {
        match expression {
            Expression::StringLit(_) => true,
            _ if instance_query(expression) => true,
            Expression::Identifier(identifier) => self.string_symbol(identifier).is_some(),
            Expression::Conditional(conditional) => self.is_string_operand(&conditional.then_expr),
            other => self.is_built_string(other),
        }
    }

    /// A string that `==`, `!=` or a `case` compares, as the index of its
    /// text in the module's string table. Equal texts share one index, so
    /// comparing the indices compares the strings, whichever of a literal, a
    /// parameter or a variable holds each.
    pub(super) fn string_comparison_operand(
        &mut self,
        expression: &Expression,
    ) -> CompileResult<Expression> {
        match expression {
            Expression::Identifier(identifier)
                if matches!(
                    self.string_symbol(identifier),
                    Some((SymbolKind::Variable, _))
                ) =>
            {
                self.lower_non_operator_expression(expression)
            }
            Expression::Conditional(conditional) => Ok(Expression::Conditional(ConditionalExpr {
                condition: Box::new(self.lower_expression(&conditional.condition)?),
                then_expr: Box::new(self.string_comparison_operand(&conditional.then_expr)?),
                else_expr: Box::new(self.string_comparison_operand(&conditional.else_expr)?),
                span: conditional.span,
            })),
            other if self.is_built_string(other) => self.built_string_index(other, false),
            _ => self.string_variable_value(expression),
        }
    }

    /// Add every text a string variable of `module` is assigned to the
    /// string table before any statement is read, so that the table is whole
    /// wherever a call reads a variable: an assignment later in the source
    /// can set the variable before the call runs again.
    pub(super) fn intern_assigned_strings(&mut self, module: &Module) -> CompileResult<()> {
        fn declared(variables: &[VariableDecl], names: &mut Vec<SmolStr>) {
            names.extend(
                variables
                    .iter()
                    .filter(|declaration| declaration.var_type == VarType::String)
                    .flat_map(|declaration| &declaration.items)
                    .map(|item| item.name.clone()),
            );
        }
        fn walk(
            statement: &AnalogStatement,
            names: &mut Vec<SmolStr>,
            found: &mut Vec<(SmolStr, Expression)>,
        ) {
            match statement {
                AnalogStatement::Assignment(assignment) => {
                    if let LValue::Variable { name, .. } = &assignment.target
                        && names.contains(name)
                    {
                        found.push((name.clone(), assignment.value.clone()));
                    }
                }
                AnalogStatement::Call(call) => {
                    if let Some(assignment) = SemanticAnalyzer::string_write_assignment(call)
                        && let LValue::Variable { name, .. } = &assignment.target
                        && names.contains(name)
                    {
                        found.push((name.clone(), assignment.value));
                    }
                }
                AnalogStatement::Block(block) => {
                    declared(&block.variables, names);
                    for statement in &block.statements {
                        walk(statement, names, found);
                    }
                }
                AnalogStatement::Conditional(conditional) => {
                    walk(&conditional.then_branch, names, found);
                    if let Some(otherwise) = &conditional.else_branch {
                        walk(otherwise, names, found);
                    }
                }
                AnalogStatement::Case(case) => {
                    for item in &case.items {
                        walk(&item.statement, names, found);
                    }
                    if let Some(default) = &case.default {
                        walk(default, names, found);
                    }
                }
                AnalogStatement::For(statement) => walk(&statement.body, names, found),
                AnalogStatement::While(statement) => {
                    walk(&statement.body, names, found);
                }
                AnalogStatement::Repeat(statement) => {
                    walk(&statement.body, names, found);
                }
                AnalogStatement::EventControl(statement) => {
                    walk(&statement.statement, names, found);
                }
                _ => {}
            }
        }
        let mut names = Vec::new();
        declared(&module.variables, &mut names);
        let mut found = Vec::new();
        let mut read = BTreeSet::new();
        for block in [
            &module.analog_initial,
            &module.analog_block,
            &module.analog_final,
        ]
        .into_iter()
        .flatten()
        {
            for statement in &block.statements {
                walk(statement, &mut names, &mut found);
            }
            each_statement(&block.statements, &mut |statement| {
                statement_expressions(statement, &mut |expression| {
                    assigned_by_calls(expression, &mut |name| {
                        if names.contains(name) {
                            read.insert(name.clone());
                        }
                    });
                });
                if let AnalogStatement::Call(call) = statement {
                    call_targets(&call.name, &call.args, &mut |name| {
                        if names.contains(name) {
                            read.insert(name.clone());
                        }
                    });
                }
            });
        }
        self.close_string_texts(&found, &names, read)
    }

    /// Complete the string table after lowering the whole module. An output
    /// before an assignment can observe its text at a later accepted point.
    /// Structured and flat sites share the table, regardless of operand count.
    pub(super) fn close_output_strings(&self, module: &mut AnalyzedModule) {
        if !self.has_output_strings {
            return;
        }
        let table: std::sync::Arc<[SmolStr]> = self.string_table.as_slice().into();
        let close = |task: &mut AnalogTaskCall<Expression, Span>| {
            for argument in &mut task.arguments {
                if let AnalogTaskOperand::StringIndex { values, .. } = argument {
                    *values = table.clone();
                }
            }
        };
        let mut statements = vec![module.statements.as_mut_slice()];
        while let Some(body) = statements.pop() {
            for statement in body {
                match statement {
                    AnalyzedStatement::Task(task) => close(task),
                    AnalyzedStatement::Loop(loop_) => statements.push(&mut loop_.body),
                    AnalyzedStatement::Initialization { body, .. } => statements.push(body),
                    AnalyzedStatement::Assignment(_) => {}
                }
            }
        }
        let mut regions = vec![module.body.as_mut_slice()];
        while let Some(body) = regions.pop() {
            for region in body {
                match region {
                    AnalyzedRegion::Task(task) => close(task),
                    AnalyzedRegion::Loop { body, .. }
                    | AnalyzedRegion::Initialization { body, .. } => regions.push(body),
                    AnalyzedRegion::Conditional {
                        then_body,
                        else_body,
                        ..
                    } => {
                        regions.push(then_body);
                        regions.push(else_body);
                    }
                    AnalyzedRegion::Assignment(_) | AnalyzedRegion::Contribution(_) => {}
                }
            }
        }
    }

    /// The text of a string literal or a string parameter, fixed when the
    /// module is elaborated; `None` for anything else.
    pub(super) fn fixed_string_text(&self, expression: &Expression) -> Option<SmolStr> {
        match expression {
            Expression::StringLit(literal) => Some(literal.value.clone()),
            Expression::Identifier(identifier) => match self.string_symbol(identifier)? {
                (SymbolKind::Parameter, name) => Some(
                    self.string_parameter_values
                        .get(&name)
                        .cloned()
                        .unwrap_or_default(),
                ),
                _ => None,
            },
            _ => None,
        }
    }

    /// What the string argument `argument` of the call `name` names; `what`
    /// is the argument, for the message.
    pub(super) fn string_argument(
        &self,
        name: &str,
        argument: &Expression,
        what: &str,
    ) -> CompileResult<StringArgument> {
        let refused = || {
            refuse(
                format!(
                    "`{name}`: {what} must be a string literal, a string parameter or a string \
                     variable"
                ),
                argument.span(),
            )
        };
        match argument {
            Expression::StringLit(literal) => Ok(StringArgument::Fixed(literal.value.to_string())),
            Expression::Identifier(identifier) => match self.string_symbol(identifier) {
                Some((SymbolKind::Parameter, name)) => Ok(StringArgument::Fixed(
                    self.string_parameter_values
                        .get(&name)
                        .map(ToString::to_string)
                        .unwrap_or_default(),
                )),
                Some(_) => Ok(StringArgument::Variable),
                None => Err(refused()),
            },
            text if self.is_string_operand(text) => Ok(StringArgument::Variable),
            _ => Err(refused()),
        }
    }

    /// [`Self::string_argument`] where the text must be fixed when the module
    /// is elaborated: a string literal or a string parameter.
    pub(super) fn fixed_string_argument(
        &self,
        name: &str,
        argument: &Expression,
        what: &str,
    ) -> CompileResult<String> {
        match self.string_argument(name, argument, what) {
            Ok(StringArgument::Fixed(text)) => Ok(text),
            _ => Err(refuse(
                format!("`{name}`: {what} must be a string literal or a string parameter"),
                argument.span(),
            )),
        }
    }

    /// Give every call that reads a string variable the module's string
    /// table, now that every assignment has added its strings.
    pub(super) fn close_system_call_strings<S>(&self, calls: &mut [AnalogSystemCall<S>]) {
        for call in calls {
            if call.site.holds_strings() {
                call.site.strings = self.string_table.iter().map(ToString::to_string).collect();
            }
        }
    }
}
