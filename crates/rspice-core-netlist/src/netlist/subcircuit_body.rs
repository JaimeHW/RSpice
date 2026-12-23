//! The body of a subcircuit.

use super::expr::FunctionDef;
use super::{Element, InitialCondition, NodeSet};
use crate::Value;

/// The cards of a body.
#[derive(Debug, Clone, Default)]
pub struct BodyCards {
    pub elements: Vec<Element>,
    /// `.IC` hints.
    pub initial_conditions: Vec<InitialCondition>,
    pub node_sets: Vec<NodeSet>,
    /// `.PARAM` definitions with a value of their own.
    pub params: Vec<(String, Value)>,
    /// `.PARAM` definitions an instance evaluates.
    pub expr_params: Vec<(String, String)>,
    pub string_params: Vec<(String, String)>,
    /// `.FUNC` definitions.
    pub functions: Vec<FunctionDef>,
}

impl BodyCards {
    /// Every `.PARAM` name defined here.
    pub fn parameter_names(&self) -> impl Iterator<Item = &str> {
        let texts = self.expr_params.iter().chain(&self.string_params);
        self.params
            .iter()
            .map(|(name, _)| name.as_str())
            .chain(texts.map(|(name, _)| name.as_str()))
    }
}

/// The body of a subcircuit definition.
#[derive(Debug, Clone, Default)]
pub struct SubcircuitBody {
    first: BodyCards,
}

impl From<BodyCards> for SubcircuitBody {
    fn from(cards: BodyCards) -> Self {
        Self { first: cards }
    }
}

impl SubcircuitBody {
    /// The cards of the body, in the order written.
    pub fn cards(&self) -> impl Iterator<Item = &BodyCards> {
        self.scoped_cards("").into_iter().map(|(_, cards)| cards)
    }

    pub fn cards_mut(&mut self) -> impl Iterator<Item = &mut BodyCards> {
        self.scoped_cards_mut("")
            .into_iter()
            .map(|(_, cards)| cards)
    }

    /// The cards of a body that no `.if` block divides between instances.
    pub fn undivided(&self) -> Option<&BodyCards> {
        Some(&self.first)
    }

    /// The elements of the body, in the order written.
    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.cards().flat_map(|cards| &cards.elements)
    }

    pub fn elements_mut(&mut self) -> impl Iterator<Item = &mut Element> {
        self.cards_mut().flat_map(|cards| &mut cards.elements)
    }

    /// The cards of the body with the name their elements' origins are filed
    /// under.
    pub(crate) fn scoped_cards<'a>(&'a self, scope: &'a str) -> Vec<(&'a str, &'a BodyCards)> {
        vec![(scope, &self.first)]
    }

    pub(crate) fn scoped_cards_mut<'a>(
        &'a mut self,
        scope: &'a str,
    ) -> Vec<(&'a str, &'a mut BodyCards)> {
        vec![(scope, &mut self.first)]
    }

    /// The cards whose elements' origins are filed under `filed_under`, when
    /// this body, whose own are filed under `scope`, has any.
    pub(crate) fn cards_filed_under_mut<'a>(
        &'a mut self,
        scope: &'a str,
        filed_under: &str,
    ) -> Option<&'a mut BodyCards> {
        self.scoped_cards_mut(scope)
            .into_iter()
            .find(|(found, _)| found.eq_ignore_ascii_case(filed_under))
            .map(|(_, cards)| cards)
    }

    /// The cards the parser is adding to.
    pub(crate) fn open(&mut self) -> &mut BodyCards {
        &mut self.first
    }
}
