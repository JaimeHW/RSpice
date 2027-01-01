//! Saved-output ownership and exact-deck preparation for immutable tasks.
//! Binding follows task expansion so each override supplies its own semantics.

use super::*;

/// Decks of a run that name one set of nets, and the saved outputs of every
/// task that executes one of them.
struct BoundDeck<'a> {
    /// The deck read for them all. `None` where the deck the run was
    /// prepared from, parsed already, is one of them.
    deck: Option<&'a TaskDeck>,
    /// The point whose values the deck sets, where a point sets any.
    point: Option<&'a rspice_results::provenance::AnalysisResultPvtPoint>,
    outputs: Vec<&'a mut [PreparedSavedOutput]>,
}

/// Bind each task's saved outputs to the deck it executes.
///
/// What an output binds to is where a net goes by the subcircuits it runs
/// through. The points and trials of a run set values in cards beside one
/// text ([`TaskDeck`]), which moves no net, so one parse binds them all,
/// however many they are. Only a text whose cards stand or fall by a value
/// is parsed again for each deck of it. Several are parsed at once, under
/// `limits`, the limits the run executes under; on a PDK whose model cards
/// make a parse cost most of a second, the parses are most of what preparing
/// the run costs. A parsed deck is let go as soon as its tasks are bound.
///
/// It is still the stage that costs most, so it is the one that reports: a
/// point counts as prepared once a deck of its tasks is bound, or from the
/// start when none of them saves an output. `run` is the run's own deck,
/// which `parsed_netlist` is; `task_bytes` is what one task of the run needs,
/// and `abort` is honoured before each deck.
pub(super) fn bind_decks(
    tasks: &mut [PreparedTask],
    (run, parsed_netlist): (&TaskDeck, &rspice_core::Netlist),
    run_set: Option<&PreparedRunSet>,
    limits: rspice_core::ResourceLimits,
    task_bytes: u64,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
    progress: &dyn Fn(PreparationProgress),
) -> Result<(), PreparationError> {
    let mut points = HashMap::new();
    let mut decks: Vec<BoundDeck<'_>> = Vec::new();
    // The points whose tasks execute each deck.
    let mut deck_points: Vec<Vec<usize>> = Vec::new();
    let mut known = HashMap::new();
    // Whether each shared text holds cards that stand or fall by a value.
    let mut chosen = HashMap::new();
    for task in tasks {
        let PreparedTask {
            saved_output_contracts,
            executable_netlist_override,
            pvt_point,
            ..
        } = task;
        let at = pvt_point.as_ref();
        let point = at.map(|point| {
            let next = points.len();
            *points.entry(point).or_insert(next)
        });
        if saved_output_contracts.is_empty() {
            continue;
        }
        let own = executable_netlist_override.as_ref();
        let changes = own.map_or(&[][..], |deck| deck.changes());
        let text = own.unwrap_or(run).shared();
        let text_key = Arc::as_ptr(text).cast::<u8>().addr();
        let by_value = !changes.is_empty()
            && *chosen
                .entry(text_key)
                .or_insert_with(|| holds_chosen_cards(text));
        let key = (text_key, if by_value { changes } else { &[] });
        let deck = *known.entry(key).or_insert_with(|| {
            decks.push(BoundDeck {
                deck: own.filter(|own| by_value || !own.shares_text_with(run)),
                point: at.filter(|_| !changes.is_empty()),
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
                        |error| match (deck.point, run_set) {
                            // The run's own deck reads: a value the point
                            // sets is what this one cannot.
                            (Some(point), Some(run_set)) => run_set.refuses_a_value(point, &error),
                            _ => {
                                PreparationError::new(PreparationStage::Netlist, error.to_string())
                            }
                        },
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

/// Whether cards of `text` stand or fall by a value a deck of it may set: a
/// conditional, in either of the languages a deck is written in, or a file
/// it includes, which may hold one.
fn holds_chosen_cards(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start().trim_start_matches('.');
        let word = line
            .split(|letter: char| !(letter.is_ascii_alphanumeric() || letter == '_'))
            .next()
            .unwrap_or_default();
        ["if", "include", "inc", "lib"]
            .iter()
            .any(|card| word.eq_ignore_ascii_case(card))
    })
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
