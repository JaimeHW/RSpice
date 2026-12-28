//! Read-only result processing. No deck, circuit elaboration or solver is involved.
use std::path::Path;

use rspice_core::{Netlist, ResourceLimits};
use rspice_results::stored_transient::{StoredTransientRun, fill_event_traces, first_non_finite};
use rspice_results_store::FileIo;
use serde_json::json;

use super::export_table::{ColumnData, ExportColumn, ExportTable, type_unit};
use super::{publish, store_input, waveform_io};
use crate::abort::ProcessAbort;
use crate::cli::{CliError, Config, InputFormat, OutputFormat, ResultsCommands};

mod inspect;
mod measure;

pub fn execute(args: ResultsCommands, config: &Config, quiet: bool) -> Result<(), CliError> {
    let input = match &args {
        ResultsCommands::Inspect { input, .. }
        | ResultsCommands::Measure { input, .. }
        | ResultsCommands::Derive { input, .. } => input,
    };
    std::fs::metadata(input).map_err(|source| CliError::InputNotFound {
        path: input.clone(),
        source,
    })?;
    let limits = config.resources.limits();
    match args {
        ResultsCommands::Inspect {
            input,
            section,
            json,
        } => inspect::inspect(&input, section.as_deref(), limits, json, quiet),
        ResultsCommands::Measure { input, meas, json } => {
            measure::measure(&input, &meas, limits, json, quiet)
        }
        ResultsCommands::Derive {
            input,
            expression,
            output,
            json,
        } => {
            publish::destinations::protect_sources(&output, config.source_paths())?;
            publish::destinations::protect_result_source(&output, &input)?;
            derive(&input, &expression, &output, limits, json, quiet)
        }
    }
}

fn invalid(message: impl Into<String>) -> CliError {
    CliError::InvalidArgument {
        message: message.into(),
        suggestion: None,
    }
}

fn unavailable(message: impl Into<String>) -> CliError {
    CliError::VerificationFailed {
        message: message.into(),
    }
}

fn evaluation(error: rspice_core::SimulationError) -> CliError {
    match error {
        rspice_core::SimulationError::ResourceLimit(_) | rspice_core::SimulationError::Aborted => {
            error.into()
        }
        _ => unavailable(format!("cannot evaluate on the stored transient: {error}")),
    }
}

// Stored projections and reducers run synchronously. Check the whole evaluation
// before reporting a measurement or staging a chunk, since a single overflow
// could otherwise disappear inside a plausible-looking MIN, MAX or crossing.
fn finite_evaluation<T>(f: impl FnOnce() -> Result<T, CliError>) -> Result<T, CliError> {
    let (result, substituted) = rspice_core::netlist::expr::observe_xyce_substitutions(f);
    let value = result?;
    if substituted {
        return Err(unavailable(
            "non-finite expression result on saved evidence (overflow or invalid operation)",
        ));
    }
    Ok(value)
}

// Neither the temperature defaults of a synthetic deck nor a new random
// draw is evidence from the stored circuit. Probe arguments are names, so
// V(temp) remains usable. Check numeric spellings before they round to zero.
fn check_tokens(body: &str, measurement: bool) -> Result<(), CliError> {
    use rspice_core::netlist::lexer::{TokenKind as T, tokenize};
    if !measurement {
        rspice_core::netlist::expr::parse_expression(body)
            .map_err(|e| invalid(format!("invalid transient expression: {e}")))?;
    }
    let tokens = tokenize(body).map_err(|e| invalid(e.to_string()))?;
    let mut probe = false;
    for (i, token) in tokens.iter().enumerate() {
        let next = tokens.get(i + 1).map(|t| &t.kind);
        match &token.kind {
            T::Ident(name) if !probe && (!measurement || i > 0) => {
                let symbol = name.to_ascii_uppercase();
                let call = matches!(next, Some(T::LParen));
                probe = call && matches!(symbol.as_str(), "V" | "I" | "D" | "E" | "N");
                if matches!(symbol.as_str(), "TEMP" | "TEMPER" | "TNOM" | "VT")
                    || call
                        && matches!(
                            symbol.as_str(),
                            "RAND"
                                | "RANDOM"
                                | "GAUSS"
                                | "AGAUSS"
                                | "UNIF"
                                | "AUNIF"
                                | "MC"
                                | "FLAT"
                                | "LIMIT"
                        )
                {
                    return Err(unavailable(format!(
                        "'{name}' needs original deck state not recorded in the store"
                    )));
                }
            }
            T::RParen => probe = false,
            T::Expression(inner) if measurement => check_tokens(inner, false)?,
            T::StringLit(_) | T::Expression(_) => {
                return Err(invalid("expected a numeric waveform expression"));
            }
            T::Number(value) if !probe => {
                let mantissa = token
                    .lexeme
                    .split(['e', 'E', 'd', 'D'])
                    .next()
                    .unwrap_or_default();
                if !value.is_finite()
                    || (*value == 0.0 && mantissa.bytes().any(|b| matches!(b, b'1'..=b'9')))
                {
                    return Err(invalid(format!(
                        "'{}' is outside the saved result's numeric precision",
                        token.lexeme
                    )));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

// Each argument is one body, never a deck fragment. In particular, reject
// line continuations, comment truncation and output redirection.
fn parse(bodies: &[String], measurement: bool) -> Result<Netlist, CliError> {
    let mut text = String::from("Stored transient\n");
    for body in bodies {
        if body.trim().is_empty()
            || body.contains(['\n', '\r', '\0', ';', '$', '\\'])
            || body.contains("//")
        {
            return Err(invalid(
                "expected one nonempty, uncommented statement per argument",
            ));
        }
        check_tokens(body, measurement)?;
        if measurement {
            text.push_str(&format!(".meas tran {body}\n"));
        } else {
            if body.contains(['{', '}']) {
                return Err(invalid("supply the expression without surrounding braces"));
            }
            text.push_str(&format!(".print tran {{{body}}}\n"));
        }
    }
    text.push_str(".end\n");
    // Bind probes against the stored signal map during evaluation. A
    // deck-level symbol check would look for devices in this empty circuit.
    let netlist = finite_evaluation(|| {
        Netlist::parse_with_abort(&text, &ProcessAbort).map_err(|error| {
            if crate::abort::reason().is_some() {
                CliError::Interrupted
            } else {
                invalid(format!("invalid saved-result request: {error}"))
            }
        })
    })?;
    if let Some(diagnostic) = netlist.diagnostics.first() {
        return Err(invalid(diagnostic.message.clone()));
    }
    if netlist.measurements.len() != if measurement { bodies.len() } else { 0 }
        || (!measurement && netlist.output_requests.len() != bodies.len())
    {
        return Err(invalid("expected exactly one request per argument"));
    }
    Ok(netlist)
}

struct Saved {
    run: StoredTransientRun<FileIo>,
    values: usize,
}

impl Saved {
    fn open(path: &Path, limits: ResourceLimits) -> Result<Self, CliError> {
        if waveform_io::detect_format(path) != InputFormat::Rsr {
            return Err(unavailable(
                "processing requires a complete .rsr store with the exact accepted transient rows and events; projected results cannot establish this evidence",
            ));
        }
        let store_input::CheckedReader {
            reader,
            values,
            notes,
        } = store_input::inspect_reader(path, limits)?;
        if !notes.is_empty() {
            return Err(unavailable(format!(
                "cannot process results store '{}': {}",
                path.display(),
                notes.join("; ")
            )));
        }
        let samples = usize::try_from(reader.rows())
            .unwrap_or(usize::MAX)
            .saturating_mul(reader.slots().saturating_add(1));
        // Keep native events, including every X and Z transition, even for
        // statements that can stream the analog columns.
        budget(path, values.saturating_sub(samples), limits)?;
        let read = |e| store_input::read_error(path, e);
        let mut run = StoredTransientRun::from_reader_leaving_events(reader).map_err(read)?;
        if let Some((slot, row, value)) =
            first_non_finite(&run.reader, &run.targets).map_err(read)?
        {
            return Err(unavailable(format!(
                "non-finite stored value {value} in slot {slot} at row {row}"
            )));
        }
        fill_event_traces(&run.reader, &mut run.shell).map_err(read)?;
        Ok(Self { run, values })
    }

    fn materialize(&mut self, path: &Path, limits: ResourceLimits) -> Result<(), CliError> {
        budget(path, self.values, limits)?;
        self.run
            .read_all()
            .map_err(|e| store_input::read_error(path, e))
    }
}

fn budget(path: &Path, values: usize, limits: ResourceLimits) -> Result<(), CliError> {
    waveform_io::enforce_resource_limit(
        path,
        rspice_core::ResourceKind::ResultValues,
        values,
        limits.max_result_values,
    )
}

fn derive(
    path: &Path,
    expressions: &[String],
    output: &Path,
    limits: ResourceLimits,
    json: bool,
    quiet: bool,
) -> Result<(), CliError> {
    let format = match waveform_io::detect_format(output) {
        InputFormat::Csv => OutputFormat::Csv,
        InputFormat::Tsv => OutputFormat::Tsv,
        InputFormat::Json => OutputFormat::Json,
        _ => {
            return Err(invalid(
                "derived table output requires a .csv, .tsv or .json extension",
            ));
        }
    };
    let netlist = parse(expressions, false)?;
    let mut saved = Saved::open(path, limits)?;
    let rows = saved.run.reader.rows();
    let transaction = publish::begin()?;
    if format != OutputFormat::Json
        && saved.run.parameters.is_empty()
        && !rspice_core::analysis::tran_print_operands_read_other_rows(&netlist)
    {
        let StoredTransientRun {
            shell,
            reader,
            targets,
            ..
        } = &mut saved.run;
        let chunks = reader.chunk_spans().map(|(first, count)| {
            rspice_results::stored_transient::fill_rows(reader, targets, shell, first, count)
                .map_err(|e| store_input::read_error(path, e))?;
            project(path, &netlist, expressions, shell, limits)
        });
        let delimiter = if format == OutputFormat::Csv {
            ','
        } else {
            '\t'
        };
        publish::artifact(output, |writer| {
            ExportTable::write_delimited_chunks(writer, output, delimiter, chunks)
        })
        .map_err(|error| crate::cli::map_atomic_output_error(output, error))?;
    } else {
        saved.materialize(path, limits)?;
        project(path, &netlist, expressions, &mut saved.run.shell, limits)?
            .write(output, format)?;
    }
    transaction.commit_reports(|| {
        if json {
            let payload =
                json!({"input":path,"output":output,"rows":rows,"expressions":expressions});
            crate::console::json(
                &crate::observability::envelope("rspice.results.derive", payload),
                true,
            )
        } else if !quiet {
            crate::console::line(format_args!("Wrote {rows} rows to {}", output.display()))
        } else {
            Ok(())
        }
    })
}

fn project(
    path: &Path,
    netlist: &Netlist,
    expressions: &[String],
    shell: &mut rspice_core::engine::TransientResult,
    limits: ResourceLimits,
) -> Result<ExportTable, CliError> {
    budget(
        path,
        shell
            .time
            .len()
            .saturating_mul(expressions.len().saturating_add(1)),
        limits,
    )?;
    let values = finite_evaluation(|| {
        rspice_core::analysis::evaluate_tran_output_requests_with_abort(
            netlist,
            shell,
            limits,
            &ProcessAbort,
        )
        .map_err(evaluation)
    })?;
    if values.len() != expressions.len() {
        return Err(unavailable("each expression must yield one complete trace"));
    }
    let mut names = std::collections::HashSet::new();
    let mut columns = Vec::with_capacity(values.len());
    for (expression, (_, kind, samples)) in expressions.iter().zip(values) {
        let name = expression.trim().to_string();
        // `@X1[gm]` and `@X1[GM]` are two variables of a Verilog-A module: one
        // text in any case is one column only where it reads the same signals.
        let reads = rspice_core::netlist::expr::parse_expression(&name)
            .map(|expression| format!("{expression:?}"))
            .unwrap_or_default();
        if !names.insert((name.to_ascii_lowercase(), reads)) || name.eq_ignore_ascii_case("time") {
            return Err(invalid(format!("duplicate output column '{name}'")));
        }
        if samples.len() != shell.time.len() || !samples.iter().all(|v| v.is_finite()) {
            return Err(unavailable(format!(
                "'{name}' has missing or non-finite samples"
            )));
        }
        columns.push(ExportColumn {
            name,
            var_type: kind.into(),
            unit: type_unit(kind).map(String::from),
            data: ColumnData::Real(samples),
        });
    }
    Ok(ExportTable {
        analysis: "transient".into(),
        plot_name: "Transient Analysis".into(),
        scale_name: "time".into(),
        scale_type: "time".into(),
        scale_unit: Some("s".into()),
        logarithmic: false,
        scale: std::mem::take(&mut shell.time),
        columns,
    })
}
