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

const FILE_IMAGE_VERSION: f64 = 1.;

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
    /// Ask the host for a precise accepted snapshot. A descriptor that the
    /// host cannot reopen safely must fail before the checkpoint is written.
    pub fn generated_file_image(&self) -> Result<String, String> {
        if self.has_candidate() || !self.accepted.is_empty() {
            return Err("deliver all accepted tasks before saving the file table".into());
        }
        let files = self
            .generated_files
            .as_ref()
            .ok_or_else(|| AnalogEffectError::MissingFileHost.to_string())?;
        files.table.checkpoint()
    }

    /// File models only. The trailing count lets histories precede this
    /// versioned record. Four little-endian bytes per exact, finite lane.
    pub fn append_generated_file_image(out: &mut Vec<f64>, image: &str) {
        for chunk in image.as_bytes().chunks(4) {
            let mut bytes = [0; 4];
            bytes[..chunk.len()].copy_from_slice(chunk);
            out.push(f64::from(u32::from_le_bytes(bytes)));
        }
        out.push(image.len() as f64);
        out.push(FILE_IMAGE_VERSION);
    }

    /// The infallible catalog ABI can be called without preflight. Retain
    /// the refusal itself so no such capture can restore as a valid model.
    pub fn append_rejected_file_image(out: &mut Vec<f64>, reason: &str) {
        Self::append_generated_file_image(out, reason);
        *out.last_mut().expect("file image version") = -FILE_IMAGE_VERSION;
    }

    pub fn split_generated_file_image(lanes: &[f64]) -> Result<(&[f64], String), String> {
        let malformed = "invalid generated file table checkpoint";
        let [payload @ .., count, version] = lanes else {
            return Err(malformed.into());
        };
        if version.abs() != FILE_IMAGE_VERSION {
            return Err("unsupported generated file table checkpoint version".into());
        }
        let bytes = *count as usize;
        if *count != bytes as f64 {
            return Err(malformed.into());
        }
        let start = payload
            .len()
            .checked_sub(bytes.div_ceil(4))
            .ok_or(malformed)?;
        let (numeric, packed) = payload.split_at(start);
        let mut image = Vec::with_capacity(bytes);
        for &word in packed {
            if word != f64::from(word as u32) {
                return Err(malformed.into());
            }
            let raw = (word as u32).to_le_bytes();
            let used = (bytes - image.len()).min(4);
            if raw[used..].iter().any(|&b| b != 0) {
                return Err(malformed.into());
            }
            image.extend_from_slice(&raw[..used]);
        }
        let decoded = String::from_utf8(image).map_err(|_| malformed)?;
        if *version < 0. {
            return Err(format!("generated file checkpoint refused: {decoded}"));
        }
        Ok((numeric, decoded))
    }

    /// Restore a private copy, publishing the result only on success. This
    /// runs after validating numerical state, never from a shape probe.
    pub fn restore_generated_files(&mut self, image: &str) -> Result<(), String> {
        if self.has_candidate() || !self.accepted.is_empty() {
            return Err("cannot replace pending generated file activity".into());
        }
        let files = self
            .generated_files
            .as_mut()
            .ok_or_else(|| AnalogEffectError::MissingFileHost.to_string())?;
        let mut copy = files.table.clone_table();
        copy.restore(image)?;
        files.table = Arc::new(copy);
        Ok(())
    }

    /// Validate before consuming anything. Missing host support leaves the
    /// entire accepted sequence available for a later dispatch.
    pub fn dispatch_accepted(
        &mut self,
        instance: &str,
        model: &str,
        consume: Option<&mut dyn FnMut(AnalogTaskEvent<'_>)>,
    ) -> Result<GeneratedTaskStatus, AnalogEffectError> {
        self.dispatch_accepted_inside(instance, model, &[], consume)
    }

    /// [`Self::dispatch_accepted`] for a model whose module places others:
    /// `paths` gives the site of each call one of those makes, and that
    /// module's path below the instance.
    pub fn dispatch_accepted_inside(
        &mut self,
        instance: &str,
        model: &str,
        paths: &[(u32, &str)],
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
            let path = paths
                .iter()
                .find_map(|&(site, path)| (site == call.site).then_some(path));
            consume(AnalogTaskEvent {
                instance,
                path: path.unwrap_or_default(),
                model,
                call,
                source: None,
                files,
            });
        }
        Ok(status)
    }
}
