//! Synchronous dispatch for generated models embedded outside the simulation core.

use super::{
    AnalogEffectError, AnalogEffectJournal, AnalogTaskArgument, AnalogTaskEvent, AnalogTaskKind,
};

/// The first accepted request to stop this batch. A diagnostic level of zero
/// suppresses diagnostics, never the failure of a fatal request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GeneratedTermination {
    pub kind: AnalogTaskKind,
    pub diagnostic_level: u8,
    pub site: u32,
    pub time: f64,
}

/// Outcome of one accepted delivery. The embedding host must stop when
/// `termination` is present and retain failures across deliveries.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[must_use]
pub struct GeneratedTaskStatus {
    pub termination: Option<GeneratedTermination>,
    pub failed: bool,
}

impl GeneratedTaskStatus {
    /// RSpice batch exit code for this delivery. `$error` fails a check
    /// without stopping, and `$stop` requests successful batch termination.
    pub fn batch_exit_code(self) -> i32 {
        if self.failed { 3 } else { 0 }
    }
}

impl AnalogEffectJournal {
    /// Validate before consuming anything. Missing host support leaves the
    /// entire accepted sequence available for a later dispatch.
    pub fn dispatch_accepted(
        &mut self,
        instance: &str,
        model: &str,
        consume: Option<&mut dyn FnMut(AnalogTaskEvent<'_>)>,
    ) -> Result<GeneratedTaskStatus, AnalogEffectError> {
        let mut status = GeneratedTaskStatus::default();
        if self.accepted.is_empty() {
            return Ok(status);
        }
        let consume = consume.ok_or(AnalogEffectError::MissingTaskHost)?;
        for call in &self.accepted {
            match call.kind {
                AnalogTaskKind::Stop | AnalogTaskKind::Finish | AnalogTaskKind::Fatal => {
                    let Some(AnalogTaskArgument::Integer(level @ 0..=2)) = call.arguments.first()
                    else {
                        return Err(AnalogEffectError::InvalidArgument);
                    };
                    if status.termination.is_none() {
                        status.termination = Some(GeneratedTermination {
                            kind: call.kind,
                            diagnostic_level: *level as u8,
                            site: call.site,
                            time: call.time,
                        });
                        status.failed |= call.kind == AnalogTaskKind::Fatal;
                    }
                }
                AnalogTaskKind::Error => status.failed = true,
                _ => {}
            }
        }
        for call in self.drain_accepted() {
            consume(AnalogTaskEvent {
                instance,
                model,
                call,
                source: None,
                files: None,
            });
        }
        Ok(status)
    }
}
