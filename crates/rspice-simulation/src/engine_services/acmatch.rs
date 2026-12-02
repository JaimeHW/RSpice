//! Run one `.ACMATCH` card against a design.
//!
//! As for `.DCMATCH`, the card is not spelled here: the Studio writes one
//! line, the one the Analyses page shows, and this service reads it back
//! through `rspice-core`'s parser to obtain the card the engine runs. The
//! spreads come from the design's own `statistics` block; when it declares
//! none, the engine's refusal is followed by where a Studio project gets one.

use rspice_core::analysis::AcMatchResult;
use rspice_core::engine::Engine;
use rspice_core::netlist::{AcMatchCard, AnalysisCommand};

use super::{ServiceRunError, ServiceRunResult};
use crate::error::ensure_not_aborted;

/// What one `.ACMATCH` task produced, with the card it ran: the card's
/// limits explain a trimmed contributor list.
pub struct AcMismatchData {
    pub result: AcMatchResult,
    pub card: AcMatchCard,
}

/// What the Studio can do about a design that declares no statistics.
const STATISTICS_REMEDY: &str = " Attach a Spectre model library whose bound section declares one, \
                                 or include a Spectre file that does.";

/// Execute with the caller's source, cancellation, and resource policy.
pub fn run_ac_mismatch_analysis_with_context(
    netlist_text: &str,
    card_line: &str,
    context: super::ServiceContext<'_>,
) -> ServiceRunResult<AcMismatchData> {
    let abort = context.abort;
    ensure_not_aborted(abort)?;
    let card = studio_card(card_line, context)?;
    ensure_not_aborted(abort)?;

    let parsed = context.parse(netlist_text)?;
    let engine = Engine::try_new(context.engine_config(&parsed)).map_err(|error| {
        ServiceRunError::Failure(format!("Invalid AC mismatch numerical policy: {error}"))
    })?;
    let result = engine
        .run_ac_match_with_abort(&parsed, &card, abort)
        .map_err(
            |error| match ServiceRunError::from_core("AC mismatch analysis error", error) {
                ServiceRunError::Failure(message)
                    if parsed.spectre_statistics.variations.is_empty() =>
                {
                    ServiceRunError::Failure(format!("{message}{STATISTICS_REMEDY}"))
                }
                other => other,
            },
        )?;
    ensure_not_aborted(abort)?;
    Ok(AcMismatchData { result, card })
}

/// Read the one `.ACMATCH` card the Studio wrote, in a carrier deck of its
/// own, refusing anything that does not read back as exactly that card.
fn studio_card(
    card_line: &str,
    context: super::ServiceContext<'_>,
) -> ServiceRunResult<AcMatchCard> {
    let carrier = format!("RSpice AC mismatch card\n{}\n.end\n", card_line.trim());
    let context = super::ServiceContext {
        source_path: None,
        ..context
    };
    let refused = |detail: String| {
        ServiceRunError::Failure(format!(
            "the AC mismatch card the Studio wrote did not read back as one .ACMATCH card: \
             {detail}"
        ))
    };
    let parsed = context.parse(&carrier).map_err(|error| match error {
        ServiceRunError::Failure(message) => refused(message),
        typed => typed,
    })?;
    match parsed.analyses.as_slice() {
        [AnalysisCommand::AcMatch(card)] => Ok((**card).clone()),
        other => Err(refused(format!("`{card_line}` parsed as {other:?}"))),
    }
}
