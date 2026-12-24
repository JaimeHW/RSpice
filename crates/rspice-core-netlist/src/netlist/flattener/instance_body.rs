//! What one instance reads of its subcircuit's body.

use super::super::expr::{
    ExprError, ExpressionEvaluationError, eval_expression_complex_with_abort,
};
use super::super::subcircuit_body::{BodyBranch, ConditionalBlock, UnreadCard};
use super::super::{BodyCards, ParamContext, ParseError, ParseWithAbortError, SubcircuitDef};
use super::instance_scope::InstanceScope;
use crate::abort_signal::AbortSignal;

/// The cards of a body one instance has: those outside its `.if` blocks, and
/// those of the branches the instance takes.
pub(super) struct InstanceBody<'a> {
    /// Each stretch, in the order written, with the name its elements'
    /// origins are filed under.
    pub(super) cards: Vec<(&'a str, &'a BodyCards)>,
    pub(super) taken: Vec<&'a BodyBranch>,
    /// The instance's parameters over all of `cards`.
    pub(super) scope: ParamContext,
}

/// Works out an [`InstanceBody`], reading each condition once, with the
/// values the cards before it give the instance.
pub(super) struct BranchChooser<'a, 'b> {
    /// The instance's full name, for a condition it cannot decide.
    pub(super) instance: &'b str,
    pub(super) abort: &'b dyn AbortSignal,
    /// The instance's parameters over `cards`.
    pub(super) scope: InstanceScope<'a, 'b>,
    pub(super) cards: Vec<(&'a str, &'a BodyCards)>,
    pub(super) taken: Vec<&'a BodyBranch>,
    /// Where the card is told that refused the instance a branch.
    pub(super) unread: &'b mut Option<&'a UnreadCard>,
}

impl<'a> BranchChooser<'a, '_> {
    /// Read `blocks`, each with the cards after it.
    pub(super) fn choose(
        mut self,
        blocks: &'a [(ConditionalBlock, BodyCards)],
        filed_under: &'a str,
    ) -> Result<InstanceBody<'a>, ParseWithAbortError> {
        self.read(blocks, filed_under)?;
        Ok(InstanceBody {
            cards: self.cards,
            taken: self.taken,
            scope: self.scope.finish()?,
        })
    }

    fn read(
        &mut self,
        blocks: &'a [(ConditionalBlock, BodyCards)],
        filed_under: &'a str,
    ) -> Result<(), ParseWithAbortError> {
        for (block, after) in blocks {
            if let Some(branch) = self.branch_taken(block)? {
                if let Some(card) = &branch.unread {
                    *self.unread = Some(card);
                    return Err(card.refused_to(self.instance).into());
                }
                self.taken.push(branch);
                let (first, blocks) = branch.body.stretches();
                self.add(&branch.scope, first)?;
                self.read(blocks, &branch.scope)?;
            }
            self.add(filed_under, after)?;
        }
        Ok(())
    }

    fn add(
        &mut self,
        filed_under: &'a str,
        cards: &'a BodyCards,
    ) -> Result<(), ParseWithAbortError> {
        self.cards.push((filed_under, cards));
        self.scope.add(cards)
    }

    fn branch_taken(
        &self,
        block: &'a ConditionalBlock,
    ) -> Result<Option<&'a BodyBranch>, ParseWithAbortError> {
        for branch in &block.branches {
            let holds = match &branch.condition {
                Some(condition) => self.holds(condition, branch)?,
                None => true,
            };
            if holds {
                return Ok(Some(branch));
            }
        }
        Ok(None)
    }

    fn holds(&self, condition: &str, branch: &BodyBranch) -> Result<bool, ParseWithAbortError> {
        let scope = self.scope.so_far();
        let error = match eval_expression_complex_with_abort(condition, scope, self.abort) {
            Ok(value) => return Ok(value.re != 0.0),
            Err(ExpressionEvaluationError::Aborted) => return Err(ParseWithAbortError::Aborted),
            Err(ExpressionEvaluationError::Expression(error)) => error,
        };
        // A parameter whose own definition could not be evaluated is
        // undefined here because of what that definition reads.
        if let ExprError::UndefinedParam(name) = &error
            && let Some(cause) = self.scope.why_missing(name)
        {
            return Err(cause.into());
        }
        let origin = &branch.opened_at;
        Err(ParseError::Syntax {
            line: origin.line,
            message: format!(
                "{origin}: in subcircuit instance '{}', the .if condition '{condition}' cannot \
                 be evaluated: {error}",
                self.instance
            ),
        }
        .into())
    }
}

/// `error`, raised by the element `element` of the instance `instance`, said
/// in full when it is about a parameter only an `.if` branch the instance
/// does not take defines.
pub(super) fn name_untaken_definition(
    error: ParseWithAbortError,
    subckt: &SubcircuitDef,
    instance: &str,
    element: &str,
) -> ParseWithAbortError {
    let ParseWithAbortError::Parse(refusal) = &error else {
        return error;
    };
    let name = match refusal {
        ParseError::UndefinedParameter(name) => name,
        ParseError::UndefinedInstanceValue(value) => &value.missing,
        _ => return error,
    };
    let mut branches = subckt.body.branches().into_iter();
    let defined = branches.any(|branch| {
        let mut names = branch.body.cards().flat_map(BodyCards::parameter_names);
        names.any(|defined| defined.eq_ignore_ascii_case(name))
    });
    if !defined {
        return error;
    }
    ParseError::Syntax {
        line: 0,
        message: format!(
            "in subcircuit instance '{instance}', '{element}' reads the parameter {name}, which \
             only an .if branch this instance does not take defines"
        ),
    }
    .into()
}
