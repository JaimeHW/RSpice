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
//! the length) of the result. A variable built from its own value could
//! hold endlessly many texts, so it is refused, as is formatting a number
//! known only while the simulation runs.

use super::SemanticAnalyzer;
use super::string_variables::instance_query;
use crate::ast::{
    ArrayLiteralElement, AssignmentStmt, BinaryExpr, BinaryOp, CallStmt, ConditionalExpr,
    Expression, Identifier, LValue, NumberLit, STRING_METHOD, StringLit, SystemFunction,
};
use crate::error::{CompileError, CompileResult, SemanticError, SemanticErrorKind};
use crate::source::Span;
use smol_str::SmolStr;
use std::collections::{BTreeMap, BTreeSet};

/// The texts each string variable can hold.
pub(super) type StringTexts = BTreeMap<SmolStr, BTreeSet<SmolStr>>;

fn refuse(message: String, span: Span) -> CompileError {
    CompileError::Semantic(SemanticError::new(
        SemanticErrorKind::InvalidExpression(message),
        span,
    ))
}

/// One value `$sformatf` formats.
#[derive(Clone)]
enum FormatValue {
    Number { value: f64, integer: bool },
    Text(SmolStr),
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

    /// The texts `expression` can have when each string variable holds one
    /// of `texts`; `Err` names what cannot be known before the run.
    fn texts_of(
        &self,
        expression: &Expression,
        texts: &StringTexts,
    ) -> Result<BTreeSet<SmolStr>, (String, Span)> {
        let single = |text: SmolStr| Ok(BTreeSet::from([text]));
        match expression {
            Expression::StringLit(literal) => single(literal.value.clone()),
            // The instance's name is known only once a deck places it.
            _ if instance_query(expression) => Ok(BTreeSet::new()),
            Expression::Identifier(identifier) => {
                if let Some(text) = self.string_parameter_values.get(&identifier.name) {
                    return single(text.clone());
                }
                match self.string_variable_name(identifier) {
                    Some(name) => Ok(texts.get(&name).cloned().unwrap_or_default()),
                    None => Err((
                        format!("'{}' is not a string.", identifier.name),
                        identifier.span,
                    )),
                }
            }
            Expression::Conditional(conditional) => {
                let mut all = self.texts_of(&conditional.then_expr, texts)?;
                all.extend(self.texts_of(&conditional.else_expr, texts)?);
                Ok(all)
            }
            Expression::ArrayLiteral(literal) if !literal.assignment_pattern => {
                let mut parts: Vec<BTreeSet<SmolStr>> = Vec::new();
                for element in &literal.elements {
                    match element {
                        ArrayLiteralElement::Value(value) => {
                            parts.push(self.texts_of(value, texts)?)
                        }
                        ArrayLiteralElement::Replication(replication) => {
                            let count = self
                                .eval_const(&replication.count)
                                .filter(|count| *count >= 0.0 && count.fract() == 0.0)
                                .ok_or_else(|| {
                                    (
                                        "A string replication count must be a constant whole \
                                         number."
                                            .to_owned(),
                                        replication.span,
                                    )
                                })? as usize;
                            for _ in 0..count {
                                for element in &replication.elements {
                                    if let ArrayLiteralElement::Value(value) = element {
                                        parts.push(self.texts_of(value, texts)?);
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(parts
                    .into_iter()
                    .fold(BTreeSet::from([SmolStr::default()]), |joined, part| {
                        joined
                            .iter()
                            .flat_map(|head| {
                                part.iter().map(move |tail| format!("{head}{tail}").into())
                            })
                            .collect()
                    }))
            }
            Expression::SystemFunction(call) if call.name == STRING_METHOD => {
                let [target, _, first, last] = call.args.as_slice() else {
                    return Err((
                        "`substr` takes two arguments: the first and the last position.".to_owned(),
                        call.span,
                    ));
                };
                let position = |argument: &Expression| {
                    self.eval_const(argument)
                        .filter(|value| value.fract() == 0.0)
                        .ok_or_else(|| {
                            (
                                "The positions `substr` takes must be constant integers."
                                    .to_owned(),
                                argument.span(),
                            )
                        })
                };
                let (first, last) = (position(first)?, position(last)?);
                Ok(self
                    .texts_of(target, texts)?
                    .into_iter()
                    .map(|text| substring(&text, first, last))
                    .collect())
            }
            Expression::SystemFunction(call)
                if matches!(call.name.as_str(), "$sformatf" | "$rspice_swrite") =>
            {
                let swrite = call.name == "$rspice_swrite";
                let (format, arguments) = if swrite {
                    (None, call.args.as_slice())
                } else {
                    let Some((format, arguments)) = call.args.split_first() else {
                        return Err(("`$sformatf` needs a format string.".to_owned(), call.span));
                    };
                    (Some(self.texts_of(format, texts)?), arguments)
                };
                let mut choices: Vec<Vec<FormatValue>> = vec![Vec::new()];
                for argument in arguments {
                    let values: Vec<FormatValue> = if self.is_text(argument) {
                        self.texts_of(argument, texts)?
                            .into_iter()
                            .map(FormatValue::Text)
                            .collect()
                    } else {
                        let value = self.eval_const(argument).ok_or_else(|| {
                            (
                                format!(
                                    "{} can format only values fixed when the module is \
                                     elaborated, such as constants and parameters; print a \
                                     value known only during the run with $strobe or \
                                     $display instead.",
                                    if swrite { "$swrite" } else { "$sformatf" }
                                ),
                                argument.span(),
                            )
                        })?;
                        vec![FormatValue::Number {
                            value,
                            integer: self.is_integer_constant(argument),
                        }]
                    };
                    choices = choices
                        .into_iter()
                        .flat_map(|chosen| {
                            values.iter().map(move |value| {
                                let mut next = chosen.clone();
                                next.push(value.clone());
                                next
                            })
                        })
                        .collect();
                }
                let mut all = BTreeSet::new();
                for values in choices {
                    match &format {
                        Some(formats) => {
                            for format in formats {
                                all.insert(
                                    format_text(format, &values)
                                        .map_err(|message| (message, call.span))?
                                        .into(),
                                );
                            }
                        }
                        None => {
                            all.insert(
                                write_text(&values)
                                    .map_err(|message| (message, call.span))?
                                    .into(),
                            );
                        }
                    }
                }
                Ok(all)
            }
            other => Err((
                "A string here must be a string literal, a string parameter, a string \
                 variable, a concatenation of strings, $sformatf, or `substr`."
                    .to_owned(),
                other.span(),
            )),
        }
    }

    fn is_integer_constant(&self, expression: &Expression) -> bool {
        self.infer_type(expression).ok() == Some(crate::types::ValueType::Integer)
    }

    /// Find every text each string variable of the module can hold, given
    /// `assignments` (each a variable and the value it is assigned), and
    /// add them to the string table.
    pub(super) fn close_string_texts(
        &mut self,
        assignments: &[(SmolStr, Expression)],
        variables: &[SmolStr],
    ) -> CompileResult<()> {
        self.string_texts = variables
            .iter()
            .map(|name| (name.clone(), BTreeSet::from([SmolStr::default()])))
            .collect();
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
            if !self.is_built_string(value) {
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
        for held in texts.values() {
            for text in held {
                self.intern_string(text, Span::dummy());
            }
        }
        self.string_texts = texts;
        self.instance_named_strings = instance_named(assignments, &reads);
        Ok(())
    }

    /// A string built from others, as the index of its text in the string
    /// table: a choice over the texts of each variable it reads.
    pub(super) fn built_string_index(
        &mut self,
        expression: &Expression,
        authored: bool,
    ) -> CompileResult<Expression> {
        self.choose_over_variables(expression, authored, &mut |analyzer, fixed| {
            let texts = analyzer
                .texts_of(fixed, &StringTexts::new())
                .map_err(|(message, span)| refuse(message, span))?;
            let Some(text) = texts.into_iter().next() else {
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
            let texts = analyzer
                .texts_of(fixed, &StringTexts::new())
                .map_err(|(message, span)| refuse(message, span))?;
            let Some(text) = texts.into_iter().next() else {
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
    /// can hold, as a choice on the variable's index, and `leaf` applied
    /// where no variable is left.
    fn choose_over_variables(
        &mut self,
        expression: &Expression,
        authored: bool,
        leaf: &mut dyn FnMut(&mut Self, &Expression) -> CompileResult<Expression>,
    ) -> CompileResult<Expression> {
        let mut found = Vec::new();
        self.read_string_variables(expression, &mut found);
        let Some(variable) = found.into_iter().next() else {
            return leaf(self, expression);
        };
        if self.instance_named_strings.contains(&variable) {
            return Err(refuse(INSTANCE_NAME_BUILT.into(), expression.span()));
        }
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

const INSTANCE_NAME_BUILT: &str = "The instance name is known only when a deck places the device, so it cannot be joined, \
     formatted or measured here; print it with %s in $strobe or $display instead.";

/// The string variables that can hold the instance's name.
fn instance_named(
    assignments: &[(SmolStr, Expression)],
    reads: &BTreeMap<SmolStr, Vec<(SmolStr, bool)>>,
) -> BTreeSet<SmolStr> {
    fn names_instance(value: &Expression) -> bool {
        match value {
            Expression::Conditional(conditional) => {
                names_instance(&conditional.then_expr) || names_instance(&conditional.else_expr)
            }
            other => instance_query(other),
        }
    }
    let sources: Vec<&SmolStr> = assignments
        .iter()
        .filter(|(_, value)| names_instance(value))
        .map(|(target, _)| target)
        .collect();
    reads
        .keys()
        .filter(|name| sources.iter().any(|source| reaches(reads, name, source)))
        .cloned()
        .collect()
}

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

/// SystemVerilog `str.substr(i, j)`: characters `i` through `j`, or the
/// empty string when the positions do not fit the text (IEEE 1800-2017
/// section 6.16.8).
fn substring(text: &str, first: f64, last: f64) -> SmolStr {
    let length = text.chars().count() as f64;
    if first < 0.0 || last < first || last >= length {
        return SmolStr::default();
    }
    text.chars()
        .skip(first as usize)
        .take((last - first) as usize + 1)
        .collect::<String>()
        .into()
}

/// `$sformatf(format, values...)` (IEEE 1364-2005 section 17.1.1).
fn format_text(format: &str, values: &[FormatValue]) -> Result<String, String> {
    let mut out = String::new();
    let mut values = values.iter();
    let mut chars = format.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let mut left = false;
        let mut zero = false;
        let mut width = String::new();
        let mut precision: Option<String> = None;
        loop {
            match chars.peek() {
                Some('-') if width.is_empty() && precision.is_none() => left = true,
                Some('0') if width.is_empty() && precision.is_none() => zero = true,
                Some(digit @ '0'..='9') => match &mut precision {
                    Some(precision) => precision.push(*digit),
                    None => width.push(*digit),
                },
                Some('.') if precision.is_none() => precision = Some(String::new()),
                _ => break,
            }
            chars.next();
        }
        let conversion = chars.next().ok_or_else(|| {
            format!("The format \"{format}\" ends in the middle of a `%` specification.")
        })?;
        if conversion == '%' {
            out.push('%');
            continue;
        }
        if conversion == 'm' || conversion == 'M' {
            return Err(
                "`%m` names the instance, which $sformatf cannot know when the module compiles."
                    .into(),
            );
        }
        let value = values.next().ok_or_else(|| {
            format!("The format \"{format}\" has more `%` specifications than values.")
        })?;
        let precision = precision.map(|digits| digits.parse::<usize>().unwrap_or(0));
        // `%0d` is the minimum width (IEEE 1364-2005 section 17.1.1.3), not
        // a zero flag with no width.
        let explicit_width = if width.is_empty() {
            zero.then_some(0)
        } else {
            width.parse::<usize>().ok()
        };
        let zero = zero && !width.is_empty();
        let text = render(conversion, value, precision, explicit_width.is_none())
            .ok_or_else(|| format!("`%{conversion}` cannot format this value."))?;
        let width = explicit_width.unwrap_or(0);
        let pad = width.saturating_sub(text.chars().count());
        if left {
            out.push_str(&text);
            out.extend(std::iter::repeat_n(' ', pad));
        } else {
            let fill = if zero { '0' } else { ' ' };
            out.extend(std::iter::repeat_n(fill, pad));
            out.push_str(&text);
        }
    }
    Ok(out)
}

/// `$swrite(s, ...)`: each string argument as a format for the values
/// after it, any other value as `%d` or `%f` would print it.
fn write_text(values: &[FormatValue]) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = values;
    while let Some((first, tail)) = rest.split_first() {
        match first {
            FormatValue::Text(format) => {
                let needed = specifications(format);
                let taken = needed.min(tail.len());
                out.push_str(&format_text(format, &tail[..taken])?);
                rest = &tail[taken..];
            }
            number => {
                out.push_str(&render('d', number, None, true).unwrap_or_default());
                rest = tail;
            }
        }
    }
    Ok(out)
}

fn specifications(format: &str) -> usize {
    let mut count = 0;
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.next() {
                Some('%') | None => {}
                Some(_) => count += 1,
            }
        }
    }
    count
}

/// One value under conversion `conversion`. `natural` is a `%d` with no
/// width, which pads an integer to the widest 32-bit value as IEEE 1364-2005
/// section 17.1.1.3 has it.
fn render(
    conversion: char,
    value: &FormatValue,
    precision: Option<usize>,
    natural: bool,
) -> Option<String> {
    match (conversion.to_ascii_lowercase(), value) {
        ('s', FormatValue::Text(text)) => Some(text.to_string()),
        ('s', FormatValue::Number { value, .. }) => Some(format!("{value}")),
        (
            'd',
            FormatValue::Number {
                value,
                integer: true,
            },
        ) => {
            let text = format!("{}", *value as i64);
            Some(if natural { format!("{text:>11}") } else { text })
        }
        ('d', FormatValue::Number { value, .. }) => Some(format!("{}", value.round() as i64)),
        ('c', FormatValue::Number { value, .. }) => char::from_u32(*value as u32).map(String::from),
        ('h' | 'x', FormatValue::Number { value, .. }) => {
            Some(format!("{:x}", *value as i64 as u32))
        }
        ('o', FormatValue::Number { value, .. }) => Some(format!("{:o}", *value as i64 as u32)),
        ('b', FormatValue::Number { value, .. }) => Some(format!("{:b}", *value as i64 as u32)),
        ('f', FormatValue::Number { value, .. }) => {
            Some(format!("{value:.*}", precision.unwrap_or(6)))
        }
        ('e', FormatValue::Number { value, .. }) => {
            Some(exponential(*value, precision.unwrap_or(6)))
        }
        ('g', FormatValue::Number { value, .. }) => Some(general(*value, precision.unwrap_or(6))),
        _ => None,
    }
}

/// C's `%e`: one digit, the decimals, and a signed two-digit exponent.
fn exponential(value: f64, precision: usize) -> String {
    let text = format!("{value:.precision$e}");
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{mantissa}e{sign}{:02}", exponent.abs())
}

/// C's `%g`.
fn general(value: f64, precision: usize) -> String {
    if !value.is_finite() {
        return format!("{value}");
    }
    let precision = precision.max(1);
    let exponent = format!("{value:.*e}", precision - 1)
        .split_once('e')
        .and_then(|(_, exponent)| exponent.parse::<i32>().ok())
        .unwrap_or(0);
    let text = if exponent < -4 || exponent >= precision as i32 {
        exponential(value, precision - 1)
    } else {
        let decimals = (precision as i32 - 1 - exponent).max(0) as usize;
        format!("{value:.decimals$}")
    };
    if !text.contains('.') {
        return text;
    }
    let (mantissa, exponent) = match text.find('e') {
        Some(position) => text.split_at(position),
        None => (text.as_str(), ""),
    };
    format!(
        "{}{exponent}",
        mantissa.trim_end_matches('0').trim_end_matches('.')
    )
}
