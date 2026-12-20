//! LTspice stores the independent run coordinates in the adjacent log.
//! Capture only the assignments, never unrelated simulator transcripts.
use super::*;
use crate::commands::publish;
use rspice_core::io::ltspice_raw::{RawFile, ltspice_log_step_values};

pub(crate) struct StepLog {
    pub(super) labels: Vec<String>,
    max_bytes: usize,
}

fn labels(path: &Path, limit: usize) -> Result<Vec<String>, CliError> {
    let log = read_input_bytes_limited(path, limit)?;
    Ok(ltspice_log_step_values(&log)
        .into_iter()
        .map(|run| {
            run.into_iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect())
}

impl StepLog {
    pub(in crate::commands) fn read(
        path: &Path,
        file: &RawFile,
        limits: rspice_core::ResourceLimits,
    ) -> Result<Option<Self>, CliError> {
        if !file.plots.iter().any(|plot| plot.is_stepped()) {
            return Ok(None);
        }
        let max_bytes = limits.max_external_data_bytes;
        let log = path.with_extension("log");
        let labels = if log
            .try_exists()
            .map_err(|source| CliError::InputReadError {
                path: log.clone(),
                source,
            })? {
            labels(&log, max_bytes)?
        } else {
            Vec::new()
        };
        if !labels.is_empty() {
            for plot in file.plots.iter().filter(|plot| plot.is_stepped()) {
                if plot
                    .has_ordinal_axis()
                    .map_err(|error| raw_read_error(path, error))?
                {
                    continue;
                }
                if let Some(scale) = plot.waveforms.first() {
                    let runs = scale
                        .y
                        .iter()
                        .filter(|&value| Some(value) == scale.y.first())
                        .count();
                    if runs != labels.len() {
                        return Err(conversion_error(
                            path,
                            format!(
                                "stepped plot has {runs} runs but '{}' lists {} steps",
                                log.display(),
                                labels.len()
                            ),
                        ));
                    }
                }
            }
        }
        Ok(Some(Self { labels, max_bytes }))
    }

    /// Preserve a matching log, including its unrelated simulator output.
    /// Only create a missing companion, in the same transaction as the RAW.
    pub(in crate::commands) fn publish(
        &self,
        source: &Path,
        output: &Path,
        write: impl FnOnce(&mut dyn std::io::Write) -> Result<(), CliError>,
    ) -> Result<(), CliError> {
        let source_log = source.with_extension("log");
        let output_log = output.with_extension("log");
        publish::destinations::protect_sources(
            output,
            [source, source_log.as_path(), output_log.as_path()],
        )?;
        let exists = match std::fs::symlink_metadata(&output_log) {
            Ok(_) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(CliError::output_error(&output_log, error)),
        };
        if exists && labels(&output_log, self.max_bytes)? != self.labels {
            return Err(CliError::InvalidArgument {
                message: format!(
                    "stepped RAW destination has a conflicting companion log '{}'",
                    output_log.display()
                ),
                suggestion: Some(
                    "choose a fresh destination or one with the same step assignments".into(),
                ),
            });
        }
        let result = if exists || self.labels.is_empty() {
            publish::artifact(output, write)
        } else {
            publish::destinations::protect_sources(&output_log, [source, source_log.as_path()])?;
            publish::artifact_pair(
                &output_log,
                |writer| {
                    for assignment in &self.labels {
                        writeln!(writer, ".step {assignment}")
                            .map_err(|error| CliError::output_error(&output_log, error))?;
                    }
                    Ok(())
                },
                output,
                write,
            )
        };
        result.map_err(|error| crate::cli::map_atomic_output_error(output, error))
    }
}

#[test]
fn a_failed_second_write_does_not_publish_the_companion() {
    let dir = std::env::temp_dir().join(format!("rspice_raw_step_pair_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let output = dir.join("steps.raw");
    std::fs::write(&output, "old raw").unwrap();
    let log = StepLog {
        labels: vec!["r=1000".into()],
        max_bytes: 1024,
    };
    let result = log.publish(&dir.join("in.raw"), &output, |writer| {
        writer.write_all(b"partial").unwrap();
        Err(CliError::output_error(
            &output,
            std::io::ErrorKind::StorageFull.into(),
        ))
    });
    assert!(result.is_err());
    assert_eq!(std::fs::read_to_string(&output).unwrap(), "old raw");
    assert!(!output.with_extension("log").exists());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    std::fs::remove_file(output).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
