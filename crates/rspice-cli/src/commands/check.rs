//! Check Command - Validate netlist syntax, topology, and circuit construction

use crate::cli::{CheckArgs, CliError, Config};
use rspice_core::{Engine, Netlist};
use std::collections::HashMap;
use std::sync::Arc;

/// Validation result
#[derive(Debug, Default)]
pub struct ValidationResult {
    pub errors: Vec<ValidationIssue>,
    pub warnings: Vec<ValidationIssue>,
    /// Each converter the build inserted on a mixed boundary, with the run
    /// coordinate whose build inserted it.
    pub converters: Vec<(String, rspice_core::circuit::ConverterInsertion)>,
}

#[derive(Debug)]
pub struct ValidationIssue {
    pub compiler_diagnostic: Option<rspice_veriloga::SourceCompileDiagnostic>,
    pub message: String,
    pub element: Option<String>,
    pub line: Option<usize>,
    pub code: Option<String>,
}

impl ValidationResult {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    pub fn add_element_warning(&mut self, element: impl Into<String>, message: impl Into<String>) {
        self.warnings.push(ValidationIssue {
            compiler_diagnostic: None,
            message: message.into(),
            element: Some(element.into()),
            line: None,
            code: None,
        });
    }
}

/// Execute the check command
pub fn execute(mut args: CheckArgs, config: &Config, quiet: bool) -> Result<(), CliError> {
    args.phase_timings = args
        .timings
        .as_ref()
        .map(|_| crate::timings::RunTimings::new());
    let destinations = args
        .timings
        .as_deref()
        .filter(|path| path.as_os_str() != "-")
        .map(|path| {
            super::publish::destinations::begin(
                &[],
                &[(crate::commands::publish::destinations::Role::TIMINGS, path)],
            )
        })
        .transpose()?;
    if let Some((registry, _scope)) = &destinations {
        registry.protect_inputs(config, &args.input)?;
    }
    if !quiet && !args.json {
        crate::console::line(format_args!("Checking: {}", args.input.display()))?;
    }

    let checked = validate_input(&args, config, destinations.is_some());
    if let Some((registry, _scope)) = &destinations {
        registry.finish()?;
    }
    if let (Some(timings), Some(path)) = (&args.phase_timings, &args.timings)
        && let Err(error) = timings.write(path, "check", &args.input, checked.is_ok())
    {
        if checked.is_ok() {
            return Err(error);
        }
        crate::observability::diagnostic("timings_unavailable", None, error);
    }
    let result = match checked {
        Ok(n) => n,
        Err(e @ CliError::InputNotFound { .. } | e @ CliError::InputReadError { .. }) => {
            return Err(e);
        }
        Err(e) => {
            if args.json {
                crate::console::line(format_args!(
                    "{}",
                    crate::observability::envelope(
                        "rspice.check",
                        serde_json::json!({
                            "valid": false,
                            "strict_valid": false,
                            "errors": [{"message": e.to_string(), "details": e.details()}],
                            "warnings": [],
                        })
                    )
                ))?;
            } else {
                crate::console::line(format_args!("✗ Netlist error: {}", e))?;
            }
            return Err(e);
        }
    };

    if args.json {
        output_json(&result, args.converters)?;
    } else {
        output_text(&result, quiet)?;
        if args.converters {
            output_converters(&result.converters)?;
        }
    }

    if !result.is_ok() {
        return Err(validation_failure(
            CliError::parse_error(format!("{} error(s)", result.errors.len())),
            &result.errors,
        ));
    }
    if args.strict && !result.warnings.is_empty() {
        return Err(validation_failure(
            CliError::InvalidArgument {
                message: format!("{} warning(s) in strict mode", result.warnings.len()),
                suggestion: None,
            },
            &result.warnings,
        ));
    }

    Ok(())
}

// The returned error must stand alone when a caller redirects stdout or reads
// only the process-level JSON error. Keep every reported issue and compiler
// diagnostic while preserving the existing failure category and exit status.
fn validation_failure(error: CliError, issues: &[ValidationIssue]) -> CliError {
    use std::fmt::Write as _;
    let mut message = error.to_string();
    let mut details = error.details();
    for issue in issues {
        message.push_str("\n  ");
        if let Some(diagnostic) = &issue.compiler_diagnostic {
            let _ = write!(message, "{diagnostic}");
            details.diagnostics.push(diagnostic.clone());
        } else {
            if let Some(code) = &issue.code {
                let _ = write!(message, "[{code}] ");
            }
            if let Some(element) = &issue.element {
                let _ = write!(message, "element {element}: ");
            }
            if let Some(line) = issue.line {
                let _ = write!(message, "line {line}: ");
            }
            message.push_str(&issue.message);
        }
    }
    if let [issue] = issues {
        details.line = issue.line;
        details.instance_name = issue.element.clone();
        details.path = issue
            .compiler_diagnostic
            .as_ref()
            .and_then(|diagnostic| diagnostic.path.clone());
    }
    CliError::reported(message, Some(details))
}

fn validate_input(
    args: &CheckArgs,
    config: &Config,
    protect_sources: bool,
) -> Result<ValidationResult, CliError> {
    use rspice_core::execution::{DeckPlan, DeckPlanError, MaterializedRunError};
    let limits = config.resources.limits();
    let timings = args.phase_timings.as_deref();
    let decks = crate::timings::time(timings, crate::timings::Phase::Expand, || {
        let source =
            crate::commands::read_netlist_input(&args.input, &args.netlist_options, config)?;
        rspice_core::netlist::multi_run::try_expand_multi_run_with_limits_and_abort(
            &source,
            limits,
            &crate::abort::ProcessAbort,
        )
        .map_err(|error| {
            if error.is_aborted() {
                return CliError::Interrupted;
            }
            if let Some(limit) = error.resource_limit_error() {
                return rspice_core::SimulationError::ResourceLimit(limit).into();
            }
            CliError::parse_error(error.to_string())
        })
    })?;
    let plan_error = |error| match error {
        DeckPlanError::Aborted => CliError::Interrupted,
        DeckPlanError::ResourceLimit(error) => {
            rspice_core::SimulationError::ResourceLimit(error).into()
        }
        error => CliError::parse_error(format!("run planning: {error}")),
    };
    let materialization_error = |error| match error {
        MaterializedRunError::Aborted => CliError::Interrupted,
        MaterializedRunError::DeckPlan(error) => plan_error(error),
        MaterializedRunError::Simulation(error) => CliError::from(error),
        error => CliError::InternalError {
            message: error.to_string(),
        },
    };
    let mut result = ValidationResult::default();
    let mut count = 0usize;
    for deck in decks {
        let label = deck.label.as_deref().unwrap_or("base");
        // A finding names its variant only when the deck has more than one.
        let mut validate = || -> Result<Vec<(Option<String>, ValidationResult)>, CliError> {
            let options =
                crate::commands::input::parse_options(&args.netlist_options, limits, true);
            let netlist = crate::timings::time(timings, crate::timings::Phase::Parse, || {
                super::preflight::source(&deck.source, &args.input)?;
                crate::commands::input::parse_source(
                    &deck.source,
                    &args.input,
                    &args.netlist_options,
                    config,
                    options,
                    None,
                    None,
                )
            })?;
            let preflight_started = timings.map(|_| std::time::Instant::now());
            let plan =
                DeckPlan::from_netlist_with_abort(&netlist, &limits, &crate::abort::ProcessAbort)
                    .map_err(plan_error)?;
            let engine = validation_engine(&netlist, args, config)?;
            if protect_sources {
                super::run::sources::protect(&netlist, &engine, None)?;
            }
            let materializer = engine
                .prepare_deck_plan_materializer_with_abort(
                    &netlist,
                    &plan,
                    &crate::abort::ProcessAbort,
                )
                .map_err(materialization_error)?;
            count = count.saturating_add(materializer.len());
            if count > limits.max_batch_runs {
                return Err(rspice_core::SimulationError::ResourceLimit(
                    rspice_core::ResourceLimitError {
                        resource: rspice_core::ResourceKind::BatchRuns,
                        requested: count,
                        limit: limits.max_batch_runs,
                    },
                )
                .into());
            }
            if let (Some(timings), Some(started)) = (timings, preflight_started) {
                timings.add(crate::timings::Phase::Preflight, started.elapsed());
            }
            let mut results = Vec::new();
            for index in 0..materializer.len() {
                let coordinate = materializer
                    .materialize_netlist_with_abort(index, &crate::abort::ProcessAbort)
                    .map_err(materialization_error)?;
                if protect_sources && !plan.axes().is_empty() {
                    super::run::sources::protect(&coordinate, &engine, None)?;
                }
                let name = if plan.axes().is_empty() {
                    deck.label.clone()
                } else {
                    Some(format!(
                        "{label} / {}",
                        materializer.coordinates()[index].stable_tag()
                    ))
                };
                results.push((name, validate_netlist(&coordinate, args, config)?));
            }
            Ok(results)
        };
        for (label, mut local) in validate().map_err(|error| match &deck.label {
            Some(label) => CliError::reported(format!("[{label}] {error}"), Some(error.details())),
            None => error,
        })? {
            for issue in local.errors.iter_mut().chain(&mut local.warnings) {
                let Some(label) = &label else {
                    continue;
                };
                issue.message = format!("[{label}] {}", issue.message);
                if let Some(diagnostic) = &mut issue.compiler_diagnostic {
                    diagnostic.message = format!("[{label}] {}", diagnostic.message);
                }
            }
            result.errors.extend(local.errors);
            result.warnings.extend(local.warnings);
            result.converters.extend(
                local
                    .converters
                    .into_iter()
                    .map(|(_, converter)| (label.clone().unwrap_or_default(), converter)),
            );
        }
    }
    Ok(result)
}

/// Resolve the same shared configuration policy as `run`, including CLI
/// dialect selection and options rematerialized for this concrete coordinate.
fn validation_engine(
    netlist: &Netlist,
    args: &CheckArgs,
    config: &Config,
) -> Result<Engine, CliError> {
    let overrides = rspice_core::SimulationConfigOverrides {
        spice_dialect: args
            .netlist_options
            .spice_dialect
            .map(crate::cli::SpiceDialectArg::simulation_dialect),
        ..Default::default()
    };
    let mut simulation_config = rspice_core::resolve_simulation_config(
        &config.core_simulation_config(),
        Some(&netlist.options),
        &overrides,
    );
    simulation_config.phase_timings = args
        .phase_timings
        .as_deref()
        .map(crate::timings::RunTimings::engine);
    Ok(Engine::try_new_with_resolved_config(simulation_config)?)
}

fn validate_netlist(
    netlist: &Netlist,
    args: &CheckArgs,
    config: &Config,
) -> Result<ValidationResult, CliError> {
    let engine = validation_engine(netlist, args, config)?;
    let resource_limits = engine.config().resource_limits;
    let timings = args.phase_timings.as_deref();
    let deferred = crate::timings::time(timings, crate::timings::Phase::Preflight, || {
        super::preflight::check_requests(netlist, &args.input, resource_limits)
    })?;
    rspice_core::netlist::validate_output_symbols_with_abort(netlist, &crate::abort::ProcessAbort)
        .map_err(|error| crate::commands::input::map_error(error, &args.input, None))?;
    // Flattened once: the topology checks read the flat elements, and the
    // build takes them.
    let flattened = crate::timings::time(timings, crate::timings::Phase::Flatten, || {
        engine.flatten_for_build_with_abort(netlist, &crate::abort::ProcessAbort)
    })
    .map_err(|error| crate::commands::input::map_error(error, &args.input, None))?;
    let mut result = ValidationResult::default();
    for line in deferred {
        let origin = netlist
            .control_script
            .as_deref()
            .and_then(|script| script.origin(line));
        result.warnings.push(ValidationIssue {
            compiler_diagnostic: None,
            message: format!("{}control analysis arguments require runtime substitution; numeric validation is deferred",
                origin.map_or_else(String::new, |origin| format!("{origin}: "))),
            element: None,
            line: Some(origin.map_or(line, |origin| origin.line)),
            code: Some("CONTROL_DYNAMIC_ANALYSIS".into()),
        });
    }
    add_parser_diagnostics(netlist, &mut result);

    // Always-on topology checks: these decks produce singular systems, so
    // catching them statically beats a NaN at runtime.
    // The native dialect solves a loop through a winding as QSPICE does,
    // with every inductor 1 pOhm at DC; the others leave it singular.
    let windings_close_loops =
        engine.config().spice_dialect != rspice_core::engine::SpiceDialect::BestAvailable;
    check_topology(
        netlist,
        flattened.elements(),
        windings_close_loops,
        &mut result,
    );
    // The connectivity checks read the flat elements after the build has
    // taken them.
    let connectivity_elements = args.connectivity.then(|| flattened.elements().to_vec());
    let built = check_circuit_build(netlist, flattened, &mut result, &engine)?;

    if let Some(elements) = &connectivity_elements {
        let reference = build_reference(netlist, elements, built.as_ref());
        check_connectivity(netlist, elements, reference, &mut result);
    }

    if args.models {
        check_model_references(netlist, &mut result);
    }

    Ok(result)
}

/// The net a deck that names no node 0 took as its reference when it was
/// built: the one its elements name that the circuit resolves to node 0
/// although it is not a ground name. `None` when the deck names ground, or
/// did not build.
fn build_reference<'a>(
    netlist: &Netlist,
    elements: &'a [rspice_core::netlist::Element],
    built: Option<&rspice_core::circuit::CircuitData>,
) -> Option<&'a str> {
    let built = built?;
    let ground = netlist.ground_policy();
    elements
        .iter()
        .flat_map(|element| &element.nodes)
        .map(String::as_str)
        .find(|node| !ground.is_ground(node) && built.get_node_by_name(node) == Some(0))
}

/// Construct every deck so native and external models receive the same checks,
/// and hand back the circuit when it builds.
///
/// External runtimes are stubbed out, while device construction uses the
/// resolved configuration for this coordinate. Cancellation is propagated as
/// an interrupt rather than reported as a defect in the customer's deck.
fn check_circuit_build(
    netlist: &Netlist,
    flattened: rspice_core::engine::FlattenedDeck<'_>,
    result: &mut ValidationResult,
    engine: &Engine,
) -> Result<Option<rspice_core::circuit::CircuitData>, CliError> {
    let has_xspice = netlist_contains_xspice(netlist);
    let _external_guard = has_xspice.then(XspiceCheckExternalRuntimeGuard::install);
    // A cached runtime still has to satisfy this invocation's source limits.
    // Use the same bounded discovery as `run` before accepting a cache hit.
    let build = engine
        .veriloga_source_dependencies_with_abort(netlist, &crate::abort::ProcessAbort)
        .and_then(|_| {
            engine.build_flattened_circuit_with_abort(flattened, &crate::abort::ProcessAbort)
        });
    result.warnings.extend(
        engine
            .compiler_diagnostics()
            .into_iter()
            // An error is reported with the failure below, once.
            .filter(|diagnostic| {
                diagnostic.severity == rspice_veriloga::CompileDiagnosticSeverity::Warning
            })
            .map(|diagnostic| ValidationIssue {
                message: diagnostic.message.clone(),
                element: None,
                line: diagnostic.line,
                code: Some(diagnostic.code.clone()),
                compiler_diagnostic: Some(diagnostic),
            }),
    );
    match build {
        Ok(circuit) => {
            super::warnings::converter_warnings(
                circuit.converter_insertions(),
                &circuit.converter_report(),
                |code, message| {
                    result.warnings.push(ValidationIssue {
                        compiler_diagnostic: None,
                        message,
                        element: None,
                        line: None,
                        code: Some(code.into()),
                    })
                },
            );
            result.converters.extend(
                circuit
                    .converter_insertions()
                    .iter()
                    .map(|converter| (String::new(), converter.clone())),
            );
            Ok(Some(circuit))
        }
        Err(rspice_core::SimulationError::Aborted) => Err(CliError::Interrupted),
        Err(error @ rspice_core::SimulationError::ResourceLimit(_)) => Err(error.into()),
        Err(rspice_core::SimulationError::Elaboration(error))
            if !error.compiler_diagnostics().is_empty() =>
        {
            result.errors.extend(
                error
                    .compiler_diagnostics()
                    .iter()
                    .cloned()
                    .map(|diagnostic| ValidationIssue {
                        message: diagnostic.message.clone(),
                        element: error.instance.clone(),
                        line: diagnostic.line,
                        code: Some(diagnostic.code.clone()),
                        compiler_diagnostic: Some(diagnostic),
                    }),
            );
            Ok(None)
        }
        Err(error) => {
            let model_kind = if has_xspice {
                "Code model"
            } else if !netlist.veriloga_includes.is_empty() {
                "Verilog-A"
            } else {
                "Circuit"
            };
            result.errors.push(ValidationIssue {
                compiler_diagnostic: None,
                message: format!("{model_kind} build validation failed: {error}"),
                element: None,
                line: None,
                code: None,
            });
            Ok(None)
        }
    }
}

fn netlist_contains_xspice(netlist: &Netlist) -> bool {
    fn elements_contain_xspice(elements: &[rspice_core::netlist::Element]) -> bool {
        elements.iter().any(|element| {
            matches!(
                element.kind,
                rspice_core::netlist::ElementKind::Xspice { .. }
            )
        })
    }

    elements_contain_xspice(&netlist.elements)
        || netlist
            .subcircuits
            .iter()
            .any(|subckt| elements_contain_xspice(&subckt.elements))
}

struct XspiceCheckExternalRuntimeGuard {
    previous_process: Option<Arc<dyn rspice_core::xspice::DigitalProcessRuntimeFactory>>,
    previous_cosim: Option<Arc<dyn rspice_core::xspice::DigitalCosimRuntimeFactory>>,
}

impl XspiceCheckExternalRuntimeGuard {
    fn install() -> Self {
        let previous_process = rspice_core::xspice::set_digital_process_runtime_factory(Some(
            Arc::new(CheckDigitalProcessFactory),
        ));
        let previous_cosim = rspice_core::xspice::set_digital_cosim_runtime_factory(Some(
            Arc::new(CheckDigitalCosimFactory),
        ));
        Self {
            previous_process,
            previous_cosim,
        }
    }
}

impl Drop for XspiceCheckExternalRuntimeGuard {
    fn drop(&mut self) {
        let previous_process = self.previous_process.take();
        let previous_cosim = self.previous_cosim.take();
        let _ = rspice_core::xspice::set_digital_process_runtime_factory(previous_process);
        let _ = rspice_core::xspice::set_digital_cosim_runtime_factory(previous_cosim);
    }
}

struct CheckDigitalProcessFactory;

impl rspice_core::xspice::DigitalProcessRuntimeFactory for CheckDigitalProcessFactory {
    fn start(
        &self,
        _spec: &rspice_core::xspice::DigitalProcessSpec,
    ) -> rspice_core::xspice::CmResult<Box<dyn rspice_core::xspice::DigitalProcessRuntime>> {
        Ok(Box::new(CheckDigitalProcessRuntime))
    }
}

struct CheckDigitalProcessRuntime;

impl rspice_core::xspice::DigitalProcessRuntime for CheckDigitalProcessRuntime {
    fn exchange(
        &mut self,
        _signed_time: rspice_core::Value,
        _input_bytes: &[u8],
        output_bytes: &mut [u8],
    ) -> rspice_core::xspice::CmResult<()> {
        output_bytes.fill(0);
        Ok(())
    }
}

struct CheckDigitalCosimFactory;

impl rspice_core::xspice::DigitalCosimRuntimeFactory for CheckDigitalCosimFactory {
    fn start(
        &self,
        spec: &rspice_core::xspice::DigitalCosimSpec,
    ) -> rspice_core::xspice::CmResult<Box<dyn rspice_core::xspice::DigitalCosimRuntime>> {
        Ok(Box::new(CheckDigitalCosimRuntime {
            output_count: spec.output_count,
            inout_count: spec.inout_count,
        }))
    }
}

struct CheckDigitalCosimRuntime {
    output_count: usize,
    inout_count: usize,
}

impl CheckDigitalCosimRuntime {
    fn step_result(&self, time: rspice_core::Value) -> rspice_core::xspice::DigitalCosimStep {
        rspice_core::xspice::DigitalCosimStep {
            vtime: time,
            outputs: vec![rspice_core::xspice::DigitalValue::default(); self.output_count],
            inouts: vec![rspice_core::xspice::DigitalValue::default(); self.inout_count],
        }
    }
}

impl rspice_core::xspice::DigitalCosimRuntime for CheckDigitalCosimRuntime {
    fn initialize(
        &mut self,
        time: rspice_core::Value,
        _inputs: &[rspice_core::xspice::DigitalValue],
        _inouts: &[rspice_core::xspice::DigitalValue],
    ) -> rspice_core::xspice::CmResult<rspice_core::xspice::DigitalCosimStep> {
        Ok(self.step_result(time))
    }

    fn step(
        &mut self,
        time: rspice_core::Value,
        _inputs: &[rspice_core::xspice::DigitalValue],
        _inouts: &[rspice_core::xspice::DigitalValue],
        _events: &[rspice_core::xspice::DigitalCosimInputEvent],
    ) -> rspice_core::xspice::CmResult<rspice_core::xspice::DigitalCosimStep> {
        Ok(self.step_result(time))
    }
}

/// Detect circuit topologies that make the MNA matrix singular:
/// loops of ideal voltage sources (and, where `windings_close_loops`,
/// DC-shorted inductors), and nodes whose only connections are current
/// sources.
fn check_topology(
    netlist: &Netlist,
    elements: &[rspice_core::netlist::Element],
    windings_close_loops: bool,
    result: &mut ValidationResult,
) {
    use rspice_core::netlist::ElementKind;

    let ground_policy = netlist.ground_policy();
    let canonical =
        |node: &str| -> String { ground_policy.canonical_node(node).to_ascii_lowercase() };

    // Union-find over voltage-source/inductor edges: an edge that joins two
    // already-connected nodes closes a loop the DC matrix cannot solve.
    let mut parent: HashMap<String, String> = HashMap::new();
    fn find(parent: &mut HashMap<String, String>, node: &str) -> String {
        let mut current = node.to_string();
        loop {
            let up = parent
                .entry(current.clone())
                .or_insert_with(|| current.clone())
                .clone();
            if up == current {
                return current;
            }
            let grand = parent.get(&up).cloned().unwrap_or_else(|| up.clone());
            parent.insert(current, grand);
            current = up;
        }
    }

    for elem in elements {
        let is_vsrc_edge = match elem.kind {
            ElementKind::VoltageSource(_) => true,
            ElementKind::Inductor { .. } => windings_close_loops,
            _ => false,
        };
        if !is_vsrc_edge || elem.nodes.len() < 2 {
            continue;
        }
        let a = find(&mut parent, &canonical(&elem.nodes[0]));
        let b = find(&mut parent, &canonical(&elem.nodes[1]));
        if a == b {
            result.errors.push(ValidationIssue {
                compiler_diagnostic: None,
                message: format!(
                    "'{}' closes a loop of voltage sources/inductors — the DC \
                     system is singular",
                    elem.name
                ),
                element: Some(elem.name.clone()),
                line: None,
                code: None,
            });
        } else {
            parent.insert(a, b);
        }
    }

    // A node touched only by current sources has no element defining its
    // voltage; KCL there may even be unsatisfiable. Without a current source
    // there is no such node, and no reason to key every node of the deck.
    if !elements
        .iter()
        .any(|elem| matches!(elem.kind, ElementKind::CurrentSource(_)))
    {
        return;
    }
    let mut only_current: HashMap<String, bool> = HashMap::new();
    for elem in elements {
        let is_current_source = matches!(elem.kind, ElementKind::CurrentSource(_));
        for node in &elem.nodes {
            let node = canonical(node);
            if node == "0" {
                continue;
            }
            only_current
                .entry(node)
                .and_modify(|flag| *flag &= is_current_source)
                .or_insert(is_current_source);
        }
    }
    let mut current_only_nodes: Vec<&String> = only_current
        .iter()
        .filter(|(_, only)| **only)
        .map(|(node, _)| node)
        .collect();
    current_only_nodes.sort();
    for node in current_only_nodes {
        result.warnings.push(ValidationIssue {
            compiler_diagnostic: None,
            message: format!(
                "node '{}' connects only to current sources; its voltage is \
                 undefined without a conductive path",
                node
            ),
            element: None,
            line: None,
            code: None,
        });
    }
}

fn add_parser_diagnostics(netlist: &Netlist, result: &mut ValidationResult) {
    for diagnostic in &netlist.diagnostics {
        match diagnostic.severity {
            rspice_core::netlist::DiagnosticSeverity::Warning => {
                result.warnings.push(ValidationIssue {
                    compiler_diagnostic: None,
                    message: diagnostic.message.clone(),
                    element: None,
                    line: (diagnostic.line != 0).then_some(diagnostic.line),
                    code: Some(diagnostic.code.clone()),
                });
            }
            // A note names a default RSpice chose; it is not a defect in
            // the deck, so validation does not count it.
            rspice_core::netlist::DiagnosticSeverity::Note => {}
        }
    }
}

fn check_connectivity(
    netlist: &Netlist,
    elements: &[rspice_core::netlist::Element],
    reference: Option<&str>,
    result: &mut ValidationResult,
) {
    if let Ok(diagnostics) = rspice_core::netlist::analyze_xyce_connectivity(elements) {
        for node in diagnostics.one_device_terminal_nodes {
            result.warnings.push(ValidationIssue {
                compiler_diagnostic: None,
                message: format!("Voltage Node ({node}) connected to only 1 device Terminal"),
                element: None,
                line: None,
                code: Some("TOPOLOGY_ONE_DEVICE_TERMINAL".to_string()),
            });
        }
        // The DC-path warning comes from the conduction analysis rather than
        // Xyce's lead groups so that this command agrees with the engine: a
        // node reported here is exactly one that would make an operating point
        // refuse to run. So it walks to the reference the build took: node 0,
        // or the net a deck that names no node 0 has aliased to it.
        if let Ok(dc_paths) = rspice_core::netlist::analyze_dc_ground_paths(elements, reference) {
            // A compiled module's equations decide the nodes on its terminals
            // (`V(o) <+ x` drives `o` from ground), which this walk cannot
            // see, so the engine does not warn about them and neither does
            // this command.
            let module_decided = dc_paths
                .floating_components
                .iter()
                .zip(&dc_paths.floating_component_has_module_terminal)
                .filter(|(_, has_module_terminal)| **has_module_terminal)
                .flat_map(|(nodes, _)| nodes.iter().cloned())
                .collect::<std::collections::HashSet<_>>();
            for node in dc_paths
                .no_dc_path_nodes
                .into_iter()
                .filter(|node| !module_decided.contains(node))
            {
                result.warnings.push(ValidationIssue {
                    compiler_diagnostic: None,
                    message: format!("Voltage Node ({node}) does not have a DC path to ground"),
                    element: None,
                    line: None,
                    code: Some("TOPOLOGY_NO_DC_PATH".to_string()),
                });
            }
        }
        return;
    }

    // Model-specific XSPICE lead groups are not available to the core
    // analyzer. Use flattened adjacency as a conservative
    // fallback instead of silently omitting connectivity feedback.
    let mut node_connections: HashMap<String, usize> = HashMap::new();
    let mut node_elements: HashMap<String, Vec<String>> = HashMap::new();

    let ground_policy = netlist.ground_policy();

    // Element.nodes contains the node connections directly
    for elem in elements {
        for node in &elem.nodes {
            if !ground_policy.is_ground(node) {
                *node_connections.entry(node.clone()).or_insert(0) += 1;
                node_elements
                    .entry(node.clone())
                    .or_default()
                    .push(elem.name.clone());
            }
        }
    }

    for (node, count) in &node_connections {
        if *count == 1 {
            if let Some(element) = node_elements
                .get(node)
                .and_then(|elements| elements.first())
            {
                result.add_element_warning(
                    element,
                    format!("Node '{}' has only one connection", node),
                );
            } else {
                // Keep validation total even if a future adjacency producer
                // changes independently from the connection counter.
                result.warnings.push(ValidationIssue {
                    compiler_diagnostic: None,
                    message: format!("Node '{node}' has only one connection"),
                    element: None,
                    line: None,
                    code: Some("TOPOLOGY_SINGLE_CONNECTION".to_string()),
                });
            }
        }
    }
}

fn check_model_references(netlist: &Netlist, result: &mut ValidationResult) {
    match rspice_core::netlist::unresolved_device_model_references(netlist) {
        Ok(references) => {
            for reference in references {
                result.add_element_warning(
                    reference.element,
                    format!("Undefined model '{}'", reference.model),
                );
            }
        }
        Err(error) => {
            result.errors.push(ValidationIssue {
                compiler_diagnostic: None,
                message: format!("Model-reference validation failed: {error}"),
                element: None,
                line: None,
                code: None,
            });
        }
    }
}

fn output_json(result: &ValidationResult, converters: bool) -> Result<(), CliError> {
    let mut json = serde_json::json!({
        "valid": result.is_ok(),
        "strict_valid": result.is_ok() && result.warnings.is_empty(),
        "errors": result.errors.iter().map(|e| serde_json::json!({
            "message": &e.message,
            "element": &e.element,
            "line": e.line,
            "code": &e.code,
            "diagnostic": &e.compiler_diagnostic,
        })).collect::<Vec<_>>(),
        "warnings": result.warnings.iter().map(|w| serde_json::json!({
            "message": &w.message,
            "element": &w.element,
            "line": w.line,
            "code": &w.code,
            "diagnostic": &w.compiler_diagnostic,
        })).collect::<Vec<_>>(),
    });
    if converters {
        // Each record as the engine keeps it, with the run coordinate whose
        // build inserted it.
        let records = result
            .converters
            .iter()
            .map(|(deck, converter)| {
                let mut record = serde_json::to_value(converter)?;
                if let Some(record) = record.as_object_mut() {
                    record.insert("deck".into(), deck.as_str().into());
                }
                Ok(record)
            })
            .collect::<Result<Vec<_>, serde_json::Error>>()
            .map_err(|error| CliError::InternalError {
                message: format!("converter records could not be written: {error}"),
            })?;
        json["converters"] = records.into();
    }
    let json = crate::observability::envelope("rspice.check", json);
    crate::console::json(&json, true)
}

/// One dense row per converter, as [`ConverterInsertion::report_row`] states
/// it: the boundary node, the port that meets it, what it converts, the
/// module, the rule that chose it, the supply, and the parameters the
/// connect statement set. `--json` carries each one's instance as well.
///
/// [`ConverterInsertion::report_row`]: rspice_core::circuit::ConverterInsertion::report_row
fn output_converters(
    converters: &[(String, rspice_core::circuit::ConverterInsertion)],
) -> Result<(), CliError> {
    if converters.is_empty() {
        return crate::console::line(format_args!("No converters inserted"));
    }
    let several_decks = converters.iter().any(|(deck, _)| *deck != converters[0].0);
    let mut rows = vec![
        [
            "NODE",
            "PORT",
            "DIR",
            "MODULE",
            "RULE",
            "SUPPLY",
            "PARAMETERS",
        ]
        .map(str::to_owned),
    ];
    for (deck, converter) in converters {
        let mut row = converter.report_row();
        if several_decks {
            row[0] = format!("[{deck}] {}", row[0]);
        }
        rows.push(row);
    }
    let mut widths = [0usize; 7];
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    crate::console::line(format_args!("Converters: {}", converters.len()))?;
    for row in &rows {
        let mut line = String::from(" ");
        for (index, cell) in row.iter().enumerate() {
            line.push(' ');
            line.push_str(cell);
            if index + 1 < row.len() {
                line.push_str(&" ".repeat(widths[index] - cell.chars().count() + 1));
            }
        }
        crate::console::line(format_args!("{line}"))?;
    }
    Ok(())
}

fn output_text(result: &ValidationResult, quiet: bool) -> Result<(), CliError> {
    for error in &result.errors {
        if let Some(diagnostic) = &error.compiler_diagnostic {
            crate::console::line(format_args!("{diagnostic}"))?;
        } else {
            crate::console::line(format_args!("✗ Error: {}", error.message))?;
        }
    }
    for warning in &result.warnings {
        if let Some(diagnostic) = &warning.compiler_diagnostic {
            crate::console::line(format_args!("{diagnostic}"))?;
            continue;
        }
        if warning.element.is_none()
            && let Some(line) = warning.line
        {
            crate::console::line(format_args!("Warning [line {line}]: {}", warning.message))?;
            continue;
        }
        if let Some(ref elem) = warning.element {
            crate::console::line(format_args!("⚠ Warning [{}]: {}", elem, warning.message))?;
        } else {
            crate::console::line(format_args!("⚠ Warning: {}", warning.message))?;
        }
    }
    if !quiet && result.is_ok() && result.warnings.is_empty() {
        crate::console::line(format_args!("✓ Netlist is valid"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn convergence_policy_check_honors_the_decks_overrides_of_configured_defaults() {
        let netlist = Netlist::parse(
            "Convergence policy\nV1 in 0 1\nR1 in 0 1k\n\
             .options gminstepping=0 sourcestepping=1 pseudotransient=0 arclength=1 damping=bankrose\n\
             .op\n.end\n",
        ).expect("valid deck");
        let args = CheckArgs {
            input: "policy.cir".into(),
            netlist_options: Default::default(),
            connectivity: true,
            models: true,
            strict: false,
            converters: false,
            json: false,
            timings: None,
            phase_timings: None,
        };
        for mode in ["default", "fast", "robust"] {
            let mut config = Config::default();
            config.simulation.convergence_mode = mode.into();
            let engine = validation_engine(&netlist, &args, &config).expect("valid check engine");
            let policy = &engine.config().convergence_config;
            assert!(!policy.gmin_stepping, "{mode}");
            assert!(policy.source_stepping, "{mode}");
            assert!(!policy.pseudo_transient, "{mode}");
            assert!(policy.arc_length, "{mode}");
            assert_eq!(
                policy.damping_strategy,
                rspice_core::config::DampingStrategy::BankRose,
                "{mode}"
            );
        }
    }

    #[test]
    fn undefined_mutual_inductor_fails_before_topology_checks() {
        let path = std::env::temp_dir().join(format!(
            "rspice-cli-bug75-{}-{}.cir",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after Unix epoch")
                .as_nanos()
        ));
        std::fs::write(
            &path,
            "BUG75 CLI ordering\n\
             L1 2 0 1\n\
             L3 2 0 1\n\
             K3 L1 L2 0\n\
             .end\n",
        )
        .expect("temporary deck writes");

        let result = execute(
            CheckArgs {
                input: path.clone(),
                netlist_options: Default::default(),
                connectivity: true,
                models: true,
                strict: false,
                converters: false,
                json: false,
                timings: None,
                phase_timings: None,
            },
            &Config::default(),
            true,
        );
        let _ = std::fs::remove_file(path);

        let error = result.expect_err("semantic reference failure must reject check");
        let message = error.to_string();
        assert!(
            message.contains("Undefined inductor L2 in mutual inductor K3 definition."),
            "{message}"
        );
        assert!(
            !message.contains("closes a loop"),
            "topology must not run before semantic validation: {message}"
        );
    }

    #[test]
    fn undefined_output_symbols_fail_before_topology_checks() {
        let path = std::env::temp_dir().join(format!(
            "rspice-cli-output-symbols-{}-{}.cir",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after Unix epoch")
                .as_nanos()
        ));
        std::fs::write(
            &path,
            "CLI semantic ordering\n\
             V1 1 0 1\n\
             V2 1 0 2\n\
             .PRINT OP V(missing)\n\
             .END\n",
        )
        .expect("temporary deck writes");

        let result = execute(
            CheckArgs {
                input: path.clone(),
                netlist_options: Default::default(),
                connectivity: true,
                models: true,
                strict: false,
                converters: false,
                json: false,
                timings: None,
                phase_timings: None,
            },
            &Config::default(),
            true,
        );
        let _ = std::fs::remove_file(path);

        let message = result
            .expect_err("undefined output symbols must reject check")
            .to_string();
        assert!(message.contains(".PRINT node 'missing' via V"), "{message}");
        assert!(
            !message.contains("closes a loop"),
            "topology must not run before semantic validation: {message}"
        );
    }

    #[test]
    fn topology_checks_use_the_netlists_effective_ground_policy() {
        let false_mode = Netlist::parse_with_options(
            "Xyce false ground\n\
             V1 GND 1 1\n\
             V2 1 0 1\n\
             .END\n",
            rspice_core::netlist::NetlistParseOptions {
                expression_dialect: rspice_core::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("Xyce false-mode deck parses");
        let mut false_result = ValidationResult::default();
        check_topology(&false_mode, &false_mode.elements, true, &mut false_result);
        assert!(false_result.errors.is_empty());

        let replace_mode = Netlist::parse(
            "Xyce replace ground\n\
             .OPTIONS PARSER EXPRESSION=XYCE\n\
             .PREPROCESS REPLACEGROUND TRUE\n\
             V1 GND 1 1\n\
             V2 1 0 1\n\
             .END\n",
        )
        .expect("Xyce replacement deck parses");
        let mut replace_result = ValidationResult::default();
        check_topology(
            &replace_mode,
            &replace_mode.elements,
            true,
            &mut replace_result,
        );
        assert_eq!(replace_result.errors.len(), 1);
    }

    #[test]
    fn a_winding_loop_is_singular_only_where_the_dialect_leaves_it_so() {
        let deck = Netlist::parse(
            "winding loop\n\
             V1 a 0 1\n\
             L1 a b 1m\n\
             L2 b 0 1m\n\
             L3 a 0 1m\n\
             V2 c 0 1\n\
             V3 c 0 2\n\
             .END\n",
        )
        .expect("loop deck parses");
        let mut native = ValidationResult::default();
        check_topology(&deck, &deck.elements, false, &mut native);
        assert_eq!(native.errors.len(), 1, "{:?}", native.errors);
        assert!(native.errors[0].message.contains("'V3'"));
        let mut singular = ValidationResult::default();
        check_topology(&deck, &deck.elements, true, &mut singular);
        assert_eq!(singular.errors.len(), 3, "{:?}", singular.errors);
    }

    #[test]
    fn model_checks_use_the_engines_generic_resolver() {
        let generic = Netlist::parse(
            "generic models\n\
             D1 d 0 D\n\
             Q1 c b 0 NPN\n\
             M1 md mg 0 0 NMOS\n\
             J1 jd jg 0 NJF\n\
             .END\n",
        )
        .expect("generic deck parses");
        let mut result = ValidationResult::default();
        check_model_references(&generic, &mut result);
        assert!(result.errors.is_empty());
        assert!(result.warnings.is_empty());

        let retired = Netlist::parse("retired name\nQ1 c b 0 RSPICE_NPN\n.END\n")
            .expect("retired-name deck parses");
        check_model_references(&retired, &mut result);
        assert_eq!(result.warnings.len(), 1);
        assert!(result.warnings[0].message.contains("RSPICE_NPN"));
        result.warnings.clear();

        let legacy =
            Netlist::parse("legacy name\nD1 d 0 1N4148\n.END\n").expect("legacy-name deck parses");
        check_model_references(&legacy, &mut result);
        assert_eq!(result.warnings.len(), 1);
        assert_eq!(result.warnings[0].element.as_deref(), Some("D1"));
        assert!(result.warnings[0].message.contains("1N4148"));
    }
}
