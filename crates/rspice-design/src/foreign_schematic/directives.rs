//! Where each directive card of a foreign drawing belongs in a project.
//!
//! A drawing's directive blocks are deck text. A project keeps the same
//! content in typed places: analyses in the simulation plan, constant
//! parameters as design variables, model and subcircuit text in a model
//! library of the project, and the files a deck includes as model libraries
//! bound in place. Each card is sorted here by the place it belongs. The
//! block itself stays on the sheet as the drawing lettered it either way.

use rspice_design_model::Point;

use super::ForeignDirective;
use crate::netlist_document::card_tokens;

/// The project place a directive card belongs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForeignCardRole {
    /// `.op`, `.tran`, `.ac`, `.dc`, `.noise`, `.tf`: an analysis of the plan.
    Analysis,
    /// `.param`: design variables, or model-library text for an expression.
    Parameter,
    /// `.options`: the plan's simulator options.
    Options,
    /// `.temp`: the plan's temperature.
    Temperature,
    /// `.step`: a sweep of the plan.
    Step,
    /// `.meas`: a measurement.
    Measurement,
    /// `.model`, `.func` and a whole `.subckt` … `.ends`: model-library text.
    ModelText,
    /// `.include` and `.lib`: a model file bound in place.
    Include,
    /// Read by the source program alone and meaningless to any other
    /// (`.backanno`, `.end`).
    SourceOnly,
    /// A whole `.control` … `.endc` block: an ngspice control script, which
    /// RSpice does not run.
    Control,
    /// Anything else, which stays on the sheet.
    Other,
}

/// One logical card of a directive block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignCard {
    /// Where the block holding the card was drawn.
    pub position: Point,
    pub role: ForeignCardRole,
    /// The card as written; a subcircuit is every line through its `.ends`.
    pub text: String,
    /// The card's words with continuation lines joined; for a subcircuit,
    /// those of its `.subckt` line.
    pub tokens: Vec<String>,
}

impl ForeignCard {
    /// The card's keyword, lower case (`.tran`).
    pub fn keyword(&self) -> String {
        self.tokens
            .first()
            .map(|word| word.to_ascii_lowercase())
            .unwrap_or_default()
    }
}

/// Every card of the drawing's directive blocks, in drawing order.
pub fn foreign_directive_cards(directives: &[ForeignDirective]) -> Vec<ForeignCard> {
    let mut cards = Vec::new();
    for directive in directives {
        push_block_cards(&mut cards, directive.position, &directive.text);
    }
    cards
}

/// The cards of one block of source text, in order.
pub(super) fn text_block_cards(text: &str) -> Vec<ForeignCard> {
    let mut cards = Vec::new();
    push_block_cards(&mut cards, Point::default(), text);
    cards
}

fn push_block_cards(cards: &mut Vec<ForeignCard>, position: Point, text: &str) {
    {
        let card = |role, text, tokens| ForeignCard {
            position,
            role,
            text,
            tokens,
        };
        let mut logical: Vec<(String, String)> = Vec::new();
        for line in text.lines() {
            // LTspice netlists a line written `..param` as `.param`.
            let line = match line.trim_start().strip_prefix('.') {
                Some(rest) if rest.starts_with('.') => rest,
                _ => line,
            };
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('*') || trimmed.starts_with(';') {
                continue;
            }
            match (trimmed.strip_prefix('+'), logical.last_mut()) {
                (Some(rest), Some((text, joined))) => {
                    text.push('\n');
                    text.push_str(line.trim_end());
                    joined.push(' ');
                    joined.push_str(rest);
                }
                _ => logical.push((line.trim_end().to_owned(), trimmed.to_owned())),
            }
        }
        let mut subcircuit: Option<(String, Vec<String>, usize)> = None;
        let mut control: Option<(String, Vec<String>)> = None;
        for (text, joined) in logical {
            let tokens = card_tokens(&joined);
            let keyword = tokens
                .first()
                .map(|word| word.to_ascii_lowercase())
                .unwrap_or_default();
            if let Some((body, _)) = control.as_mut() {
                body.push('\n');
                body.push_str(&text);
                if keyword == ".endc"
                    && let Some((body, tokens)) = control.take()
                {
                    cards.push(card(ForeignCardRole::Control, body, tokens));
                }
                continue;
            }
            if keyword == ".control" {
                control = Some((text, tokens));
                continue;
            }
            if let Some((body, _, depth)) = subcircuit.as_mut() {
                body.push('\n');
                body.push_str(&text);
                match keyword.as_str() {
                    ".subckt" => *depth += 1,
                    ".ends" => *depth -= 1,
                    _ => {}
                }
                if *depth == 0
                    && let Some((body, tokens, _)) = subcircuit.take()
                {
                    cards.push(card(ForeignCardRole::ModelText, body, tokens));
                }
                continue;
            }
            if keyword == ".subckt" {
                subcircuit = Some((text, tokens, 1));
                continue;
            }
            cards.push(card(role(&keyword), text, tokens));
        }
        // A subcircuit the block never closes is still the block's text; a
        // control script it never closes is still a control script.
        if let Some((body, tokens, _)) = subcircuit {
            cards.push(card(ForeignCardRole::Other, body, tokens));
        }
        if let Some((body, tokens)) = control {
            cards.push(card(ForeignCardRole::Control, body, tokens));
        }
    }
}

fn role(keyword: &str) -> ForeignCardRole {
    match keyword {
        ".op" | ".tran" | ".ac" | ".dc" | ".noise" | ".tf" => ForeignCardRole::Analysis,
        ".param" | ".params" => ForeignCardRole::Parameter,
        ".option" | ".options" | ".opt" => ForeignCardRole::Options,
        ".temp" => ForeignCardRole::Temperature,
        ".step" => ForeignCardRole::Step,
        ".meas" | ".measure" => ForeignCardRole::Measurement,
        ".model" | ".func" => ForeignCardRole::ModelText,
        ".include" | ".inc" | ".lib" => ForeignCardRole::Include,
        ".backanno" | ".end" => ForeignCardRole::SourceOnly,
        _ => ForeignCardRole::Other,
    }
}

/// The model names a drawing's own model text defines, lower case.
pub fn defined_model_names(cards: &[ForeignCard]) -> Vec<String> {
    cards
        .iter()
        .filter(|card| card.role == ForeignCardRole::ModelText)
        .filter_map(|card| match card.keyword().as_str() {
            ".model" | ".subckt" => card.tokens.get(1).map(|name| name.to_ascii_lowercase()),
            _ => None,
        })
        .collect()
}
