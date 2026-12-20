//! The files a deck's `.SAVEBIAS` cards write: an operating point the run
//! solved, as one `.nodeset` card a later run reads back with `.LOADBIAS`.
//!
//! An operating point, the analyses that solve one first (AC, noise and the
//! rest) and a transient's starting point are written as LTspice writes
//! them; `time=` picks a transient's point, `DC1=` to `DC3=` a DC sweep's,
//! and `temp=` and `step=` a `.STEP` coordinate's. Every context records the
//! points its cards pick, and the run writes each card's file once it has
//! finished, holding the latest point recorded for it, as LTspice rewrites
//! the file at each point and keeps the last. A `.LOADBIAS` of the same file
//! was read when the deck was, so a deck that loads and saves one file
//! starts from the old point and leaves the new one.
//!
//! A file lands in the deck's folder; a card whose file leaves that folder
//! is refused before the run solves anything.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use rspice_core::netlist::bias_file::{BiasCoordinate, BiasPoint, is_device_internal_node};
use rspice_core::netlist::{AnalysisCommand, BiasSave};
use rspice_core::solver::SimulationResult;

use super::RunContext;
use crate::cli::{CliError, RunArgs};

/// One point a card picked: the card's file, the text it would hold, and
/// where the point stands in the run, so the latest one is written.
struct Recorded {
    file: String,
    order: (usize, u64),
    text: String,
}

fn log() -> MutexGuard<'static, Vec<Recorded>> {
    static LOG: OnceLock<Mutex<Vec<Recorded>>> = OnceLock::new();
    LOG.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// While it lives, the run's recorded points do; a run that fails before it
/// writes them leaves no file behind.
pub(super) struct Recording;

impl Drop for Recording {
    fn drop(&mut self) {
        log().clear();
    }
}

/// Refuse a card whose file would land outside the deck's folder, or on a
/// file the run reads or writes, before the run solves anything.
pub(super) fn check_destinations(
    netlist: &rspice_core::Netlist,
    args: &RunArgs,
) -> Result<(), CliError> {
    for card in &netlist.bias_files.saves {
        let destination = destination(card, args)?;
        if let Some(registry) = crate::commands::publish::destinations::current() {
            registry.reserve(
                &destination,
                crate::commands::publish::destinations::Role::BIAS,
            )?;
        }
    }
    Ok(())
}

fn destination(card: &BiasSave, args: &RunArgs) -> Result<PathBuf, CliError> {
    let named = rspice_core::netlist::source_path_literal_to_host_path(&card.path);
    if named.has_root() || named.is_absolute() {
        return Err(CliError::InvalidArgument {
            message: format!(
                "{}: .SAVEBIAS {} names a file by an absolute path; the file is written in \
                 the deck's folder",
                card.origin, card.path
            ),
            suggestion: Some(
                "name a file inside the deck's folder, such as a bare file name".to_owned(),
            ),
        });
    }
    match super::control::deck_directory_destination(&card.path, args)? {
        Ok(destination) => Ok(destination),
        Err((destination, directory)) => Err(CliError::InvalidArgument {
            message: format!(
                "{}: .SAVEBIAS {} resolves to {}, outside the deck's folder {}",
                card.origin,
                card.path,
                destination.display(),
                directory.display()
            ),
            suggestion: Some(
                "name a file inside the deck's folder, such as a bare file name".to_owned(),
            ),
        }),
    }
}

/// Where this context's points stand in the run.
fn coordinate(ctx: &RunContext<'_>) -> BiasCoordinate {
    let temperature = ctx
        .netlist
        .options
        .temp
        .unwrap_or_else(|| ctx.engine.config().temperature - 273.15);
    BiasCoordinate {
        temperature,
        step: ctx
            .run_coordinate()
            .map_or(0, rspice_core::execution::RunCoordinate::ordinal),
    }
}

fn circuit(args: &RunArgs) -> String {
    if crate::commands::is_stdin(&args.input) {
        return "<stdin>".to_owned();
    }
    std::path::absolute(&args.input)
        .unwrap_or_else(|_| args.input.clone())
        .display()
        .to_string()
}

/// The nodes a card writes from one solved point, in the solver's order:
/// every net's voltage, and with `internal` every device's internal nodes.
/// Names are written in lower case, as LTspice writes them; a deck reads
/// them back whatever their case.
fn nodes<'a>(
    card: &BiasSave,
    voltages: impl Iterator<Item = (&'a str, f64)>,
) -> Vec<(String, f64)> {
    voltages
        .filter(|(name, value)| {
            value.is_finite() && (card.internal || !is_device_internal_node(name))
        })
        .map(|(name, value)| (name.to_ascii_lowercase(), value))
        .collect()
}

/// The node voltages of a DC result, without ground, event-only nets,
/// a Verilog-A instance's unknowns or a net whose potential is not a voltage.
fn operating_point_voltages(result: &SimulationResult) -> impl Iterator<Item = (&str, f64)> {
    (1..result.node_voltages.len()).filter_map(move |node| {
        (result.event_only_node_kind(node).is_none()
            && result.instance_unknown(node).is_none()
            && result.potential_units(node).is_none())
        .then(|| {
            result
                .node_names
                .get(node)
                .map(|name| (name.as_str(), result.node_voltages[node]))
        })
        .flatten()
    })
}

fn record(ctx: &RunContext<'_>, card: &BiasSave, point: BiasPoint, nodes: &[(String, f64)]) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let text = card.file_text(&circuit(ctx.args), point, nodes);
    log().push(Recorded {
        file: card.path.clone(),
        order: (point.coordinate.step, NEXT.fetch_add(1, Ordering::Relaxed)),
        text,
    });
}

/// An operating point, which every card of this coordinate without `DCn=`
/// writes.
pub(super) fn record_operating_point(ctx: &RunContext<'_>, result: &SimulationResult) {
    let coordinate = coordinate(ctx);
    for card in &ctx.netlist.bias_files.saves {
        if card.selects(coordinate) && card.sweep.iter().all(Option::is_none) {
            let nodes = nodes(card, operating_point_voltages(result));
            record(
                ctx,
                card,
                BiasPoint {
                    coordinate,
                    time: None,
                },
                &nodes,
            );
        }
    }
}

/// A DC sweep's point its `DCn=` values pick, or its first point.
pub(super) fn record_dc_sweep(ctx: &RunContext<'_>, result: &rspice_core::engine::DcSweepResult) {
    let coordinate = coordinate(ctx);
    let axes = result.axes.len();
    for card in &ctx.netlist.bias_files.saves {
        if !card.selects(coordinate) {
            continue;
        }
        // The first swept source is the innermost axis, which varies fastest.
        let picked = (0..result.points.len()).find(|&row| {
            let sweep = (0..axes.min(3))
                .filter_map(|axis| result.axis_value(axes - 1 - axis, row))
                .collect::<Vec<_>>();
            card.selects_sweep_point(row, &sweep)
        });
        if let Some(row) = picked {
            let nodes = nodes(card, operating_point_voltages(&result.points[row].result));
            record(
                ctx,
                card,
                BiasPoint {
                    coordinate,
                    time: None,
                },
                &nodes,
            );
        }
    }
}

/// A transient's point its `time=` picks, or its starting point, read back
/// from the rows its run stored.
pub(super) fn record_transient(
    ctx: &RunContext<'_>,
    stored: &mut super::stored_transient::StoredTransient,
) -> Result<(), CliError> {
    let coordinate = coordinate(ctx);
    let Some(last) = stored.rows.last_time()? else {
        return Ok(());
    };
    for card in &ctx.netlist.bias_files.saves {
        if !card.selects(coordinate) || card.sweep.iter().any(Option::is_some) {
            continue;
        }
        let Some(threshold) = card.transient_threshold(last) else {
            continue;
        };
        let Some((row, time)) = stored.rows.first_row_from(threshold)? else {
            continue;
        };
        let shell = &stored.shell;
        let voltages = stored.rows.voltages_at(row)?;
        let nodes = nodes(
            card,
            voltages.iter().filter_map(|&(node, value)| {
                let analog = shell.event_only_nodes.get(node).is_none_or(Option::is_none)
                    && shell
                        .instance_unknowns
                        .get(node)
                        .is_none_or(Option::is_none)
                    && shell.potential_units.get(node).is_none_or(Option::is_none);
                analog
                    .then(|| shell.node_names.get(node))
                    .flatten()
                    .map(|name| (name.as_str(), value))
            }),
        );
        record(
            ctx,
            card,
            BiasPoint {
                coordinate,
                time: Some(time),
            },
            &nodes,
        );
    }
    Ok(())
}

/// A small-signal analysis solves the operating point it linearizes at
/// without publishing it: a card writes that point, as LTspice writes it.
pub(super) fn record_after(
    ctx: &RunContext<'_>,
    analysis: &AnalysisCommand,
) -> Result<(), CliError> {
    if !matches!(
        analysis,
        AnalysisCommand::Ac { .. }
            | AnalysisCommand::Noise { .. }
            | AnalysisCommand::Tf { .. }
            | AnalysisCommand::Disto { .. }
            | AnalysisCommand::PoleZero { .. }
            | AnalysisCommand::Sensitivity { .. }
            | AnalysisCommand::Sp { .. }
            | AnalysisCommand::Stb { .. }
    ) {
        return Ok(());
    }
    let coordinate = coordinate(ctx);
    if !ctx
        .netlist
        .bias_files
        .saves
        .iter()
        .any(|card| card.selects(coordinate) && card.sweep.iter().all(Option::is_none))
    {
        return Ok(());
    }
    let (result, _) = ctx
        .engine
        .run_dc_op_with_report_and_abort(ctx.netlist, &crate::abort::ProcessAbort)
        .map_err(|error| match error {
            rspice_core::SimulationError::Aborted => {
                super::cancellation_cli_error(ctx.args.timeout)
            }
            source => CliError::CoreSimulationError {
                source,
                analysis: Some("DC OP for .SAVEBIAS".to_owned()),
            },
        })?;
    record_operating_point(ctx, &result);
    Ok(())
}

/// Write the latest point each card recorded, one line naming each file;
/// returns the files written.
pub(super) fn publish(args: &RunArgs, quiet: bool) -> Result<Vec<PathBuf>, CliError> {
    let recorded = std::mem::take(&mut *log());
    let mut latest: Vec<Recorded> = Vec::new();
    for point in recorded {
        match latest.iter_mut().find(|known| known.file == point.file) {
            Some(known) if known.order < point.order => *known = point,
            Some(_) => {}
            None => latest.push(point),
        }
    }
    let mut written = Vec::with_capacity(latest.len());
    for point in latest {
        let destination = match super::control::deck_directory_destination(&point.file, args)? {
            Ok(destination) => destination,
            // Refused before the run; a file that cannot land is never written.
            Err(_) => continue,
        };
        super::publish::deck_output(
            &destination,
            crate::commands::publish::destinations::Role::BIAS,
            point.text.as_bytes(),
        )?;
        if !quiet {
            crate::console::line(format_args!("wrote {}", destination.display()))?;
        }
        written.push(destination);
    }
    Ok(written)
}
