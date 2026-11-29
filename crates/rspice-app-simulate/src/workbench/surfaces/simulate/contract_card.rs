//! The line an analysis adds to the deck, in the notation a designer writes
//! it in, and the prerequisite choices its Uses row offers.

use super::*;

#[derive(Clone)]
pub(super) struct DependencyCandidate {
    pub(super) id: AnalysisInstanceId,
    pub(super) label: String,
}

/// The engine directive this draft contributes to the deck.
///
/// Read through [`crate::simulation::SimulationController::analysis_draft_directive`],
/// which is the same path the directive-parse ratchet proves parses. What the
/// operator reads here is therefore the statement the engine is actually
/// offered, not a re-spelling of it that happens to look like one.
///
/// Takes the two things it needs rather than the whole application: it has no
/// business reaching the schematic, the workspace or the documents, and saying
/// so in the signature is what keeps that true.
pub fn plan_statement_for(
    model: &Model,
    controller: &SimulationController,
    draft: &AnalysisDraft,
) -> Result<String, String> {
    controller.analysis_draft_directive(model, draft)
}

/// How far a re-parsed engineering spelling may sit from the number it was
/// made from before the statement keeps the number as written. The same
/// relative tolerance the netlist value hover and the models manager use.
const STATEMENT_ROUND_TRIP_TOLERANCE: f64 = 1e-12;

/// A directive in the notation a designer writes it in: `.tran 10n 1m`, not
/// `.tran 0.00000001 0.001`.
///
/// The card writer spells every number with `f64`'s own `Display`, so this
/// respells each numeric token — bare or after `KEY=` — with the deck spelling
/// [`crate::quantity::format_engineering_value`] gives (`Meg`, `u`), which is
/// what a SPICE parser reads back. A spelling that does not re-parse to the
/// same number keeps the digits as written. Integers below a million stay as
/// written too: those are counts (`.ac dec 10`, `.mc 1000`) as often as
/// quantities, and a count respelled `1k` reads as a quantity.
pub fn engineering_statement(statement: &str) -> String {
    statement
        .split(' ')
        .map(|token| match token.split_once('=') {
            Some((key, value)) => format!("{key}={}", engineering_token(value)),
            None => engineering_token(token),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn engineering_token(token: &str) -> String {
    let Ok(value) = token.parse::<f64>() else {
        return token.to_owned();
    };
    if !value.is_finite() || (value.fract() == 0.0 && value.abs() < 1e6) {
        return token.to_owned();
    }
    let spelled = crate::quantity::format_engineering_value(value);
    let round_trips = crate::quantity::parse_engineering_value(&spelled)
        .is_ok_and(|parsed| (parsed - value).abs() <= value.abs() * STATEMENT_ROUND_TRIP_TOLERANCE);
    if round_trips {
        spelled
    } else {
        token.to_owned()
    }
}
