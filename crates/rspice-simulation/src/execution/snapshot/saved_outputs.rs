//! Saved-output ownership and exact-deck preparation for immutable tasks.
//! Binding follows task expansion so each override supplies its own semantics.

use super::*;

/// One deck of a run, and the saved outputs of every task that executes it.
struct BoundDeck<'a> {
    /// `None` for the deck the run was prepared from, parsed already.
    deck: Option<&'a TaskDeck>,
    outputs: Vec<&'a mut [PreparedSavedOutput]>,
}

/// Bind each task's saved outputs to the deck it executes.
///
/// A Run Set repeats a few decks many times: every analysis at a point runs
/// its point's deck, and points that differ only in temperature or supply
/// share one. Each distinct deck is parsed once, however many tasks run it,
/// and several at once, under `limits`, the limits the run executes under;
/// on a PDK whose model cards make a parse cost most of a second, the parses
/// are most of what preparing the run costs. A parsed deck is let go as soon
/// as its tasks are bound.
///
/// It is still the stage that costs most, so it is the one that reports: a
/// point counts as prepared once a deck of its tasks is bound, or from the
/// start when none of them saves an output. `task_bytes` is what one task of
/// the run needs, and `abort` is honoured before each deck.
pub(super) fn bind_decks(
    tasks: &mut [PreparedTask],
    parsed_netlist: &rspice_core::Netlist,
    limits: rspice_core::ResourceLimits,
    task_bytes: u64,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
    progress: &dyn Fn(PreparationProgress),
) -> Result<(), PreparationError> {
    let mut points = Vec::new();
    let mut decks: Vec<BoundDeck<'_>> = Vec::new();
    // The points whose tasks execute each deck.
    let mut deck_points: Vec<Vec<usize>> = Vec::new();
    let mut known = HashMap::new();
    for task in tasks {
        let PreparedTask {
            saved_output_contracts,
            executable_netlist_override,
            pvt_point,
            ..
        } = task;
        let point = pvt_point.as_ref().map(|point| {
            points
                .iter()
                .position(|known| *known == point)
                .unwrap_or_else(|| {
                    points.push(point);
                    points.len() - 1
                })
        });
        if saved_output_contracts.is_empty() {
            continue;
        }
        let own = executable_netlist_override.as_ref();
        let deck = *known.entry(own.map(|deck| deck.key())).or_insert_with(|| {
            decks.push(BoundDeck {
                deck: own,
                outputs: Vec::new(),
            });
            deck_points.push(Vec::new());
            decks.len() - 1
        });
        decks[deck].outputs.push(saved_output_contracts);
        deck_points[deck].extend(point);
    }

    let total = points.len();
    let mut prepared = vec![true; total];
    for &point in deck_points.iter().flatten() {
        prepared[point] = false;
    }
    let mut count = 0;
    progress(PreparationProgress {
        prepared: count,
        total,
    });
    let mut report = |newly: usize| {
        for _ in 0..newly {
            count += 1;
            progress(PreparationProgress {
                prepared: count,
                total,
            });
        }
    };
    report(prepared.iter().filter(|ready| **ready).count());

    let longest = decks
        .iter()
        .filter_map(|deck| deck.deck)
        .map(|deck| deck.shared())
        .max_by_key(|text| text.len());
    let at_once = longest.map_or(1, |text| {
        super::super::run_memory::decks_at_once(task_bytes, text, limits)
    });
    super::each_deck::each_deck(
        decks,
        at_once,
        abort,
        |deck| {
            PreparationError::check_abort(abort)?;
            let parsed;
            let source = match deck.deck {
                Some(own) => {
                    parsed = crate::netlist_preparation::parse_under(&own.text(), limits).map_err(
                        |error| PreparationError::new(PreparationStage::Netlist, error.to_string()),
                    )?;
                    &parsed
                }
                None => parsed_netlist,
            };
            deck.outputs.into_iter().try_for_each(|outputs| {
                PreparedSavedOutput::bind_deck(outputs, source)
                    .map_err(|error| PreparationError::new(PreparationStage::AnalysisPlan, error))
            })
        },
        |deck| {
            let newly = deck_points[deck]
                .iter()
                .filter(|point| !std::mem::replace(&mut prepared[**point], true))
                .count();
            report(newly);
        },
    )?;
    Ok(())
}

pub(super) fn validate_task(task: &PreparedTask) -> Result<(), PreparationError> {
    let mut output_ids = HashSet::with_capacity(task.saved_output_contracts.len());
    let mut output_names = HashSet::with_capacity(task.saved_output_contracts.len());
    let mut output_digests = HashSet::with_capacity(task.saved_output_contracts.len());
    for contract in &task.saved_output_contracts {
        if contract.analysis_id() != task.instance_id {
            return Err(PreparationError::new(
                PreparationStage::AnalysisPlan,
                format!(
                    "Prepared saved output {} targets analysis {}, not its owning task {}",
                    contract.output_id(),
                    contract.analysis_id(),
                    task.instance_id
                ),
            ));
        }
        if !output_ids.insert(contract.output_id())
            || !output_names.insert(contract.name())
            || !output_digests.insert(contract.digest())
        {
            return Err(PreparationError::new(
                PreparationStage::AnalysisPlan,
                "An analysis saves one output twice; remove the copy on the Outputs page",
            ));
        }
    }
    Ok(())
}
