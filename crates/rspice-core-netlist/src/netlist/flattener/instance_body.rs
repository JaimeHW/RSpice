//! What one instance reads of its subcircuit's body.

use std::borrow::Cow;

use super::super::BodyCards;
use super::super::expr::FunctionDef;
use crate::Value;

/// The parameters and functions a run of stretches defines, one definition
/// to a name in each list.
#[derive(Clone)]
pub(super) struct BodyValues<'a> {
    pub(super) params: Cow<'a, [(String, Value)]>,
    pub(super) expr_params: Cow<'a, [(String, String)]>,
    pub(super) string_params: Cow<'a, [(String, String)]>,
    pub(super) functions: Cow<'a, [FunctionDef]>,
}

impl<'a> BodyValues<'a> {
    pub(super) fn of(cards: &'a BodyCards) -> Self {
        Self {
            params: Cow::Borrowed(&cards.params),
            expr_params: Cow::Borrowed(&cards.expr_params),
            string_params: Cow::Borrowed(&cards.string_params),
            functions: Cow::Borrowed(&cards.functions),
        }
    }

    pub(super) fn parameter_names(&self) -> impl Iterator<Item = &String> {
        let texts = self.expr_params.iter().chain(self.string_params.iter());
        self.params
            .iter()
            .map(|(name, _)| name)
            .chain(texts.map(|(name, _)| name))
    }
}
