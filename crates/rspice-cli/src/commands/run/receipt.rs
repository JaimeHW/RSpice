//! A run receipt comes from preflight's concrete netlists and reservations.
//! The solver never needs to materialize a coordinate again for reporting.
use super::*;
use publish::destinations::{Inventory, Role, SourceStamp};
use rspice_core::abort_signal::AbortSignal;
use rspice_vocabulary::{canonical::CanonicalWriter, product::ContentDigest};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;

fn abort(args: &RunArgs) -> Result<(), CliError> {
    if crate::abort::ProcessAbort.is_aborted() {
        Err(cancellation_cli_error(args.timeout))
    } else {
        Ok(())
    }
}

pub(super) fn worker_count(
    args: &RunArgs,
    outer: usize,
    limits: rspice_core::ResourceLimits,
) -> Result<usize, CliError> {
    if outer > 1 || args.corners.is_none() {
        Ok(outer)
    } else {
        effective_jobs(
            args.jobs,
            corners::names(args, limits)?.len(),
            limits.max_parallel_workers,
        )
    }
}

/// Preserve numeric type, sorted object keys and array order. This shares
/// the study's length-prefixed, domain-separated encoding. Neither JSON
/// whitespace nor the process ID, temporary path or clock enter it.
fn encode(writer: &mut CanonicalWriter, value: &Value) {
    match value {
        Value::Null => writer.u8(0),
        Value::Bool(flag) => {
            writer.u8(1);
            writer.bool(*flag);
        }
        Value::Number(number) => {
            writer.u8(2);
            writer.string(&number.to_string());
        }
        Value::String(text) => {
            writer.u8(3);
            writer.string(text);
        }
        Value::Array(values) => {
            writer.u8(4);
            writer.sequence(values.len());
            for value in values {
                encode(writer, value);
            }
        }
        Value::Object(fields) => {
            writer.u8(5);
            writer.sequence(fields.len());
            let mut keys = fields.keys().collect::<Vec<_>>();
            keys.sort_unstable();
            for key in keys {
                writer.string(key);
                encode(writer, &fields[key]);
            }
        }
    }
}
fn digest(domain: &str, value: &Value) -> ContentDigest {
    let mut writer = CanonicalWriter::new(domain);
    encode(&mut writer, value);
    writer.finish()
}

pub(super) struct Plan {
    pub(super) artifacts: Vec<Value>,
    pub(super) digest: ContentDigest,
    metadata: Value,
    expected: Value,
    outputs: Vec<Value>,
    runs: Vec<Value>,
}

impl Plan {
    pub(super) fn evaluation_identity(&self) -> ContentDigest {
        let mut writer = CanonicalWriter::new("rspice.cli.mc.voltage/v1");
        writer.string(env!("RSPICE_BUILD_COMMIT"));
        writer.string(env!("RSPICE_BUILD_TARGET"));
        writer.string(env!("RSPICE_BUILD_PROFILE"));
        writer.string(&matrix_solver());
        encode(&mut writer, &self.metadata["features"]);
        encode(&mut writer, &self.metadata["dependencies"]);
        writer.finish()
    }

    pub(super) fn bind_batch(&mut self, batch: &mc_batch::Batch) {
        self.metadata["monte_carlo_checkpoint"] = batch.provenance();
        let mut writer = CanonicalWriter::new("rspice.cli.mc.plan/v1");
        writer.digest(self.digest);
        encode(&mut writer, &self.metadata["monte_carlo_checkpoint"]);
        self.digest = writer.finish();
    }

    pub(super) fn attach(self, json: &mut Value) {
        json["plan_digest"] = json!(self.digest);
        json["artifact_digests"] = Value::Array(self.artifacts);
        json["reproducibility"] = self.metadata;
        json["expected_checks"] = self.expected;
    }
}

#[derive(Default)]
pub(super) struct Collector {
    source_root: Option<Root>,
    runs: Vec<Value>,
    identities: Vec<ContentDigest>,
    parsed: BTreeMap<PathBuf, ContentDigest>,
    settings: BTreeMap<ContentDigest, Value>,
    dynamic: BTreeSet<&'static str>,
    assertions: usize,
    measurements: usize,
    targets: usize,
    efficiency: usize,
    analyses: usize,
    aggregate_alternative: bool,
}

fn report_name(args: &RunArgs, label: Option<&str>) -> String {
    let mut name = args
        .input
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|stem| *stem != "-")
        .unwrap_or("stdin")
        .to_owned();
    if let Some(label) = label {
        name.push_str(&format!(" [{label}]"));
    }
    if let Some(corner) = &args.selected_corner {
        name.push_str(&format!(" [corner {corner}]"));
    }
    name
}

fn settings(
    source_root: &Root,
    args: &RunArgs,
    config: &Config,
    deck: &Netlist,
    coordinate: Option<&RunCoordinate>,
) -> Value {
    let effective = deck::build_sim_config(args, config, deck);
    let conv = &effective.convergence_config;
    let policy = effective.resolved_numerical_policy();
    let transient = effective.resolved_transient_numerical_policy();
    let relative_origin = |specific: Option<f64>, name: &'static str| {
        if specific.is_some() {
            name
        } else if args.reltol.is_some() {
            "command_line"
        } else if deck.options.reltol.is_some() {
            "deck"
        } else {
            "solver_or_configuration"
        }
    };
    let overlay = deck.ast_overlay();
    let profile_origin = if args.netlist_options.spice_dialect.is_some() {
        "command_line"
    } else if overlay
        .profile_declarations
        .iter()
        .any(|declaration| declaration.root)
    {
        "deck"
    } else {
        "default"
    };
    let declarations = overlay
        .profile_declarations
        .iter()
        .map(|declaration| {
            let location = &declaration.origin;
            json!({
                "profile": declaration.profile.name(),
                "root": declaration.root,
                "file": location.path.as_deref().map(|path| source_root.name(path)),
                "line": location.line,
            })
        })
        .collect::<Vec<_>>();
    let mut seeds = Vec::new();
    if let Some(runs) = args.monte_carlo {
        seeds.push(json!({"trials":runs,"seed":args.seed.unwrap_or(1),"first_trial":args.mc_start.unwrap_or(0)}));
    } else if requested_mode_name(args).is_none() && deck.control_script.is_none() {
        for analysis in &deck.analyses {
            if let AnalysisCommand::MonteCarlo(mc) = analysis {
                let root = args.seed.or(mc.seed).unwrap_or(1);
                let seed = coordinate.map_or(root, |point| {
                    rspice_core::execution::monte_carlo_seed_at_coordinate(root, point.stable_id())
                });
                seeds.push(json!({"trials":mc.runs,"root_seed":root,"seed":seed,"first_trial":mc.first_trial}));
            }
        }
    }
    let temp_source = if args.temp.is_some() {
        "command_line"
    } else if coordinate.is_some_and(|point| {
        point
            .assignments()
            .iter()
            .any(|a| a.kind() == AxisKind::Temperature)
    }) {
        "axis"
    } else if deck.options.temp.is_some() && !deck.ast_overlay().used_default_temperature {
        "deck"
    } else if config.temperature_supplied {
        "configuration"
    } else {
        "default"
    };
    json!({
        "dialect":format!("{:?}",effective.spice_dialect),
        "input_profile":{
            "name":overlay.input_profile.name(),
            "rule_version":1,
            "origin":profile_origin,
            "declarations":declarations,
            "source_simulator":deck.options.source_simulator.map(|s|format!("{s:?}")),
            "statistics":format!("{:?}",deck.params.statistical_mode()),
        },
        "temperature_c":effective.temperature-273.15,"temperature_source":temp_source,
        "numerics":{
            "policy":{
                "matrix":format!("{:?}",policy.matrix),
                "nonlinear":format!("{:?}",policy.nonlinear),
                "timestep":format!("{:?}",policy.timestep),
                "periodic":format!("{:?}",policy.periodic),
            },
            "transient":{
                "timestep":format!("{:?}",transient.timestep),
                "nonlinear":format!("{:?}",transient.nonlinear),
                "lte_reference":format!("{:?}",effective.resolved_transient_lte_reference()),
                "lte_reltol":effective.resolved_transient_lte_reltol(),
                "lte_reltol_origin":relative_origin(deck.options.timeint_reltol, "timeint"),
                "lte_abstol":effective.resolved_transient_lte_abstol(),
                "newton_reltol":effective.resolved_transient_nonlinear_reltol(),
                "newton_reltol_origin":relative_origin(deck.options.nonlin_transient_reltol, "nonlin_tran"),
                "newton_abstol":effective.resolved_transient_nonlinear_abstol(),
                "delmax":effective.transient_timeint_max_timestep,
                "min_steps_between_breakpoints":effective.effective_transient_min_steps_between_breakpoints(),
                "error_control":format!("{:?}",effective.transient_error_control),
            },
            "diode_constants":format!("{:?}",effective.diode_constants),
            "gp_constants":format!("{:?}",effective.gp_constants),
            "xyce_tff_step_sampling":effective.xyce_tff_step_sampling,
            "classic_mos_model":format!("{:?}",effective.classic_mos_model),
            "noise_reference":format!("{:?}",effective.noise_reference),
            "mos_noise_model":format!("{:?}",effective.mos_noise_model),
            "max_iterations":effective.max_iterations,"transient_max_iterations":effective.transient_max_iterations,
            "dc_transfer_max_iterations":effective.dc_transfer_max_iterations,
            "min_timestep":effective.min_timestep,"max_timestep":effective.max_timestep,
            "integration_method":format!("{:?}",effective.integration_method),
            "trtol":effective.resolved_transient_trtol(),"event_flux_abstol":effective.transient_event_flux_abstol,
            "abstol":effective.tolerance,"reltol":conv.voltage_reltol,"residual_reltol":conv.residual_reltol,
            "voltage_abstol":conv.voltage_abstol,"current_abstol":conv.current_abstol,"charge_abstol":conv.charge_abstol,
            "gmin_initial":conv.gmin_initial,"pivot_tolerance":effective.matrix_pivot_tolerance,
            "matrix_solver":effective.matrix_solver.map_or_else(matrix_solver, |backend|format!("{backend:?}").to_ascii_lowercase()),
            "absolute_pivot_tolerance":effective.matrix_absolute_pivot_tolerance,
        },
        "seeds":{"deck":deck.options.seed,"monte_carlo":seeds,"hdl":effective.hdl.seed},
        "hdl":{"delay_select":format!("{:?}",effective.hdl.delay_select),
            "event_rounding":format!("{:?}", effective.hdl.foreign_event_tick),
            "path_delays":effective.hdl.path_delays,"timing_checks":effective.hdl.timing_checks,
            "unrestricted_io":effective.hdl.unrestricted_io,
            "plusargs_count":effective.hdl.plusargs.len(),
            "plusargs_digest":digest("rspice.cli.plusargs/v1",&json!(effective.hdl.plusargs))},
        "models":deck.models.iter().map(|model|json!({"name":rspice_core::netlist::name_without_branches(&model.name),"type":model.model_type})).collect::<Vec<_>>()
    })
}

fn text_digest(args: &RunArgs, text: &str) -> Result<ContentDigest, CliError> {
    let mut sha = Sha256::new();
    for part in text.as_bytes().chunks(64 * 1024) {
        abort(args)?;
        sha.update(part);
    }
    Ok(ContentDigest::from_bytes(sha.finalize().into()))
}

impl Collector {
    /// Source replay shares these snapshots. Hash each file once per parsed
    /// variant, never once per STEP coordinate or repeated library selection.
    pub(super) fn sources(&mut self, deck: &Netlist, args: &RunArgs) -> Result<(), CliError> {
        let mut observed = BTreeSet::new();
        for dependency in deck.resolved_includes() {
            abort(args)?;
            let path = dependency.resolved_path();
            if !observed.insert(path) {
                continue;
            }
            let hash = text_digest(args, dependency.source())?;
            if self
                .parsed
                .insert(path.to_owned(), hash)
                .is_some_and(|previous| previous != hash)
            {
                return Err(CliError::InputReadError {
                    path: path.to_owned(),
                    source: std::io::Error::other("source changed between variants"),
                });
            }
        }
        Ok(())
    }

    pub(super) fn capture(
        &mut self,
        deck: &Netlist,
        args: &RunArgs,
        config: &Config,
        label: Option<&str>,
        coordinate: Option<&RunCoordinate>,
        identities: impl Iterator<Item = AnalysisInstanceId>,
    ) -> Result<(), CliError> {
        abort(args)?;
        if args.dry_run {
            args.warnings.netlist(deck, true);
        }
        if self.source_root.is_none() {
            self.source_root = Some(Root::new(&args.input)?);
        }
        let source_root = self
            .source_root
            .as_ref()
            .expect("source root initialized above");
        let settings = settings(source_root, args, config, deck, coordinate);
        let key = digest("rspice.cli.settings/v1", &settings);
        self.settings.entry(key).or_insert(settings);
        let mode = requested_mode_name(args).filter(|mode| *mode != "--corners");
        if !deck.veriloga_includes.is_empty() {
            self.dynamic
                .insert("HDL system tasks, file I/O and runtime diagnostics");
        }
        if deck.control_script.is_some() {
            self.dynamic
                .insert("control flow, datasets, checks and files");
        }
        let mut analyses = Vec::new();
        let mut ids = identities;
        let mut four = 0;
        if deck.control_script.is_none() || mode.is_some() {
            for card in analyses_in_execution_order(deck) {
                let tag = naming::analysis_output_tag(card).unwrap_or("four");
                let id = if tag == "four" {
                    four += 1;
                    format!("four-{four:03}")
                } else {
                    ids.next()
                        .ok_or_else(|| CliError::InternalError {
                            message: "analysis has no preflight identity".into(),
                        })?
                        .tag()
                };
                analyses.push(self.analysis(deck, args, tag, &id, mode.is_none())?);
            }
            if analyses.is_empty() {
                analyses.push(self.analysis(deck, args, "op", "op-001", mode.is_none())?);
                if coordinate.is_some_and(|point| point.assignments().len() == 1) {
                    self.aggregate_alternative = true;
                    self.dynamic.insert(
                        "implicit OP aggregate or per-coordinate files depend on solved schemas",
                    );
                }
            }
            if let Some(mode) = mode {
                analyses.push(self.analysis(deck, args, mode, mode, true)?);
            }
        }
        let axes = coordinate
            .into_iter()
            .flat_map(|p| p.assignments())
            .map(|assignment| {
                let value = match assignment.value() {
                    RunAxisValue::Numeric(value) => json!(value),
                    RunAxisValue::DataRow(bindings) => json!(
                        bindings
                            .iter()
                            .map(|binding| json!({"name":binding.name(),"value":binding.value()}))
                            .collect::<Vec<_>>()
                    ),
                    RunAxisValue::AlterVariant { label, .. } => json!(label),
                };
                json!({"name":assignment.name(),"index":assignment.value_index(),"value":value})
            })
            .collect::<Vec<_>>();
        let run = json!({
            "name":report_name(args,label),"corner":args.selected_corner,
            "coordinate":coordinate.map(|point|point.stable_id().to_string()),"axes":axes,
            "settings_id":key,"analyses":analyses,
        });
        self.identities.push(digest("rspice.cli.run/v1", &run));
        if args.dry_run {
            self.runs.push(run);
        }
        Ok(())
    }

    fn analysis(
        &mut self,
        deck: &Netlist,
        args: &RunArgs,
        kind: &str,
        id: &str,
        active: bool,
    ) -> Result<Value, CliError> {
        abort(args)?;
        if !active {
            return Ok(json!({"id":id,"kind":kind,"status":"inapplicable"}));
        }
        let mut measurements = Vec::new();
        for statement in crate::checks::required_measurements(deck, kind) {
            let continuous = statement.analysis.ends_with("_CONT");
            if continuous {
                self.dynamic.insert("continuous measurement record counts");
            }
            let name = args.selected_corner.as_ref().map_or_else(
                || statement.name.clone(),
                |corner| format!("{corner}:{}", statement.name),
            );
            self.targets += usize::from(statement.goal.is_some() || statement.fail_value.is_some());
            measurements.push(json!({"name":name,"goal":statement.goal,"tolerance":statement.tolerance,"fail_value":statement.fail_value,"continuous":continuous}));
        }
        let assertions = crate::checks::required_assertions(deck, kind)
            .into_iter()
            .map(|card| card.name.as_str())
            .collect::<Vec<_>>();
        let efficiency = kind == "tran"
            && (deck.options.efficiency.requested() || deck.options.steady_state.requested);
        self.assertions = self.assertions.saturating_add(assertions.len());
        self.measurements = self.measurements.saturating_add(measurements.len());
        self.efficiency += usize::from(efficiency);
        self.analyses += 1;
        Ok(
            json!({"id":id,"kind":kind,"status":"planned","measurements":measurements,"assertions":assertions,"efficiency":efficiency}),
        )
    }

    pub(super) fn finish(
        self,
        args: &RunArgs,
        config: &Config,
        outer: usize,
        runs: usize,
        source: &str,
        mut inventory: Inventory,
    ) -> Result<Plan, CliError> {
        abort(args)?;
        if runs != self.identities.len() {
            return Err(CliError::InternalError {
                message: "coordinate inventory and execution plan disagree".into(),
            });
        }
        let workers = worker_count(args, outer, config.resources.limits())?;
        let expected = json!({"runs":runs,"analyses":self.analyses,"assertions":self.assertions,"measurements":self.measurements,
            "measurement_targets":self.targets,"efficiency":self.efficiency,
            "total":self.assertions.saturating_add(self.measurements).saturating_add(self.efficiency)});
        let root = match self.source_root {
            Some(root) => root,
            None => Root::new(&args.input)?,
        };
        let dependencies =
            root.dependencies(args, config, inventory.sources, self.parsed, source)?;
        let files = config
            .source_paths()
            .map(|path| root.name(path))
            .collect::<BTreeSet<_>>();
        let format = args.format.map_or_else(
            || config.output.format.clone(),
            |format| format!("{format:?}").to_ascii_lowercase(),
        );
        let execution = json!({"requested_jobs":args.jobs,"workers":workers,"parallel":workers>1});
        let output = json!({"format":format,"compress":args.compress||config.simulation.compress_waveforms,
            "compression_tolerance":args.compress_tol.unwrap_or(config.simulation.compression_tolerance),
            "hb_two_sided":args.hb_two_sided,
            "deck_output_dir":args.deck_output_dir.as_deref().map(|path|root.name(path)),
            "replace_deck_files":args.replace_deck_files,
            "xyce_output_dir":args.xyce_output_dir.as_deref().map(|path|root.name(path)),
            "expand_buses":args.expand_buses,"no_store":args.no_store,"hdl_output_bytes":args.hdl_output_bytes,
            "report_format":args.report_format.map(|f|format!("{f:?}")),"meas_format":args.meas_format.map(|f|format!("{f:?}"))});
        let mut metadata = json!({
            "algorithm":"sha256","input":root.name(&args.input),"version":env!("CARGO_PKG_VERSION"),
            "features":{"generated_veriloga_catalog":cfg!(feature="generated-veriloga-catalog")},
            "dependencies":dependencies,"execution":execution,"output":output,"timeout_secs":args.timeout,
            "waivers":{"allow_failed_meas":args.allow_failed_meas,"allow_nonfinite":args.allow_nonfinite},
            "resource_limits":resource_limits_summary(config.resources.limits()),
            "configuration":{"isolated":config.isolated,"shipped_limits":config.resources.shipped_limits,
                "files":files,"environment":environment(config),"defaults":config.simulation,
                "precedence":["built_in","configuration_files","environment","deck","command_line"]},
            "overrides":overrides(args,&root),"dynamic_work":self.dynamic
        });
        metadata["settings"] = Value::Object(
            self.settings
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect(),
        );
        if stdout_table(args) {
            inventory.outputs.insert("-".into(), Role::RESULT);
        }
        if let Some(path) = args.checkpoint.as_ref().or(args.mc_checkpoint.as_ref()) {
            inventory.outputs.insert(path.to_owned(), Role::CHECKPOINT);
        }
        let mut normalized = Vec::new();
        let mut outputs = Vec::new();
        if let Some(member) = &args.campaign {
            metadata["campaign"] = json!({
                "job_id":member.id, "deck":args.input,
                "commit":env!("RSPICE_BUILD_COMMIT"), "target":env!("RSPICE_BUILD_TARGET"),
                "profile":env!("RSPICE_BUILD_PROFILE")
            });
        }
        for (path, role) in inventory.outputs {
            let name = match &args.campaign {
                Some(member) => member.output_name(&path)?,
                None => root.name(&path),
            };
            normalized.push((name, role.to_string()));
            let conditional = matches!(role, Role::TRANSCRIPT | Role::STORE | Role::STORE_LOCK)
                || (role == Role::RESULT && self.aggregate_alternative);
            outputs.push(json!({"path":path.display().to_string(),"role":role.to_string(),"conditional":conditional}));
        }
        normalized.sort_unstable();
        let mut canonical = CanonicalWriter::new("rspice.cli.plan/v1");
        // The receipt retains an explicit native request, but the execution
        // identity must agree with the same policy obtained by default.
        // The resolved per-axis policies are already part of settings.
        let native_request = (args.solver_policy == Some(crate::cli::SolverPolicyArg::Rspice))
            .then(|| metadata["overrides"]["solver_policy"].take());
        encode(&mut canonical, &metadata);
        if let Some(request) = native_request {
            metadata["overrides"]["solver_policy"] = request;
        }
        encode(&mut canonical, &expected);
        encode(&mut canonical, &json!(normalized));
        canonical.sequence(self.identities.len());
        for key in self.identities {
            canonical.digest(key);
        }
        Ok(Plan {
            artifacts: Vec::new(),
            digest: canonical.finish(),
            metadata,
            expected,
            outputs,
            runs: self.runs,
        })
    }
}

fn overrides(args: &RunArgs, root: &Root) -> Value {
    let simulation = json!({
        "temperature_c":args.temp,"tran_stop":args.tran_stop,"max_iterations":args.maxiter,
        "abstol":args.abstol,"reltol":args.reltol,"residual_reltol":args.residual_reltol,
        "min_step":args.min_step,"max_step":args.max_step,"convergence":args.convergence,
        "integration_method":args.integration_method,"trtol":args.trtol,"gmin":args.gmin,
        "voltage_abstol":args.voltage_abstol,"current_abstol":args.current_abstol,
        "charge_abstol":args.charge_abstol,"event_flux_abstol":args.event_flux_abstol,
        "hdl_delay_select":args.hdl_delay_select.map(|value|format!("{value:?}")),
        "hdl_path_delays":args.hdl_path_delays,"hdl_timing_checks":args.hdl_timing_checks,
        "hdl_run_dir":args.hdl_run_dir.as_deref().map(|p|root.name(p)),
    });
    let analysis = json!({
        "pss_freq":args.pss_freq,"pss_harmonics":args.pss_harmonics,"pss_tstab":args.pss_tstab,
        "hb_freq":args.hb_freq,"hb_harmonics":args.hb_harmonics,
        "pz_input":args.pz_input,"pz_output":args.pz_output,"pz_transfer":args.pz_transfer.map(|v|format!("{v:?}")),
        "sens_output":args.sens_output,"sens_param":args.sens_param,"sens_value":args.sens_value,
        "sparam":args.sparam,"sparam_z0":args.sparam_z0,
        "seed":args.seed,"monte_carlo":args.monte_carlo,"mc_distribution":args.mc_distribution,
        "mc_spread":args.mc_spread,"mc_params":args.mc_params
    });
    json!({
        "parameters":args.netlist_options.defines,
        "spice_dialect":args.netlist_options.spice_dialect.map(|v|format!("{v:?}")),
        "solver_policy":args.solver_policy.map(|v|format!("{v:?}")),
        "redefined_params":args.netlist_options.redefined_params.map(|v|format!("{v:?}")),
        "includes":args.netlist_options.includes.iter().map(|p|root.name(p)).collect::<Vec<_>>(),
        "saves":args.saves,"simulation":simulation,"analysis":analysis
    })
}

fn matrix_solver() -> String {
    match std::env::var("RSPICE_SOLVER") {
        Ok(value) if value.eq_ignore_ascii_case("klu") => "klu",
        Ok(value) if value.eq_ignore_ascii_case("faer") => "faer",
        _ => "auto",
    }
    .into()
}

fn environment(config: &Config) -> Vec<String> {
    if config.isolated {
        return Vec::new();
    }
    // Only settings read by the application. Never enumerate unrelated
    // environment names or copy raw values into either JSON surface.
    let mut names = [
        "RSPICE_TEMPERATURE",
        "RSPICE_INCLUDE_PATH",
        "RSPICE_LIBRARY_PATH",
        "RSPICE_OUTPUT_FORMAT",
        "RSPICE_SHIPPED_LIMITS",
        "RSPICE_SOLVER",
        "NGSPICE_INPUT_DIR",
        "RAYON_NUM_THREADS",
    ]
    .into_iter()
    .filter(|name| std::env::var_os(name).is_some())
    .map(String::from)
    .collect::<Vec<_>>();
    if let Value::Object(limits) = resource_limits_summary(config.resources.limits()) {
        for key in limits.keys() {
            let name = format!("RSPICE_{}", key.to_ascii_uppercase());
            if std::env::var_os(&name).is_some() {
                names.push(name);
            }
        }
    }
    names.sort_unstable();
    names
}

struct Root {
    bases: Vec<(PathBuf, PathBuf)>,
}
impl Root {
    fn new(input: &Path) -> Result<Self, CliError> {
        let directory = std::path::absolute(input)
            .map_err(|source| CliError::InputReadError {
                path: input.to_owned(),
                source,
            })?
            .parent()
            .unwrap_or(Path::new("."))
            .to_owned();
        let mut bases = Vec::new();
        let mut add = |base: &Path, relative: PathBuf| {
            if let Ok(canonical) = base.canonicalize()
                && canonical != base
            {
                bases.push((canonical, relative.clone()));
            }
            bases.push((base.to_owned(), relative));
        };
        add(&directory, PathBuf::new());
        // CI often invokes a subdirectory deck with configuration and models
        // beside it in the checkout. Spell these relative to the deck too,
        // without folding unrelated absolute host paths or guessing a VCS root.
        if let Ok(cwd) = std::env::current_dir()
            && let Ok(subdir) = directory.strip_prefix(&cwd)
            && !subdir.as_os_str().is_empty()
            && subdir
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
        {
            add(&cwd, subdir.components().map(|_| "..").collect());
        }
        Ok(Self { bases })
    }
    fn name(&self, path: &Path) -> String {
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        for (base, relative) in &self.bases {
            if let Ok(suffix) = absolute.strip_prefix(base) {
                return relative.join(suffix).to_string_lossy().replace('\\', "/");
            }
        }
        path.to_string_lossy().replace('\\', "/")
    }
    fn dependencies(
        &self,
        args: &RunArgs,
        config: &Config,
        sources: BTreeMap<PathBuf, SourceStamp>,
        mut parsed: BTreeMap<PathBuf, ContentDigest>,
        source: &str,
    ) -> Result<Vec<Value>, CliError> {
        let mut files = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let root_hash = text_digest(args, source)?;
        if crate::commands::is_stdin(&args.input) {
            files.insert(("-".to_owned(), Some(root_hash), "text"));
        } else {
            let root = args
                .input
                .canonicalize()
                .map_err(|source| CliError::InputReadError {
                    path: args.input.clone(),
                    source,
                })?;
            parsed.insert(root, root_hash);
        }
        parsed.extend(config.source_digests.iter().cloned());
        let mut buffer = Vec::new();
        for (path, stamp) in sources {
            abort(args)?;
            if let Some(job) = &args.campaign {
                job.check_source(&path)?;
            }
            // Missing candidate spellings are not required inputs. A real
            // input disappearing is always an error, never a null hash.
            if !stamp.verify(&path)? && !parsed.contains_key(&path) {
                files.insert((self.name(&path), None, "candidate"));
                continue;
            }
            let resolved = path
                .canonicalize()
                .map_err(|source| CliError::InputReadError {
                    path: path.clone(),
                    source,
                })?;
            if let Some(job) = &args.campaign {
                job.check_source(&resolved)?;
            }
            if !seen.insert(resolved.clone()) {
                continue;
            }
            if let Some(hash) = parsed.get(&resolved).or_else(|| parsed.get(&path)) {
                files.insert((self.name(&resolved), Some(*hash), "text"));
                continue;
            }
            if buffer.is_empty() {
                buffer.resize(64 * 1024, 0u8);
            }
            let (file, size) =
                crate::input_file::open(&resolved, config.resources.max_external_data_bytes)
                    .map_err(|e| e.into_cli_error(&path))?;
            let mut reader = file.take((size as u64).saturating_add(1));
            let mut hash = Sha256::new();
            let mut bytes = 0;
            loop {
                abort(args)?;
                let count =
                    reader
                        .read(&mut buffer)
                        .map_err(|source| CliError::InputReadError {
                            path: path.clone(),
                            source,
                        })?;
                if count == 0 {
                    break;
                }
                bytes += count;
                hash.update(buffer.get(..count).ok_or_else(|| CliError::InternalError {
                    message: "invalid input byte count".into(),
                })?);
            }
            if bytes != size {
                return Err(CliError::InputReadError {
                    path,
                    source: std::io::Error::other("dependency changed during preparation"),
                });
            }
            stamp.verify(&path)?;
            files.insert((
                self.name(&resolved),
                Some(ContentDigest::from_bytes(hash.finalize().into())),
                "bytes",
            ));
        }
        Ok(files
            .into_iter()
            .map(|(path, hash, basis)| json!({"path":path,"sha256":hash,"basis":basis}))
            .collect())
    }
}

pub(super) fn publish(args: &RunArgs, plan: Option<Plan>) -> Result<(), CliError> {
    let (Some(mut plan), Some(path)) = (plan, args.summary.as_deref()) else {
        return Err(CliError::InternalError {
            message: "missing dry-run plan".into(),
        });
    };
    abort(args)?;
    let mut result = crate::observability::envelope(
        "rspice.run.plan",
        json!({
            "status":"planned","warnings":args.warnings.entries(),
            "resource_limits":plan.metadata["resource_limits"],"execution":plan.metadata["execution"]
        }),
    );
    result["runs"] = Value::Array(std::mem::take(&mut plan.runs));
    result["outputs"] = Value::Array(std::mem::take(&mut plan.outputs));
    plan.attach(&mut result);
    let transaction = publish::begin()?;
    let stdout = stage_json(path, result)?;
    abort(args)?;
    transaction.commit_reports(|| match stdout {
        Some(json) => crate::console::json(&json, true),
        None => Ok(()),
    })
}
