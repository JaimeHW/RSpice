//! Compile-VA Command - Compile Verilog-A models
//!
//! Compiles Verilog-A model files and displays model information.

use crate::cli::{CliError, CompileVaArgs, Config, map_atomic_output_error};
use crate::commands::publish;
use rspice_veriloga::canonical_ir::CanonicalValueType;
use rspice_veriloga::{
    DeclaredParameter, RuntimeAbiParameterRange, RuntimeAbiParameterValue, RuntimeAbiRangeBound,
    RuntimeAbiRangeValue, VerilogACompiler,
};

/// Execute the compile-va command
pub fn execute(
    args: CompileVaArgs,
    config: &Config,
    verbose: bool,
    quiet: bool,
) -> Result<(), CliError> {
    crate::abort::install_interrupt_handler();
    if let Some(output) = args.output.as_deref() {
        publish::destinations::protect_sources(output, config.source_paths())?;
    }
    let usage_source = (args.show_usage && !quiet)
        .then(|| usage_source_path(&args.input))
        .transpose()?;
    // The app's options: AMS enabled, so a module with digital declarations
    // compiles here exactly as it does in a project.
    let mut options = rspice_simulation::compilation::unified_runtime_compiler_options();
    options.limexp = args.limexp;
    options.discipline_resolution = args.discipline_resolution.unwrap_or_default();
    // A deck's run accepts the SPICE primitives `resistor`, `capacitor` and
    // `inductor` as leaves; with no deck here, they are the only ones.
    options.external_cells = Some(Vec::new());

    options.include_paths = super::input::hdl_include_paths(&args.includes, config)?;

    // Preprocessor macros, as a project's build settings give them.
    for name in &args.undefines {
        options.undefines.push(macro_name(name, "-U")?.to_owned());
    }
    for definition in &args.defines {
        let (name, value) = match definition.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (definition.as_str(), None),
        };
        options
            .defines
            .push((macro_name(name, "-D")?.to_owned(), value));
    }

    if verbose && !quiet {
        crate::console::line(format_args!("Verilog-A Compiler Options:"))?;
        crate::console::line(format_args!("  Include paths: {:?}", options.include_paths))?;
        crate::console::line(format_args!("  Defines: {:?}", options.defines))?;
        crate::console::line(format_args!("  Undefines: {:?}", options.undefines))?;
        crate::console::line(format_args!("  limexp = {}", options.limexp.keyword()))?;
        crate::console::line(format_args!(
            "  discipline resolution = {}",
            options.discipline_resolution.keyword()
        ))?;
        crate::console::line(format_args!(""))?;
    }
    // A deck has a narrower quoting grammar than a command line. Check
    // representability only when an example was actually requested.
    let mut usage_profile = String::new();
    if usage_source.is_some() {
        if let Some(mode) = args.discipline_resolution {
            usage_profile.push_str(&format!(" discipline_resolution={}", mode.keyword()));
        }
        for path in &options.include_paths {
            usage_profile.push_str(&format!(" incdir={}", usage_source_path(path)?));
        }
        for name in &options.undefines {
            usage_profile.push_str(&format!(" undef={name}"));
        }
        for (name, value) in &options.defines {
            let definition = match value {
                Some(value) => format!("{name}={value}"),
                None => name.clone(),
            };
            usage_profile.push_str(&format!(" define={}", quote_netlist_token(&definition)?));
        }
    }

    // Compile the model
    if !quiet {
        crate::console::line(format_args!("Compiling: {}", args.input.display()))?;
    }
    let compiler = VerilogACompiler::new(options);
    let limits = config.resources.limits();
    let provider = rspice_veriloga::preprocessor::BoundedFileSystemSourceProvider::new(
        rspice_veriloga::SourceProviderLimits {
            max_dependencies: usize::MAX,
            max_total_source_bytes: limits.max_dependency_source_bytes,
            max_include_depth: limits.max_include_depth,
            max_expanded_bytes: limits.max_expanded_source_bytes,
        },
        limits.max_netlist_bytes,
        limits.max_netlist_lines,
        &ProcessControl,
    );
    let backend = args.backend.map(|backend| match backend {
        crate::cli::CompileVaBackend::Native => rspice_veriloga::device::RuntimeBackend::NativeJit,
    });
    let compiled = compiler
        .compile_provider_module_for_backend_and_control(
            &provider,
            &args.input,
            args.module.as_deref(),
            backend,
            &ProcessControl,
        )
        .map_err(|error| compile_error(error, &args.input, args.module.as_deref()))?;
    if let Some(output) = args.output.as_deref() {
        publish::destinations::protect_sources(
            output,
            std::iter::once(args.input.as_path()).chain(
                compiled
                    .dependencies
                    .iter()
                    .map(std::path::PathBuf::as_path),
            ),
        )?;
    }
    let model = compiled.model;
    let parameters = &compiled.parameters;

    // Quiet suppresses all text; an explicitly requested file still publishes.
    if !quiet {
        for diagnostic in &compiled.diagnostics {
            crate::observability::compiler_diagnostic(diagnostic);
        }
        // Display model information
        crate::console::line(format_args!(""))?;
        crate::console::line(format_args!(
            "===================================================================="
        ))?;
        crate::console::line(format_args!("Module: {}", model.name))?;
        crate::console::line(format_args!(
            "===================================================================="
        ))?;
        crate::console::line(format_args!(""))?;

        // Ports, in the order an instance connects them.
        crate::console::line(format_args!("Ports ({}):", compiled.ports.len()))?;
        crate::console::line(format_args!(
            "  {:<20} {:<9} Discipline",
            "Name", "Direction"
        ))?;
        crate::console::line(format_args!("  {:-<20} {:-<9} {:-<15}", "", "", ""))?;
        for port in &compiled.ports {
            crate::console::line(format_args!(
                "  {:<20} {:<9} {}",
                port_text(port),
                port.direction.label(),
                port.discipline
            ))?;
        }
        crate::console::line(format_args!(""))?;

        // Internal nodes
        if model.internal_nodes > 0 {
            crate::console::line(format_args!("Internal Nodes: {}", model.internal_nodes))?;
            crate::console::line(format_args!(""))?;
        }

        // Parameters: the public ones, as declared. The compiled model's list
        // also holds the hidden slots of child instances, and keeps 0 for a
        // default computed from other parameters or a string.
        if !parameters.is_empty() {
            crate::console::line(format_args!("Parameters ({}):", parameters.len()))?;
            crate::console::line(format_args!(
                "  {:<20} {:<7} {:<15} Range",
                "Name", "Type", "Default"
            ))?;
            crate::console::line(format_args!(
                "  {:-<20} {:-<7} {:-<15} {:-<15}",
                "", "", "", ""
            ))?;

            for parameter in parameters {
                crate::console::line(format_args!(
                    "  {:<20} {:<7} {:<15} {}",
                    parameter.name,
                    type_name(parameter.value_type),
                    default_text(parameter).unwrap_or_else(|| "-".into()),
                    parameter
                        .range
                        .as_ref()
                        .map_or_else(|| "-".into(), range_text)
                ))?;
            }
            crate::console::line(format_args!(""))?;
        }

        // Branch equations (stamp programs)
        if args.detailed {
            crate::console::line(format_args!(
                "Branch Equations: {}",
                model.stamp_programs.len()
            ))?;
            for (i, program) in model.stamp_programs.iter().enumerate() {
                crate::console::line(format_args!(
                    "  [{}] {} stamp locations, {} jacobian entries",
                    i,
                    program.stamp_locations.len(),
                    program.jacobian_programs.len()
                ))?;
            }
            crate::console::line(format_args!(""))?;
        }

        // Summary
        crate::console::line(format_args!("Front-end compilation successful"))?;
        if backend.is_some() {
            crate::console::line(format_args!(
                "Native backend qualified with default parameters"
            ))?;
        }
    }

    // Machine-readable interface summary
    if let Some(ref output_path) = args.output {
        // Version 3: `ports` gives each header port's direction,
        // discipline, domain and declared range.
        // Version 4 is needed only when a parameter has an interval set.
        let has_intervals = parameters
            .iter()
            .any(|p| p.range.as_ref().is_some_and(|r| !r.intervals.is_empty()));
        let mut json = crate::observability::versioned_envelope(
            "rspice.compile_va",
            if has_intervals { 4 } else { 3 },
            serde_json::json!({
                "source": args.input.display().to_string(),
                "model": model.name,
                "limexp": model.limexp.keyword(),
                "terminals": model.terminal_names,
                "ports": compiled.ports.iter().map(port_json).collect::<Vec<_>>(),
                "internal_nodes": model.internal_nodes,
                "diagnostics": compiled.diagnostics,
                "parameters": parameters.iter().map(parameter_json).collect::<Vec<_>>(),
            }),
        );
        if backend.is_some() {
            json["qualified_backend"] = "native".into();
        }
        let text = serde_json::to_string_pretty(&json)
            .map_err(|e| CliError::output_json_error(output_path, e))?;
        let document = text + "\n";
        publish::artifact(output_path, |writer| {
            writer
                .write_all(document.as_bytes())
                .map_err(|error| CliError::output_error(output_path, error))
        })
        .map_err(|error| map_atomic_output_error(output_path, error))?;
        if !quiet {
            crate::console::line(format_args!(
                "Interface summary written to: {}",
                output_path.display()
            ))?;
        }
    }

    // Keep the first card bare. Even an override equal to the declared
    // default changes the model's answer to $param_given.
    if let Some(source) = usage_source {
        let (alias, master) = if simple_card_name(&model.name) {
            ("", model.name.as_str())
        } else {
            (" va_device", "va_device")
        };
        let instance = usage_instance(master, &compiled.ports);
        crate::console::line(format_args!(""))?;
        crate::console::line(format_args!("Usage in SPICE netlist:"))?;
        crate::console::line(format_args!("  .options limexp={}", model.limexp.keyword()))?;
        crate::console::line(format_args!(
            "  .va {}{alias} module={}{}",
            source,
            quote_netlist_token(&model.name)?,
            usage_profile
        ))?;
        crate::console::line(format_args!("  {instance}"))?;
        if let Some((name, value)) = parameters.iter().find_map(|parameter| {
            let value = parameter.default.as_ref()?.numeric()?;
            simple_card_name(&parameter.name).then_some((&parameter.name, value))
        }) {
            crate::console::line(format_args!(
                "  * Optional override (use instead of X1 to set $param_given({name}))"
            ))?;
            crate::console::line(format_args!("  * {instance} {name}={value}"))?;
        }
    }

    Ok(())
}

/// An escaped HDL name may contain delimiters on an X card.
fn simple_card_name(name: &str) -> bool {
    !name.eq_ignore_ascii_case("PARAMS")
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The deck binds conductors left bound first, just like the engine's
/// boundary mapping. Start from header ports so electrical vectors, whose
/// terminals are already scalar, are expanded exactly once.
fn usage_instance(module: &str, ports: &[rspice_veriloga::RuntimeAbiFormalPort]) -> String {
    let mut card = String::from("X1");
    let mut used = std::collections::HashSet::new();
    let mut connect = |base: &str| {
        let mut node = base.to_owned();
        // XyceReplace covers all the supported dialects' ground aliases.
        // PARAMS starts the X card's parameter list.
        let mut suffix = 2;
        while rspice_core::netlist::GroundPolicy::XyceReplace.is_ground(&node)
            || node.eq_ignore_ascii_case("PARAMS")
            || !used.insert(node.to_ascii_uppercase())
        {
            node = format!("{base}_{suffix}");
            suffix += 1;
        }
        card.push(' ');
        card.push_str(&node);
    };
    for port in ports {
        let mut name = port
            .name
            .replace(|c: char| !c.is_ascii_alphanumeric() && c != '_', "_");
        if name.starts_with(|c: char| c.is_ascii_digit()) {
            name.insert_str(0, "n_");
        }
        if let Some(range) = port.range {
            for bit in range.indices_msb_first() {
                if bit < 0 {
                    connect(&format!("{name}_neg{}", bit.unsigned_abs()));
                } else {
                    connect(&format!("{name}_{bit}"));
                }
            }
        } else {
            connect(&name);
        }
    }
    card.push(' ');
    card.push_str(module);
    card
}

fn type_name(value_type: CanonicalValueType) -> &'static str {
    match value_type {
        CanonicalValueType::Integer => "integer",
        CanonicalValueType::String => "string",
        _ => "real",
    }
}

/// A number as short as it reads exactly: `1e3`, `0.25`, `3e-8`.
fn number_text(value: f64) -> String {
    let plain = value.to_string();
    let scientific = format!("{value:e}");
    if scientific.len() < plain.len() {
        scientific
    } else {
        plain
    }
}

/// The default as the declaration states it: a constant, a quoted string,
/// or the expression that computes it per instance.
fn default_text(parameter: &DeclaredParameter) -> Option<String> {
    match &parameter.default {
        Some(RuntimeAbiParameterValue::Real(value)) => Some(number_text(*value)),
        Some(RuntimeAbiParameterValue::Integer(value)) => Some(value.to_string()),
        Some(RuntimeAbiParameterValue::String(text)) => Some(format!("{text:?}")),
        None => parameter.default_text.as_ref().map(ToString::to_string),
    }
}

fn range_value_text(value: &RuntimeAbiRangeValue) -> String {
    match value {
        RuntimeAbiRangeValue::Constant(value) => number_text(*value),
        RuntimeAbiRangeValue::Dependent(text) => text.to_string(),
    }
}

/// A range as a declaration writes it: `[0:10] exclude 5`, `(0:inf)`.
fn range_text(range: &RuntimeAbiParameterRange) -> String {
    let (open, lower) = match &range.lower {
        RuntimeAbiRangeBound::Unbounded => ('(', "-inf".to_string()),
        RuntimeAbiRangeBound::Inclusive(bound) => ('[', range_value_text(bound)),
        RuntimeAbiRangeBound::Exclusive(bound) => ('(', range_value_text(bound)),
    };
    let (upper, close) = match &range.upper {
        RuntimeAbiRangeBound::Unbounded => ("inf".to_string(), ')'),
        RuntimeAbiRangeBound::Inclusive(bound) => (range_value_text(bound), ']'),
        RuntimeAbiRangeBound::Exclusive(bound) => (range_value_text(bound), ')'),
    };
    let mut clauses = Vec::new();
    clauses.extend(range.intervals.iter().map(ToString::to_string));
    if range.lower != RuntimeAbiRangeBound::Unbounded
        || range.upper != RuntimeAbiRangeBound::Unbounded
    {
        clauses.push(format!("{open}{lower}:{upper}{close}"));
    }
    clauses.extend(
        range
            .exclude
            .iter()
            .map(|value| format!("exclude {}", range_value_text(value))),
    );
    clauses.join(" ")
}

/// One parameter of the `-o` summary. `default` is a constant default typed
/// as declared (a string for a string parameter), or null with
/// `default_expression` giving the source text of a default computed per
/// instance. `min`/`max` are constant bounds, `*_exclusive` says the bound
/// itself is refused, and `*_expression` gives a bound read from other
/// parameters; `exclude` lists excluded constants and expressions.
fn parameter_json(parameter: &DeclaredParameter) -> serde_json::Value {
    let value_json = |value: &RuntimeAbiRangeValue| match value {
        RuntimeAbiRangeValue::Constant(value) => serde_json::json!(value),
        RuntimeAbiRangeValue::Dependent(text) => serde_json::json!(text.as_str()),
    };
    let bound = |bound: Option<&RuntimeAbiRangeBound>| {
        let (value, exclusive) = match bound {
            Some(RuntimeAbiRangeBound::Inclusive(value)) => (Some(value), false),
            Some(RuntimeAbiRangeBound::Exclusive(value)) => (Some(value), true),
            Some(RuntimeAbiRangeBound::Unbounded) | None => (None, false),
        };
        let constant = match value {
            Some(RuntimeAbiRangeValue::Constant(value)) => Some(*value),
            _ => None,
        };
        let expression = match value {
            Some(RuntimeAbiRangeValue::Dependent(text)) => Some(text.to_string()),
            _ => None,
        };
        (constant, exclusive, expression)
    };
    let range = parameter.range.as_ref();
    let (min, min_exclusive, min_expression) = bound(range.map(|range| &range.lower));
    let (max, max_exclusive, max_expression) = bound(range.map(|range| &range.upper));
    let mut json = serde_json::json!({
        "name": parameter.name.as_str(),
        "type": type_name(parameter.value_type),
        "default": match &parameter.default {
            Some(RuntimeAbiParameterValue::Real(value)) => serde_json::json!(value),
            Some(RuntimeAbiParameterValue::Integer(value)) => serde_json::json!(value),
            Some(RuntimeAbiParameterValue::String(text)) => serde_json::json!(text.as_str()),
            None => serde_json::Value::Null,
        },
        "default_expression": parameter.default_text.as_deref(),
        "min": min,
        "min_exclusive": min_exclusive,
        "min_expression": min_expression,
        "max": max,
        "max_exclusive": max_exclusive,
        "max_expression": max_expression,
        "exclude": range
            .map(|range| range.exclude.iter().map(value_json).collect::<Vec<_>>())
            .unwrap_or_default(),
    });
    if let Some(range) = range.filter(|r| !r.intervals.is_empty()) {
        json["intervals"] = serde_json::json!(range.intervals);
    }
    json
}

fn usage_source_path(input: &std::path::Path) -> Result<String, CliError> {
    let absolute = std::path::absolute(input).map_err(|source| CliError::InputReadError {
        path: input.to_path_buf(),
        source,
    })?;
    let source = absolute
        .to_str()
        .filter(|source| !source.contains(['\r', '\n']))
        .ok_or_else(|| CliError::InvalidArgument {
            message: "--show-usage requires UTF-8 source and include paths without line breaks"
                .into(),
            suggestion: Some("rename the source file or omit --show-usage".into()),
        })?;
    quote_netlist_token(source)
}

/// A `-D`/`-U` macro name: a simple identifier, as `` `define `` takes.
fn macro_name<'a>(name: &'a str, flag: &str) -> Result<&'a str, CliError> {
    let mut characters = name.chars();
    let valid = characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '$'
        });
    if valid {
        Ok(name)
    } else {
        Err(CliError::InvalidArgument {
            message: format!("{flag} '{name}' does not name a preprocessor macro"),
            suggestion: Some(format!(
                "write {flag} NAME{}, with NAME a letter or '_' followed by letters, digits, '_' or '$'",
                if flag == "-D" { "[=VALUE]" } else { "" }
            )),
        })
    }
}

/// One field of the printed source line, quoted as the deck reads it back:
/// as written, so a Windows path keeps its separators.
fn quote_netlist_token(value: &str) -> Result<String, CliError> {
    rspice_core::netlist::lexer::quote_deck_path(value).ok_or_else(|| CliError::InvalidArgument {
        message: format!(
            "cannot print {value:?} losslessly on a SPICE source line because it contains both quote characters or a line break"
        ),
        suggestion: Some("rename it or omit --show-usage".into()),
    })
}

struct ProcessControl;
impl rspice_veriloga::PipelineControl for ProcessControl {
    fn is_cancelled(&self) -> bool {
        crate::abort::reason().is_some()
    }
}

fn compile_error(
    error: rspice_veriloga::ProviderCompileError,
    input: &std::path::Path,
    module: Option<&str>,
) -> CliError {
    use rspice_veriloga::preprocessor::SourceResource;
    use rspice_veriloga::{CompileError, ProviderCompileError};
    match error {
        ProviderCompileError::Compile {
            source: CompileError::Cancelled(_),
            ..
        } => CliError::Interrupted,
        ProviderCompileError::Source(error) if error.cancelled => CliError::Interrupted,
        ProviderCompileError::Source(error) if error.resource_limit.is_some() => {
            let limit = error.resource_limit.expect("matched resource failure");
            let resource = match limit.resource {
                SourceResource::RootBytes => rspice_core::ResourceKind::NetlistBytes,
                SourceResource::RootLines => rspice_core::ResourceKind::NetlistLines,
                SourceResource::TotalSourceBytes | SourceResource::Dependencies => {
                    rspice_core::ResourceKind::DependencySourceBytes
                }
                SourceResource::IncludeDepth => rspice_core::ResourceKind::IncludeDepth,
                SourceResource::ExpandedBytes => rspice_core::ResourceKind::ExpandedSourceBytes,
            };
            CliError::ResourceLimit {
                path: error.file.unwrap_or_else(|| input.to_path_buf()),
                source: rspice_core::ResourceLimitError {
                    resource,
                    requested: limit.requested,
                    limit: limit.limit,
                },
            }
        }
        ProviderCompileError::Source(rspice_veriloga::PreprocessorError {
            io_error: Some(source),
            file,
            ..
        }) => {
            let path = file.unwrap_or_else(|| input.to_path_buf());
            let source = std::sync::Arc::try_unwrap(source)
                .unwrap_or_else(|source| std::io::Error::new(source.kind(), source));
            if source.kind() == std::io::ErrorKind::NotFound {
                CliError::InputNotFound { path, source }
            } else {
                CliError::InputReadError { path, source }
            }
        }
        ProviderCompileError::Source(source) => {
            let diagnostic = rspice_veriloga::SourceCompileDiagnostic::from(&source);
            let error = CliError::VerilogAError {
                message: source.message,
            };
            let mut details = error.details();
            details.path = source.file.map(|path| path.display().to_string());
            details.line = (source.line > 0).then_some(source.line);
            details.diagnostics.push(diagnostic);
            CliError::reported(error.to_string(), Some(details))
        }
        ProviderCompileError::Compile {
            source,
            mut diagnostics,
        } => {
            if module.is_none() {
                for diagnostic in &mut diagnostics {
                    diagnostic.explain_module_selection("with --module <name>", input);
                }
            }
            let error = CliError::VerilogAError {
                message: if diagnostics.is_empty() {
                    source.to_string()
                } else {
                    diagnostics
                        .iter()
                        .map(|diagnostic| diagnostic.message.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                },
            };
            let mut details = error.details();
            if let Some(primary) = diagnostics.first() {
                details.path = primary.path.clone();
                details.line = primary.line;
            }
            details.diagnostics = diagnostics;
            CliError::reported(error.to_string(), Some(details))
        }
    }
}

/// A port as the header writes it: `d[7:0]` for a vector.
fn port_text(port: &rspice_veriloga::RuntimeAbiFormalPort) -> String {
    match port.range {
        Some(range) => format!("{}[{}:{}]", port.name, range.msb, range.lsb),
        None => port.name.to_string(),
    }
}

/// One header port in the interface summary.
fn port_json(port: &rspice_veriloga::RuntimeAbiFormalPort) -> serde_json::Value {
    serde_json::json!({
        "name": port.name,
        "direction": port.direction.label(),
        "discipline": port.discipline,
        "domain": port.domain.label(),
        "msb": port.range.map(|range| range.msb),
        "lsb": port.range.map(|range| range.lsb),
    })
}
