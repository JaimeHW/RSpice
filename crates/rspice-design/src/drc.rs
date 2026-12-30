//! Design rule configuration, input mapping, and complete electrical reports.

mod checker;
mod extraction;
mod input;
mod net;
mod open_pins;
mod rule_deck;
mod rules;
mod source_loops;
mod types;
mod waivers;

pub use checker::{DrcChecker, DrcConfig, PinOrderChange};
#[cfg(any(test, feature = "test-support"))]
pub use extraction::extract_checked_design;
pub use extraction::{
    CheckReach, CheckReads, HIERARCHY_RULES, LIVE_RULES, append_unused_cellviews, check_reads,
    live_check_reads, run_check_of_cellview, run_check_with_hierarchy, run_live_check,
};
pub use input::{BrokenReference, ComponentInfo, ParameterRangeIssue, PinInfo, SettingFinding};
pub use open_pins::FindingRow;
pub use rule_deck::{DESIGN_RULE_DECK_SCHEMA_VERSION, DeckEditRefusal, DeckIssue, DesignRuleDeck};
pub use rules::{DrcFloor, DrcRule};
pub use types::{
    DrcLocation, DrcRelated, DrcRelation, DrcResult, DrcRuleCategory, DrcSeverity, DrcSummary,
    DrcViolation, DrcViolationType,
};
pub use waivers::{
    CheckWaivers, DRC_WAIVER_SCHEMA_VERSION, DrcWaiver, DrcWaivers, WaiverEditRefusal,
    location_key, waiver_site,
};

/// Whether the check has been told to stop; see [`crate::interrupt`]. A
/// check asks between rules, between cellviews and between the parts it
/// reads, and one that stops returns with [`DrcResult::completed`] false,
/// which nothing publishes.
fn stopped() -> bool {
    crate::interrupt::interrupted()
}
