//! A bounded local campaign. A job is a normal preflight + run in a private
//! directory. The only shortcut is a verified match at the preflight boundary.
mod evidence;

use super::{RunArgs, effective_jobs, publish, stage_json};
use crate::cli::{
    CampaignArgs, Cli, CliError, Commands, Config, OutputFormat, map_atomic_output_error,
};
use crate::report::xml_escape;
use clap::Parser;
use evidence::Evidence;
use rspice_core::Netlist;
use rspice_vocabulary::product::ContentDigest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

const SCHEMA: &str = "rspice.campaign";
const FILE: &str = "campaign.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    jobs: Vec<Job>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    id: String,
    deck: PathBuf,
    #[serde(default)]
    includes: Vec<PathBuf>,
    #[serde(default)]
    defines: Vec<String>,
    seed: Option<u64>,
}

#[derive(Debug)]
pub(crate) struct Member {
    pub(super) id: String,
    directory: PathBuf,
    prior: Option<Evidence>,
    plan: OnceLock<ContentDigest>,
    reused: OnceLock<()>,
}

// No nested job workers or per-job deadlines. One handler and the aggregate
// completion latch own this command's cancellation. The per-job scope tags
// machine diagnostics and limits exceptional disk-full store receipts.
thread_local! {
    static MEMBER: RefCell<Option<Arc<Member>>> = const { RefCell::new(None) };
}

struct Scope(Option<Arc<Member>>);
impl Drop for Scope {
    fn drop(&mut self) {
        MEMBER.with(|current| current.replace(self.0.take()));
    }
}

pub(crate) fn attach_job(fields: &mut serde_json::Map<String, Value>) {
    MEMBER.with_borrow(|current| {
        if let Some(member) = current {
            fields.insert("job_id".into(), json!(member.id));
        }
    });
}

pub(super) fn owns(path: &Path) -> bool {
    MEMBER.with_borrow(|current| {
        current
            .as_ref()
            .is_none_or(|m| path.starts_with(&m.directory))
    })
}

pub(super) fn check_deck(deck: &Netlist) -> Result<(), CliError> {
    if deck.control_script.is_some()
        || !deck.veriloga_includes.is_empty()
        || !deck.bias_files.saves.is_empty()
        || !deck.wave_files.is_empty()
        || deck.options.restart.is_some()
        || deck
            .options
            .add_resistors
            .as_ref()
            .is_some_and(|r| !r.is_empty())
    {
        return Err(rspice_core::SimulationError::UnsupportedCapability(Box::new(
            rspice_core::UnsupportedCapabilityError::new(
                "campaign.external_effects",
                "campaign jobs cannot isolate external HDL, scripts, restart or deck-directed writes. Use rspice run for this deck",
            ),
        )).into());
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> CliError {
    CliError::parse_error(format!("campaign: {}", message.into()))
}

fn read(path: &Path, config: &Config) -> Result<Vec<u8>, CliError> {
    crate::input_file::read(path, config.resources.max_external_data_bytes)
        .map_err(|e| e.into_cli_error(path))
}

fn canonical(path: &Path) -> Result<PathBuf, CliError> {
    let result = path
        .canonicalize()
        .map_err(|source| CliError::InputReadError {
            path: path.into(),
            source,
        })?;
    if result.to_str().is_none() {
        return Err(invalid("paths must round-trip through JSON"));
    }
    Ok(result)
}

// Restrict output names to one portable, case-insensitively unique component.
// No dots, path separators, Windows drive/stream syntax or device names.
fn valid_id(id: &str) -> bool {
    let upper = id.to_ascii_uppercase();
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && !matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !matches!(
            upper.as_bytes(),
            [b'C', b'O', b'M', b'0'..=b'9'] | [b'L', b'P', b'T', b'0'..=b'9']
        )
}

impl Manifest {
    fn load(path: &Path, config: &Config) -> Result<Self, CliError> {
        let bytes = read(path, config)?;
        let manifest: Self = toml::from_str(
            std::str::from_utf8(&bytes).map_err(|_| invalid("expected UTF-8 TOML"))?,
        )
        .map_err(|e| invalid(e.message()))?;
        if manifest.schema_version != 1 || manifest.jobs.is_empty() {
            return Err(invalid(
                "expected schema_version = 1 and one or more [[jobs]]",
            ));
        }
        rspice_core::ResourceLimitError::ensure(
            rspice_core::ResourceKind::BatchRuns,
            manifest.jobs.len(),
            config.resources.max_batch_runs,
        )
        .map_err(|source| CliError::ResourceLimit {
            path: path.into(),
            source,
        })?;
        let mut names = BTreeSet::new();
        for job in &manifest.jobs {
            if !valid_id(&job.id) || !names.insert(job.id.to_ascii_uppercase()) {
                return Err(invalid(format!("invalid or duplicate job ID {:?}", job.id)));
            }
            if job.deck.as_os_str().is_empty() || crate::commands::is_stdin(&job.deck) {
                return Err(invalid(format!("job {} requires a deck file", job.id)));
            }
        }
        Ok(manifest)
    }
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Status {
    Passed,
    Reused,
    Failed,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    id: String,
    status: Status,
    exit_code: u8,
    message: Option<String>,
    evidence: Option<Evidence>,
}

struct Outcome {
    record: Record,
    error: Option<CliError>,
}

impl Member {
    pub(super) fn check_source(&self, path: &Path) -> Result<(), CliError> {
        let root = self
            .directory
            .parent()
            .ok_or_else(|| invalid("missing campaign root"))?;
        if path.starts_with(root) {
            return Err(invalid(format!(
                "a job cannot read campaign output {}",
                path.display()
            )));
        }
        Ok(())
    }

    pub(super) fn output_name(&self, path: &Path) -> Result<String, CliError> {
        path.strip_prefix(&self.directory)
            .ok()
            .filter(|relative| {
                relative
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
            })
            .and_then(Path::to_str)
            .map(|s| s.replace('\\', "/"))
            .ok_or_else(|| {
                invalid(format!(
                    "output outside private job directory: {}",
                    path.display()
                ))
            })
    }
}

fn run_job(
    job: &Job,
    args: &RunArgs,
    config: &Config,
    parent: &Path,
    root: &Path,
    prior: Option<Evidence>,
) -> Outcome {
    let member = Arc::new(Member {
        id: job.id.clone(),
        directory: root.join(&job.id),
        prior,
        plan: OnceLock::new(),
        reused: OnceLock::new(),
    });
    let _scope = Scope(MEMBER.with(|slot| slot.replace(Some(member.clone()))));
    let run = || {
        if crate::abort::reason().is_some() {
            return Err(super::cancellation_cli_error(None));
        }
        std::fs::create_dir(&member.directory)
            .map_err(|e| CliError::output_error(&member.directory, e))?;
        let mut args = args.clone();
        args.input = parent.join(&job.deck);
        args.output = Some(member.directory.join("result.json"));
        args.summary = Some(member.directory.join("summary.json"));
        args.netlist_options.defines.clone_from(&job.defines);
        args.netlist_options.includes = job.includes.iter().map(|p| parent.join(p)).collect();
        args.seed = job.seed;
        args.warnings = Default::default();
        args.campaign = Some(member.clone());
        rspice_core::engine::with_loop_abort(&crate::abort::ProcessAbort, || {
            super::execute(args, config, false, true)
        })?;
        member.evidence(config)
    };
    let mut record = Record {
        id: job.id.clone(),
        status: Status::Failed,
        exit_code: 0,
        message: None,
        evidence: None,
    };
    let error = match run() {
        Ok(proof) => {
            record.status = if member.reused.get().is_some() {
                Status::Reused
            } else {
                Status::Passed
            };
            record.evidence = Some(proof);
            None
        }
        Err(error) => {
            record.exit_code = error.exit_code() as u8;
            record.message = Some(error.to_string());
            Some(error)
        }
    };
    Outcome { record, error }
}

fn write_junit(
    w: &mut dyn std::io::Write,
    records: &[Record],
    failed: usize,
) -> std::io::Result<()> {
    let total = records.len();
    writeln!(
        w,
        r#"<testsuite name="rspice.campaign" tests="{total}" failures="{failed}">"#
    )?;
    writeln!(
        w,
        r#"  <properties><property name="run_id" value="{}"/></properties>"#,
        xml_escape(crate::observability::run_id())
    )?;
    for record in records {
        writeln!(
            w,
            r#"  <testcase classname="campaign" name="{}">"#,
            xml_escape(&record.id)
        )?;
        if let Some(error) = &record.message {
            writeln!(
                w,
                r#"    <failure message="{}" type="exit-{}"/>"#,
                xml_escape(error),
                record.exit_code
            )?;
        } else if record.status == Status::Reused {
            writeln!(w, "    <system-out>reused verified result</system-out>")?;
        }
        writeln!(w, "  </testcase>")?;
    }
    writeln!(w, "</testsuite>")
}

fn publish_results(
    root: &Path,
    path: &Path,
    workers: usize,
    records: &[Record],
    quiet: bool,
    interrupted: bool,
) -> Result<(), CliError> {
    let total = records.len();
    let failed = records
        .iter()
        .filter(|r| r.status == Status::Failed)
        .count();
    let reused = records
        .iter()
        .filter(|r| r.status == Status::Reused)
        .count();
    let transaction = publish::begin()?;
    let xml = root.join("junit.xml");
    publish::artifact(&xml, |w| {
        write_junit(w, records, failed).map_err(|e| CliError::output_error(&xml, e))
    })
    .map_err(|e| map_atomic_output_error(&xml, e))?;
    let receipt = crate::observability::envelope(
        SCHEMA,
        json!({
            "manifest":path, "directory":root,"workers":workers, "jobs":records,
            "accepted":failed==0 && !interrupted, "interrupted":interrupted,
            "counts":{"total":total,"failed":failed,"passed":total-failed,"reused":reused}
        }),
    );
    let summary = root.join(FILE);
    stage_json(&summary, receipt)?;
    transaction.commit_reports(|| {
        if !quiet {
            crate::console::line(format_args!(
                "Campaign {total} jobs, {failed} failed, {reused} reused. {}",
                summary.display()
            ))?;
        }
        Ok(())
    })
}

pub(crate) fn execute(args: CampaignArgs, config: &Config, quiet: bool) -> Result<(), CliError> {
    crate::abort::install_interrupt_handler();
    let path = canonical(&args.manifest)?;
    let parent = path
        .parent()
        .ok_or_else(|| invalid("missing manifest directory"))?;
    let manifest = Manifest::load(&path, config)?;
    let jobs = manifest.jobs;
    let workers = effective_jobs(args.jobs, jobs.len(), config.resources.max_parallel_workers)?;
    let prior = match args.retry {
        Some(file) => evidence::load_prior(&file, &path, &jobs, config)?,
        None => BTreeMap::new(),
    };
    // Use the ordinary isolated run defaults, without parsing any manifest
    // values as flags. Clone the template with fresh per-run sinks for each job.
    let Commands::Run(mut template) = Cli::try_parse_from(["rspice", "run", "deck.cir"])
        .map_err(|error| CliError::InternalError {
            message: error.to_string(),
        })?
        .command
    else {
        return Err(CliError::InternalError {
            message: "missing run defaults".into(),
        });
    };
    template.format = Some(OutputFormat::Json);
    template.no_store = true;
    let mut config = config.clone();
    config.resources.max_parallel_workers = 1;
    let root = args.out_dir;
    if let Some(parent) = root.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| CliError::output_error(parent, e))?;
    }
    std::fs::create_dir(&root).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => CliError::InvalidArgument {
            message: format!("campaign output {} already exists", root.display()),
            suggestion: Some("choose a new --out-dir, including when using --retry".into()),
        },
        _ => CliError::output_error(&root, e),
    })?;
    let root = canonical(&root)?;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .stack_size(8 * 1024 * 1024)
        .build()
        .map_err(|e| CliError::InternalError {
            message: format!("campaign worker pool: {e}"),
        })?;
    // One dispatcher per worker. Nested solver joins cannot steal a pending
    // job onto the stack of a running one. Slots retain manifest order.
    let next = AtomicUsize::new(0);
    let outcomes: Vec<_> = jobs.iter().map(|job| (job, OnceLock::new())).collect();
    pool.broadcast(|_| {
        while let Some((job, slot)) = outcomes.get(next.fetch_add(1, Ordering::Relaxed)) {
            slot.get_or_init(|| {
                run_job(
                    job,
                    &template,
                    &config,
                    parent,
                    &root,
                    prior.get(&job.id).cloned(),
                )
            });
        }
    });
    let interrupted = crate::abort::finish().is_some();
    let mut failure = interrupted.then_some(CliError::Interrupted);
    let mut records = Vec::with_capacity(outcomes.len());
    for (_, slot) in outcomes {
        let outcome = slot.into_inner().ok_or_else(|| CliError::InternalError {
            message: "missing campaign outcome".into(),
        })?;
        if failure.is_none()
            && let Some(error) = outcome.error
        {
            failure = Some(CliError::reported(
                format!("campaign job {}: {error}", outcome.record.id),
                Some(error.details()),
            ));
        }
        records.push(outcome.record);
    }
    if let Err(error) = publish_results(&root, &path, workers, &records, quiet, interrupted) {
        return Err(CliError::publication_failure(failure, error, &[]));
    }
    failure.map_or(Ok(()), Err)
}
