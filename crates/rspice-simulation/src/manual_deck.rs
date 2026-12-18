//! Running a hand-written deck.
//!
//! Composes the source a Netlist-workspace run executes and queues the
//! analyses the deck itself declares, rather than the ones the Simulate
//! workspace configured.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
#![cfg_attr(not(test), deny(clippy::panic, clippy::unreachable))]

use crate::execution_options::SpecExecutionOptions;
use crate::preparation::QueuedAnalysis;
use rspice_core::netlist::{
    AnalysisCommand, ElementKind, FreqVariation, Netlist, PoleZeroAnalysisType,
    PoleZeroTransferType, StepCommand, StepTarget,
};
use rspice_simulation_contract::analysis_spec::{AnalysisSpec, HbToneSpec};
use rspice_simulation_contract::config::{
    AcAnalysisConfig, AnalysisConfig, DcSweepConfig, FrequencySweep, NoiseAnalysisConfig,
    NoiseSweepType, PoleZeroConfig, PzAnalysisType, SensitivityConfig, TransientAnalysisConfig,
};

use crate::sweeps::{CornerBaseMode, TempRunConfig, expand_step_sweep_values};

mod periodic;
pub(crate) use periodic::has_pss_card;
mod recorded_fft;

/// Why a deck's analyses could not be queued.
#[derive(Debug)]
pub enum ManualDeckError {
    /// What is wrong with the deck's analysis cards, one message per problem.
    Cards(Vec<String>),
    /// The engine's refusal of an analysis the deck asks for, over the circuit
    /// the deck describes, met while lowering the card: a driven `.PSS` reads
    /// its tone list off the elaborated circuit, and a circuit the periodic
    /// steady state cannot take part in is refused there, by the engine's
    /// capability gate, with its token, instance and analysis.
    Refused(Box<crate::error::SimulationError>),
}

impl ManualDeckError {
    /// The error as the messages a deck's card problems are reported in.
    pub fn into_messages(self) -> Vec<String> {
        match self {
            Self::Cards(messages) => messages,
            Self::Refused(refusal) => vec![refusal.to_string()],
        }
    }
}

impl From<Vec<String>> for ManualDeckError {
    fn from(messages: Vec<String>) -> Self {
        Self::Cards(messages)
    }
}

/// Parse authored analyses; returned tasks still require snapshot validation and authorization.
#[cfg(any(test, feature = "test-support"))]
pub fn build_manual_deck_queue(
    reference_temperature_celsius: f64,
    source: &str,
) -> Result<Vec<QueuedAnalysis>, Vec<String>> {
    build_manual_deck_queue_with_runtimes(
        reference_temperature_celsius,
        source,
        &crate::veriloga::PreparedVerilogARuntimeSet::default(),
        rspice_core::ResourceLimits::default(),
    )
    .map_err(ManualDeckError::into_messages)
}

/// Parse authored analyses for a deck whose Verilog-A and HDL sources are
/// the run's sealed runtimes, with an engine refusal met while lowering kept
/// as the structured refusal it is.
///
/// A driven `.PSS` takes its tone list from the circuit's elaborated sources,
/// so lowering it elaborates the circuit, and a `.veriloga` directive that
/// names a sealed key elaborates only against the runtimes the run carries.
///
/// The deck is read under `limits`, the limits its run executes under, so a
/// deck the run takes is never refused here.
pub fn build_manual_deck_queue_with_runtimes(
    reference_temperature_celsius: f64,
    source: &str,
    runtimes: &crate::veriloga::PreparedVerilogARuntimeSet,
    limits: rspice_core::ResourceLimits,
) -> Result<Vec<QueuedAnalysis>, ManualDeckError> {
    build_manual_deck_queue_with_abort(
        reference_temperature_celsius,
        source,
        runtimes,
        limits,
        &rspice_core::NoAbort,
    )
}

/// [`build_manual_deck_queue_with_runtimes`], whose parse of the deck stops
/// once `abort` is raised. A stopped parse is refused as one that failed;
/// whoever raised `abort` reads no verdict from it.
pub fn build_manual_deck_queue_with_abort(
    reference_temperature_celsius: f64,
    source: &str,
    runtimes: &crate::veriloga::PreparedVerilogARuntimeSet,
    limits: rspice_core::ResourceLimits,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<Vec<QueuedAnalysis>, ManualDeckError> {
    let source = compose_manual_deck_source(source);
    let options = rspice_core::netlist::NetlistParseOptions {
        resource_limits: limits,
        ..Default::default()
    };
    let parsed = Netlist::parse_with_options_and_abort(&source, options, abort)
        .map_err(|err| vec![format!("Netlist parse error: {err}")])?;
    build_manual_deck_queue_of_parsed(reference_temperature_celsius, &source, &parsed, runtimes)
}

/// [`build_manual_deck_queue_with_runtimes`] for a deck already parsed:
/// `parsed` is the parse of `deck`, read here rather than parsed again. A
/// run's preparation queues its deck from the one parse it makes of it.
pub fn build_manual_deck_queue_of_parsed(
    reference_temperature_celsius: f64,
    deck: &str,
    parsed: &Netlist,
    runtimes: &crate::veriloga::PreparedVerilogARuntimeSet,
) -> Result<Vec<QueuedAnalysis>, ManualDeckError> {
    let periodic_tasks = periodic::parse_periodic_tasks(parsed, deck, runtimes)?;
    queue_manual_deck_analyses(reference_temperature_celsius, deck, parsed, periodic_tasks)
        .map_err(ManualDeckError::Cards)
}

/// Why a deck with nothing to run does not run: it names no analysis, or
/// only cards that run none, as `.temp` alone does.
const NO_ANALYSIS: &str = "the deck has no analysis, such as .op, .ac or .tran";

/// Queue the deck's own analyses around its lowered periodic tasks.
///
/// `deck` is the source `parsed` was read from, with its includes expanded
/// wherever the caller has them.
fn queue_manual_deck_analyses(
    reference_temperature_celsius: f64,
    deck: &str,
    parsed: &Netlist,
    periodic_tasks: Vec<QueuedAnalysis>,
) -> Result<Vec<QueuedAnalysis>, Vec<String>> {
    if parsed.analyses.is_empty() && periodic_tasks.is_empty() {
        return Err(vec![NO_ANALYSIS.to_owned()]);
    }

    let step_count = parsed
        .analyses
        .iter()
        .filter(|command| matches!(command, AnalysisCommand::Step(_)))
        .count();
    let mc_count = parsed
        .analyses
        .iter()
        .filter(|command| matches!(command, AnalysisCommand::MonteCarlo(_)))
        .count();
    // A `.STEP` over a swept analysis is a family: one analysis per point,
    // nested `.STEP` cards included. It claims the deck's temperature and
    // parameter steps alike, so neither older plan runs beside it.
    let step_family_plan = match build_step_family_plan(reference_temperature_celsius, parsed) {
        Ok(plan) => plan,
        Err(err) => return Err(vec![err]),
    };
    let mut preflight_errors = Vec::new();
    if step_count > 1 && step_family_plan.is_none() {
        preflight_errors.push(format!(
            "Manual deck runs support one .step command per run; found {step_count}. Split independent sweeps into separate runs."
        ));
    }
    if mc_count > 1 {
        preflight_errors.push(format!(
            "Manual deck runs support one .mc command per run; found {mc_count}. Split independent Monte Carlo studies into separate runs."
        ));
    }
    if !preflight_errors.is_empty() {
        return Err(preflight_errors);
    }

    let (temperature_plan, parameter_step_plan) = if step_family_plan.is_some() {
        (None, None)
    } else {
        let temperature_plan = match build_temperature_plan(&parsed.analyses) {
            Ok(plan) => plan,
            Err(err) => return Err(vec![err]),
        };
        match build_parameter_step_plan(parsed) {
            Ok(plan) => (temperature_plan, plan),
            Err(err) => return Err(vec![err]),
        }
    };
    let monte_carlo_plan = match build_monte_carlo_transient_plan(
        reference_temperature_celsius,
        parsed,
        deck,
        [&temperature_plan, &parameter_step_plan, &step_family_plan],
    ) {
        Ok(plan) => plan,
        Err(err) => return Err(vec![err]),
    };
    let plans = [
        temperature_plan,
        parameter_step_plan,
        step_family_plan,
        monte_carlo_plan,
    ];
    let family = plans
        .iter()
        .flatten()
        .flat_map(|plan| &plan.items)
        .any(|item| item.spec_options.member.is_some());
    if family
        && (parsed
            .analyses
            .iter()
            .any(|command| matches!(command, AnalysisCommand::Four { .. }))
            || !parsed.fft_analyses.is_empty())
    {
        return Err(vec![
            "A Monte Carlo or .step family runs one analysis per trial or point, and a .four or .fft card would read only the first of them. Remove the card, or run the analysis without its .mc or .step."
                .to_owned(),
        ]);
    }

    let mut queue = Vec::with_capacity(parsed.analyses.len());
    let mut errors = Vec::new();
    for (idx, command) in parsed.analyses.iter().enumerate() {
        for plan in plans.iter().flatten() {
            if idx == plan.insert_index {
                queue.extend(plan.items.iter().cloned());
            }
        }
        if plans
            .iter()
            .flatten()
            .any(|plan| plan.skip_indices.contains(&idx))
        {
            continue;
        }
        if matches!(command, AnalysisCommand::Temp { .. }) {
            continue;
        }
        // A queued analysis is a typed request with no transient state in
        // it, so the card would silently linearize at the operating point.
        if let Some(state) = parsed.small_signal_state(idx) {
            errors.push(format!(
                "{} carries {}=, which linearizes it around a transient state, and the Netlist \
                 workspace cannot run that yet. Run the deck with `rspice run`, or remove the \
                 keyword to linearize at the operating point.",
                command_name(command),
                small_signal_state_keyword(state)
            ));
            continue;
        }
        // The netlist parser owns `.PSS`, `.PAC` and `.PNOISE`, so they arrive
        // here as parsed cards as well as in the periodic reader's queue. Only
        // that reader can queue them: it is what binds each dependent card to
        // the deck's one PSS operating point and freezes its execution
        // options, and queueing them here too would run every periodic
        // analysis twice. `.ENVELOPE` is left to its refusal below — it has no
        // manual-deck route at all.
        if matches!(
            command,
            AnalysisCommand::Pss(_)
                | AnalysisCommand::Pac(_)
                | AnalysisCommand::Pxf(_)
                | AnalysisCommand::Hbxf(_)
                | AnalysisCommand::Pnoise(_)
        ) {
            continue;
        }
        if let AnalysisCommand::Four { outputs, .. } = command {
            for output in outputs {
                match fourier_queue_item(parsed, command, output) {
                    Ok(item) => queue.push(item),
                    Err(error) => errors.push(error),
                }
            }
            continue;
        }
        match command_to_queue_item(reference_temperature_celsius, parsed, command) {
            Ok(item) => queue.push(item),
            Err(err) => errors.push(err),
        }
    }

    let periodic_pss_count = periodic_tasks
        .iter()
        .filter(|task| matches!(task.spec, AnalysisSpec::Pss { .. }))
        .count();
    let qpss_count = queue
        .iter()
        .filter(|task| matches!(task.spec, AnalysisSpec::Qpss { .. }))
        .count();
    let hb_count = queue
        .iter()
        .filter(|task| matches!(task.spec, AnalysisSpec::HarmonicBalance { .. }))
        .count();
    if periodic_pss_count > 0 || qpss_count > 0 || hb_count > 0 {
        let family = if qpss_count > 0 {
            "QPSS"
        } else if hb_count > 0 {
            "HB"
        } else {
            "PSS"
        };
        let op_count = queue
            .iter()
            .filter(|task| {
                matches!(
                    task.spec,
                    AnalysisSpec::LegacyDcOp | AnalysisSpec::DcOp { .. }
                )
            })
            .count();
        if op_count > 1 {
            errors.push(format!(
                "Manual-deck {family} requires one unambiguous operating-point seed; found {op_count} .OP analyses."
            ));
        } else if op_count == 0 {
            match command_to_queue_item(reference_temperature_celsius, parsed, &AnalysisCommand::Op)
            {
                Ok(mut item) => {
                    item.analysis_line = format!(".op (implicit {family} seed)");
                    queue.push(item);
                }
                Err(error) => errors.push(format!("Implicit {family} operating point: {error}")),
            }
        }
    }
    queue.extend(periodic_tasks);
    // The deck already carries these cards and the engine already evaluates
    // them inside the transient; what was missing was the task that publishes
    // the spectrum, so that is all this adds.
    match recorded_fft::manual_fft_tasks(parsed) {
        Ok(tasks) => queue.extend(tasks),
        Err(mut card_errors) => errors.append(&mut card_errors),
    }

    if errors.is_empty() && queue.is_empty() {
        Err(vec![NO_ANALYSIS.to_owned()])
    } else if errors.is_empty() {
        match finalize_manual_fourier_contracts(&mut queue) {
            Ok(()) => Ok(queue),
            Err(error) => Err(vec![error]),
        }
    } else {
        Err(errors)
    }
}

/// The card keyword a transient state request is spelled with.
fn small_signal_state_keyword(
    state: &rspice_core::netlist::SmallSignalStateSource,
) -> &'static str {
    match state {
        rspice_core::netlist::SmallSignalStateSource::TransientTimes(_) => "ACTIMES",
        rspice_core::netlist::SmallSignalStateSource::CheckpointFile(_) => "CHECKPOINT",
    }
}

fn finalize_manual_fourier_contracts(queue: &mut [QueuedAnalysis]) -> Result<(), String> {
    let fourier_count = queue
        .iter()
        .filter(|item| matches!(&item.spec, AnalysisSpec::Fourier { .. }))
        .count();
    if fourier_count == 0 {
        return Ok(());
    }

    let transient_windows = queue
        .iter()
        .filter_map(|item| match &item.spec {
            AnalysisSpec::Transient {
                start_time,
                stop_time,
                ..
            } => Some((*start_time, *stop_time)),
            _ => None,
        })
        .collect::<Vec<_>>();
    if transient_windows.len() != 1 {
        return Err(format!(
            "Manual-deck .FOUR requires exactly one .TRAN analysis so its numerical trajectory is unambiguous; found {}",
            transient_windows.len()
        ));
    }
    let (transient_start, transient_stop) = transient_windows[0];
    for item in queue {
        if let AnalysisSpec::Fourier {
            start_time,
            stop_time,
            ..
        } = &mut item.spec
        {
            *start_time = start_time.max(transient_start);
            if *stop_time == 0.0 {
                *stop_time = transient_stop;
            }
            if *stop_time > transient_stop {
                return Err(".FOUR TO exceeds the retained .TRAN stop time".to_owned());
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct PlannedQueueItem {
    insert_index: usize,
    skip_indices: Vec<usize>,
    items: Vec<QueuedAnalysis>,
}

fn build_temperature_plan(
    analyses: &[AnalysisCommand],
) -> Result<Option<PlannedQueueItem>, String> {
    let step_temp = analyses
        .iter()
        .enumerate()
        .find_map(|(idx, command)| match command {
            AnalysisCommand::Step(step) if step.target == StepTarget::Temp => Some((idx, step)),
            _ => None,
        });
    let temp_indices: Vec<usize> = analyses
        .iter()
        .enumerate()
        .filter_map(|(idx, command)| matches!(command, AnalysisCommand::Temp { .. }).then_some(idx))
        .collect();

    if step_temp.is_none() && temp_indices.is_empty() {
        return Ok(None);
    }
    if step_temp.is_some() && !temp_indices.is_empty() {
        return Err(
            "Manual temperature sweeps must use either .step temp or .temp, not both".to_string(),
        );
    }

    let temperatures_c = if let Some((_, step)) = step_temp {
        expand_step_sweep_values(&step.sweep)
            .map_err(|err| format!("temperature .step is invalid: {err}"))?
    } else {
        unique_temp_directive_values(analyses)
    };
    if temperatures_c.is_empty() {
        return Err("Manual temperature sweep requires at least one temperature".to_string());
    }

    let mut supported_bases = Vec::new();
    let mut unsupported_bases = Vec::new();
    for (idx, command) in analyses.iter().enumerate() {
        if Some(idx) == step_temp.map(|(step_idx, _)| step_idx) || temp_indices.contains(&idx) {
            continue;
        }
        if is_temperature_base_command(command) {
            supported_bases.push((idx, command));
        } else if is_analysis_command(command) {
            unsupported_bases.push(command_name(command));
        }
    }

    if !unsupported_bases.is_empty() {
        unsupported_bases.sort_unstable();
        unsupported_bases.dedup();
        return Err(format!(
            "Manual temperature sweeps currently support .op, .dc, .tran, or .ac as the base analysis; found {}",
            unsupported_bases.join(", ")
        ));
    }
    if supported_bases.len() > 1 {
        let names = supported_bases
            .iter()
            .map(|(_, command)| command_name(command))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "Manual temperature sweeps currently support one base analysis per run; found {names}"
        ));
    }
    if supported_bases.is_empty() && step_temp.is_none() {
        return Ok(None);
    }

    let (base_index, base_mode) = match (supported_bases.first(), step_temp) {
        (Some((idx, command)), _) => (*idx, temperature_base_mode(command)?),
        (None, Some((idx, _))) => (idx, CornerBaseMode::Op),
        (None, None) => return Ok(None),
    };

    let mut skip_indices = temp_indices;
    if let Some((idx, _)) = step_temp {
        skip_indices.push(idx);
    }
    if Some(base_index) != step_temp.map(|(idx, _)| idx) {
        skip_indices.push(base_index);
    }
    skip_indices.sort_unstable();
    skip_indices.dedup();

    let insert_index = skip_indices.iter().copied().min().unwrap_or(base_index);
    let analysis_line = if step_temp.is_some() {
        ".step temp"
    } else {
        ".temp"
    }
    .to_string();

    Ok(Some(PlannedQueueItem {
        insert_index,
        skip_indices,
        items: vec![QueuedAnalysis {
            numeric_override: None,
            spec: AnalysisSpec::Parametric,
            config: None,
            spec_options: SpecExecutionOptions {
                temp: Some(TempRunConfig {
                    temperatures_c,
                    base_mode,
                }),
                ..SpecExecutionOptions::default()
            },
            analysis_line,
        }],
    }))
}

/// One analysis per member of the deck's `.MC` study or `.STEP` sweep: the
/// deck's card lowered as it is on its own, each copy naming its member. The
/// deck keeps the family card, which is what each member is materialized
/// from.
fn family_items(
    reference_temperature_celsius: f64,
    parsed: &Netlist,
    base: &AnalysisCommand,
    members: Vec<crate::deck_family::DeckFamilyMember>,
) -> Result<Vec<QueuedAnalysis>, String> {
    let base = command_to_queue_item(reference_temperature_celsius, parsed, base)?;
    Ok(members
        .into_iter()
        .map(|member| {
            let mut item = base.clone();
            item.spec_options.member = Some(member.member);
            item
        })
        .collect())
}

/// A `.MC` study paired with the deck's `.TRAN`: one transient per trial,
/// each keeping its own waveforms, events and `.MEAS` results.
///
/// The study varies the transient the deck states. A deck with no `.TRAN`
/// keeps its operating-point study; a `.TRAN` that a temperature or
/// parameter `.STEP` already sweeps is refused, because a trial and a point
/// cannot both be the member one transient solves.
fn build_monte_carlo_transient_plan(
    reference_temperature_celsius: f64,
    parsed: &Netlist,
    deck: &str,
    claimed: [&Option<PlannedQueueItem>; 3],
) -> Result<Option<PlannedQueueItem>, String> {
    let analyses = &parsed.analyses;
    let Some(mc_index) = analyses
        .iter()
        .position(|command| matches!(command, AnalysisCommand::MonteCarlo(_)))
    else {
        return Ok(None);
    };
    let transients = analyses
        .iter()
        .enumerate()
        .filter(|(_, command)| matches!(command, AnalysisCommand::Tran { .. }))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let [tran_index] = transients.as_slice() else {
        if transients.is_empty() {
            return Ok(None);
        }
        return Err(format!(
            "A manual Monte Carlo transient varies one .tran; found {}. Split the transients into separate runs.",
            transients.len()
        ));
    };
    if claimed
        .iter()
        .copied()
        .flatten()
        .any(|plan| plan.skip_indices.contains(tran_index))
    {
        return Err(
            "The deck's .tran is both a Monte Carlo study (.mc) and a .step sweep; a manual deck runs one of them per run. Split them into separate runs."
                .to_owned(),
        );
    }
    let members = crate::deck_family::monte_carlo_members(
        parsed,
        crate::deck_family::deck_states_statistics(deck),
    )
    .map_err(|error| format!("Monte Carlo transient: {error}"))?;
    let mut skip_indices = vec![mc_index, *tran_index];
    skip_indices.sort_unstable();
    Ok(Some(PlannedQueueItem {
        insert_index: skip_indices[0],
        skip_indices,
        items: family_items(
            reference_temperature_celsius,
            parsed,
            &analyses[*tran_index],
            members,
        )?,
    }))
}

/// A `.STEP` sweep of a swept analysis: one analysis per point of the deck
/// plan, each keeping its whole sweep — one Id–Vds curve per gate voltage,
/// one Bode curve per capacitor, one forward curve per temperature — as
/// LTspice and QSPICE keep one curve per step. Nested `.STEP` cards,
/// `.STEP TEMP` among them, are the cross product of their points, the first
/// card varying fastest.
///
/// `None` when the deck states no `.STEP`, or when what it steps is not a
/// swept analysis: a stepped operating point is a value per point, which the
/// parameter and temperature plans lower.
fn build_step_family_plan(
    reference_temperature_celsius: f64,
    parsed: &Netlist,
) -> Result<Option<PlannedQueueItem>, String> {
    let analyses = &parsed.analyses;
    let mut skip_indices = analyses
        .iter()
        .enumerate()
        .filter(|(_, command)| {
            matches!(
                command,
                AnalysisCommand::Step(_) | AnalysisCommand::Temp { .. }
            )
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    if !analyses
        .iter()
        .any(|command| matches!(command, AnalysisCommand::Step(_)))
    {
        return Ok(None);
    }
    let bases = analyses
        .iter()
        .enumerate()
        .filter(|(_, command)| {
            !matches!(
                command,
                AnalysisCommand::Step(_)
                    | AnalysisCommand::Temp { .. }
                    | AnalysisCommand::MonteCarlo(_)
                    | AnalysisCommand::Four { .. }
            )
        })
        .collect::<Vec<_>>();
    if !bases
        .iter()
        .any(|(_, command)| is_step_family_base(command))
    {
        return Ok(None);
    }
    let [(base_index, base)] = bases.as_slice() else {
        return Err(format!(
            "A .step family solves one analysis per point, and the deck states {}. Split them into separate runs.",
            bases
                .iter()
                .map(|(_, command)| command_name(command))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    };
    let members = crate::deck_family::step_members(parsed, &Default::default())
        .map_err(|error| format!(".step of {}: {error}", command_name(base)))?;
    skip_indices.push(*base_index);
    skip_indices.sort_unstable();
    Ok(Some(PlannedQueueItem {
        insert_index: skip_indices[0],
        skip_indices,
        items: family_items(reference_temperature_celsius, parsed, base, members)?,
    }))
}

/// Whether a `.STEP` of `command` keeps one whole sweep per point.
const fn is_step_family_base(command: &AnalysisCommand) -> bool {
    matches!(
        command,
        AnalysisCommand::Dc { .. }
            | AnalysisCommand::Ac { .. }
            | AnalysisCommand::Noise { .. }
            | AnalysisCommand::Tran { .. }
    )
}

fn build_parameter_step_plan(parsed: &Netlist) -> Result<Option<PlannedQueueItem>, String> {
    let analyses = &parsed.analyses;
    let Some((step_index, step)) = analyses.iter().enumerate().find_map(|(idx, command)| {
        if let AnalysisCommand::Step(step) = command {
            (step.target != StepTarget::Temp).then_some((idx, step))
        } else {
            None
        }
    }) else {
        return Ok(None);
    };

    // A stepped swept analysis is a family, lowered before this plan; what
    // reaches it steps an operating point or nothing at all.
    let mut supported_bases = Vec::new();
    let mut unsupported = Vec::new();
    for (idx, command) in analyses.iter().enumerate() {
        match command {
            AnalysisCommand::Op => supported_bases.push((idx, command)),
            AnalysisCommand::Step(_) | AnalysisCommand::Temp { .. } => {}
            AnalysisCommand::MonteCarlo(_) => {}
            other if is_analysis_command(other) => unsupported.push(command_name(other)),
            _ => {}
        }
    }

    if !unsupported.is_empty() {
        unsupported.sort_unstable();
        unsupported.dedup();
        return Err(format!(
            "Manual parameter .step supports .op, .dc, .ac, .noise, or .tran as its paired base analysis; found unsupported analysis {} for target {}",
            unsupported.join(", "),
            step_target_name(step)
        ));
    }
    if supported_bases.len() > 1 {
        return Err(format!(
            "Manual parameter .step requires one unambiguous base analysis; found {}",
            supported_bases
                .iter()
                .map(|(_, command)| command_name(command))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    let base_index = supported_bases
        .first()
        .map_or(step_index, |(index, _)| *index);
    let mut skip_indices = vec![step_index];
    if base_index != step_index {
        skip_indices.push(base_index);
    }
    skip_indices.sort_unstable();
    skip_indices.dedup();

    Ok(Some(PlannedQueueItem {
        insert_index: skip_indices[0],
        skip_indices,
        items: vec![QueuedAnalysis {
            numeric_override: None,
            spec: AnalysisSpec::Parametric,
            config: None,
            spec_options: SpecExecutionOptions {
                parametric_base: Some(CornerBaseMode::Op),
                ..SpecExecutionOptions::default()
            },
            analysis_line: format!(".step {}", step_target_name(step)),
        }],
    }))
}

fn unique_temp_directive_values(analyses: &[AnalysisCommand]) -> Vec<f64> {
    let mut temperatures = Vec::new();
    for command in analyses {
        if let AnalysisCommand::Temp {
            temperatures: temps,
        } = command
        {
            for &temp in temps {
                if !temperatures
                    .iter()
                    .any(|existing: &f64| (*existing - temp).abs() < 1e-15)
                {
                    temperatures.push(temp);
                }
            }
        }
    }
    temperatures
}

/// The app runs a `.DC` card over at most two sources.
fn nested_dc_refusal(sources: usize) -> String {
    format!(
        "This .DC card sweeps {sources} sources, but the app can run a DC sweep over at most two."
    )
}

fn is_analysis_command(command: &AnalysisCommand) -> bool {
    !matches!(command, AnalysisCommand::Temp { .. })
}

fn is_temperature_base_command(command: &AnalysisCommand) -> bool {
    matches!(
        command,
        AnalysisCommand::Op
            | AnalysisCommand::Dc { .. }
            | AnalysisCommand::Tran { .. }
            | AnalysisCommand::Ac { .. }
    )
}

fn temperature_base_mode(command: &AnalysisCommand) -> Result<CornerBaseMode, String> {
    match command {
        AnalysisCommand::Op => Ok(CornerBaseMode::Op),
        AnalysisCommand::Dc {
            source,
            start,
            stop,
            step,
            sweep2,
            further_sweeps,
            mode,
            ..
        } => {
            if !further_sweeps.is_empty() {
                return Err(nested_dc_refusal(further_sweeps.len() + 2));
            }
            if let Some(second) = sweep2 {
                return Ok(CornerBaseMode::DcSweepNested {
                    modes: rspice_simulation_contract::config::DcSweepModes {
                        primary: mode.into(),
                        secondary: sweep2
                            .as_ref()
                            .map_or_else(Default::default, |second| (&second.mode).into()),
                    },
                    source_name: source.clone(),
                    start: *start,
                    stop: *stop,
                    step: *step,
                    source2: second.source.clone(),
                    start2: second.start,
                    stop2: second.stop,
                    step2: second.step,
                });
            }
            Ok(CornerBaseMode::DcSweep {
                modes: rspice_simulation_contract::config::DcSweepModes {
                    primary: mode.into(),
                    secondary: sweep2
                        .as_ref()
                        .map_or_else(Default::default, |second| (&second.mode).into()),
                },
                source_name: source.clone(),
                start: *start,
                stop: *stop,
                step: *step,
            })
        }
        AnalysisCommand::Tran {
            step,
            stop,
            start,
            max_step,
            uic,
        } => {
            if start.is_some() || max_step.is_some() || *uic {
                return Ok(CornerBaseMode::TransientWindow {
                    stop_time: *stop,
                    step_time: *step,
                    start_time: start.unwrap_or(0.0),
                    max_timestep: *max_step,
                    uic: *uic,
                });
            }
            Ok(CornerBaseMode::Transient {
                stop_time: *stop,
                step_time: *step,
            })
        }
        AnalysisCommand::Ac {
            variation,
            points,
            start_freq,
            stop_freq,
        } => Ok(CornerBaseMode::Ac {
            start_freq: *start_freq,
            stop_freq: *stop_freq,
            points_per_unit: *points,
            sweep: corner_frequency_sweep(*variation),
        }),
        _ => Err(format!(
            "{} cannot be used as a manual temperature sweep base analysis",
            command_name(command)
        )),
    }
}

fn corner_frequency_sweep(variation: FreqVariation) -> FrequencySweep {
    match variation {
        FreqVariation::Lin => FrequencySweep::Linear,
        FreqVariation::Oct => FrequencySweep::Octave,
        FreqVariation::Dec => FrequencySweep::Decade,
    }
}

fn step_target_name(step: &StepCommand) -> &'static str {
    match step.target {
        StepTarget::Param => "PARAM",
        StepTarget::Device => "device",
        StepTarget::Model => "MODEL",
        StepTarget::Temp => "TEMP",
    }
}

fn command_name(command: &AnalysisCommand) -> &'static str {
    match command {
        AnalysisCommand::Op => ".op",
        AnalysisCommand::Dc { .. } => ".dc",
        AnalysisCommand::Ac { .. } => ".ac",
        AnalysisCommand::AcData { .. } => ".ac data",
        AnalysisCommand::Hb(_) => ".hb",
        AnalysisCommand::Qpss(_) => ".qpss",
        AnalysisCommand::Qpac(_) => ".qpac",
        AnalysisCommand::Qpxf(_) => ".qpxf",
        AnalysisCommand::Qpnoise(_) => ".qpnoise",
        AnalysisCommand::Qpsp(_) => ".qpsp",
        AnalysisCommand::Psp(card) => match card.carrier {
            rspice_core::netlist::PspCarrier::Shooting => ".psp",
            rspice_core::netlist::PspCarrier::HarmonicBalance => ".hbsp",
        },
        AnalysisCommand::Sp { .. } => ".sp",
        AnalysisCommand::Stb { .. } => ".stb",
        AnalysisCommand::Disto { .. } => ".disto",
        AnalysisCommand::Tran { .. } => ".tran",
        AnalysisCommand::Noise { .. } => ".noise",
        AnalysisCommand::NoiseData { .. } => ".noise data",
        AnalysisCommand::PoleZero { .. } => ".pz",
        AnalysisCommand::Sensitivity { .. } => ".sens",
        AnalysisCommand::Tf { .. } => ".tf",
        AnalysisCommand::Four { .. } => ".four",
        AnalysisCommand::MonteCarlo(_) => ".mc",
        AnalysisCommand::Step(_) => ".step",
        AnalysisCommand::Temp { .. } => ".temp",
        AnalysisCommand::Pss(_) => ".pss",
        AnalysisCommand::Pac(_) => ".pac",
        AnalysisCommand::Pxf(_) | AnalysisCommand::Hbxf(_) => ".pxf",
        AnalysisCommand::Pstb(_) => ".pstb",
        AnalysisCommand::Pnoise(_) => ".pnoise",
        AnalysisCommand::Envelope(_) => ".envelope",
        AnalysisCommand::DcMatch(_) => ".dcmatch",
        AnalysisCommand::AcMatch(_) => ".acmatch",
    }
}

/// `source` ended with the `.end` card a deck run reads up to, when it has
/// none. Spectre has no such card and refuses SPICE's, so a deck whose last
/// `simulator lang=` line names Spectre is given the card after a line that
/// returns to SPICE.
pub fn compose_manual_deck_source(source: &str) -> String {
    compose_manual_deck_file_source(source, None)
}

/// [`compose_manual_deck_source`] for the deck saved at `origin`. A `.scs`
/// file is Spectre from its first line, so one with no `simulator lang=`
/// line ends in Spectre too.
pub fn compose_manual_deck_file_source(source: &str, origin: Option<&std::path::Path>) -> String {
    if crate::netlist_preparation::terminal_end_card_offset(source).is_some() {
        return source.to_string();
    }
    let separator = if source.is_empty() || source.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let ends_in_spectre = source
        .lines()
        .rev()
        .map(|line| line.trim().to_ascii_lowercase())
        .find_map(|line| match line.as_str() {
            "simulator lang=spectre" => Some(true),
            "simulator lang=spice" => Some(false),
            _ => None,
        })
        .unwrap_or_else(|| {
            origin
                .and_then(std::path::Path::extension)
                .is_some_and(|extension| extension.eq_ignore_ascii_case("scs"))
        });
    let boundary = if ends_in_spectre {
        "simulator lang=spice\n"
    } else {
        ""
    };
    format!("{source}{separator}{boundary}.end\n")
}

fn frequency_sweep(variation: FreqVariation) -> FrequencySweep {
    match variation {
        FreqVariation::Lin => FrequencySweep::Linear,
        FreqVariation::Oct => FrequencySweep::Octave,
        FreqVariation::Dec => FrequencySweep::Decade,
    }
}

fn ac_sweep(variation: FreqVariation) -> FrequencySweep {
    match variation {
        FreqVariation::Lin => FrequencySweep::Linear,
        FreqVariation::Oct => FrequencySweep::Octave,
        FreqVariation::Dec => FrequencySweep::Decade,
    }
}

fn pz_transfer_name(transfer_type: PoleZeroTransferType) -> String {
    match transfer_type {
        PoleZeroTransferType::Voltage => "VOL",
        PoleZeroTransferType::Current => "CUR",
    }
    .to_string()
}

fn pz_analysis_name(analysis_type: PoleZeroAnalysisType) -> String {
    match analysis_type {
        PoleZeroAnalysisType::PoleZero => "PZ",
        PoleZeroAnalysisType::PolesOnly => "POL",
        PoleZeroAnalysisType::ZerosOnly => "ZER",
    }
    .to_string()
}

/// The band a hand-written `.SENS ... AC` card states, or `None` when the
/// card is the degenerate single frequency the form writes.
///
/// `DEC 1 f f` is what the Studio has always written for one frequency, and
/// the engine's grid function turns it back into exactly that one point. Any
/// other spelling — more points, or a stop above the start — is a band the
/// reader authored, and it reaches the run whole.
fn sensitivity_sweep_from_card(
    sweep: &rspice_core::netlist::SensitivityAcSweep,
) -> Option<rspice_simulation_contract::config::SensitivitySweep> {
    use rspice_core::netlist::FreqVariation;
    use rspice_simulation_contract::config::FrequencySweep;
    use rspice_simulation_contract::config::SensitivitySweep;

    if sweep.variation == FreqVariation::Dec
        && sweep.points == 1
        && sweep.start_freq == sweep.stop_freq
    {
        return None;
    }
    Some(SensitivitySweep {
        stop_frequency: sweep.stop_freq,
        points: u32::try_from(sweep.points).unwrap_or(u32::MAX),
        variation: match sweep.variation {
            FreqVariation::Dec => FrequencySweep::Decade,
            FreqVariation::Oct => FrequencySweep::Octave,
            FreqVariation::Lin => FrequencySweep::Linear,
        },
    })
}

fn pz_config_type(analysis_type: PoleZeroAnalysisType) -> PzAnalysisType {
    match analysis_type {
        PoleZeroAnalysisType::PoleZero => PzAnalysisType::PoleZero,
        PoleZeroAnalysisType::PolesOnly => PzAnalysisType::PolesOnly,
        PoleZeroAnalysisType::ZerosOnly => PzAnalysisType::ZerosOnly,
    }
}

/// The frequency axis a `.AC DATA=` card refers to, resolved the way the
/// engine resolves it.
///
/// Delegated to `Netlist::frequency_data_table_points`, which is the resolver
/// `Engine::run_ac_data` itself uses, exactly as the `.NOISE DATA=` arm above
/// delegates to it. This function used to re-state the rule and stated it
/// differently: it accepted a `FREQ` column only, while the engine accepts
/// `FREQ` *or* `HERTZ`. A hand-written deck whose table said `HERTZ` therefore
/// ran in the engine and in the CLI and was refused here — and so did the
/// Studio's own generated table, which is written in the one spelling both
/// analyses share.
fn ac_data_table_frequencies(netlist: &Netlist, table_name: &str) -> Result<Vec<f64>, String> {
    Ok(netlist
        .frequency_data_table_points(table_name)
        .map_err(|error| format!(".AC DATA {error}"))?
        .into_iter()
        .map(|point| point.frequency)
        .collect())
}

/// The engine's own default transient-noise seed.
///
/// Duplicated from `rspice-core`'s `DEFAULT_NOISE_SEED` rather than exported
/// from it, because exporting a constant would widen that crate's public
/// surface to carry a number this crate can hold and prove instead. The proof
/// is `a_deck_without_a_noise_seed_carries_the_engine_resolved_default`, which
/// runs two decks — one silent about the seed, one stating this value — and
/// requires the realizations to be bit-identical. A drift in either crate
/// fails that test rather than silently re-pointing this card at a different
/// realization.
const ENGINE_DEFAULT_NOISE_SEED: u64 = 0x5EED_0001;

/// The seed the engine will actually play, resolved the way the engine
/// resolves it.
///
/// A hand-written deck is free to say nothing about the seed, and the run is
/// still reproducible — the engine falls back to `.OPTIONS SEED` and then to
/// its own constant. The resolved value is carried into the specification so
/// that the card the Studio would write for this analysis re-runs the same
/// realization the deck just ran. Leaving it unresolved would produce a plan
/// whose seed field disagreed with the run it came from.
pub(crate) const fn resolved_transient_noise_seed(
    noise: &rspice_core::netlist::TransientNoiseConfig,
    options_seed: Option<u64>,
) -> u64 {
    match (noise.seed, options_seed) {
        (Some(seed), _) => seed,
        (None, Some(seed)) => seed,
        (None, None) => ENGINE_DEFAULT_NOISE_SEED,
    }
}

pub(crate) fn command_to_queue_item(
    reference_temperature_celsius: f64,
    netlist: &Netlist,
    command: &AnalysisCommand,
) -> Result<QueuedAnalysis, String> {
    let spec_options = SpecExecutionOptions::default();
    match command {
        AnalysisCommand::Op => Ok(QueuedAnalysis {
            numeric_override: None,
            spec: AnalysisSpec::dc_op(),
            config: Some(AnalysisConfig::dc_op()),
            spec_options,
            analysis_line: ".op".to_string(),
        }),
        AnalysisCommand::Dc {
            source,
            start,
            stop,
            step,
            sweep2,
            further_sweeps,
            mode,
            ..
        } => {
            if !further_sweeps.is_empty() {
                return Err(nested_dc_refusal(further_sweeps.len() + 2));
            }
            let (source2, start2, stop2, step2) = match sweep2 {
                Some(second) => (
                    Some(second.source.clone()),
                    Some(second.start),
                    Some(second.stop),
                    Some(second.step),
                ),
                None => (None, None, None, None),
            };
            let spec = AnalysisSpec::DcSweep {
                source_name: source.clone(),
                start: *start,
                stop: *stop,
                step: *step,
                source2: source2.clone(),
                start2,
                stop2,
                step2,
                // LIST retains the card's visiting order, including retraces.
                hysteresis: false,
                modes: rspice_simulation_contract::config::DcSweepModes {
                    primary: mode.into(),
                    secondary: sweep2
                        .as_ref()
                        .map_or_else(Default::default, |second| (&second.mode).into()),
                },
            };
            Ok(QueuedAnalysis {
                numeric_override: None,
                config: Some(AnalysisConfig::DcSweep(DcSweepConfig {
                    source: source.clone(),
                    start: *start,
                    stop: *stop,
                    step: *step,
                    source2,
                    start2,
                    stop2,
                    step2,
                    hysteresis: false,
                    modes: rspice_simulation_contract::config::DcSweepModes {
                        primary: mode.into(),
                        secondary: sweep2
                            .as_ref()
                            .map_or_else(Default::default, |second| (&second.mode).into()),
                    },
                })),
                analysis_line: ".dc".to_string(),
                spec,
                spec_options,
            })
        }
        AnalysisCommand::Ac {
            variation,
            points,
            start_freq,
            stop_freq,
        } => {
            let spec = AnalysisSpec::Ac {
                start_freq: *start_freq,
                stop_freq: *stop_freq,
                points_per_unit: *points,
                sweep: frequency_sweep(*variation),
            };
            Ok(QueuedAnalysis {
                numeric_override: None,
                config: Some(AnalysisConfig::Ac(AcAnalysisConfig {
                    sweep_type: ac_sweep(*variation),
                    num_points: *points,
                    start_freq: *start_freq,
                    stop_freq: *stop_freq,
                })),
                analysis_line: ".ac".to_string(),
                spec,
                spec_options,
            })
        }
        AnalysisCommand::AcData { table_name } => Ok(QueuedAnalysis {
            numeric_override: None,
            spec: AnalysisSpec::AcData {
                table_name: table_name.clone(),
                frequencies: ac_data_table_frequencies(netlist, table_name)?,
                table_options: Default::default(),
            },
            config: None,
            spec_options,
            analysis_line: format!(".ac data={table_name}"),
        }),
        AnalysisCommand::Qpnoise(card) => {
            let spec = AnalysisSpec::from_qpnoise_card(card)?;
            let analysis_line = spec.qpnoise_card()?.to_spice();
            Ok(QueuedAnalysis {
                numeric_override: None,
                spec,
                config: None,
                spec_options,
                analysis_line,
            })
        }
        AnalysisCommand::Qpxf(card) => {
            let spec = AnalysisSpec::from_qpxf_card(card)?;
            let analysis_line = spec.qpxf_card()?.to_spice();
            Ok(QueuedAnalysis {
                numeric_override: None,
                spec,
                config: None,
                spec_options,
                analysis_line,
            })
        }
        AnalysisCommand::Qpac(card) => {
            let spec = AnalysisSpec::from_qpac_card(card)?;
            let analysis_line = spec.qpac_card()?.to_spice();
            Ok(QueuedAnalysis {
                numeric_override: None,
                spec,
                config: None,
                spec_options,
                analysis_line,
            })
        }
        AnalysisCommand::Qpss(card) => {
            let config = rspice_core::engine::QpssConfig::from_qpss_card(card)
                .map_err(|error| error.to_string())?;
            let analysis_line = config.to_spice().map_err(|error| error.to_string())?;
            Ok(QueuedAnalysis {
                numeric_override: None,
                spec: AnalysisSpec::from_qpss_config(config),
                config: None,
                spec_options,
                analysis_line,
            })
        }
        AnalysisCommand::Hb(hb) => {
            let defaults = rspice_core::analysis::HbConfig::from_hb_card(hb, &netlist.options)
                .map_err(|error| error.to_string())?;
            let tones = if defaults.tones.is_empty() {
                vec![
                    HbToneSpec::new(defaults.fundamental_freq, defaults.num_harmonics)
                        .with_name("tone1"),
                ]
            } else {
                defaults
                    .tones
                    .iter()
                    .map(|tone| {
                        let mut spec = HbToneSpec::new(tone.frequency, tone.num_harmonics)
                            .with_name(&tone.name);
                        if let Some(source) = &tone.source_name {
                            spec = spec.with_source(source);
                        }
                        spec
                    })
                    .collect()
            };
            let collocation_points = defaults.collocation_points;
            Ok(QueuedAnalysis {
                numeric_override: None,
                spec: AnalysisSpec::HarmonicBalance {
                    tones,
                    reltol: defaults.tolerance,
                    abstol: defaults.abstol,
                    max_iterations: defaults.max_iterations,
                    damping: defaults.damping,
                    min_damping: defaults.min_damping,
                    oversample: defaults.oversample_factor,
                    collocation_points,
                    max_mixing_order: defaults.max_mixing_order,
                    use_krylov: defaults.use_krylov,
                    gmres_restart: defaults.gmres_restart,
                    source_stepping: defaults.source_stepping,
                    use_exact_jacobian: defaults.use_exact_jacobian,
                    verbose: defaults.verbose,
                },
                config: None,
                spec_options,
                analysis_line: ".hb".to_string(),
            })
        }
        AnalysisCommand::Sp {
            variation,
            points,
            start_freq,
            stop_freq,
            do_noise,
            ports,
        } => Ok(QueuedAnalysis {
            numeric_override: None,
            spec: AnalysisSpec::SParameter {
                start_freq: *start_freq,
                stop_freq: *stop_freq,
                points_per_unit: *points,
                sweep: frequency_sweep(*variation),
                z0: 50.0,
                ports: ports
                    .iter()
                    .map(|port| rspice_simulation_contract::analysis_spec::SpPort {
                        node_pos: port.node_pos.clone(),
                        node_neg: port.node_neg.clone(),
                        z0: Some(port.z0),
                    })
                    .collect(),
                do_noise: *do_noise,
            },
            config: None,
            spec_options,
            analysis_line: ".sp".to_string(),
        }),
        AnalysisCommand::Stb {
            variation,
            points,
            start_freq,
            stop_freq,
            probe,
            compute_nyquist,
            pair,
            carrier,
            loop_gain,
        } => {
            if *loop_gain == rspice_core::netlist::StbLoopGain::Transmission {
                return Err(
                    ".STB LOOPGAIN=TRANSMISSION reports the loop gain with the opposite \
                            sign, which Simulate cannot report; remove LOOPGAIN= to report the \
                            return ratio, whose margins are the same, or run the deck from the \
                            command line"
                        .to_owned(),
                );
            }
            let probe_pair =
                pair.as_ref()
                    .map(|pair| rspice_simulation_contract::stb_draft::StbProbePair {
                        second: pair.second.clone(),
                        loop_mode: match pair.mode {
                            rspice_core::netlist::StbLoopMode::Differential => {
                                rspice_simulation_contract::stb_draft::StbLoop::Differential
                            }
                            rspice_core::netlist::StbLoopMode::CommonMode => {
                                rspice_simulation_contract::stb_draft::StbLoop::CommonMode
                            }
                        },
                    });
            let second = probe_pair
                .as_ref()
                .map(|pair| format!(" probe2={} loop={}", pair.second, pair.loop_mode.keyword()))
                .unwrap_or_default();
            let spec = AnalysisSpec::Stb {
                probe_node: probe.clone(),
                start_freq: *start_freq,
                stop_freq: *stop_freq,
                sweep: frequency_sweep(*variation),
                points_per_decade: *points,
                compute_nyquist: *compute_nyquist,
                probe_pair,
            };
            // The loop measured around a periodic steady state is its own
            // request, which the task preparation binds to that `.HB` or
            // `.PSS`.
            let (spec, carrier) = match carrier {
                rspice_core::netlist::StbCarrier::OperatingPoint => (spec, ""),
                rspice_core::netlist::StbCarrier::HarmonicBalance => {
                    (spec.around_harmonic_balance(), " FROM=HB")
                }
                rspice_core::netlist::StbCarrier::Shooting => {
                    (spec.around_periodic_steady_state(), " FROM=PSS")
                }
            };
            Ok(QueuedAnalysis {
                numeric_override: None,
                spec,
                config: None,
                spec_options,
                analysis_line: format!(
                    ".stb {} {} {} {} probe={}{second} NYQUIST={}{carrier}",
                    frequency_sweep(*variation).runner_keyword(),
                    points,
                    start_freq,
                    stop_freq,
                    probe,
                    if *compute_nyquist { "yes" } else { "no" }
                ),
            })
        }
        // `.PSTB` is `.STB FROM=PSS` under Spectre's name: the same request,
        // its card written back as `.PSTB`.
        AnalysisCommand::Pstb(card) => {
            command_to_queue_item(reference_temperature_celsius, netlist, &card.as_stb()).map(
                |mut item| {
                    item.analysis_line = item
                        .analysis_line
                        .replacen(".stb ", ".pstb ", 1)
                        .replace(" FROM=PSS", "");
                    item
                },
            )
        }
        AnalysisCommand::Disto {
            variation,
            points,
            start_freq,
            stop_freq,
            f2_over_f1,
        } => Ok(QueuedAnalysis {
            numeric_override: None,
            spec: AnalysisSpec::Disto {
                start_freq: *start_freq,
                stop_freq: *stop_freq,
                points_per_unit: *points,
                sweep: frequency_sweep(*variation),
                f2_over_f1: *f2_over_f1,
            },
            config: None,
            spec_options,
            analysis_line: ".disto".to_string(),
        }),
        AnalysisCommand::Tran {
            step,
            stop,
            start,
            max_step,
            uic,
        } => {
            let start_time = start.unwrap_or(0.0);
            // The noise keywords a `.TRAN` card carries are parsed into the
            // deck's options rather than onto the command, so a reader that
            // only looked at the command would plan an ordinary transient and
            // drop the whole noise request without a word. The deck asked for
            // a different analysis, and this is where it is recognized as one.
            let spec = match netlist.options.transient_noise {
                Some(noise) => AnalysisSpec::TransientNoise {
                    stop_time: *stop,
                    step_time: *step,
                    start_time,
                    // A card that states no bound leaves it to the engine,
                    // exactly as a transient with noise on and its maximum
                    // step left automatic does.
                    max_timestep: *max_step,
                    seed: Some(resolved_transient_noise_seed(&noise, netlist.options.seed)),
                    noise_fmax: noise.fmax,
                    noise_fmin: noise.fmin,
                    scale: noise.scale,
                    uic: *uic,
                },
                None => AnalysisSpec::Transient {
                    stop_time: *stop,
                    step_time: *step,
                    start_time,
                    max_timestep: *max_step,
                    uic: *uic,
                },
            };
            Ok(QueuedAnalysis {
                numeric_override: None,
                config: Some(AnalysisConfig::Transient(TransientAnalysisConfig {
                    stop_time: *stop,
                    step_time: *step,
                    start_time,
                    max_timestep: *max_step,
                    uic: *uic,
                })),
                analysis_line: ".tran".to_string(),
                spec,
                spec_options,
            })
        }
        AnalysisCommand::Noise {
            output_node,
            reference_node,
            input_source,
            variation,
            points,
            start_freq,
            stop_freq,
        } => {
            let reference_node = reference_node.clone().unwrap_or_else(|| "0".to_string());
            let temperature = netlist
                .options
                .temp
                .unwrap_or(reference_temperature_celsius)
                + 273.15;
            let sweep = match variation {
                FreqVariation::Dec => NoiseSweepType::Decade,
                FreqVariation::Oct => NoiseSweepType::Octave,
                FreqVariation::Lin => NoiseSweepType::Linear,
            };
            let spec = AnalysisSpec::Noise {
                output_node: output_node.clone(),
                reference_node: reference_node.clone(),
                input_source: input_source.clone(),
                start_freq: *start_freq,
                stop_freq: *stop_freq,
                points_per_decade: *points,
                sweep,
                explicit_frequencies: None,
                data_table_name: None,
                parameter_columns: Vec::new(),
                contribution_detail:
                    rspice_simulation_contract::config::NoiseContributionDetail::Top50,
                integration_mode: rspice_simulation_contract::config::NoiseIntegrationMode::Enabled,
                temperature,
            };
            Ok(QueuedAnalysis {
                numeric_override: None,
                config: Some(AnalysisConfig::Noise(NoiseAnalysisConfig {
                    output_node: output_node.clone(),
                    reference_node,
                    input_source: input_source.clone(),
                    sweep_type: ac_sweep(*variation),
                    num_points: *points,
                    start_freq: *start_freq,
                    stop_freq: *stop_freq,
                    explicit_frequencies: None,
                    data_table_name: None,
                    parameter_columns: Vec::new(),
                    contribution_detail:
                        rspice_simulation_contract::config::NoiseContributionDetail::Top50,
                    integration_mode:
                        rspice_simulation_contract::config::NoiseIntegrationMode::Enabled,
                    temperature_kelvin: temperature,
                })),
                analysis_line: ".noise".to_string(),
                spec,
                spec_options,
            })
        }
        AnalysisCommand::NoiseData {
            output_node,
            reference_node,
            input_source,
            table_name,
        } => {
            let reference_node = reference_node.clone().unwrap_or_else(|| "0".to_owned());
            let points = netlist
                .frequency_data_table_points(table_name)
                .map_err(|error| format!(".NOISE DATA {error}"))?;
            let frequencies = points
                .into_iter()
                .map(|point| point.frequency)
                .collect::<Vec<_>>();
            let start_freq = frequencies.first().copied().unwrap_or_default();
            let stop_freq = frequencies.last().copied().unwrap_or_default();
            let temperature = netlist
                .options
                .temp
                .unwrap_or(reference_temperature_celsius)
                + 273.15;
            let config = NoiseAnalysisConfig {
                output_node: output_node.clone(),
                reference_node: reference_node.clone(),
                input_source: input_source.clone(),
                sweep_type: FrequencySweep::Decade,
                num_points: frequencies.len(),
                start_freq,
                stop_freq,
                explicit_frequencies: Some(frequencies.clone()),
                data_table_name: Some(table_name.clone()),
                parameter_columns: Vec::new(),
                contribution_detail:
                    rspice_simulation_contract::config::NoiseContributionDetail::Top50,
                integration_mode: rspice_simulation_contract::config::NoiseIntegrationMode::Enabled,
                temperature_kelvin: temperature,
            };
            config.validate().map_err(|errors| errors.join("; "))?;
            Ok(QueuedAnalysis {
                numeric_override: None,
                spec: AnalysisSpec::Noise {
                    output_node: output_node.clone(),
                    reference_node,
                    input_source: input_source.clone(),
                    start_freq,
                    stop_freq,
                    points_per_decade: frequencies.len(),
                    sweep: NoiseSweepType::ExplicitFrequencyList,
                    explicit_frequencies: Some(frequencies),
                    data_table_name: Some(table_name.clone()),
                    parameter_columns: Vec::new(),
                    contribution_detail:
                        rspice_simulation_contract::config::NoiseContributionDetail::Top50,
                    integration_mode:
                        rspice_simulation_contract::config::NoiseIntegrationMode::Enabled,
                    temperature,
                },
                config: Some(AnalysisConfig::Noise(config)),
                spec_options,
                analysis_line: format!(".noise data={table_name}"),
            })
        }
        AnalysisCommand::PoleZero {
            input_pos,
            input_neg,
            output_pos,
            output_neg,
            transfer_type,
            analysis_type,
        } => {
            let transfer_name = pz_transfer_name(*transfer_type);
            let analysis_name = pz_analysis_name(*analysis_type);
            let spec = AnalysisSpec::PoleZero {
                input_node: input_pos.clone(),
                input_ref: input_neg.clone(),
                output_node: output_pos.clone(),
                output_ref: output_neg.clone(),
                transfer_type: transfer_name.clone(),
                analysis_type: analysis_name.clone(),
            };
            Ok(QueuedAnalysis {
                numeric_override: None,
                config: Some(AnalysisConfig::PoleZero(PoleZeroConfig {
                    input_node: input_pos.clone(),
                    input_ref: input_neg.clone(),
                    output_node: output_pos.clone(),
                    output_ref: output_neg.clone(),
                    transfer_type: transfer_name,
                    analysis_type: pz_config_type(*analysis_type),
                })),
                analysis_line: ".pz".to_string(),
                spec,
                spec_options,
            })
        }
        AnalysisCommand::Sensitivity {
            output_node,
            reference_node,
            output_is_current,
            filters,
            ac_sweep,
        } => {
            let output_var = if *output_is_current {
                format!("I({output_node})")
            } else {
                match reference_node {
                    Some(reference) => format!("V({output_node},{reference})"),
                    None => format!("V({output_node})"),
                }
            };
            let frequency = ac_sweep.as_ref().map(|sweep| sweep.start_freq);
            // The card's own filter list reaches the run. A bare `.sens
            // V(out)` therefore means here exactly what it means to the
            // engine: every device and model parameter, no design parameter.
            let filter = filters.join(" ");
            // A card is "one frequency" only when it is exactly what the form
            // writes for one — `DEC 1 f f`. Anything else is a band, and it
            // is kept whole rather than collapsed to its lower edge.
            let sweep = ac_sweep.as_ref().and_then(sensitivity_sweep_from_card);
            let spec = AnalysisSpec::Sensitivity {
                output_var: output_var.clone(),
                ac_mode: ac_sweep.is_some(),
                frequency,
                filter: filter.clone(),
                sweep: sweep.map(rspice_simulation_contract::config::SensitivitySweep::to_spec),
            };
            Ok(QueuedAnalysis {
                numeric_override: None,
                config: Some(AnalysisConfig::Sensitivity(SensitivityConfig {
                    output_var,
                    ac_mode: ac_sweep.is_some(),
                    frequency,
                    filter,
                    sweep,
                })),
                analysis_line: ".sens".to_string(),
                spec,
                spec_options,
            })
        }
        AnalysisCommand::Tf {
            output_node,
            reference_node,
            output_is_current,
            input_source,
            sweep,
        } => {
            let output_expression = if *output_is_current {
                format!("I({output_node})")
            } else if let Some(reference_node) = reference_node {
                format!("V({output_node},{reference_node})")
            } else {
                format!("V({output_node})")
            };

            Ok(QueuedAnalysis {
                numeric_override: None,
                config: None,
                analysis_line: ".tf".to_string(),
                spec: AnalysisSpec::Tf {
                    input_source: input_source.clone(),
                    output_expression,
                    // Classic SPICE .TF requests all three DC-linearized
                    // quantities as one indivisible analysis result.
                    transfer_gain: true,
                    input_resistance: true,
                    output_resistance: true,
                    // The directive has no normalization or solver-profile
                    // operands. Preserve raw SPICE semantics and use the
                    // product's standard numerical policy.
                    normalization: rspice_simulation_contract::analysis_spec::TfNormalization::None,
                    accuracy: rspice_simulation_contract::analysis_spec::TfAccuracy::Balanced,
                    sweep: sweep.map(|sweep| rspice_simulation_contract::config::TfSweepSpec {
                        start_freq: sweep.start_freq,
                        stop_freq: sweep.stop_freq,
                        points_per_unit: sweep.points,
                        sweep: match sweep.variation {
                            rspice_core::netlist::FreqVariation::Dec => {
                                rspice_simulation_contract::config::FrequencySweep::Decade
                            }
                            rspice_core::netlist::FreqVariation::Oct => {
                                rspice_simulation_contract::config::FrequencySweep::Octave
                            }
                            rspice_core::netlist::FreqVariation::Lin => {
                                rspice_simulation_contract::config::FrequencySweep::Linear
                            }
                        },
                    }),
                },
                spec_options,
            })
        }
        AnalysisCommand::Four { outputs, .. } => {
            let Some(output) = outputs.first() else {
                return Err(".four requires at least one output".to_string());
            };
            fourier_queue_item(netlist, command, output)
        }
        AnalysisCommand::MonteCarlo(command) => Ok(QueuedAnalysis {
            numeric_override: None,
            spec: AnalysisSpec::MonteCarlo {
                variation_source: Default::default(),
                // The card's own `PARAMS` list, so a hand-written subset is the
                // same run identity as the authored one. The engine reads the
                // list off this deck; carrying it here is what keeps two
                // different subsets from digesting as one run.
                params: command.params.clone(),
            },
            config: None,
            spec_options,
            analysis_line: ".mc".to_string(),
        }),
        AnalysisCommand::Step(_) => Ok(QueuedAnalysis {
            numeric_override: None,
            spec: AnalysisSpec::Parametric,
            config: None,
            spec_options,
            analysis_line: ".step".to_string(),
        }),
        AnalysisCommand::Temp { .. } => Err(
            ".temp directives must be planned as temperature sweeps before queueing".to_string(),
        ),
        AnalysisCommand::Pss(_)
        | AnalysisCommand::Pac(_)
        | AnalysisCommand::Pxf(_)
        | AnalysisCommand::Hbxf(_)
        | AnalysisCommand::Pnoise(_) => Err(format!(
            "{} is queued from the deck's own card by the periodic reader, which binds it to \
                 the PSS operating point; reaching this route means the deck walk did not skip it",
            command_name(command)
        )),
        // Every field of the card is already resolved by the parser — the
        // defaults among them — so the reader converts rather than
        // re-deriving what the deck asked for. The probe is rebuilt in the
        // spelling the engine itself echoes back, which is also the spelling
        // the `.TF` arm above uses.
        AnalysisCommand::DcMatch(card) => {
            let output_expression = mismatch_probe(card);
            Ok(QueuedAnalysis {
                numeric_override: None,
                config: None,
                analysis_line: ".dcmatch".to_string(),
                spec: AnalysisSpec::DcMismatch {
                    moment_options: card.moments,
                    output_expression,
                    sigma_multiplier: card.sigma_multiplier,
                    contributor_limit: card.contributor_limit,
                    include_process: card.process,
                    include_mismatch: card.mismatch,
                    // The card has no operand for the report basis — the
                    // engine always computes both the signed contribution and
                    // the share — so the product default applies, exactly as
                    // the `.TF` arm above takes the product's numerical
                    // policy for operands the directive does not carry.
                    normalized_contributions: true,
                    // The engine's own default threshold is exactly zero, so
                    // an unstated one and a `THRESHOLD=0` are the same card
                    // and read back as the same specification.
                    contribution_threshold: (card.threshold != 0.0).then_some(card.threshold),
                },
                spec_options,
            })
        }
        // The band converts as `.AC`'s does and the report as `.DCMATCH`'s.
        AnalysisCommand::AcMatch(card) => {
            let report = &card.report;
            Ok(QueuedAnalysis {
                numeric_override: None,
                config: None,
                analysis_line: ".acmatch".to_string(),
                spec: AnalysisSpec::AcMismatch {
                    start_freq: card.start_freq,
                    stop_freq: card.stop_freq,
                    points_per_unit: card.points,
                    sweep: corner_frequency_sweep(card.variation),
                    moment_options: report.moments,
                    output_expression: mismatch_probe(report),
                    sigma_multiplier: report.sigma_multiplier,
                    contributor_limit: report.contributor_limit,
                    include_process: report.process,
                    include_mismatch: report.mismatch,
                    contribution_threshold: (report.threshold != 0.0).then_some(report.threshold),
                },
                spec_options,
            })
        }
        // The card's sweep, window and tolerances are the request's; its
        // ports are named by number, and the request names each by its
        // plane, read off the deck's own port elements. Naming a port adds
        // no termination: the run reports the ports named, in their order,
        // with every port the deck declares terminated as the deck states it,
        // which is what the card reports. The task preparation binds the
        // request to the deck's `.PSS` or `.HB`. `DONOISE=YES` asks for the
        // noise waves, and `NOISEIN=` and `NOISEOUT=` for the noise
        // parameters between two of the reported channels.
        AnalysisCommand::Psp(card) => {
            let ports = listed_port_planes(netlist, card)?;
            let noise_reference =
                rspice_core::analysis::s_param::PeriodicPortNoiseReference::from_psp_card(card)
                    .map_err(|error| error.to_string())?;
            let noise_parameters = card.donoise == Some(true);
            let (start_freq, stop_freq, points_per_unit, sweep) = (
                card.sweep.start_freq,
                card.sweep.stop_freq,
                card.sweep.points,
                frequency_sweep(card.sweep.variation),
            );
            let max_sideband = usize::try_from(card.max_sideband).map_err(|_| {
                format!(
                    "{} MAXSIDEBAND={} exceeds this platform's index range",
                    card.carrier.directive(),
                    card.max_sideband
                )
            })?;
            let spec = match card.carrier {
                rspice_core::netlist::PspCarrier::Shooting => AnalysisSpec::Psp {
                    start_freq,
                    stop_freq,
                    points_per_unit,
                    sweep,
                    ports,
                    max_sideband,
                    reltol: card.reltol,
                    abstol: card.abstol,
                    mixed_mode: false,
                    noise_parameters,
                    noise_reference,
                },
                rspice_core::netlist::PspCarrier::HarmonicBalance => AnalysisSpec::Hbsp {
                    start_freq,
                    stop_freq,
                    points_per_unit,
                    sweep,
                    ports,
                    max_sideband,
                    reltol: card.reltol,
                    abstol: card.abstol,
                    mixed_mode: false,
                    noise_parameters,
                    noise_reference,
                },
            };
            Ok(QueuedAnalysis {
                numeric_override: None,
                spec,
                config: None,
                spec_options,
                analysis_line: card.to_spice(),
            })
        }
        AnalysisCommand::Qpsp(card) => {
            let spec = AnalysisSpec::from_qpsp_card(card)?;
            let analysis_line = spec.qpsp_card()?.to_spice();
            Ok(QueuedAnalysis {
                numeric_override: None,
                spec,
                config: None,
                spec_options,
                analysis_line,
            })
        }
        // `.ENVELOPE` stays refused: the queue carries an `AnalysisSpec`,
        // and it has no manual-deck route yet.
        AnalysisCommand::Envelope(_) => Err(format!(
            "{} has no manual-deck queue route in this build",
            command_name(command)
        )),
    }
}

/// The plane of each port a periodic scattering card's `PORTS=` lists, in
/// its order, read off the port elements of the deck with its hierarchy
/// expanded; none when it lists none, which reports every port.
fn listed_port_planes(
    netlist: &Netlist,
    card: &rspice_core::netlist::PspCard,
) -> Result<Vec<rspice_simulation_contract::analysis_spec::SpPort>, String> {
    if card.ports.is_empty() {
        return Ok(Vec::new());
    }
    let directive = card.carrier.directive();
    let mut expanded = netlist.clone();
    expanded.elements = rspice_core::netlist::flatten_netlist(netlist).map_err(|error| {
        format!("{directive} PORTS= names the deck's ports, which could not be read: {error}")
    })?;
    let declared = rspice_core::analysis::s_param::collect_ports(&expanded).map_err(|error| {
        format!("{directive} PORTS= names the deck's ports, which could not be read: {error}")
    })?;
    card.ports
        .iter()
        .map(|number| {
            declared
                .iter()
                .find(|port| port.number == *number)
                .map(|port| rspice_simulation_contract::analysis_spec::SpPort {
                    node_pos: port.node_pos.clone(),
                    node_neg: port.node_neg.clone(),
                    z0: Some(port.z0),
                })
                .ok_or_else(|| {
                    format!(
                        "{directive} PORTS= lists port {number}, and the deck declares ports {}; \
                         list ports it declares",
                        declared
                            .iter()
                            .map(|port| port.number.to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })
        })
        .collect()
}

/// A mismatch card's probe in the spelling the engine itself echoes back,
/// which is also the spelling the `.TF` route uses.
fn mismatch_probe(card: &rspice_core::netlist::DcMatchCard) -> String {
    if card.output_is_current {
        format!("I({})", card.output_node)
    } else if let Some(reference_node) = &card.reference_node {
        format!("V({},{reference_node})", card.output_node)
    } else {
        format!("V({})", card.output_node)
    }
}

fn fourier_queue_item(
    netlist: &Netlist,
    command: &AnalysisCommand,
    output: &str,
) -> Result<QueuedAnalysis, String> {
    let configured = rspice_core::analysis::fourier::FourierConfig::try_from(command)
        .map_err(|error| error.to_string())?;
    let (output_node, output_ref) = parse_fourier_output(output)?;
    validate_manual_fourier_current_capability(netlist, &output_node)?;
    Ok(QueuedAnalysis {
        numeric_override: None,
        spec: AnalysisSpec::Fourier {
            fundamental_freq: configured.fundamental_freq,
            num_harmonics: configured.num_harmonics,
            num_periods: configured.num_periods,
            output_node,
            output_ref,
            // The manual route fans one card's output list into one queued
            // analysis per output, so each of those carries exactly its own.
            additional_outputs: Vec::new(),
            // Bound to the exact manual .TRAN window after the complete
            // directive list has been compiled.
            start_time: configured.earliest_start.unwrap_or(0.0),
            stop_time: configured.window_stop.unwrap_or(0.0),
            // Classic .FOUR retains THD and dimensional Fourier components.
            compute_thd: true,
            normalize: false,
        },
        config: None,
        spec_options: SpecExecutionOptions::default(),
        analysis_line: ".four".to_string(),
    })
}

fn validate_manual_fourier_current_capability(
    netlist: &Netlist,
    output_node: &str,
) -> Result<(), String> {
    let Some(device) = output_node
        .strip_prefix("I(")
        .or_else(|| output_node.strip_prefix("i("))
        .and_then(|inner| inner.strip_suffix(')'))
        .map(str::trim)
    else {
        return Ok(());
    };

    let designator = device
        .rsplit(['.', ':'])
        .next()
        .and_then(|leaf| leaf.chars().next())
        .map(|value| value.to_ascii_uppercase());
    let supported = matches!(
        designator,
        Some('R' | 'C' | 'L' | 'V' | 'I' | 'E' | 'H' | 'B' | 'S' | 'W' | 'Y' | 'O' | 'T')
    );
    if !supported {
        return Err(format!(
            "Manual-deck .FOUR current output 'I({device})' is not an exact retained Transient branch. Use a voltage/current source, passive branch, supported controlled source, switch, memristor, or transmission-line branch; semiconductor terminal currents require a typed terminal-current selector."
        ));
    }

    // Top-level names are fully known at parse time. Hierarchical names are
    // resolved after subcircuit expansion, so their designator contract is the
    // strongest fail-closed check available at this stage.
    if !device.contains('.') && !device.contains(':') {
        let Some(element) = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case(device))
        else {
            return Err(format!(
                "Manual-deck .FOUR current output 'I({device})' does not name a top-level circuit element"
            ));
        };
        if !matches!(
            element.kind,
            ElementKind::Resistor { .. }
                | ElementKind::Capacitor { .. }
                | ElementKind::Inductor { .. }
                | ElementKind::JilesAthertonInductor { .. }
                | ElementKind::VoltageSource(_)
                | ElementKind::VoltageSourceDeferred(_)
                | ElementKind::RfPortDeferred { .. }
                | ElementKind::CurrentSource(_)
                | ElementKind::CurrentSourceDeferred(_)
                | ElementKind::Vcvs { .. }
                | ElementKind::Ccvs { .. }
                | ElementKind::BehavioralVoltage { .. }
                | ElementKind::BehavioralCurrent { .. }
                | ElementKind::VSwitch { .. }
                | ElementKind::ISwitch { .. }
                | ElementKind::GenericSwitch { .. }
                | ElementKind::XyceMemristor { .. }
                | ElementKind::TransmissionLine { .. }
        ) {
            return Err(format!(
                "Manual-deck .FOUR current output 'I({device})' does not map to an exact retained Transient branch"
            ));
        }
    }
    Ok(())
}

/// Read one card output through the shared `.FOUR` accessor grammar, and say
/// where a refusal came from: a hand-written deck's own card.
fn parse_fourier_output(output: &str) -> Result<(String, String), String> {
    rspice_simulation_contract::fourier_output::split_fourier_output(output).map_err(|error| {
        format!(
            "Manual-deck .FOUR output '{}' is unsupported: {error}",
            output.trim()
        )
    })
}

#[cfg(test)]
mod tests;
