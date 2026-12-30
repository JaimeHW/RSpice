//! The value-returning system functions of analog code: `$random`,
//! `$arandom`, the `$dist_*` and `$rdist_*` distributions, `$realtobits`
//! (and `$bitstoreal` of it), `$test$plusargs`, `$value$plusargs`, `$fopen`
//! and the functions that read a file or a string: `$fgets`, `$fscanf`,
//! `$sscanf`, `$feof`, `$ferror`, `$ftell`, `$fseek` and `$rewind` (LRM 2.4
//! sections 9.5, 9.10 and 9.13).
//!
//! A call returns a value and may assign variables: a seed variable, what
//! `$fgets`, `$fscanf` or `$value$plusargs` read. An expression cannot assign, so
//! each call is materialized at its statement boundary, the way a call of an
//! analog function with output arguments is: the call is assigned to a
//! private temporary, each variable it assigns is assigned from a read of the
//! call's output, and the expression reads the temporary. Every route then
//! evaluates the call, with its source order and its guard, as a statement.
//!
//! The call's site holds what is not a number: the function, where its seed
//! lives, and its strings. `$fopen`'s file name, `$fscanf`'s format and
//! `$sscanf`'s input and format may be a string literal, a string parameter or
//! a string variable, and so may `$simprobe`'s names, when the compiler knows
//! every text the variable can hold; a mode, a
//! plusarg name and a `$value$plusargs` format, a literal or a string
//! parameter (see `string_variables`). The module keeps one site per call.

use rspice_veriloga_runtime::{
    AnalogDrawScope, AnalogProbe, AnalogSeed, AnalogSystemFunction, AnalogSystemSite,
    AnalogValueType,
};
use smol_str::SmolStr;

use super::string_variables::StringArgument;
use super::{AnalyzedModule, AnalyzedStatement, SemanticAnalyzer, SymbolKind, visit_expression};
use crate::analog_tasks::{AnalogSystemCall, SYSTEM_CALL, SYSTEM_OUTPUT};
use crate::ast::{
    AssignmentStmt, ConditionalExpr, DigitalExpr, Expression, Identifier, LValue, NumberLit,
    SystemFunction, UnaryExpr, UnaryOp, VarType,
};
use crate::error::{CompileError, CompileResult, SemanticError, SemanticErrorKind};
use crate::source::Span;
use crate::types::ValueType;

/// Whether `name` is one of the internal names a materialized call takes.
pub(crate) fn is_internal_system_name(name: &str) -> bool {
    name == SYSTEM_CALL || name == SYSTEM_OUTPUT
}

fn refuse(name: &str, detail: impl std::fmt::Display, span: Span) -> CompileError {
    CompileError::Semantic(SemanticError::new(
        SemanticErrorKind::InvalidAnalogOperator(format!("`{name}`: {detail}")),
        span,
    ))
}

fn arity(name: &str, expected: &str, got: usize, span: Span) -> CompileError {
    CompileError::Semantic(SemanticError::new(
        SemanticErrorKind::ArgumentCountMismatch {
            name: name.to_string(),
            expected: expected.to_string(),
            got,
        },
        span,
    ))
}

/// `$fopen` modes (LRM 2.4 table 9-24).
const FILE_MODES: [&str; 15] = [
    "r", "rb", "w", "wb", "a", "ab", "r+", "r+b", "rb+", "w+", "w+b", "wb+", "a+", "a+b", "ab+",
];

/// A seed argument, as LRM 2.4 section 9.13 reads it.
enum Seed {
    /// An integer variable, which the call updates.
    Variable(SmolStr),
    /// An integer parameter or a constant, which starts an internal seed.
    Constant(Expression),
}

/// A variable a call assigns, or an element of an array of them.
pub(super) struct Target {
    place: LValue,
    kind: AnalogValueType,
    /// The value it keeps when the call does not assign it.
    current: Expression,
    span: Span,
}

impl Target {
    fn variable(name: SmolStr, kind: AnalogValueType, span: Span) -> Self {
        Self {
            place: LValue::Variable {
                name: name.clone(),
                span,
            },
            kind,
            current: Expression::Identifier(Identifier { name, span }),
            span,
        }
    }
}

/// A call's text arguments as its site keeps them.
#[derive(Default)]
struct Texts {
    text: Vec<String>,
    /// The entries a string variable supplies, and what each one reads.
    variables: Vec<usize>,
    operands: Vec<Expression>,
}

impl SemanticAnalyzer {
    /// Whether materialization turns `function` into statements. A constant
    /// declaration cannot run one, so it reports the call as unsupported.
    pub(super) fn is_system_value_call(&self, function: &SystemFunction) -> bool {
        !self.lowering_declaration_constant
            && (AnalogSystemFunction::from_name(&function.name).is_some()
                || function.name == "$bitstoreal")
    }

    /// Materialize `function` into `sink` and return the expression that reads
    /// its value, or `None` when it is not a value-returning system function.
    pub(super) fn materialize_system_value_call(
        &mut self,
        function: &SystemFunction,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Option<Expression>> {
        if !self.is_system_value_call(function) {
            return Ok(None);
        }
        let name = function.name.as_str();
        let span = function.span;
        if name == "$bitstoreal" {
            // IEEE 1364-2005 section 17.8: the argument is a 64-bit pattern,
            // which no analog integer holds; Icarus refuses a 32-bit one. The
            // pattern `$realtobits` gives is the one analog code can pass.
            return match function.args.as_slice() {
                [Expression::SystemFunction(inner)]
                    if inner.name == "$realtobits" && inner.args.len() == 1 =>
                {
                    let value =
                        self.materialize_output_function_calls(&inner.args[0], module, sink)?;
                    Ok(Some(Expression::Unary(UnaryExpr {
                        op: UnaryOp::ToReal,
                        operand: Box::new(value),
                        span,
                    })))
                }
                [_] => Err(refuse(
                    name,
                    "the argument must be the 64-bit pattern `$realtobits` returns; an analog \
                     integer holds only 32 bits",
                    span,
                )),
                args => Err(arity(name, "1", args.len(), span)),
            };
        }
        let kind = AnalogSystemFunction::from_name(name).expect("checked above");
        let args = function.args.as_slice();
        let mut operands = Vec::new();
        let mut outputs = Vec::new();
        let mut texts = Texts::default();
        let mut seed = AnalogSeed::Stream;
        let mut scope = AnalogDrawScope::Unscoped;
        let mut probes = Vec::new();
        let mut default = None;
        // The read of what a call with a default found.
        let mut probed = None;
        match kind {
            _ if kind.is_random() => {
                let parameters = kind.distribution_parameters();
                let takes_type =
                    kind == AnalogSystemFunction::Arandom || kind.is_real_distribution();
                let mut args = args;
                if takes_type && let Some(Expression::StringLit(literal)) = args.last() {
                    scope = match literal.value.as_str() {
                        "global" => AnalogDrawScope::Global,
                        "instance" => AnalogDrawScope::Instance,
                        _ => {
                            return Err(refuse(
                                name,
                                format!(
                                    "the type string is \"global\" or \"instance\", not \"{}\"",
                                    literal.value
                                ),
                                literal.span,
                            ));
                        }
                    };
                    args = &args[..args.len() - 1];
                }
                let optional_seed = matches!(
                    kind,
                    AnalogSystemFunction::Random | AnalogSystemFunction::Arandom
                );
                let expected = 1 + parameters;
                if args.len() != expected && !(optional_seed && args.is_empty()) {
                    let expected = if optional_seed {
                        "0..1".to_string()
                    } else {
                        expected.to_string()
                    };
                    return Err(arity(name, &expected, function.args.len(), span));
                }
                if let Some(argument) = args.first() {
                    let constant_allowed =
                        kind == AnalogSystemFunction::Arandom || kind.is_real_distribution();
                    match self.seed_argument(argument) {
                        Some(Seed::Variable(variable)) => {
                            seed = AnalogSeed::Variable;
                            operands.push(Expression::Identifier(Identifier {
                                name: variable.clone(),
                                span: argument.span(),
                            }));
                            outputs.push(Target::variable(
                                variable,
                                AnalogValueType::Integer,
                                argument.span(),
                            ));
                        }
                        Some(Seed::Constant(value)) if constant_allowed => {
                            seed = AnalogSeed::Internal;
                            operands.push(value);
                        }
                        _ => {
                            let accepted = if constant_allowed {
                                "an integer variable, an integer parameter or a constant"
                            } else {
                                "an integer variable"
                            };
                            return Err(refuse(
                                name,
                                format!("the seed must be {accepted} (LRM 2.4 section 9.13)"),
                                argument.span(),
                            ));
                        }
                    }
                    for argument in &args[1..] {
                        operands
                            .push(self.materialize_output_function_calls(argument, module, sink)?);
                    }
                }
            }
            AnalogSystemFunction::RealToBits => {
                let [argument] = args else {
                    return Err(arity(name, "1", args.len(), span));
                };
                operands.push(self.materialize_output_function_calls(argument, module, sink)?);
            }
            AnalogSystemFunction::TestPlusargs => {
                let [argument] = args else {
                    return Err(arity(name, "1", args.len(), span));
                };
                texts
                    .text
                    .push(self.fixed_string_argument(name, argument, "the plusarg name")?);
            }
            AnalogSystemFunction::ValuePlusargs => {
                let [format, target] = args else {
                    return Err(arity(name, "2", args.len(), span));
                };
                let format_text = self.fixed_string_argument(name, format, "the format")?;
                let target = self.assigned_number(name, target, module, sink)?;
                let conversion = format_text
                    .split_once('%')
                    .and_then(|(_, rest)| rest.chars().find(|c| !c.is_ascii_digit()))
                    .map(|c| c.to_ascii_lowercase());
                if !matches!(
                    conversion,
                    Some('d' | 'o' | 'h' | 'x' | 'b' | 'e' | 'f' | 'g')
                ) {
                    return Err(refuse(
                        name,
                        format!(
                            "format \"{format_text}\" needs one of %d %o %h %b %e %f %g for an \
                             analog variable (IEEE 1364-2005 section 17.10.2)"
                        ),
                        format.span(),
                    ));
                }
                texts.text.push(format_text);
                outputs.push(target);
            }
            AnalogSystemFunction::Fopen => {
                let (file, mode) = match args {
                    [file] => (file, None),
                    [file, mode] => (file, Some(mode)),
                    _ => return Err(arity(name, "1..2", args.len(), span)),
                };
                self.text_argument(name, file, "the file name", &mut texts, module, sink)?;
                if let Some(mode) = mode {
                    let mode_text = self.fixed_string_argument(name, mode, "the mode")?;
                    if !FILE_MODES.contains(&mode_text.as_str()) {
                        return Err(refuse(
                            name,
                            format!(
                                "mode \"{mode_text}\" is not one of LRM 2.4 table 9-24's: {}",
                                FILE_MODES.join(" ")
                            ),
                            mode.span(),
                        ));
                    }
                    texts.text.push(mode_text);
                }
            }
            AnalogSystemFunction::Fscanf | AnalogSystemFunction::Sscanf => {
                let [input, format, targets @ ..] = args else {
                    return Err(arity(name, "2+", args.len(), span));
                };
                if kind == AnalogSystemFunction::Fscanf {
                    operands.push(self.descriptor(name, input, module, sink)?);
                } else {
                    self.text_argument(name, input, "the input", &mut texts, module, sink)?;
                }
                self.text_argument(name, format, "the format", &mut texts, module, sink)?;
                let mut assigned = Vec::new();
                for target in targets {
                    let target =
                        self.assigned_variable(name, target, &mut assigned, module, sink)?;
                    outputs.push(target);
                }
            }
            AnalogSystemFunction::Fgets => {
                let [line, descriptor] = args else {
                    return Err(arity(name, "2", args.len(), span));
                };
                operands.push(self.descriptor(name, descriptor, module, sink)?);
                outputs.push(self.assigned_string(name, line, "the line it reads")?);
            }
            AnalogSystemFunction::Ferror => {
                let [descriptor, message] = args else {
                    return Err(arity(name, "2", args.len(), span));
                };
                operands.push(self.descriptor(name, descriptor, module, sink)?);
                outputs.push(self.assigned_string(name, message, "the error's description")?);
            }
            AnalogSystemFunction::Feof
            | AnalogSystemFunction::Ftell
            | AnalogSystemFunction::Rewind => {
                let [descriptor] = args else {
                    return Err(arity(name, "1", args.len(), span));
                };
                operands.push(self.descriptor(name, descriptor, module, sink)?);
            }
            AnalogSystemFunction::Fseek => {
                let [descriptor, offset, whence] = args else {
                    return Err(arity(name, "3", args.len(), span));
                };
                if let Some(whence_value) = self.eval_const_invariant(whence)
                    && ![0.0, 1.0, 2.0].contains(&whence_value)
                {
                    return Err(refuse(
                        name,
                        format!(
                            "the third argument is 0 (from the start of the file), 1 (from the \
                             present position) or 2 (from the end), not {whence_value}"
                        ),
                        whence.span(),
                    ));
                }
                operands.push(self.descriptor(name, descriptor, module, sink)?);
                for argument in [offset, whence] {
                    operands.push(self.materialize_output_function_calls(argument, module, sink)?);
                }
            }
            AnalogSystemFunction::Simprobe => {
                let (instance, quantity) = match args {
                    [instance, quantity] => (instance, quantity),
                    [instance, quantity, fallback] => {
                        default =
                            Some(self.materialize_output_function_calls(fallback, module, sink)?);
                        (instance, quantity)
                    }
                    _ => return Err(arity(name, "2..3", args.len(), span)),
                };
                let instances = self.probe_texts(
                    name,
                    instance,
                    "the instance name",
                    &mut texts,
                    module,
                    sink,
                )?;
                let quantities = self.probe_texts(
                    name,
                    quantity,
                    "the quantity name",
                    &mut texts,
                    module,
                    sink,
                )?;
                for instance in &instances {
                    probes.extend(quantities.iter().map(|quantity| AnalogProbe {
                        instance: instance.to_string(),
                        quantity: quantity.to_string(),
                    }));
                }
                if default.is_some() {
                    self.local_counter += 1;
                    let value: SmolStr = format!("__sys{} @value", self.local_counter).into();
                    self.register_function_temp(module, value.clone(), VarType::Real, span)?;
                    outputs.push(Target {
                        // The default is read where the call finds nothing, so
                        // the variable has no value of its own to keep.
                        current: Expression::Number(NumberLit {
                            value: 0.0,
                            raw: "0".into(),
                            span,
                        }),
                        ..Target::variable(value.clone(), AnalogValueType::Real, span)
                    });
                    probed = Some(Expression::Identifier(Identifier { name: value, span }));
                }
            }
            _ => unreachable!("every analog system function is matched"),
        }
        operands.append(&mut texts.operands);
        let targets = match kind {
            AnalogSystemFunction::Fscanf
            | AnalogSystemFunction::Sscanf
            | AnalogSystemFunction::ValuePlusargs
            | AnalogSystemFunction::Simprobe => outputs.iter().map(|target| target.kind).collect(),
            _ => Vec::new(),
        };
        let site = AnalogSystemSite {
            function: kind,
            seed,
            scope,
            instance: String::new(),
            text: texts.text,
            text_variables: texts.variables,
            strings: Vec::new(),
            targets,
            probes,
            file: String::new(),
            line: 0,
        };
        let result = self.push_system_call(site, operands, outputs, span, module, sink)?;
        Ok(Some(match (default, probed) {
            // The probed value has no derivative; the default keeps its own.
            (Some(default), Some(value)) => Expression::Conditional(ConditionalExpr {
                condition: Box::new(result),
                then_expr: Box::new(value),
                else_expr: Box::new(default),
                span,
            }),
            _ => result,
        }))
    }

    /// An operation on strings only the run knows, as the variable its result
    /// is assigned to; `targets` are the types of the values it formats.
    pub(super) fn push_string_operation(
        &mut self,
        function: AnalogSystemFunction,
        targets: Vec<AnalogValueType>,
        operands: Vec<Expression>,
        span: Span,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Expression> {
        let site = AnalogSystemSite {
            function,
            seed: AnalogSeed::Stream,
            scope: AnalogDrawScope::Unscoped,
            instance: String::new(),
            text: Vec::new(),
            text_variables: Vec::new(),
            strings: Vec::new(),
            targets,
            probes: Vec::new(),
            file: String::new(),
            line: 0,
        };
        self.push_system_call(site, operands, Vec::new(), span, module, sink)
    }

    /// Assign the call `site` describes to a variable of its own and each of
    /// `outputs` from what the call gave it, and return the read of the
    /// call's value.
    fn push_system_call(
        &mut self,
        site: AnalogSystemSite,
        operands: Vec<Expression>,
        outputs: Vec<Target>,
        span: Span,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Expression> {
        let var_type = match site.function.result() {
            AnalogValueType::Integer => VarType::Integer,
            AnalogValueType::Real => VarType::Real,
            AnalogValueType::String => VarType::String,
        };
        let index = u32::try_from(module.analog_system_calls.len())
            .expect("system-function sites are fewer than u32::MAX");
        module
            .analog_system_calls
            .push(AnalogSystemCall { site, span });

        self.local_counter += 1;
        let result: SmolStr = format!("__sys{} @result", self.local_counter).into();
        self.register_function_temp(module, result.clone(), var_type, span)?;
        let number = |value: f64| {
            Expression::Number(NumberLit {
                value,
                raw: value.to_string().into(),
                span,
            })
        };
        let mut call_args = vec![number(f64::from(index))];
        call_args.extend(operands);
        let call = AssignmentStmt {
            target: LValue::Variable {
                name: result.clone(),
                span,
            },
            value: Expression::SystemFunction(SystemFunction {
                name: SYSTEM_CALL.into(),
                args: call_args,
                span,
            }),
            span,
        };
        self.analyze_assignment(&call, module, sink)?;
        for (position, target) in outputs.into_iter().enumerate() {
            let read = AssignmentStmt {
                target: target.place,
                value: Expression::SystemFunction(SystemFunction {
                    name: SYSTEM_OUTPUT.into(),
                    args: vec![
                        number(f64::from(index)),
                        number(position as f64),
                        target.current,
                    ],
                    span,
                }),
                span: target.span,
            };
            self.analyze_assignment(&read, module, sink)?;
        }
        Ok(Expression::Identifier(Identifier { name: result, span }))
    }

    /// A string argument that a string variable may supply when the call runs.
    fn text_argument(
        &mut self,
        name: &str,
        argument: &Expression,
        what: &str,
        texts: &mut Texts,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        match self.string_argument(name, argument, what)? {
            StringArgument::Fixed(text) => texts.text.push(text),
            StringArgument::Variable => {
                texts.variables.push(texts.text.len());
                texts.text.push(String::new());
                let argument = self.settle_run_time_string(argument, module, sink)?;
                let index = self.string_variable_value(&argument)?;
                texts
                    .operands
                    .push(self.materialize_output_function_calls(&index, module, sink)?);
            }
        }
        Ok(())
    }

    /// Every text a name in a `$simprobe` can hold, which the setup of the
    /// run looks up; the call picks one of them.
    fn probe_texts(
        &mut self,
        name: &str,
        argument: &Expression,
        what: &str,
        texts: &mut Texts,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Vec<SmolStr>> {
        let known = self
            .known_texts(argument)
            .map_err(|(detail, span)| refuse(name, detail, span))?;
        self.text_argument(name, argument, what, texts, module, sink)?;
        let mut known = known.ok_or_else(|| {
            refuse(
                name,
                format!(
                    "{what} must be known before the run starts, because it is looked up then. \
                     This text comes from a file, a number or the instance's own name"
                ),
                argument.span(),
            )
        })?;
        // A variable holds the empty text until it is assigned.
        if known.len() > 1 {
            known.retain(|text| !text.is_empty());
        }
        Ok(known)
    }

    /// The file descriptor a call reads through.
    fn descriptor(
        &mut self,
        name: &str,
        argument: &Expression,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Expression> {
        if self.is_string_operand(argument) {
            return Err(refuse(
                name,
                "the file descriptor must be the integer `$fopen` returned, not a string",
                argument.span(),
            ));
        }
        self.materialize_output_function_calls(argument, module, sink)
    }

    /// What a seed argument names, after the enclosing function's formals are
    /// substituted.
    fn seed_argument(&self, argument: &Expression) -> Option<Seed> {
        let substituted = match argument {
            Expression::Identifier(identifier) => self.lookup_substitution(&identifier.name),
            _ => None,
        };
        let argument = substituted.as_ref().unwrap_or(argument);
        match argument {
            Expression::Identifier(identifier) => {
                let symbol = self.symbols.lookup(&identifier.name)?;
                match symbol.kind {
                    SymbolKind::Variable if symbol.value_type == ValueType::Integer => {
                        Some(Seed::Variable(identifier.name.clone()))
                    }
                    SymbolKind::Parameter if symbol.value_type == ValueType::Integer => {
                        Some(Seed::Constant(argument.clone()))
                    }
                    SymbolKind::LoopVar => Some(Seed::Constant(argument.clone())),
                    _ => None,
                }
            }
            Expression::Number(number) if number.value.fract() == 0.0 => {
                Some(Seed::Constant(argument.clone()))
            }
            Expression::Unary(UnaryExpr {
                op: UnaryOp::Neg | UnaryOp::Pos,
                operand,
                ..
            }) if matches!(&**operand, Expression::Number(number) if number.value.fract() == 0.0) => {
                Some(Seed::Constant(argument.clone()))
            }
            _ => None,
        }
    }

    /// The integer, real or string variable, or the element of an array, a
    /// call assigns. `assigned` holds the names the call assigns before this
    /// one: an index that reads one of them is evaluated before the call.
    fn assigned_variable(
        &mut self,
        name: &str,
        argument: &Expression,
        assigned: &mut Vec<SmolStr>,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Target> {
        let not_assignable = || {
            refuse(
                name,
                "the argument it assigns must be an integer, real or string variable, or an \
                 element of an array of them",
                argument.span(),
            )
        };
        let (array, indices, span) = match argument {
            Expression::Identifier(identifier) => {
                let resolved = self.resolve_substituted_name(&identifier.name);
                if self.arrays.contains_key(&resolved) {
                    return Err(refuse(
                        name,
                        format!(
                            "'{}' is a whole array; the call assigns one element at a time, such \
                             as {}[0]",
                            identifier.name, identifier.name
                        ),
                        identifier.span,
                    ));
                }
                let kind = self.assigned_kind(&resolved).ok_or_else(not_assignable)?;
                assigned.push(resolved.clone());
                return Ok(Target::variable(resolved, kind, identifier.span));
            }
            Expression::ArrayAccess(access) if access.packed.is_none() => (
                &access.array,
                vec![access.index.as_ref().clone()],
                access.span,
            ),
            Expression::Digital(DigitalExpr::ArraySelect(select)) => {
                let resolved = self.resolve_substituted_name(&select.name);
                let dimensions = self
                    .arrays
                    .get(&resolved)
                    .map_or(0, |array| array.dimensions.len());
                match select.split(dimensions) {
                    Some((indices, None)) if dimensions > 0 => (
                        &select.name,
                        indices.into_iter().cloned().collect(),
                        select.span,
                    ),
                    _ => return Err(not_assignable()),
                }
            }
            _ => return Err(not_assignable()),
        };
        let resolved = self.resolve_substituted_name(array);
        if !self.arrays.contains_key(&resolved) {
            return Err(not_assignable());
        }
        let kind = self.assigned_kind(&resolved).ok_or_else(not_assignable)?;
        let mut held = Vec::with_capacity(indices.len());
        for index in indices {
            let mut early = self.expression_contains_output_function_call(&index);
            visit_expression(&index, &mut |expression| {
                if let Expression::Identifier(identifier) = expression {
                    early |= assigned.contains(&self.resolve_substituted_name(&identifier.name));
                }
            });
            held.push(if early {
                let span = index.span();
                let name = self.evaluate_once(index, VarType::Integer, span, module, sink)?;
                Expression::Identifier(Identifier { name, span })
            } else {
                index
            });
        }
        let current = match argument {
            Expression::ArrayAccess(access) => {
                let mut access = access.clone();
                *access.index = held[0].clone();
                Expression::ArrayAccess(access)
            }
            Expression::Digital(DigitalExpr::ArraySelect(select)) => {
                let mut select = select.clone();
                for (index, held) in select.children_mut().into_iter().zip(&held) {
                    index.clone_from(held);
                }
                Expression::Digital(DigitalExpr::ArraySelect(select))
            }
            _ => unreachable!("only an element reaches here"),
        };
        let mut held = held.into_iter();
        Ok(Target {
            place: LValue::ArrayAccess {
                normalized: false,
                name: resolved,
                index: Box::new(held.next().expect("an element has an index")),
                additional_indices: held.collect(),
                span,
            },
            kind,
            current,
            span,
        })
    }

    fn assigned_kind(&self, resolved: &SmolStr) -> Option<AnalogValueType> {
        let symbol = self.symbols.lookup(resolved)?;
        if symbol.kind != SymbolKind::Variable {
            return None;
        }
        match symbol.value_type {
            ValueType::Integer => Some(AnalogValueType::Integer),
            ValueType::Real => Some(AnalogValueType::Real),
            ValueType::String => Some(AnalogValueType::String),
            _ => None,
        }
    }

    /// An integer or real variable a call assigns.
    fn assigned_number(
        &mut self,
        name: &str,
        argument: &Expression,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Target> {
        let target = self.assigned_variable(name, argument, &mut Vec::new(), module, sink)?;
        if target.kind == AnalogValueType::String {
            return Err(refuse(
                name,
                "the argument it assigns must be an integer or real variable",
                argument.span(),
            ));
        }
        Ok(target)
    }

    /// The string variable a call assigns `what` to.
    fn assigned_string(
        &self,
        name: &str,
        argument: &Expression,
        what: &str,
    ) -> CompileResult<Target> {
        if let Expression::Identifier(identifier) = argument {
            let resolved = self.resolve_substituted_name(&identifier.name);
            if self.assigned_kind(&resolved) == Some(AnalogValueType::String) {
                return Ok(Target::variable(
                    resolved,
                    AnalogValueType::String,
                    identifier.span,
                ));
            }
        }
        Err(refuse(
            name,
            format!("{what} goes into a string variable, declared with `string`"),
            argument.span(),
        ))
    }
}
