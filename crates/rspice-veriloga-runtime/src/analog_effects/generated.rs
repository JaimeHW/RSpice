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

use crate::{AnalogFileOpen, AnalogFileTable};
use std::sync::Arc;

/// Journal clones share an exact opaque host snapshot until the next write.
/// Identity means the same snapshot, independent of host serialization.
#[derive(Debug, Clone)]
pub(super) struct GeneratedFiles {
    table: Arc<Box<dyn AnalogFileTable>>,
    pub(super) pending: bool,
}

impl PartialEq for GeneratedFiles {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.table, &other.table) && self.pending == other.pending
    }
}

impl GeneratedFiles {
    pub(super) fn table_mut(&mut self) -> &mut (dyn AnalogFileTable + 'static) {
        Arc::make_mut(&mut self.table).as_mut()
    }
}

impl AnalogEffectJournal {
    /// Install one host per instance before initialization. Replacing a live
    /// table would silently invalidate descriptors already held by the model.
    pub fn set_generated_files(&mut self, table: Box<dyn AnalogFileTable>) -> Result<(), String> {
        if self.generated_files.is_some() || self.has_candidate() || !self.accepted.is_empty() {
            return Err("install the generated file table once, before initialization".into());
        }
        self.generated_files = Some(GeneratedFiles {
            table: Arc::new(table),
            pending: false,
        });
        Ok(())
    }

    pub fn take_generated_file_warnings(&mut self) -> Vec<String> {
        self.generated_files
            .as_mut()
            .map(|files| files.table_mut().take_warnings())
            .unwrap_or_default()
    }

    /// Observation loads need the same descriptor values as a real trial
    /// while preserving its candidate. Each load owns its private scratch.
    pub fn generated_open(
        &mut self,
        name: Option<&str>,
        mode: Option<&str>,
        record: bool,
        observation: &mut Option<Box<dyn AnalogFileTable>>,
    ) -> Result<f64, AnalogEffectError> {
        let name = name.ok_or(AnalogEffectError::InvalidArgument)?;
        let files = self
            .generated_files
            .as_mut()
            .ok_or(AnalogEffectError::MissingFileHost)?;
        let table = if record {
            if !files.pending {
                files.table_mut().begin_evaluation();
                files.pending = true;
            }
            files.table_mut()
        } else {
            observation
                .get_or_insert_with(|| {
                    let mut copy = files.table.clone_table();
                    copy.begin_evaluation();
                    copy
                })
                .as_mut()
        };
        Ok(match table.open(name, mode) {
            AnalogFileOpen::Opened(descriptor) => f64::from(descriptor as i32),
            AnalogFileOpen::Failed(_) => 0.,
        })
    }

    pub fn has_generated_files(&self) -> bool {
        self.generated_files.is_some()
    }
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
                kind if kind.writes_file() && !self.has_generated_files() => {
                    return Err(AnalogEffectError::MissingFileHost);
                }
                AnalogTaskKind::Error => status.failed = true,
                _ => {}
            }
        }
        self.accepted_bytes = 0;
        for call in self.accepted.drain(..) {
            let files = if call.kind.writes_file() {
                self.generated_files
                    .as_mut()
                    .map(|files| files.table_mut() as &mut dyn AnalogFileTable)
            } else {
                None
            };
            consume(AnalogTaskEvent {
                instance,
                model,
                call,
                source: None,
                files,
            });
        }
        Ok(status)
    }
}
