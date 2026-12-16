//! Contributions inside a loop whose trip count is known only when the
//! instance runs.
//!
//! A stamp is a fixed set of matrix entries, so a contribution cannot execute
//! a varying number of times. It does not need to: contributions to one branch
//! add up (VAMS-2023 section 5.6.1), so each one inside the loop adds its value
//! into a hidden variable that every evaluation starts at zero, and a single
//! contribution of that variable follows the loop. The loop runs at most once
//! per evaluation, since a contribution can be in neither an event statement
//! nor a function, so one total per loop is enough. The branch itself
//! must be the same on every iteration; a branch the loop index chooses is
//! what a genvar loop is for, and is refused with that advice.

use super::*;
use crate::branch_identity::BranchIdentity;

/// The contributions of the outermost runtime loop being analyzed.
#[derive(Debug)]
pub(super) struct LoopContributions {
    /// The symbol scope the loop opened in: every accumulator is declared
    /// there, so the contribution after the loop can read it.
    scope: usize,
    accumulators: Vec<LoopAccumulator>,
}

/// One branch's running total.
#[derive(Debug)]
struct LoopAccumulator {
    /// The branch as the compiler keys it, and whether it is a flow.
    branch: BranchIdentity<SmolStr>,
    is_current: bool,
    /// The resolved target of the first write and its orientation against
    /// the canonical branch. Later writes add in this first direction.
    target: BranchAccess,
    sign: f64,
    /// The hidden variable holding the total.
    variable: SmolStr,
    /// A zero sum can still represent an executed short. This scratch bit
    /// is reset with the sum and persists only across iterations.
    written: SmolStr,
    span: Span,
}

impl SemanticAnalyzer {
    /// Open the contribution totals of a runtime loop. Only the outermost
    /// loop owns them, since an inner loop runs inside the outer one's
    /// evaluation. Returns whether this loop is that outermost one.
    pub(super) fn open_loop_contributions(&mut self) -> bool {
        if self.runtime_loop_depth != 0 {
            return false;
        }
        self.loop_contributions = Some(LoopContributions {
            scope: self.symbols.current_scope(),
            accumulators: Vec::new(),
        });
        true
    }

    /// The totals an outermost loop collected, closing them.
    pub(super) fn take_loop_contributions(&mut self, outermost: bool) -> Option<LoopContributions> {
        if outermost {
            self.loop_contributions.take()
        } else {
            None
        }
    }

    /// Contribute each branch's total once; emitted just after the loop.
    pub(super) fn finish_loop_contributions(
        &mut self,
        contributions: Option<LoopContributions>,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        let Some(contributions) = contributions else {
            return Ok(());
        };
        for accumulator in contributions.accumulators {
            // Only this loop writes the bit, so its final value is already
            // a stable snapshot. Emit the same guard in both representations.
            let condition = Expression::Identifier(Identifier {
                name: accumulator.written,
                span: accumulator.span,
            });
            self.guard_stack.push(condition.clone());
            self.open_region();
            let result = self.analyze_contribution(
                &ContributionStmt {
                    target: accumulator.target,
                    value: Expression::Identifier(Identifier {
                        name: accumulator.variable,
                        span: accumulator.span,
                    }),
                    span: accumulator.span,
                },
                module,
                sink,
            );
            let then_body = self.close_region();
            self.guard_stack.pop();
            result?;
            self.record_region(AnalyzedRegion::Conditional {
                condition,
                condition_site: None,
                then_body,
                else_body: Vec::new(),
                span: accumulator.span,
            });
        }
        Ok(())
    }

    /// Add a contribution met inside a runtime loop to its branch's total.
    pub(super) fn accumulate_loop_contribution(
        &mut self,
        contribution: &ContributionStmt,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        if let Some(variable) = self.loop_selected_branch_variable(&contribution.target) {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidContribution(format!(
                    "the branch of this contribution depends on '{variable}', which changes \
                     while the loop runs, so the loop has no fixed branch to add to; declare \
                     '{variable}' as a genvar so that each pass of the loop contributes to its \
                     own branch"
                )),
                contribution.span,
            )));
        }
        let (label, is_current, declared) =
            self.resolve_contribution_target(&contribution.target, module, contribution.span)?;
        let (branch, _, _, sign) = flow_probes::BranchResolver {
            declared: &module.branches,
            grounds: &module.ground_nodes,
        }
        .source(&label, declared.as_ref());
        let frame = self
            .loop_contributions
            .as_ref()
            .expect("every runtime loop body opens its contribution totals");
        let existing = frame
            .accumulators
            .iter()
            .find(|accumulator| accumulator.branch == branch);
        if existing.is_some_and(|accumulator| accumulator.is_current != is_current) {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidContribution(
                    "this loop contributes both a potential and a flow to the same branch; a \
                     loop's contributions to one branch must all be potentials or all flows"
                        .into(),
                ),
                contribution.span,
            )));
        }
        let (variable, written, direction) = match existing {
            Some(accumulator) => (
                accumulator.variable.clone(),
                accumulator.written.clone(),
                sign * accumulator.sign,
            ),
            None => {
                let scope = frame.scope;
                // Capture vector selectors while their substitutions are in scope.
                let target = self.resolve_vector_access(&contribution.target)?;
                let variable = self.declare_loop_accumulator(scope, module, contribution.span)?;
                let written = self.declare_loop_accumulator(scope, module, contribution.span)?;
                self.loop_contributions
                    .as_mut()
                    .expect("opened above")
                    .accumulators
                    .push(LoopAccumulator {
                        branch,
                        is_current,
                        target,
                        sign,
                        variable: variable.clone(),
                        written: written.clone(),
                        span: contribution.span,
                    });
                (variable, written, 1.)
            }
        };
        let total = Expression::Identifier(Identifier {
            name: variable.clone(),
            span: contribution.span,
        });
        self.analyze_assignment(
            &AssignmentStmt {
                target: LValue::Variable {
                    name: variable,
                    span: contribution.span,
                },
                value: Self::binary_expr(
                    BinaryOp::Add,
                    total,
                    flow_probes::signed(contribution.value.clone(), direction),
                ),
                span: contribution.span,
            },
            module,
            sink,
        )?;
        self.analyze_assignment(
            &AssignmentStmt {
                target: LValue::Variable {
                    name: written,
                    span: contribution.span,
                },
                value: Self::number_expr(1., contribution.span),
                span: contribution.span,
            },
            module,
            sink,
        )
    }

    /// A variable the target's node or branch selector reads: the loop
    /// counter, or anything else that can change between iterations.
    fn loop_selected_branch_variable(&self, target: &BranchAccess) -> Option<SmolStr> {
        let selectors: Vec<&Expression> = match target {
            BranchAccess::Nodes {
                pos_indices,
                neg_indices,
                ..
            } => pos_indices.iter().chain(neg_indices).collect(),
            BranchAccess::Branch { index, .. } => index.as_deref().into_iter().collect(),
        };
        let mut found = None;
        for selector in selectors {
            flow_probes::visit_expression(selector, &mut |expression| {
                if found.is_none()
                    && let Expression::Identifier(identifier) = expression
                    && self.lookup_substitution(&identifier.name).is_none()
                    && self
                        .symbols
                        .lookup(&identifier.name)
                        .is_some_and(|symbol| symbol.kind == SymbolKind::Variable)
                {
                    found = Some(identifier.name.clone());
                }
            });
        }
        found
    }

    fn declare_loop_accumulator(
        &mut self,
        scope: usize,
        module: &mut AnalyzedModule,
        span: Span,
    ) -> CompileResult<SmolStr> {
        self.local_counter += 1;
        let name: SmolStr = format!("$rspice$loop_contribution${}", self.local_counter).into();
        let var_index = module.variables.len();
        module.variables.push(AnalyzedVariable {
            name: name.clone(),
            var_type: VarType::Real,
            value_type: ValueType::Real,
            is_state: false,
            retains_input: false,
            is_event_controlled: false,
            output: None,
        });
        let symbol = Symbol {
            name: name.clone(),
            kind: SymbolKind::Variable,
            value_type: ValueType::Real,
            span,
            attrs: Default::default(),
        };
        if let Err(existing) = self.symbols.define_in(scope, symbol) {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::DuplicateSymbol {
                    name,
                    first_defined: existing.span,
                },
                span,
            )));
        }
        // Zeroed where every evaluation starts, like a system task's variable;
        // the site moves to the front with it.
        let site = self.next_analog_site();
        self.task_resets.push(AnalyzedAssignment {
            occurrence_source: None,
            target: name.clone(),
            var_index,
            index: None,
            expression: Self::number_expr(0.0, span),
            site,
            expression_guard: AnalogSiteGuard::None,
            expr_type: ValueType::Real,
            span,
            unfiltered_initial_step_guard: None,
        });
        Ok(name)
    }
}
