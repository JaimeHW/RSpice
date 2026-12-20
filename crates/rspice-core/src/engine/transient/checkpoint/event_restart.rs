//! A checkpoint at a device event may already propose the next tiny landing.
//! The restart after it still measures from the original interrupted step.
use super::*;
use crate::engine::transient::{EventRestart, VERILOGA_ROOT_STAGNATION_LANDINGS};

pub(super) fn validate(
    restart: EventRestart,
    time: Value,
    continuation: IntegrationContinuation,
) -> Result<(), String> {
    if !matches!(continuation, IntegrationContinuation::Proposed { .. })
        || time <= 0.0
        || !restart.approach_step.is_finite()
        || restart.approach_step <= 0.0
        || restart
            .root_bound
            .is_some_and(|end| !end.is_finite() || end <= time)
        || restart.stagnant_landings > VERILOGA_ROOT_STAGNATION_LANDINGS + 1
    {
        return Err(format!(
            "invalid checkpoint event restart at {time}: {restart:?}"
        ));
    }
    Ok(())
}

pub(super) fn write(out: &mut String, restart: EventRestart) {
    out.push_str(&format!(
        "event_restart {} {} {} {}\n",
        restart.approach_step,
        restart
            .root_bound
            .map_or_else(|| "none".to_owned(), |end| end.to_string()),
        restart.stagnant_landings,
        u8::from(restart.probe_at_landing),
    ));
}

pub(super) fn read(lines: &mut CheckpointLines<'_>) -> Result<EventRestart, String> {
    let line = lines.next().ok_or("missing event restart line")?;
    let mut fields = line.split_whitespace();
    let malformed = || "malformed event restart line".to_owned();
    let [
        Some("event_restart"),
        Some(step),
        Some(bound),
        Some(stagnant),
        Some(probe),
        None,
    ] = std::array::from_fn(|_| fields.next())
    else {
        return Err(malformed());
    };
    Ok(EventRestart {
        approach_step: step.parse().map_err(|_| malformed())?,
        root_bound: if bound == "none" {
            None
        } else {
            Some(bound.parse().map_err(|_| malformed())?)
        },
        stagnant_landings: stagnant.parse().map_err(|_| malformed())?,
        probe_at_landing: parse_checkpoint_bool(probe, "event restart probe")?,
    })
}
