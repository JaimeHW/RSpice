//! Private strict-run handoff. The ordinary case JSON remains replayable.
//! The child writes the receipt to a separate inherited output handle, so
//! replacing or reusing the case file cannot accidentally satisfy this run.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;

use rspice_core::backends::{DigitalBackend, ExecutionBackends};
use serde::{Deserialize, Serialize};

use super::super::{
    case::CaseResult,
    dispatch::{self, CaseRequest},
    oracle,
};

fn digest(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn file_digest(path: &Path) -> Result<String, String> {
    let mut hasher = blake3::Hasher::new();
    let file = fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    hasher
        .update_reader(file)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(hasher.finalize().to_hex().to_string())
}

/// The executable, including its compiled-in feature selection. In particular
/// two different builds at one Git revision are not interchangeable.
fn executable() -> Result<String, String> {
    static BUILD: OnceLock<Result<String, String>> = OnceLock::new();
    BUILD
        .get_or_init(|| file_digest(&std::env::current_exe().map_err(|e| e.to_string())?))
        .clone()
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    run: String,
    design: String,
    variant: String,
    analysis: String,
    o5: bool,
    route: String,
    budget_s: u64,
    executable: String,
    requires_verilog_host: bool,
    icarus: Option<String>,
    quantities: Vec<(String, String)>,
    inputs: BTreeMap<PathBuf, String>,
}

impl Request {
    /// The parent computes this before launch and the case independently
    /// recomputes it from the arguments and files it actually received.
    fn capture(case: &CaseRequest<'_>, output: &Path) -> Result<Self, String> {
        let design = case.design;
        let variant = case.variant;
        let analysis = case.analysis;
        let mut paths = BTreeSet::from([
            design.dir.join("design.toml"),
            design.dir.join("tolerance.toml"),
            design.deck_path(variant, analysis),
        ]);
        if let Some(web) = case.worker {
            for name in [
                "simulation-worker.js",
                "wasm-loader.js",
                "pkg/rspice-ui-worker.js",
                "pkg/rspice-ui-worker_bg.wasm",
            ] {
                paths.insert(web.join(name));
            }
        }
        let mut quantities = Vec::new();
        let mut icarus = None;
        for q in design.quantities_for(variant, analysis) {
            quantities.push((q.id.clone(), q.oracle.clone()));
            if let Some(reference) = q.reference.as_ref().and_then(|r| r.for_variant(variant)) {
                let path = design.dir.join(reference);
                let events = path.with_extension("events.tsv");
                if events.is_file() {
                    paths.insert(events);
                }
                paths.insert(path);
            }
            match q.oracle.as_str() {
                "O5" => {
                    paths.insert(design.o5_path_for(variant, analysis));
                }
                "O3" if icarus.is_none() => {
                    use crate::suites::verilog::oracle::{VerilogEngine, detect};
                    let available = detect(VerilogEngine::Icarus);
                    let programs = available.tools().ok_or_else(|| {
                        format!(
                            "required Icarus O3 replay unavailable: {}",
                            available.diagnostic()
                        )
                    })?;
                    icarus = Some(programs.identity());
                    let root = design.o3_dir(variant);
                    let tb = root.join("tb.v");
                    let source =
                        fs::read_to_string(&tb).map_err(|e| format!("{}: {e}", tb.display()))?;
                    paths.insert(tb);
                    let listed = oracle::icarus::template_directive(&source, "rspice-o3-sources")
                        .unwrap_or_default();
                    paths.extend(listed.split_whitespace().map(|name| root.join(name)));
                }
                _ => {}
            }
        }
        let inputs = paths
            .into_iter()
            .map(|path| file_digest(&path).map(|hash| (path, hash)))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            run: output
                .parent()
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
                .ok_or("missing live-run identity")?
                .to_owned(),
            design: design.id().into(),
            variant: variant.into(),
            analysis: analysis.into(),
            o5: case.o5,
            route: case.route().token().into(),
            budget_s: case.budget.as_secs(),
            executable: executable()?,
            requires_verilog_host: super::requires_verilog_host(design, variant, analysis, case.o5),
            icarus,
            quantities,
            inputs,
        })
    }
}

/// Capture the prepared plan and the backends reported by each completed
/// task before the runner aggregates the observations of a sweep or family.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct DispatchEvidence {
    pub preparing: bool,
    /// The poll that returned each task's terminal result. This includes
    /// a failed task even when it could not report engine backends.
    pub observed: Vec<(usize, String, String, bool)>,
    pub source: String,
    pub snapshot: String,
    pub receipt: String,
    pub analyses: Vec<String>,
    pub completed: Vec<(usize, ExecutionBackends)>,
    dependencies: Vec<(PathBuf, String)>,
    data_files: Vec<(PathBuf, String)>,
}

impl DispatchEvidence {
    pub fn dependencies(&mut self, inputs: &[rspice_core::netlist::ResolvedIncludeDependency]) {
        self.dependencies.extend(inputs.iter().map(|input| {
            (
                input.resolved_path().to_owned(),
                digest(input.source().as_bytes()),
            )
        }));
    }

    pub fn data_files(&mut self, paths: Vec<PathBuf>) -> Result<(), String> {
        for path in paths {
            let hash = file_digest(&path)?;
            self.data_files.push((path, hash));
        }
        Ok(())
    }

    fn validate(&self, result: &CaseResult, requires_verilog_host: bool) -> Result<(), String> {
        // Combining reports keeps the first small-signal backend. Check each
        // task first so another task cannot hide a runtime fallback.
        let route = super::Route::from_token(&result.route).ok_or("unknown result route")?;
        for (index, backends) in &self.completed {
            if let Some(error) = super::super::classify::backend_mismatch(route, backends) {
                return Err(format!("task {index}: {error}"));
            }
        }
        if result.outcome != "completed" {
            return self.validate_inputs();
        }
        if self.preparing {
            return Err("completed while still in preparation".into());
        }
        let count = self.analyses.len();
        if self.source.is_empty()
            || self.snapshot.is_empty()
            || self.receipt.is_empty()
            || count == 0
            || self.analyses.iter().collect::<BTreeSet<_>>().len() != count
        {
            return Err("missing or duplicate prepared task identity".into());
        }
        let mut ran = vec![false; count];
        let mut observed = vec![false; count];
        for (index, label, route, ok) in &self.observed {
            if *index >= count
                || !ok
                || route != &result.route
                || std::mem::replace(&mut observed[*index], true)
            {
                return Err(format!(
                    "invalid terminal result for {label} at task {index}"
                ));
            }
            // The Fourier projection uses the solved orbit. It does not
            // perform a third independent circuit solve or report a backend.
            if label == "PSS Spectrum" {
                if *index != 2
                    || !result
                        .results
                        .get(1)
                        .is_some_and(|o| o.label == "PSS" && o.kind == "tran")
                    || !result
                        .results
                        .get(2)
                        .is_some_and(|o| o.label == *label && o.kind == "ac")
                    || !self
                        .observed
                        .iter()
                        .any(|(slot, name, ..)| *slot == 1 && name == "PSS")
                {
                    return Err("orphaned PSS spectrum".into());
                }
                ran[*index] = true;
            }
        }
        let mut merged = ExecutionBackends::default();
        for (index, backends) in &self.completed {
            if *index >= count || std::mem::replace(&mut ran[*index], true) {
                return Err(format!("unexpected or duplicate completed task {index}"));
            }
            if requires_verilog_host && !backends.digital.contains(&DigitalBackend::VerilogHost) {
                return Err(format!("missing digital Verilog host for task {index}"));
            }
            merged.merge(backends);
        }
        if let Some(missing) = ran
            .iter()
            .zip(observed)
            .position(|(ran, observed)| !ran || !observed)
        {
            return Err(format!("missing completed task {}", self.analyses[missing]));
        }
        if Some(&merged) != result.backends.as_ref() {
            return Err("task backend reports disagree with the case result".into());
        }
        self.validate_inputs()
    }

    fn validate_inputs(&self) -> Result<(), String> {
        for (path, hash) in &self.dependencies {
            let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let source = rspice_core::netlist::decode_source_bytes(&bytes)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            if digest(source.as_bytes()) != *hash {
                return Err(format!("changed sealed dependency {}", path.display()));
            }
        }
        for (path, hash) in &self.data_files {
            if file_digest(path)? != *hash {
                return Err(format!("changed data source {}", path.display()));
            }
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    request: Request,
    dispatch: DispatchEvidence,
    transfer_digest: String,
}

// Include the task identities and closure in the transfer check. A valid
// result JSON paired with a partial or altered receipt is not live evidence.
fn transfer_digest(
    request: &Request,
    dispatch: &DispatchEvidence,
    bytes: &[u8],
) -> Result<String, String> {
    let metadata = serde_json::to_vec(&(request, dispatch)).map_err(|e| e.to_string())?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(&(metadata.len() as u64).to_le_bytes());
    hasher.update(&metadata);
    hasher.update(bytes);
    Ok(hasher.finalize().to_hex().to_string())
}

/// The runner's internal `case --live` mode. Only a locally spawned child
/// can supply this receipt to a strict run.
pub fn run_live_case(case: &CaseRequest<'_>, output: &Path) -> Result<(), String> {
    let mut dispatch = DispatchEvidence::default();
    let result = dispatch::run_case_observed(case, Some(&mut dispatch));
    let bytes = serde_json::to_vec(&result).map_err(|e| e.to_string())?;
    let request = Request::capture(case, output)?;
    let receipt = Receipt {
        transfer_digest: transfer_digest(&request, &dispatch, &bytes)?,
        request,
        dispatch,
    };
    fs::write(output, bytes).map_err(|e| format!("{}: {e}", output.display()))?;
    serde_json::to_writer(std::io::stdout().lock(), &receipt).map_err(|e| e.to_string())
}

pub(super) struct Ticket {
    dir: tempfile::TempDir,
    request: Request,
    pub output: PathBuf,
}

impl Ticket {
    pub fn new(
        case: &CaseRequest<'_>,
        output: &Path,
        shard: Option<(usize, usize)>,
    ) -> Result<Self, String> {
        let (k, n) = shard.unwrap_or((1, 1));
        let dir = tempfile::Builder::new()
            .prefix(&format!("live-{k}-{n}-"))
            .rand_bytes(16)
            .tempdir_in(output.parent().ok_or("missing output directory")?)
            .map_err(|e| e.to_string())?;
        let output = dir.path().join("result.json");
        let request = Request::capture(case, &output)?;
        Ok(Self {
            dir,
            request,
            output,
        })
    }

    pub fn channel(&self) -> Result<Stdio, String> {
        fs::File::create_new(self.dir.path().join("receipt"))
            .map(Stdio::from)
            .map_err(|e| e.to_string())
    }

    pub fn read(&self) -> Result<CaseResult, String> {
        let path = self.dir.path().join("receipt");
        let receipt: Receipt = serde_json::from_slice(&fs::read(&path).map_err(|e| e.to_string())?)
            .map_err(|e| format!("invalid live receipt: {e}"))?;
        if receipt.request != self.request {
            return Err("stale or mismatched live request, build, inputs or references".into());
        }
        let bytes = fs::read(&self.output).map_err(|e| e.to_string())?;
        if receipt.transfer_digest != transfer_digest(&receipt.request, &receipt.dispatch, &bytes)?
        {
            return Err("altered live result or dispatch receipt".into());
        }
        let result = CaseResult::decode(&self.output, &bytes)?;
        if let Some(expected) = super::refusals::expected(
            &self.request.design,
            &self.request.variant,
            &self.request.analysis,
        ) && expected.check(&result).is_ok()
        {
            expected.verify_dispatch(
                &receipt.dispatch,
                &self.request.analysis,
                &self.request.route,
            )?;
        }
        receipt
            .dispatch
            .validate(&result, self.request.requires_verilog_host)?;
        Ok(result)
    }

    pub fn publish(self, destination: &Path) -> Result<(), String> {
        // Keep the original JSON format for --cases and later offline comparison.
        fs::rename(&self.output, destination).map_err(|e| e.to_string())?;
        fs::rename(
            self.dir.path().join("receipt"),
            destination.with_extension("receipt"),
        )
        .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn one_task() -> (CaseResult, DispatchEvidence) {
        let host = ExecutionBackends {
            digital: vec![DigitalBackend::VerilogHost],
            ..Default::default()
        };
        let mut result = CaseResult::new("interp", "simulation");
        result.backends = Some(host.clone());
        let evidence = DispatchEvidence {
            source: "source".into(),
            snapshot: "snapshot".into(),
            receipt: "receipt".into(),
            analyses: vec!["tran0".into()],
            completed: vec![(0, host)],
            observed: vec![(0, "Transient".into(), "interp".into(), true)],
            ..Default::default()
        };
        (result, evidence)
    }

    #[test]
    fn a_spectrum_needs_its_pss_and_cannot_supply_a_periodic_ac_task() {
        use crate::suites::mixed::case::Observation;
        use rspice_core::backends::AnalogBackend;
        let (mut case, mut proof) = one_task();
        proof.analyses.clear();
        proof.observed.clear();
        for (i, (label, kind)) in [
            ("DC Operating Point", "op"),
            ("PSS", "tran"),
            ("PSS Spectrum", "ac"),
            ("PAC", "ac"),
        ]
        .into_iter()
        .enumerate()
        {
            case.results.push(Observation {
                label: label.into(),
                kind: kind.into(),
                ..Default::default()
            });
            proof.analyses.push(label.into());
            proof
                .observed
                .push((i, label.into(), case.route.clone(), true));
        }
        let mut backend = case.backends.clone().unwrap();
        backend.small_signal = Some(AnalogBackend::Interpreter);
        case.backends = Some(backend.clone());
        proof.completed.push((1, backend.clone()));
        assert!(proof.validate(&case, true).unwrap_err().contains("PAC"));
        proof.completed.push((3, backend));
        proof.validate(&case, true).unwrap();
        case.results.swap(2, 3);
        assert!(
            proof
                .validate(&case, true)
                .unwrap_err()
                .contains("orphaned")
        );
        case.results.swap(2, 3);
        proof.completed[2].1.small_signal = Some(AnalogBackend::NativeJit);
        assert!(
            proof
                .validate(&case, true)
                .unwrap_err()
                .contains("task 3: route mismatch")
        );
        proof.completed.remove(1);
        proof.completed.remove(1);
        assert!(
            proof
                .validate(&case, true)
                .unwrap_err()
                .contains("missing completed task PSS")
        );
    }

    #[test]
    fn every_prepared_task_needs_its_own_completion_and_backend() {
        let (case, mut proof) = one_task();
        proof.analyses.push("tran1".into());
        proof
            .observed
            .push((1, "Transient".into(), "interp".into(), true));
        assert!(
            proof
                .validate(&case, true)
                .unwrap_err()
                .contains("missing completed")
        );
        proof.completed.push((0, ExecutionBackends::default()));
        assert!(
            proof
                .validate(&case, true)
                .unwrap_err()
                .contains("duplicate completed")
        );
        proof.completed[1].0 = 1;
        // The aggregate still reports the Verilog host from task zero.
        proof.validate(&case, false).unwrap();
        assert!(proof.validate(&case, true).unwrap_err().contains("task 1"));
        proof.completed[1].1 = case.backends.clone().unwrap();
        proof.completed.reverse();
        proof.validate(&case, true).unwrap();
        proof.analyses[1] = "tran0".into();
        assert!(
            proof
                .validate(&case, true)
                .unwrap_err()
                .contains("duplicate prepared")
        );
    }

    #[test]
    fn sealed_text_and_binary_inputs_are_checked_against_the_consumed_values() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("header.vh");
        let data = dir.path().join("data.vec");
        fs::write(&src, b"\xef\xbb\xbfwidth").unwrap();
        fs::write(&data, [1, 2, 3]).unwrap();
        let (case, mut proof) = one_task();
        proof.dependencies.push((src.clone(), digest(b"width")));
        proof.data_files(vec![data.clone()]).unwrap();
        proof.validate(&case, true).unwrap();
        fs::write(&data, [4, 5, 6]).unwrap();
        assert!(
            proof
                .validate(&case, true)
                .unwrap_err()
                .contains("data source")
        );
        fs::write(&src, b"depth").unwrap();
        assert!(
            proof
                .validate(&case, true)
                .unwrap_err()
                .contains("sealed dependency")
        );
    }

    #[test]
    fn only_the_requested_live_cell_can_publish_its_case_file() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("kept.json");
        let mut design = super::super::selected_designs(&["C8".into()])
            .unwrap()
            .remove(0);
        fs::create_dir(dir.path().join("deck")).unwrap();
        for name in ["design.toml", "tolerance.toml", "deck/sv.tran.cir"] {
            fs::copy(design.dir.join(name), dir.path().join(name)).unwrap();
        }
        design.dir = dir.path().to_owned();
        let request = CaseRequest {
            design: &design,
            variant: "sv",
            analysis: "tran",
            o5: false,
            budget: Duration::from_secs(10),
            worker: None,
        };
        let ticket = Ticket::new(&request, &out, Some((2, 3))).unwrap();
        let other = Ticket::new(&request, &out, Some((2, 3))).unwrap();
        assert!(ticket.request.run.starts_with("live-2-3-"));
        assert_ne!(ticket.request.run, other.request.run);
        let (case, dispatch) = one_task();
        let bytes = serde_json::to_vec(&case).unwrap();
        let fields = Request::capture(&request, &ticket.output).unwrap();
        let mut receipt = Receipt {
            transfer_digest: transfer_digest(&fields, &dispatch, &bytes).unwrap(),
            request: fields,
            dispatch,
        };
        fs::write(&ticket.output, &bytes).unwrap();
        let write = |r: &Receipt| {
            fs::write(
                ticket.dir.path().join("receipt"),
                serde_json::to_vec(r).unwrap(),
            )
            .unwrap()
        };
        let rejected = |r: &Receipt, expected: &str| {
            write(r);
            let error = ticket.read().unwrap_err();
            assert!(error.contains(expected), "{error}");
            assert!(!out.exists());
        };
        let original = receipt.request.run.clone();
        receipt.request.run = other.request.run;
        rejected(&receipt, "mismatched live request");
        receipt.request.run = original;
        receipt.request.executable.clear();
        rejected(&receipt, "mismatched live request");
        receipt.request.executable = executable().unwrap();
        receipt.request.analysis = "op".into();
        rejected(&receipt, "mismatched live request");
        receipt.request.analysis = "tran".into();
        receipt.dispatch.snapshot = "different snapshot".into();
        rejected(&receipt, "altered live result");
        receipt.dispatch.snapshot = "snapshot".into();
        let mut altered = bytes.clone();
        altered.push(b' '); // Still valid JSON, different producer bytes.
        fs::write(&ticket.output, &altered).unwrap();
        rejected(&receipt, "altered live result");
        fs::write(&ticket.output, &bytes).unwrap();
        write(&receipt);
        ticket.read().unwrap();
        fs::write(design.dir.join("tolerance.toml"), "different").unwrap();
        assert_ne!(
            ticket.request,
            Request::capture(&request, &ticket.output).unwrap()
        );
        ticket.publish(&out).unwrap();
        assert_eq!(fs::read(&out).unwrap(), bytes);
        assert!(out.with_extension("receipt").is_file());
    }
}
