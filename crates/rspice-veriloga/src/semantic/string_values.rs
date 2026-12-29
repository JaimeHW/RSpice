//! String expressions built from other strings: concatenation (`{a, b}`),
//! `$sformatf` (and `$sformat`, `$swrite`, which assign the same), and the
//! `len` and `substr` methods.
//!
//! A string variable holds the index of its text in the module's string
//! table (see `string_variables`), so every text a variable can hold is
//! found before the module's statements are read: each assignment's value
//! is evaluated over the texts the variables it reads can hold, until no
//! variable gains a text. An expression that reads a variable becomes a
//! choice over that variable's texts, each arm the index (or, for `len`,
//! the length) of the result; a condition inside the expression becomes a
//! choice between its two results. A variable built from its own value
//! could hold endlessly many texts, so it is refused, as is formatting a
//! number an instance can change or only the simulation knows.
//!
//! The text of `$sformatf` and `$swrite` is the one `$strobe` and `$write`
//! print: both use the formatter of the output tasks (`digital_format`).
//!
//! A variable that `$fgets`, `$fscanf`, `$sscanf` or `$ferror` assigns holds
//! a text only the run knows. So does a string built from such a variable,
//! from the instance's name, or from a number that is not a constant: a call
//! the run makes builds it and gives the index of its text, and the
//! expression reads the call's result.

use super::SemanticAnalyzer;
use super::string_variables::instance_query;
use crate::ast::{
    ArrayLiteralElement, AssignmentStmt, BinaryExpr, BinaryOp, CallStmt, ConditionalExpr,
    Expression, Identifier, LValue, NumberLit, STRING_METHOD, StringLit, SystemFunction, VarType,
};
use crate::canonical_ir::digital_format;
use crate::error::{CompileError, CompileResult, SemanticError, SemanticErrorKind};
use crate::semantic::{AnalyzedModule, AnalyzedStatement};
use crate::source::Span;
use crate::types::ValueType;
use rspice_veriloga_runtime::{AnalogSystemFunction, AnalogTaskArgument, AnalogValueType};
use smol_str::SmolStr;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

/// The texts each string variable can hold.
pub(super) type StringTexts = BTreeMap<SmolStr, BTreeSet<SmolStr>>;

fn refuse(message: String, span: Span) -> CompileError {
    CompileError::Semantic(SemanticError::new(
        SemanticErrorKind::InvalidExpression(message),
        span,
    ))
}

/// What one text costs besides its characters: its place in the table and
/// the arm that chooses it.
const TEXT_COST: usize = 64;

/// The first choice a string expression holds: the variable it reads, or
/// the condition it depends on with the expression each side of it gives.
enum Choice {
    Variable(SmolStr),
    Condition(Expression, Box<Expression>, Box<Expression>),
}

impl SemanticAnalyzer {
    /// `$sformat(s, ...)` and `$swrite(s, ...)` as the assignment of the
    /// text they write to `s`.
    pub(super) fn string_write_assignment(call: &CallStmt) -> Option<AssignmentStmt> {
        let function = match call.name.as_str() {
            "$sformat" => "$sformatf",
            "$swrite" => "$rspice_swrite",
            _ => return None,
        };
        let (Expression::Identifier(target), rest) = call.args.split_first()? else {
            return None;
        };
        Some(AssignmentStmt {
            target: LValue::Variable {
                name: target.name.clone(),
                span: target.span,
            },
            value: Expression::SystemFunction(SystemFunction {
                name: function.into(),
                args: rest.to_vec(),
                span: call.span,
            }),
            span: call.span,
        })
    }

    /// Whether `expression` builds a string from others.
    pub(super) fn is_built_string(&self, expression: &Expression) -> bool {
        match expression {
            Expression::SystemFunction(call) => {
                matches!(call.name.as_str(), "$sformatf" | "$rspice_swrite")
                    || (call.name == STRING_METHOD && method_name(call) == Some("substr"))
            }
            Expression::ArrayLiteral(literal) if !literal.assignment_pattern => {
                literal.elements.iter().any(|element| match element {
                    ArrayLiteralElement::Value(value) => self.is_text(value),
                    ArrayLiteralElement::Replication(replication) => {
                        replication.elements.iter().any(|element| {
                            matches!(element, ArrayLiteralElement::Value(value)
                                if self.is_text(value))
                        })
                    }
                })
            }
            _ => false,
        }
    }

    /// The string variable `identifier` names, by the name the string
    /// texts are kept under; `None` for anything else.
    fn string_variable_name(&self, identifier: &Identifier) -> Option<SmolStr> {
        if self.string_parameter_values.contains_key(&identifier.name) {
            return None;
        }
        if self.string_texts.contains_key(&identifier.name) {
            return Some(identifier.name.clone());
        }
        let resolved = self.resolve_substituted_name(&identifier.name);
        self.string_texts
            .contains_key(&resolved)
            .then_some(resolved)
    }

    /// Whether `expression` is a string, whether or not the module's
    /// symbols are known yet.
    fn is_text(&self, expression: &Expression) -> bool {
        match expression {
            Expression::StringLit(_) => true,
            _ if instance_query(expression) => true,
            Expression::Identifier(identifier) => {
                self.string_parameter_values.contains_key(&identifier.name)
                    || self.string_variable_name(identifier).is_some()
            }
            Expression::Conditional(conditional) => self.is_text(&conditional.then_expr),
            other => self.is_built_string(other),
        }
    }

    /// The string variables `expression` reads.
    fn read_string_variables(&self, expression: &Expression, found: &mut Vec<SmolStr>) {
        match expression {
            Expression::Identifier(identifier) => {
                if let Some(name) = self.string_variable_name(identifier)
                    && !found.contains(&name)
                {
                    found.push(name);
                }
            }
            Expression::Conditional(conditional) => {
                self.read_string_variables(&conditional.then_expr, found);
                self.read_string_variables(&conditional.else_expr, found);
            }
            Expression::SystemFunction(call) => {
                for argument in &call.args {
                    self.read_string_variables(argument, found);
                }
            }
            Expression::ArrayLiteral(literal) => {
                for element in &literal.elements {
                    match element {
                        ArrayLiteralElement::Value(value) => {
                            self.read_string_variables(value, found);
                        }
                        ArrayLiteralElement::Replication(replication) => {
                            for element in &replication.elements {
                                if let ArrayLiteralElement::Value(value) = element {
                                    self.read_string_variables(value, found);
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// The first variable or condition `expression`'s text depends on.
    fn first_choice(&self, expression: &Expression) -> Option<Choice> {
        let nested = |part: &Expression, rebuild: &dyn Fn(Expression) -> Expression| {
            Some(match self.first_choice(part)? {
                Choice::Condition(condition, then_part, else_part) => Choice::Condition(
                    condition,
                    Box::new(rebuild(*then_part)),
                    Box::new(rebuild(*else_part)),
                ),
                variable => variable,
            })
        };
        match expression {
            Expression::Identifier(identifier) => {
                self.string_variable_name(identifier).map(Choice::Variable)
            }
            Expression::Conditional(conditional) if self.is_text(expression) => {
                Some(Choice::Condition(
                    (*conditional.condition).clone(),
                    conditional.then_expr.clone(),
                    conditional.else_expr.clone(),
                ))
            }
            Expression::SystemFunction(call) => {
                call.args.iter().enumerate().find_map(|(position, part)| {
                    nested(part, &|part| {
                        let mut call = call.clone();
                        call.args[position] = part;
                        Expression::SystemFunction(call)
                    })
                })
            }
            Expression::ArrayLiteral(literal) => {
                literal
                    .elements
                    .iter()
                    .enumerate()
                    .find_map(|(position, element)| match element {
                        ArrayLiteralElement::Value(part) => nested(part, &|part| {
                            let mut literal = literal.clone();
                            literal.elements[position] = ArrayLiteralElement::Value(part);
                            Expression::ArrayLiteral(literal)
                        }),
                        ArrayLiteralElement::Replication(replication) => replication
                            .elements
                            .iter()
                            .enumerate()
                            .find_map(|(inner, element)| match element {
                                ArrayLiteralElement::Value(part) => nested(part, &|part| {
                                    let mut literal = literal.clone();
                                    let mut replication = replication.clone();
                                    replication.elements[inner] = ArrayLiteralElement::Value(part);
                                    literal.elements[position] =
                                        ArrayLiteralElement::Replication(replication);
                                    Expression::ArrayLiteral(literal)
                                }),
                                ArrayLiteralElement::Replication(_) => None,
                            }),
                    })
            }
            _ => None,
        }
    }

    /// The texts `expression` can have when each string variable holds one
    /// of `texts`; `Err` names what cannot be known before the run.
    fn texts_of(
        &self,
        expression: &Expression,
        texts: &StringTexts,
    ) -> Result<BTreeSet<SmolStr>, (String, Span)> {
        let limit = super::max_replication_work();
        let mut found = BTreeSet::new();
        let mut held = 0usize;
        let mut pending = vec![expression.clone()];
        while let Some(expression) = pending.pop() {
            match self.first_choice(&expression) {
                Some(Choice::Condition(_, then_expr, else_expr)) => {
                    pending.push(*else_expr);
                    pending.push(*then_expr);
                }
                Some(Choice::Variable(name)) => {
                    for text in texts.get(&name).into_iter().flatten() {
                        pending.push(replace_variable(&expression, &name, text));
                    }
                }
                None => {
                    if let Some(text) = self.fixed_text(&expression)? {
                        held = held.saturating_add(text.len() + TEXT_COST);
                        found.insert(text);
                    }
                }
            }
            if held.saturating_add(pending.len().saturating_mul(TEXT_COST)) > limit {
                return Err((TOO_MANY_TEXTS.into(), expression.span()));
            }
        }
        Ok(found)
    }

    /// The text of `expression`, which reads no string variable and holds no
    /// condition, or `None` when it names the instance, which only a deck
    /// that places the device knows.
    fn fixed_text(&self, expression: &Expression) -> Result<Option<SmolStr>, (String, Span)> {
        match expression {
            Expression::StringLit(literal) => Ok(Some(literal.value.clone())),
            _ if instance_query(expression) => Ok(None),
            Expression::Identifier(identifier) => self
                .string_parameter_values
                .get(&identifier.name)
                .map(|text| Some(text.clone()))
                .ok_or_else(|| {
                    (
                        format!("'{}' is not a string.", identifier.name),
                        identifier.span,
                    )
                }),
            Expression::ArrayLiteral(literal) if !literal.assignment_pattern => {
                let mut joined = String::new();
                for element in &literal.elements {
                    match element {
                        ArrayLiteralElement::Value(value) => match self.fixed_text(value)? {
                            Some(text) => push_text(&mut joined, &text, 1, literal.span)?,
                            None => return Ok(None),
                        },
                        ArrayLiteralElement::Replication(replication) => {
                            let count = self
                                .eval_const_invariant(&replication.count)
                                .filter(|count| *count >= 0.0 && count.fract() == 0.0)
                                .ok_or_else(|| {
                                    (
                                        "This text is needed before the run starts, so its \
                                         replication count must be a constant whole number."
                                            .to_owned(),
                                        replication.span,
                                    )
                                })?;
                            let mut body = String::new();
                            for element in &replication.elements {
                                if let ArrayLiteralElement::Value(value) = element {
                                    match self.fixed_text(value)? {
                                        Some(text) => {
                                            push_text(&mut body, &text, 1, replication.span)?;
                                        }
                                        None => return Ok(None),
                                    }
                                }
                            }
                            push_text(&mut joined, &body, count as usize, replication.span)?;
                        }
                    }
                }
                Ok(Some(joined.into()))
            }
            Expression::SystemFunction(call) if call.name == STRING_METHOD => {
                let [target, _, first, last] = call.args.as_slice() else {
                    return Err((
                        "`substr` takes two arguments: the first and the last position.".to_owned(),
                        call.span,
                    ));
                };
                let position = |argument: &Expression| {
                    self.eval_const_invariant(argument)
                        .filter(|value| value.fract() == 0.0)
                        .ok_or_else(|| {
                            (
                                "This text is needed before the run starts, so the positions \
                                 `substr` takes must be constant integers."
                                    .to_owned(),
                                argument.span(),
                            )
                        })
                };
                let (first, last) = (position(first)?, position(last)?);
                Ok(self
                    .fixed_text(target)?
                    .map(|text| rspice_veriloga_runtime::substring(&text, first, last).into()))
            }
            Expression::SystemFunction(call)
                if matches!(call.name.as_str(), "$sformatf" | "$rspice_swrite") =>
            {
                self.formatted_text(call)
            }
            other => Err((
                "A string here must be a string literal, a string parameter, a string \
                 variable, a concatenation of strings, $sformatf, or `substr`."
                    .to_owned(),
                other.span(),
            )),
        }
    }

    /// The task or function a source wrote for the format `call`.
    fn format_task(&self, call: &SystemFunction) -> Result<&'static str, (String, Span)> {
        if call.name == "$rspice_swrite" {
            return Ok("$swrite");
        }
        match call.args.first() {
            None => Err(("`$sformatf` needs a format string.".to_owned(), call.span)),
            Some(format) if !self.is_text(format) => Err((
                "The first argument of $sformatf must be a string: the format.".to_owned(),
                format.span(),
            )),
            Some(_) => Ok("$sformatf"),
        }
    }

    /// A number `task` formats, and whether it is an integer.
    fn formatted_number(
        &self,
        task: &str,
        argument: &Expression,
    ) -> Result<(f64, bool), (String, Span)> {
        let value = self.eval_const_invariant(argument).ok_or_else(|| {
            (
                format!(
                    "This text is needed before the run starts, so {task} can format only \
                     constants here, such as numbers and the localparams made of them."
                ),
                argument.span(),
            )
        })?;
        let integer = matches!(
            self.infer_type(argument),
            Ok(ValueType::Integer | ValueType::Boolean)
        );
        Ok((value, integer))
    }

    /// The text of `$sformatf(format, values...)` or `$swrite(s, values...)`.
    fn formatted_text(&self, call: &SystemFunction) -> Result<Option<SmolStr>, (String, Span)> {
        let task = self.format_task(call)?;
        let mut arguments = Vec::with_capacity(call.args.len());
        let mut values = FormatValues::default();
        for argument in &call.args {
            if self.is_text(argument) {
                let Some(text) = self.fixed_text(argument)? else {
                    return Ok(None);
                };
                let names_instance = values
                    .text(&text)
                    .map_err(|message| (message, argument.span()))?;
                if names_instance {
                    return Ok(None);
                }
                arguments.push(AnalogTaskArgument::String(text.as_str().into()));
                continue;
            }
            values.number();
            let (value, integer) = self.formatted_number(task, argument)?;
            arguments.push(if integer {
                AnalogTaskArgument::Integer(value as i64)
            } else {
                AnalogTaskArgument::Real(value)
            });
        }
        Ok(Some(
            digital_format::format_analog(&arguments, "", "").into(),
        ))
    }

    /// Find every text each string variable of the module can hold, given
    /// `assignments` (each a variable and the value it is assigned), and
    /// add them to the string table. The variables `read` holds, and those
    /// assigned from them, hold texts only the run knows.
    pub(super) fn close_string_texts(
        &mut self,
        assignments: &[(SmolStr, Expression)],
        variables: &[SmolStr],
        read: BTreeSet<SmolStr>,
    ) -> CompileResult<()> {
        self.string_texts = variables
            .iter()
            .map(|name| (name.clone(), BTreeSet::from([SmolStr::default()])))
            .collect();
        self.run_time_strings = read;
        self.close_run_time_strings(assignments);
        let known = |analyzer: &Self, target: &SmolStr| !analyzer.run_time_strings.contains(target);
        // A variable built from its own value through a concatenation or a
        // format could hold endlessly many texts.
        let mut reads: BTreeMap<SmolStr, Vec<(SmolStr, bool)>> = BTreeMap::new();
        for (target, value) in assignments {
            let mut found = Vec::new();
            self.read_string_variables(value, &mut found);
            let grows = self.is_built_string(value);
            reads
                .entry(target.clone())
                .or_default()
                .extend(found.into_iter().map(|read| (read, grows)));
        }
        for (target, value) in assignments {
            if !self.is_built_string(value) || !known(self, target) {
                continue;
            }
            let mut found = Vec::new();
            self.read_string_variables(value, &mut found);
            for read in found {
                if reaches(&reads, &read, target) {
                    return Err(refuse(
                        format!(
                            "String variable '{target}' is built from its own value, so it \
                             could hold endlessly many texts. Build it from other strings, \
                             or print the parts with one $strobe instead."
                        ),
                        value.span(),
                    ));
                }
            }
        }
        let mut texts = self.string_texts.clone();
        loop {
            let mut grew = false;
            for (target, value) in assignments {
                if !known(self, target) {
                    continue;
                }
                let found = match self.texts_of(value, &texts) {
                    Ok(found) => found,
                    Err((message, span)) if self.is_built_string(value) => {
                        return Err(refuse(message, span));
                    }
                    // The assignment itself is refused when it is lowered.
                    Err(_) => continue,
                };
                let held = texts.entry(target.clone()).or_default();
                for text in found {
                    grew |= held.insert(text);
                }
            }
            if !grew {
                break;
            }
        }
        self.string_texts = texts.clone();
        // A format held in a variable may turn out to hold `%m`.
        self.close_run_time_strings(assignments);
        for (name, held) in &mut texts {
            if self.run_time_strings.contains(name) {
                *held = BTreeSet::from([SmolStr::default()]);
            }
            for text in &*held {
                self.intern_string(text, Span::dummy());
            }
        }
        self.string_texts = texts;
        Ok(())
    }

    /// Count each variable assigned a text only the run knows among those
    /// that hold one.
    fn close_run_time_strings(&mut self, assignments: &[(SmolStr, Expression)]) {
        while let Some((target, _)) = assignments.iter().find(|(target, value)| {
            !self.run_time_strings.contains(target) && self.is_run_time_text(value)
        }) {
            self.run_time_strings.insert(target.clone());
        }
    }

    /// Whether a format of the `$sformatf` or `$swrite` `call` can hold `%m`.
    fn formats_instance_name(&self, call: &SystemFunction) -> bool {
        let mut values = 0;
        for argument in &call.args {
            if values > 0 {
                values -= 1;
                continue;
            }
            if !self.is_text(argument) {
                continue;
            }
            let Ok(texts) = self.texts_of(argument, &self.string_texts) else {
                return false;
            };
            let formats = texts.iter().filter_map(|text| check_format(text).ok());
            if formats.clone().any(|format| format.names_instance) {
                return true;
            }
            values = formats.map(|format| format.values).min().unwrap_or(0);
        }
        false
    }

    /// Whether only the run knows the text of `expression`: it reads a string
    /// variable that holds such a text, the instance's name, or a number that
    /// is not a constant.
    fn is_run_time_text(&self, expression: &Expression) -> bool {
        let varies = |number: &Expression| self.eval_const_invariant(number).is_none();
        match expression {
            _ if instance_query(expression) => true,
            Expression::Identifier(identifier) => self
                .string_variable_name(identifier)
                .is_some_and(|name| self.run_time_strings.contains(&name)),
            Expression::Conditional(conditional) => {
                self.is_run_time_text(&conditional.then_expr)
                    || self.is_run_time_text(&conditional.else_expr)
            }
            Expression::ArrayLiteral(literal) if !literal.assignment_pattern => {
                let run_time = |element: &ArrayLiteralElement| {
                    matches!(element, ArrayLiteralElement::Value(value)
                        if self.is_run_time_text(value))
                };
                literal.elements.iter().any(|element| match element {
                    ArrayLiteralElement::Replication(replication) => {
                        varies(&replication.count) || replication.elements.iter().any(run_time)
                    }
                    value => run_time(value),
                })
            }
            Expression::SystemFunction(call) if call.name == STRING_METHOD => {
                call.args
                    .first()
                    .is_some_and(|target| self.is_run_time_text(target))
                    || call.args.iter().skip(2).any(varies)
            }
            Expression::SystemFunction(call)
                if matches!(call.name.as_str(), "$sformatf" | "$rspice_swrite") =>
            {
                call.args.iter().any(|argument| {
                    if self.is_text(argument) {
                        self.is_run_time_text(argument)
                    } else {
                        varies(argument)
                    }
                }) || self.formats_instance_name(call)
            }
            _ => false,
        }
    }

    /// Whether `expression` builds or measures a string only the run knows,
    /// so that a call the run makes has to do it. A constant declaration
    /// cannot make one, so it refuses such a string instead.
    pub(super) fn is_run_time_string_operation(&self, expression: &Expression) -> bool {
        if self.lowering_declaration_constant {
            return false;
        }
        match expression {
            Expression::Conditional(conditional) if self.is_text(expression) => {
                self.is_run_time_string_operation(&conditional.then_expr)
                    || self.is_run_time_string_operation(&conditional.else_expr)
            }
            Expression::SystemFunction(call) if call.name == STRING_METHOD => {
                self.is_run_time_text(expression)
            }
            _ => self.is_built_string(expression) && self.is_run_time_text(expression),
        }
    }

    /// Every text the string `expression` can hold, or `None` when only the
    /// run knows it.
    pub(super) fn known_texts(
        &self,
        expression: &Expression,
    ) -> Result<Option<Vec<SmolStr>>, (String, Span)> {
        if !self.is_text(expression) {
            return Ok(Some(Vec::new()));
        }
        if self.is_run_time_text(expression) {
            return Ok(None);
        }
        let texts = self.texts_of(expression, &self.string_texts)?;
        Ok(Some(texts.into_iter().collect()))
    }

    /// The text of `expression` when it has one and no variable or condition
    /// chooses it.
    fn single_text(&self, expression: &Expression) -> Option<Result<SmolStr, (String, Span)>> {
        if self.is_run_time_text(expression) || self.first_choice(expression).is_some() {
            return None;
        }
        self.fixed_text(expression).transpose()
    }

    /// `expression` with a string only the run can build replaced by the
    /// variable a call assigns it to.
    pub(super) fn settle_run_time_string<'e>(
        &mut self,
        expression: &'e Expression,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Cow<'e, Expression>> {
        Ok(
            if self.is_text(expression) && self.is_run_time_string_operation(expression) {
                Cow::Owned(self.run_time_string(expression, module, sink)?)
            } else {
                Cow::Borrowed(expression)
            },
        )
    }

    /// The result of a string operation for the run, `len` included.
    pub(super) fn run_time_string(
        &mut self,
        expression: &Expression,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Expression> {
        let span = expression.span();
        if let Some(text) = self.single_text(expression) {
            let value = text.map_err(|(message, span)| refuse(message, span))?;
            return Ok(Expression::StringLit(StringLit { value, span }));
        }
        let one = || {
            Expression::Number(NumberLit {
                value: 1.0,
                raw: "1".into(),
                span,
            })
        };
        let (function, targets, operands) = match expression {
            _ if instance_query(expression) => return Ok(expression.clone()),
            Expression::Identifier(identifier)
                if self.string_variable_name(identifier).is_some() =>
            {
                return Ok(expression.clone());
            }
            Expression::Conditional(conditional) => {
                let chosen = Expression::Conditional(ConditionalExpr {
                    condition: conditional.condition.clone(),
                    then_expr: Box::new(self.run_time_string(
                        &conditional.then_expr,
                        module,
                        sink,
                    )?),
                    else_expr: Box::new(self.run_time_string(
                        &conditional.else_expr,
                        module,
                        sink,
                    )?),
                    span,
                });
                let name = self.evaluate_once(chosen, VarType::String, span, module, sink)?;
                return Ok(Expression::Identifier(Identifier { name, span }));
            }
            Expression::ArrayLiteral(literal) => {
                let mut operands = Vec::with_capacity(2 * literal.elements.len());
                for element in &literal.elements {
                    let (part, count) = match element {
                        ArrayLiteralElement::Value(value) => (Cow::Borrowed(value), one()),
                        ArrayLiteralElement::Replication(replication) => {
                            let mut body = literal.clone();
                            body.elements.clone_from(&replication.elements);
                            body.span = replication.span;
                            let count = self.materialize_output_function_calls(
                                &replication.count,
                                module,
                                sink,
                            )?;
                            (Cow::Owned(Expression::ArrayLiteral(body)), count)
                        }
                    };
                    operands.push(self.string_operand(&part, module, sink)?);
                    operands.push(count);
                }
                (AnalogSystemFunction::JoinStrings, Vec::new(), operands)
            }
            Expression::SystemFunction(call) if call.name == STRING_METHOD => {
                let function = match (method_name(call), call.args.len()) {
                    (Some("len"), 2) => AnalogSystemFunction::StringLength,
                    (Some("len"), _) => {
                        return Err(refuse("`len` takes no arguments.".into(), call.span));
                    }
                    (_, 4) => AnalogSystemFunction::Substring,
                    _ => {
                        return Err(refuse(
                            "`substr` takes two arguments: the first and the last position.".into(),
                            call.span,
                        ));
                    }
                };
                let mut operands = vec![self.string_operand(&call.args[0], module, sink)?];
                for position in &call.args[2..] {
                    operands.push(self.materialize_output_function_calls(position, module, sink)?);
                }
                (function, Vec::new(), operands)
            }
            Expression::SystemFunction(call) => {
                let task = self
                    .format_task(call)
                    .map_err(|(message, span)| refuse(message, span))?;
                let mut targets = Vec::with_capacity(call.args.len());
                let mut operands = Vec::with_capacity(call.args.len());
                // A format only the run knows is checked by the run, and so
                // is all that follows it.
                let mut values = Some(FormatValues::default());
                for argument in &call.args {
                    if self.is_text(argument) {
                        if let Some(held) = &mut values {
                            match self.single_text(argument) {
                                _ if held.expects_value() => held.number(),
                                Some(Ok(text)) => {
                                    held.text(&text)
                                        .map_err(|message| refuse(message, argument.span()))?;
                                }
                                _ => values = None,
                            }
                        }
                        targets.push(AnalogValueType::String);
                        operands.push(self.string_operand(argument, module, sink)?);
                        continue;
                    }
                    if let Some(held) = &mut values {
                        held.number();
                    }
                    let number = self.materialize_output_function_calls(argument, module, sink)?;
                    targets.push(match self.infer_type(&number) {
                        Ok(ValueType::Integer | ValueType::Boolean) => AnalogValueType::Integer,
                        Ok(found) if !found.is_numeric() => {
                            return Err(refuse(
                                format!("{task} formats numbers and strings, and this is neither."),
                                argument.span(),
                            ));
                        }
                        _ => AnalogValueType::Real,
                    });
                    operands.push(number);
                }
                (AnalogSystemFunction::FormatString, targets, operands)
            }
            other => {
                return Err(refuse("This is not a string.".into(), other.span()));
            }
        };
        self.push_string_operation(function, targets, operands, span, module, sink)
    }

    /// A string as the number a call reads it by: the index of its text.
    fn string_operand(
        &mut self,
        expression: &Expression,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Expression> {
        let text = self.run_time_string(expression, module, sink)?;
        self.string_variable_value(&text)
    }

    /// A string built from others, as the index of its text in the string
    /// table: a choice over the texts of each variable it reads.
    pub(super) fn built_string_index(
        &mut self,
        expression: &Expression,
        authored: bool,
    ) -> CompileResult<Expression> {
        self.choose_over_variables(expression, authored, &mut |analyzer, fixed| {
            let text = analyzer
                .fixed_text(fixed)
                .map_err(|(message, span)| refuse(message, span))?;
            let Some(text) = text else {
                return Err(refuse(INSTANCE_NAME_BUILT.into(), fixed.span()));
            };
            Ok(analyzer.intern_string(&text, fixed.span()))
        })
    }

    /// `s.len()`: the number of characters of the text `s` holds.
    pub(super) fn string_length(&mut self, call: &SystemFunction) -> CompileResult<Expression> {
        let [target, _] = call.args.as_slice() else {
            return Err(refuse("`len` takes no arguments.".into(), call.span));
        };
        let target = target.clone();
        self.choose_over_variables(&target, false, &mut |analyzer, fixed| {
            let text = analyzer
                .fixed_text(fixed)
                .map_err(|(message, span)| refuse(message, span))?;
            let Some(text) = text else {
                return Err(refuse(INSTANCE_NAME_BUILT.into(), fixed.span()));
            };
            let length = text.chars().count();
            Ok(Expression::Number(NumberLit {
                value: length as f64,
                raw: length.to_string().into(),
                span: fixed.span(),
            }))
        })
    }

    /// `expression` with its first string variable replaced by each text it
    /// can hold, as a choice on the variable's index, or with its first
    /// condition moved outside it, and `leaf` applied where neither is left.
    fn choose_over_variables(
        &mut self,
        expression: &Expression,
        authored: bool,
        leaf: &mut dyn FnMut(&mut Self, &Expression) -> CompileResult<Expression>,
    ) -> CompileResult<Expression> {
        let variable = match self.first_choice(expression) {
            None => return leaf(self, expression),
            Some(Choice::Variable(variable)) => variable,
            Some(Choice::Condition(condition, then_expr, else_expr)) => {
                let condition = if authored {
                    condition
                } else {
                    self.lower_expression(&condition)?
                };
                return Ok(Expression::Conditional(ConditionalExpr {
                    condition: Box::new(condition),
                    then_expr: Box::new(self.choose_over_variables(&then_expr, authored, leaf)?),
                    else_expr: Box::new(self.choose_over_variables(&else_expr, authored, leaf)?),
                    span: expression.span(),
                }));
            }
        };
        let texts: Vec<SmolStr> = self
            .string_texts
            .get(&variable)
            .map(|texts| texts.iter().cloned().collect())
            .unwrap_or_else(|| vec![SmolStr::default()]);
        let span = expression.span();
        // An authored choice is lowered again with the statement it builds,
        // which compares a string only with a string; a lowered one compares
        // the variable's slot with the text's index.
        let variable_read = Expression::Identifier(Identifier {
            name: variable.clone(),
            span,
        });
        let read = if authored {
            variable_read
        } else {
            self.lower_non_operator_expression(&variable_read)?
        };
        let mut arms = Vec::new();
        for text in &texts {
            let replaced = replace_variable(expression, &variable, text);
            let compared = if authored {
                Expression::StringLit(StringLit {
                    value: text.clone(),
                    span,
                })
            } else {
                self.intern_string(text, span)
            };
            arms.push((
                compared,
                self.choose_over_variables(&replaced, authored, leaf)?,
            ));
        }
        let (_, mut chosen) = arms.pop().expect("a variable holds at least one text");
        for (compared, value) in arms.into_iter().rev() {
            chosen = Expression::Conditional(ConditionalExpr {
                condition: Box::new(Expression::Binary(BinaryExpr {
                    op: BinaryOp::Eq,
                    left: Box::new(read.clone()),
                    right: Box::new(compared),
                    span,
                })),
                then_expr: Box::new(value),
                else_expr: Box::new(chosen),
                span,
            });
        }
        Ok(chosen)
    }
}

fn method_name(call: &SystemFunction) -> Option<&str> {
    match call.args.get(1)? {
        Expression::StringLit(name) => Some(name.value.as_str()),
        _ => None,
    }
}

const TOO_MANY_TEXTS: &str = "This string can have more different texts than this computer's memory holds. Build it from \
     fewer string variables.";

const INSTANCE_NAME_BUILT: &str = "This text is needed before the run starts, and the instance name is known only when a \
     deck places the device.";

/// Whether `from` reaches `to` through the variables assignments read.
fn reaches(reads: &BTreeMap<SmolStr, Vec<(SmolStr, bool)>>, from: &SmolStr, to: &SmolStr) -> bool {
    let mut seen = BTreeSet::new();
    let mut stack = vec![from.clone()];
    while let Some(name) = stack.pop() {
        if &name == to {
            return true;
        }
        if seen.insert(name.clone()) {
            stack.extend(
                reads
                    .get(&name)
                    .into_iter()
                    .flatten()
                    .map(|(read, _)| read.clone()),
            );
        }
    }
    false
}

/// `expression` with string variable `name` replaced by the literal `text`.
fn replace_variable(expression: &Expression, name: &SmolStr, text: &SmolStr) -> Expression {
    let literal = |span| {
        Expression::StringLit(StringLit {
            value: text.clone(),
            span,
        })
    };
    match expression {
        Expression::Identifier(identifier) if &identifier.name == name => literal(identifier.span),
        Expression::Conditional(conditional) => Expression::Conditional(ConditionalExpr {
            condition: conditional.condition.clone(),
            then_expr: Box::new(replace_variable(&conditional.then_expr, name, text)),
            else_expr: Box::new(replace_variable(&conditional.else_expr, name, text)),
            span: conditional.span,
        }),
        Expression::SystemFunction(call) => Expression::SystemFunction(SystemFunction {
            name: call.name.clone(),
            args: call
                .args
                .iter()
                .map(|a| replace_variable(a, name, text))
                .collect(),
            span: call.span,
        }),
        Expression::ArrayLiteral(literal_expr) => {
            let mut literal_expr = literal_expr.clone();
            for element in &mut literal_expr.elements {
                match element {
                    ArrayLiteralElement::Value(value) => {
                        *value = replace_variable(value, name, text)
                    }
                    ArrayLiteralElement::Replication(replication) => {
                        for element in &mut replication.elements {
                            if let ArrayLiteralElement::Value(value) = element {
                                *value = replace_variable(value, name, text);
                            }
                        }
                    }
                }
            }
            Expression::ArrayLiteral(literal_expr)
        }
        other => other.clone(),
    }
}

/// Add `text` to `joined` `count` times, unless that is more text than this
/// computer's memory holds.
fn push_text(
    joined: &mut String,
    text: &str,
    count: usize,
    span: Span,
) -> Result<(), (String, Span)> {
    let length = text
        .len()
        .saturating_mul(count)
        .saturating_add(joined.len());
    if length > super::max_replication_work() {
        return Err((
            "This string is longer than this computer's memory holds.".into(),
            span,
        ));
    }
    if !text.is_empty() {
        joined.extend(std::iter::repeat_n(text, count));
    }
    Ok(())
}

/// How many of the next arguments the last format takes as values: a text
/// among them is printed as it is, not read as a format.
#[derive(Default)]
struct FormatValues(usize);

impl FormatValues {
    fn expects_value(&self) -> bool {
        self.0 > 0
    }

    fn number(&mut self) {
        self.0 = self.0.saturating_sub(1);
    }

    /// Whether `text` is a format that names the instance.
    fn text(&mut self, text: &str) -> Result<bool, String> {
        if self.expects_value() {
            self.number();
            return Ok(false);
        }
        let format = check_format(text)?;
        self.0 = format.values;
        Ok(format.names_instance)
    }
}

/// The text of a `$sformatf` that the module with the full name `instance`
/// makes in the run.
pub(crate) fn format_string(
    arguments: &[AnalogTaskArgument],
    instance: &str,
) -> Result<String, String> {
    let mut values = FormatValues::default();
    for argument in arguments {
        match argument {
            AnalogTaskArgument::String(text) => {
                values.text(text)?;
            }
            _ => values.number(),
        }
    }
    Ok(digital_format::format_analog(arguments, instance, ""))
}

/// What a format takes besides its own characters.
struct Format {
    /// How many of the arguments after it.
    values: usize,
    /// The instance's name (`%m`), which only the run knows.
    names_instance: bool,
}

/// What `format` takes, refusing in it what a string cannot hold: the
/// module's library, and a field wider than this computer's memory holds.
fn check_format(format: &str) -> Result<Format, String> {
    let mut found = Format {
        values: 0,
        names_instance: false,
    };
    let mut rest = format;
    while let Some(start) = rest.find('%') {
        let specification = &rest[start + 1..];
        let end = specification
            .find(|c: char| !matches!(c, '-' | '.' | '0'..='9'))
            .unwrap_or(specification.len());
        let (field, conversion) = specification.split_at(end);
        let too_wide = field
            .split(['-', '.'])
            .filter(|digits| !digits.is_empty())
            .any(|digits| {
                digits
                    .parse::<usize>()
                    .map_or(true, |width| width > super::max_replication_work())
            });
        if too_wide {
            return Err(format!(
                "The field `%{field}` is wider than this computer's memory holds."
            ));
        }
        let mut conversion = conversion.chars();
        match conversion.next().map(|c| (c, c.to_ascii_lowercase())) {
            Some((_, 'm')) => found.names_instance = true,
            Some((name, 'l')) => {
                return Err(format!(
                    "`%{name}`, the module's library and name, works only in the output tasks. \
                     Print it with $strobe or $display instead."
                ));
            }
            Some((_, lower)) if digital_format::takes_value(lower) => found.values += 1,
            _ => {}
        }
        rest = conversion.as_str();
    }
    Ok(found)
}
