//! `.if` / `.elseif` / `.else` / `.endif` netlist conditionals.
//!
//! Conditions are evaluated against the parameters known at the point the
//! directive is reached (ngspice numparam semantics), in the active scope
//! (subcircuit-local parameters when inside a `.subckt` body). Lines inside
//! a false branch are skipped entirely — their `.param`, element, and model
//! definitions never take effect — while nesting is still tracked so block
//! structure is validated everywhere.
//!
//! Conditions in regions that are themselves suppressed are *not* evaluated
//! (they may reference parameters that were never defined); their branches
//! are unconditionally inactive.
//!
//! A condition in a subcircuit that reads what its instances can set is not
//! decided here: every branch is read, and the block stays in the body for
//! each instance to decide (see [`super::instance_choice`]).
//!
//! An expression failure leaves the decision unresolved for the current pass.
//! No branch of that chain emits cards, but its structure is still validated.
//! Independent later cards can select TEMP/TNOM; the retained error prevents
//! publication unless a fresh source pass evaluates the decision successfully.
//!
//! Every branch not taken is recorded as an [`UnreadSourceRegion`]: the lines
//! between the directive that opens it and the one that closes it, with the
//! condition that decided it. A branch inside a skipped branch is covered by
//! the outer region. A chain left unresolved records nothing, because its
//! retained error keeps the pass from publishing a netlist.

use super::instance_choice::{InstanceBlock, InstanceValue};

use super::*;

/// One open `.if`/`.elseif`/`.else` block.
#[derive(Debug, Clone)]
pub(super) struct ConditionalFrame {
    /// Whether the currently selected branch emits lines.
    active: bool,
    /// Whether any branch of this block has already been taken (or the
    /// whole block is inside a suppressed region, in which case no branch
    /// may ever activate).
    branch_taken: bool,
    /// A failed decision cannot select this or any later branch in this pass.
    unresolved: bool,
    /// Whether `.else` has been seen (no further branches are legal).
    else_seen: bool,
    /// Line number of the opening `.if` in the text read, for
    /// unbalanced-block diagnostics.
    pub(super) opened_at_line: usize,
    /// The file and line that wrote the opening `.if`, and whether that file
    /// is an include.
    pub(super) opened_at: NetlistSourceLocation,
    pub(super) opened_in_include: bool,
    /// The directive that opened the current branch.
    branch_opened_at: NetlistSourceLocation,
    /// Why this block skips the current branch, when it is this block's own
    /// decision rather than an enclosing one.
    skipped_because: Option<UnreadSourceReason>,
    /// The condition of the branch this block took, as a reader writes it.
    taken_condition: Option<String>,
    /// The branches kept for each instance to choose from, once one of the
    /// block's conditions is an instance's to decide.
    instance_block: Option<InstanceBlock>,
}

/// Why a condition decides nothing.
enum Undecided {
    Aborted,
    /// It is wrong, whatever it reads.
    Refused(ParseError),
    /// It could not be evaluated, which a temperature set further down the
    /// deck can change.
    Unevaluated(ParseError),
}

impl From<ParseWithAbortError> for Undecided {
    fn from(error: ParseWithAbortError) -> Self {
        match error {
            ParseWithAbortError::Aborted => Self::Aborted,
            ParseWithAbortError::Parse(error) => Self::Refused(error),
        }
    }
}

impl From<ParseError> for Undecided {
    fn from(error: ParseError) -> Self {
        Self::Refused(error)
    }
}

/// What a condition decides as its card is read.
enum Decision {
    Holds(bool),
    /// Each instance decides, by the value named.
    PerInstance(InstanceValue),
    /// It could not be evaluated; the error is kept for the end of the pass.
    Unresolved,
}

impl ConditionalFrame {
    /// Close the current branch at the directive `closed_at`, recording its
    /// lines when this block skipped them.
    fn close_branch(
        &mut self,
        closed_at: &NetlistSourceLocation,
        unread: &mut Vec<UnreadSourceRegion>,
    ) {
        let Some(reason) = self.skipped_because.take() else {
            return;
        };
        unread.extend(UnreadSourceRegion::between(
            &self.branch_opened_at,
            closed_at,
            reason,
        ));
    }
}

/// A condition as a reader writes it about the deck: without the parentheses
/// `.if (condition)` wraps it in.
fn condition_text(condition: &str) -> String {
    let text = condition.trim();
    let unwrapped = text
        .strip_prefix('(')
        .and_then(|rest| rest.strip_suffix(')'))
        .filter(|inner| {
            inner.chars().try_fold(0usize, |depth, ch| match ch {
                '(' => Some(depth + 1),
                ')' => depth.checked_sub(1),
                _ => Some(depth),
            }) == Some(0)
        });
    unwrapped.unwrap_or(text).trim().to_owned()
}

/// Conditional directive recognized on a logical line.
pub(super) enum ConditionalDirective<'a> {
    If(&'a str),
    ElseIf(&'a str),
    Else,
    EndIf,
}

/// Why a block skips a branch that follows the one it took: the taken
/// branch's condition holds. Nothing when an enclosing block skips the whole
/// block, or when no branch was decided.
fn taken_branch_skips(frame: &ConditionalFrame, parent_active: bool) -> Option<UnreadSourceReason> {
    if !parent_active || !frame.branch_taken {
        return None;
    }
    frame
        .taken_condition
        .clone()
        .map(|condition| UnreadSourceReason::ConditionalBranch {
            condition,
            holds: true,
        })
}

/// Recognize a conditional directive, returning the condition text for
/// `.if`/`.elseif`. Requires a clean token boundary so commands such as
/// `.ifx` are left to the normal (unknown-command) path.
pub(super) fn parse_conditional_directive(line: &str) -> Option<ConditionalDirective<'_>> {
    let trimmed = line.trim();

    let take = |keyword: &str| -> Option<&str> {
        let rest = trimmed.get(..keyword.len())?;
        if !rest.eq_ignore_ascii_case(keyword) {
            return None;
        }
        let tail = &trimmed[keyword.len()..];
        match tail.chars().next() {
            None => Some(""),
            Some(c) if c.is_whitespace() || c == '(' => Some(tail.trim()),
            _ => None,
        }
    };

    // Longest keywords first so `.elseif` is not consumed as `.else`.
    if let Some(cond) = take(".elseif") {
        return Some(ConditionalDirective::ElseIf(cond));
    }
    if let Some(rest) = take(".endif") {
        // Tolerate trailing text after `.endif` (some decks annotate the
        // closer, e.g. `.endif ; corners`); the block structure is what
        // matters here.
        let _ = rest;
        return Some(ConditionalDirective::EndIf);
    }
    if let Some(rest) = take(".else") {
        // `.else` takes no condition; tolerate trailing comment-free text
        // only if empty (anything else is likelier a typo than intent).
        return rest.is_empty().then_some(ConditionalDirective::Else);
    }
    if let Some(cond) = take(".if") {
        return Some(ConditionalDirective::If(cond));
    }
    None
}

impl ParseState {
    /// Whether the current position is inside a false conditional branch.
    pub(super) fn conditionals_suppress(&self) -> bool {
        self.conditional_stack.iter().any(|frame| !frame.active)
    }

    /// The open blocks that each instance decides, outermost first.
    pub(super) fn open_instance_blocks(&self) -> impl DoubleEndedIterator<Item = &InstanceBlock> {
        self.conditional_stack
            .iter()
            .filter_map(|frame| frame.instance_block.as_ref())
    }

    /// The innermost of [`Self::open_instance_blocks`].
    pub(super) fn open_instance_block(&self) -> Option<&InstanceBlock> {
        self.open_instance_blocks().next_back()
    }

    /// Leave the branch of the innermost block that ends at the directive
    /// `closed_at`, whether this pass skipped it or read it for the instances.
    fn close_branch(
        &mut self,
        closed_at: &NetlistSourceLocation,
        line_num: usize,
    ) -> Result<(), ParseError> {
        let Some(frame) = self.conditional_stack.last_mut() else {
            return Ok(());
        };
        frame.close_branch(closed_at, &mut self.unread_source);
        if frame.instance_block.is_some() && frame.active {
            let branch = self.close_instance_branch(closed_at, line_num)?;
            if let Some(block) = self
                .conditional_stack
                .last_mut()
                .and_then(|frame| frame.instance_block.as_mut())
            {
                block.branches.push(branch);
            }
        }
        Ok(())
    }

    /// Parameter scope for evaluating a condition: subcircuit-local when
    /// inside a `.subckt` body, global otherwise.
    pub(super) fn condition_scope(&self) -> &ParamContext {
        self.subckt_stack
            .last()
            .map(|frame| &frame.local_params)
            .unwrap_or(&self.params)
    }

    /// Apply one conditional directive to the stack.
    pub(super) fn apply_conditional_directive(
        &mut self,
        directive: ConditionalDirective<'_>,
        line_num: usize,
        origin: &NetlistSourceLocation,
        source_is_included: bool,
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        match directive {
            ConditionalDirective::If(condition) => {
                let parent_active = !self.conditionals_suppress();
                let decision = if parent_active {
                    self.decide(condition, line_num, origin, source_is_included, abort)?
                } else {
                    Decision::Holds(false)
                };
                let reader_condition = condition_text(condition);
                let (holds, instances) = match decision {
                    Decision::Holds(holds) => (Some(holds), None),
                    Decision::PerInstance(value) => (None, Some(value)),
                    Decision::Unresolved => (None, None),
                };
                let for_instances = instances.is_some();
                self.conditional_stack.push(ConditionalFrame {
                    active: parent_active && (holds == Some(true) || for_instances),
                    // Inside a suppressed region no branch may ever fire.
                    branch_taken: holds == Some(true) || !parent_active,
                    unresolved: holds.is_none() && !for_instances,
                    else_seen: false,
                    opened_at_line: line_num,
                    opened_at: origin.clone(),
                    opened_in_include: source_is_included,
                    branch_opened_at: origin.clone(),
                    skipped_because: (parent_active && holds == Some(false)).then(|| {
                        UnreadSourceReason::ConditionalBranch {
                            condition: reader_condition.clone(),
                            holds: false,
                        }
                    }),
                    taken_condition: (holds == Some(true)).then(|| reader_condition.clone()),
                    instance_block: instances.map(InstanceBlock::on),
                });
                if for_instances {
                    self.open_instance_branch(Some(reader_condition), origin);
                }
            }
            ConditionalDirective::ElseIf(condition) => {
                let parent_active = self
                    .conditional_stack
                    .split_last()
                    .map(|(_, below)| below.iter().all(|frame| frame.active))
                    .unwrap_or(true);
                let frame =
                    self.conditional_stack
                        .last_mut()
                        .ok_or_else(|| ParseError::Syntax {
                            line: line_num,
                            message: ".elseif without a matching .if".to_string(),
                        })?;
                if frame.else_seen {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: ".elseif after .else".to_string(),
                    }
                    .into());
                }
                self.close_branch(origin, line_num)?;
                let frame = self
                    .conditional_stack
                    .last_mut()
                    .expect("frame checked above");
                frame.branch_opened_at = origin.clone();
                if frame.branch_taken || frame.unresolved || !parent_active {
                    frame.active = false;
                    frame.skipped_because = taken_branch_skips(frame, parent_active);
                } else {
                    let decision =
                        self.decide_next(condition, line_num, origin, source_is_included, abort)?;
                    let frame = self
                        .conditional_stack
                        .last_mut()
                        .expect("frame checked above");
                    let reader_condition = condition_text(condition);
                    let holds = match &decision {
                        Decision::Holds(holds) => Some(*holds),
                        Decision::PerInstance(_) | Decision::Unresolved => None,
                    };
                    frame.branch_taken = holds == Some(true);
                    frame.unresolved = matches!(decision, Decision::Unresolved);
                    frame.skipped_because =
                        (holds == Some(false)).then(|| UnreadSourceReason::ConditionalBranch {
                            condition: reader_condition.clone(),
                            holds: false,
                        });
                    frame.taken_condition = (holds == Some(true)).then(|| reader_condition.clone());
                    let mut for_instances = false;
                    if let Decision::PerInstance(value) = decision {
                        frame
                            .instance_block
                            .get_or_insert_with(|| InstanceBlock::on(value));
                        for_instances = true;
                    }
                    frame.active = holds == Some(true) || for_instances;
                    if for_instances {
                        self.open_instance_branch(Some(reader_condition), origin);
                    } else if frame.active && frame.instance_block.is_some() {
                        // Whatever the conditions before it leave, this one
                        // holds for.
                        self.open_instance_branch(None, origin);
                    }
                }
            }
            ConditionalDirective::Else => {
                let parent_active = self
                    .conditional_stack
                    .split_last()
                    .map(|(_, below)| below.iter().all(|frame| frame.active))
                    .unwrap_or(true);
                let frame =
                    self.conditional_stack
                        .last_mut()
                        .ok_or_else(|| ParseError::Syntax {
                            line: line_num,
                            message: ".else without a matching .if".to_string(),
                        })?;
                if frame.else_seen {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: "duplicate .else".to_string(),
                    }
                    .into());
                }
                self.close_branch(origin, line_num)?;
                let frame = self
                    .conditional_stack
                    .last_mut()
                    .expect("frame checked above");
                frame.branch_opened_at = origin.clone();
                frame.else_seen = true;
                frame.active = parent_active && !frame.branch_taken && !frame.unresolved;
                frame.skipped_because = taken_branch_skips(frame, parent_active);
                frame.branch_taken = true;
                if frame.active && frame.instance_block.is_some() {
                    self.open_instance_branch(None, origin);
                }
            }
            ConditionalDirective::EndIf => {
                self.close_branch(origin, line_num)?;
                let frame = self
                    .conditional_stack
                    .pop()
                    .ok_or_else(|| ParseError::Syntax {
                        line: line_num,
                        message: ".endif without a matching .if".to_string(),
                    })?;
                if let Some(block) = frame.instance_block {
                    self.finish_instance_block(block);
                }
            }
        }
        Ok(())
    }

    /// Decide `condition`. One that cannot be decided in a branch of a block
    /// around it is left to the instances that take that branch.
    fn decide(
        &mut self,
        condition: &str,
        line_num: usize,
        origin: &NetlistSourceLocation,
        source_is_included: bool,
        abort: &dyn AbortSignal,
    ) -> Result<Decision, ParseWithAbortError> {
        match self.condition_decision(condition, line_num, abort) {
            Ok(decision) => return Ok(decision),
            Err(Undecided::Aborted) => return Err(ParseWithAbortError::Aborted),
            Err(Undecided::Refused(error)) => {
                self.leave_to_instances(error, line_num, origin, source_is_included)?;
            }
            Err(Undecided::Unevaluated(error)) => {
                if let Err(error) =
                    self.leave_to_instances(error, line_num, origin, source_is_included)
                {
                    self.temperature_options
                        .retain_card_error(error, line_num, origin);
                }
            }
        }
        Ok(Decision::Unresolved)
    }

    /// Decide the condition of an `.elseif`. When the instances choose from
    /// the branches before it, one that cannot be decided is left to those
    /// that reach it.
    fn decide_next(
        &mut self,
        condition: &str,
        line_num: usize,
        origin: &NetlistSourceLocation,
        source_is_included: bool,
        abort: &dyn AbortSignal,
    ) -> Result<Decision, ParseWithAbortError> {
        let block = self.conditional_stack.last();
        let Some(block) = block.and_then(|frame| frame.instance_block.as_ref()) else {
            return self.decide(condition, line_num, origin, source_is_included, abort);
        };
        match self.condition_decision(condition, line_num, abort) {
            Ok(decision) => Ok(decision),
            Err(Undecided::Aborted) => Err(ParseWithAbortError::Aborted),
            Err(Undecided::Refused(_) | Undecided::Unevaluated(_)) => {
                Ok(Decision::PerInstance(block.depends_on.clone()))
            }
        }
    }

    fn condition_decision(
        &self,
        condition: &str,
        line_num: usize,
        abort: &dyn AbortSignal,
    ) -> Result<Decision, Undecided> {
        let text = condition.trim();
        if text.is_empty() {
            return Err(ParseError::Syntax {
                line: line_num,
                message: ".if/.elseif requires a condition expression".to_string(),
            }
            .into());
        }
        let invalid = |error: crate::netlist::expr::ExprError| ParseError::Syntax {
            line: line_num,
            message: format!("invalid conditional expression '{text}': {error}"),
        };
        if let Some(value) = self.instance_value_read_by(text, abort)? {
            crate::netlist::expr::parse_expression(text).map_err(invalid)?;
            if let Some(machine) = &self.open_machine {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "an .if inside the .machine block opened at line {} is decided once for \
                         every instance, so it cannot depend on {value}. Write a whole .machine \
                         block in each branch instead.",
                        machine.opened_at()
                    ),
                }
                .into());
            }
            return Ok(Decision::PerInstance(value));
        }
        match crate::netlist::expr::eval_expression_complex_with_abort(
            text,
            self.condition_scope(),
            abort,
        ) {
            Ok(value) => Ok(Decision::Holds(value.re != 0.0)),
            Err(crate::netlist::expr::ExpressionEvaluationError::Aborted) => {
                Err(Undecided::Aborted)
            }
            Err(crate::netlist::expr::ExpressionEvaluationError::Expression(error)) => {
                Err(Undecided::Unevaluated(invalid(error)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unresolved_chains_emit_nothing_and_skip_later_condition_samples() {
        let mut state = ParseState::new();
        state.params.set_random_seed(37);
        let reference = state.params.isolated_random_clone();
        for (index, line) in [
            ".if (1/(TEMP-27))",
            ".param first=1",
            ".if missing",
            ".param nested=1",
            ".endif",
            ".elseif aunif(0,1)",
            ".param second=1",
            ".else",
            ".param third=1",
            ".endif",
        ]
        .into_iter()
        .enumerate()
        {
            process_line_gated(
                line,
                index + 2,
                &NetlistSourceLocation::in_memory(index + 2),
                &mut state,
                false,
                &NoAbort,
            )
            .unwrap();
        }
        assert!(state.conditional_stack.is_empty());
        for name in ["first", "nested", "second", "third"] {
            assert_eq!(state.params.get(name), None, "{name}");
        }
        let error = state.temperature_options.take_error().unwrap();
        assert!(error.to_string().contains("Division by zero"), "{error}");
        assert_eq!(
            eval_expression("aunif(0,1)", &state.params).unwrap(),
            eval_expression("aunif(0,1)", &reference).unwrap()
        );
    }
}
