//! A prior campaign is an index into immutable producer directories. An old
//! receipt is never rewritten as if its artifacts belonged to this attempt.
use super::{FILE, Job, Member, Record, SCHEMA, Status, canonical, invalid, read};
use crate::cli::{CliError, Config};
use rspice_vocabulary::product::ContentDigest;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Evidence {
    directory: PathBuf,
    producer_run_id: String,
    plan_digest: ContentDigest,
    summary_sha256: ContentDigest,
}

#[derive(Deserialize)]
struct Campaign {
    schema: String,
    schema_version: u32,
    manifest: PathBuf,
    directory: PathBuf,
    run_id: String,
    jobs: Vec<Record>,
    counts: Counts,
    accepted: bool,
    interrupted: bool,
}

#[derive(Deserialize)]
struct Counts {
    total: usize,
    passed: usize,
    failed: usize,
    reused: usize,
}

pub(super) fn load_prior(
    file: &Path,
    manifest: &Path,
    jobs: &[Job],
    config: &Config,
) -> Result<BTreeMap<String, Evidence>, CliError> {
    let prior: Campaign = serde_json::from_slice(&read(file, config)?)
        .map_err(|e| invalid(format!("invalid prior receipt: {e}")))?;
    let total = jobs.len();
    let failed = prior
        .jobs
        .iter()
        .filter(|r| r.status == Status::Failed)
        .count();
    let reused = prior
        .jobs
        .iter()
        .filter(|r| r.status == Status::Reused)
        .count();
    if prior.schema != SCHEMA
        || prior.schema_version != 1
        || prior.manifest != manifest
        || prior.run_id.is_empty()
        || prior.directory.join(FILE) != canonical(file)?
        || prior.jobs.len() != total
        || prior.counts.total != total
        || prior.counts.failed != failed
        || prior.counts.passed != total - failed
        || prior.counts.reused != reused
        || prior.accepted != (failed == 0 && !prior.interrupted)
    {
        return Err(invalid(
            "prior campaign has the wrong schema, path or job counts",
        ));
    }
    let mut expected = jobs
        .iter()
        .map(|job| job.id.as_str())
        .collect::<BTreeSet<_>>();
    let mut accepted = BTreeMap::new();
    for record in prior.jobs {
        if !expected.remove(record.id.as_str()) {
            return Err(invalid("prior job set is missing or duplicates a job"));
        }
        match (
            record.status,
            record.exit_code,
            record.message,
            record.evidence,
        ) {
            (Status::Failed, code, Some(_), None) if code != 0 => (),
            (Status::Passed | Status::Reused, 0, None, Some(proof))
                if proof.directory.file_name() == Some(record.id.as_ref())
                    && !proof.producer_run_id.is_empty()
                    && (record.status == Status::Reused
                        || proof.producer_run_id == prior.run_id
                            && proof.directory == prior.directory.join(&record.id)) =>
            {
                accepted.insert(record.id, proof);
            }
            _ => return Err(invalid(format!("contradictory receipt for {}", record.id))),
        }
    }
    Ok(accepted)
}

#[derive(Deserialize)]
struct Summary {
    schema: String,
    schema_version: u32,
    run_id: String,
    job_id: String,
    status: String,
    accepted: bool,
    raw_passed: bool,
    passed: bool,
    plan_digest: ContentDigest,
    counts: RunCounts,
    expected_checks: Expected,
    outputs: Vec<PathBuf>,
    artifact_digests: Vec<Artifact>,
}

#[derive(Deserialize)]
struct RunCounts {
    outputs: usize,
    runs: usize,
    passed_runs: usize,
    accepted_runs: usize,
    missing: usize,
}

#[derive(Deserialize)]
struct Expected {
    runs: usize,
}

#[derive(Deserialize)]
struct Artifact {
    path: PathBuf,
    sha256: ContentDigest,
}

fn check_abort() -> Result<(), CliError> {
    if crate::abort::reason().is_some() {
        return Err(super::super::cancellation_cli_error(None));
    }
    Ok(())
}

fn verify(artifact: &Artifact, limit: usize, buffer: &mut [u8]) -> Result<(), CliError> {
    let path = &artifact.path;
    if canonical(path)? != *path {
        return Err(invalid(format!("redirected result {}", path.display())));
    }
    let (file, bytes) = crate::input_file::open(path, limit).map_err(|e| e.into_cli_error(path))?;
    let mut stream = file.take((bytes as u64).saturating_add(1));
    let mut sha = Sha256::new();
    let mut read_bytes = 0;
    loop {
        check_abort()?;
        let count = stream
            .read(buffer)
            .map_err(|source| CliError::InputReadError {
                path: path.clone(),
                source,
            })?;
        if count == 0 {
            break;
        }
        read_bytes += count;
        sha.update(
            buffer
                .get(..count)
                .ok_or_else(|| invalid("invalid artifact read size"))?,
        );
    }
    if bytes == 0
        || bytes != read_bytes
        || ContentDigest::from_bytes(sha.finalize().into()) != artifact.sha256
    {
        return Err(invalid(format!("stale result {}", path.display())));
    }
    Ok(())
}

impl Member {
    // Invoked exactly once by the same preflight that would run this job.
    // Changing inputs recomputes a job. Missing evidence for an unchanged
    // success is a hard error, never a silent cache hit.
    pub(in crate::commands::run) fn restore(
        &self,
        digest: ContentDigest,
        config: &Config,
    ) -> Result<bool, CliError> {
        self.plan
            .set(digest)
            .map_err(|_| invalid("duplicate job plan"))?;
        let Some(prior) = &self.prior else {
            return Ok(false);
        };
        if prior.plan_digest != digest || env!("RSPICE_BUILD_COMMIT") == "unknown" {
            return Ok(false);
        }
        self.inspect(
            &prior.directory,
            &prior.producer_run_id,
            Some(prior.summary_sha256),
            config,
        )?;
        self.reused
            .set(())
            .map_err(|_| invalid("duplicate job restore"))?;
        Ok(true)
    }

    pub(super) fn evidence(&self, config: &Config) -> Result<Evidence, CliError> {
        if self.reused.get().is_some()
            && let Some(prior) = &self.prior
        {
            return Ok(prior.clone());
        }
        self.inspect(
            &self.directory,
            crate::observability::run_id(),
            None,
            config,
        )
    }

    fn inspect(
        &self,
        directory: &Path,
        run_id: &str,
        expected_hash: Option<ContentDigest>,
        config: &Config,
    ) -> Result<Evidence, CliError> {
        check_abort()?;
        let path = directory.join("summary.json");
        if canonical(&path)? != path {
            return Err(invalid("redirected job summary"));
        }
        let bytes = read(&path, config)?;
        let hash = ContentDigest::from_bytes(Sha256::digest(&bytes).into());
        if expected_hash.is_some_and(|expected| expected != hash) {
            return Err(invalid("stale job summary"));
        }
        let summary: Summary = serde_json::from_slice(&bytes)
            .map_err(|e| invalid(format!("invalid job summary: {e}")))?;
        let counts = summary.counts;
        if summary.schema != "rspice.run.summary"
            || summary.schema_version != super::super::RUN_SUMMARY_SCHEMA_VERSION
            || summary.job_id != self.id
            || summary.run_id != run_id
            || summary.status != "passed"
            || !summary.accepted
            || !summary.raw_passed
            || !summary.passed
            || Some(&summary.plan_digest) != self.plan.get()
            || counts.missing != 0
            || counts.runs == 0
            || counts.runs != summary.expected_checks.runs
            || counts.passed_runs != counts.runs
            || counts.accepted_runs != counts.runs
            || counts.outputs == 0
            || counts.outputs != summary.outputs.len()
            || counts.outputs != summary.artifact_digests.len()
        {
            return Err(invalid(
                "job summary does not certify a complete current success",
            ));
        }
        let mut expected = summary.outputs.into_iter().collect::<BTreeSet<_>>();
        let mut buffer = Vec::new();
        for artifact in summary.artifact_digests {
            if artifact.path.parent() != Some(directory)
                || !expected.remove(&artifact.path)
                || artifact.path == path
            {
                return Err(invalid("duplicate or unowned job artifact"));
            }
            // Fresh results were hashed in the write path. Only reused results
            // need another read, with bounded scratch shared by all its files.
            if expected_hash.is_some() {
                if buffer.is_empty() {
                    buffer.resize(64 * 1024, 0);
                }
                verify(
                    &artifact,
                    config.resources.max_external_data_bytes,
                    &mut buffer,
                )?;
            }
        }
        Ok(Evidence {
            directory: directory.into(),
            producer_run_id: run_id.into(),
            plan_digest: summary.plan_digest,
            summary_sha256: hash,
        })
    }
}
