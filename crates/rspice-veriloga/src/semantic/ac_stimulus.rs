//! `ac_stim`, the stimulus a module drives in a small-signal analysis.
//!
//! Verilog-AMS LRM 2.4, the AC stimulus function: `ac_stim([analysis_name [, mag [, phase]]])` is
//! zero in every large-signal analysis and, in the small-signal analysis it
//! names ("ac" unless given), a source of magnitude `mag` (one unless given)
//! and phase `phase` radians (zero unless given).
//!
//! Where it reaches the circuit, through whatever operators and scaling, is
//! found exactly as a noise source's injections are, so the analyzer writes
//! it as unit white-noise processes scaled by the real and imaginary parts of
//! `mag * exp(j * phase)`, under reserved names. The device keeps those
//! processes out of every noise analysis and the AC analysis adds their
//! injections to its excitation.

use super::*;

/// The start of the name of every process that carries an `ac_stim`; the
/// part follows (`re$` or `im$`), then the process number.
pub(crate) const AC_STIMULUS_PROCESS_PREFIX: &str = "$rspice$ac_stim$";

/// Whether a noise process of this name carries an `ac_stim`, and whether
/// it is the imaginary part.
pub(crate) fn ac_stimulus_part(name: &str) -> Option<bool> {
    let part = name.strip_prefix(AC_STIMULUS_PROCESS_PREFIX)?;
    if part.starts_with("re$") {
        Some(false)
    } else if part.starts_with("im$") {
        Some(true)
    } else {
        None
    }
}

impl SemanticAnalyzer {
    pub(super) fn materializes_ac_stimulus(&self, call: &CallExpr) -> bool {
        call.name == "ac_stim"
            && !call.resolved_builtin
            && self.user_function_for_call(call).is_none()
            && !self.digital_function_names.contains(&call.name)
    }

    /// Keep the synthetic processes in a single assignment at the call site.
    /// The grouped small-signal pass then differentiates the enclosing
    /// expression at its DC bias, including nonlinear and stateful operators.
    /// The static noise projection sees only the user's actual noise terms.
    pub(super) fn materialize_ac_stimulus(
        &mut self,
        call: &CallExpr,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Expression> {
        let span = call.span;
        let name = loop {
            self.local_counter += 1;
            let name = SmolStr::from(format!("$rspice$ac_stim$value${}", self.local_counter));
            if !self.block_local_canonical_name_is_taken(module, &name) {
                break name;
            }
        };
        self.register_function_temp(module, name.clone(), VarType::Real, span)?;
        // Resolve the intrinsic once. Its operands still pass through normal
        // assignment lowering, including any side effects and active guard.
        let value = Expression::Call(CallExpr {
            resolved_builtin: true,
            ..call.clone()
        });
        self.analyze_assignment(
            &AssignmentStmt {
                target: LValue::Variable {
                    name: name.clone(),
                    span,
                },
                value,
                span,
            },
            module,
            sink,
        )?;
        Ok(Expression::Identifier(Identifier { name, span }))
    }

    /// Lower `ac_stim(...)` to the processes the module docs describe, or to
    /// zero when it names an analysis other than AC.
    pub(super) fn lower_ac_stimulus(&mut self, call: &CallExpr) -> CompileResult<Expression> {
        let span = call.span;
        let invalid = |message: String, span: Span| {
            Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidAnalogOperator(message),
                span,
            )))
        };
        if call.args.len() > 3 {
            return invalid(
                "ac_stim takes at most three operands: the analysis it drives, a magnitude and a phase in radians".into(),
                span,
            );
        }
        let operand = |index: usize| {
            call.args
                .get(index)
                .filter(|operand| !matches!(operand, Expression::NullArgument(_)))
        };
        let analysis = match operand(0) {
            None => "ac".to_owned(),
            Some(Expression::StringLit(name)) => name.value.to_ascii_lowercase(),
            Some(other) => {
                return invalid(
                    "the first operand of ac_stim names the analysis it drives, as a string such as \"ac\"".into(),
                    other.span(),
                );
            }
        };
        for argument in [operand(1), operand(2)].into_iter().flatten() {
            if matches!(argument, Expression::ArrayLiteral(_))
                || self.infer_type(argument)? == ValueType::String
            {
                return invalid(
                    "ac_stim magnitude and phase must be numeric scalars".into(),
                    argument.span(),
                );
            }
        }
        let magnitude = match operand(1) {
            Some(magnitude) => self.lower_expression(magnitude)?,
            None => Self::number_expr(1.0, span),
        };
        let phase = operand(2)
            .map(|phase| self.lower_expression(phase))
            .transpose()?;
        if analysis != "ac" {
            // Only AC drives a small-signal stimulus here; in any other
            // analysis the operator is zero, as in a large-signal one.
            return Ok(Self::number_expr(0.0, span));
        }
        let product = |left: Expression, right: Expression| {
            Expression::Binary(BinaryExpr {
                op: BinaryOp::Mul,
                left: Box::new(left),
                right: Box::new(right),
                span,
            })
        };
        let trigonometric = |name: &str, phase: &Expression| {
            Expression::Call(CallExpr {
                resolved_builtin: true,
                name: name.into(),
                args: vec![phase.clone()],
                span,
            })
        };
        let parts = match &phase {
            None => vec![("re", magnitude)],
            Some(phase) => vec![
                (
                    "re",
                    product(magnitude.clone(), trigonometric("cos", phase)),
                ),
                ("im", product(magnitude, trigonometric("sin", phase))),
            ],
        };
        let mut terms = Vec::with_capacity(parts.len());
        for (part, scale) in parts {
            let process_id = self.allocate_noise_process_id(span)?;
            let process = Expression::NoiseSource(NoiseSource::White {
                process_id: Some(process_id),
                power: Box::new(Self::number_expr(1.0, span)),
                name: Some(format!("{AC_STIMULUS_PROCESS_PREFIX}{part}${process_id}").into()),
                span,
            });
            terms.push(product(scale, process));
        }
        Ok(terms
            .into_iter()
            .reduce(|left, right| {
                Expression::Binary(BinaryExpr {
                    op: BinaryOp::Add,
                    left: Box::new(left),
                    right: Box::new(right),
                    span,
                })
            })
            .expect("at least one part"))
    }
}
