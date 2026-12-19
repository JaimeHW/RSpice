//! Ordered analysis bindings. Ready cards keep their eager values; failed
//! cards bind in their authored scope after declarations are complete.
use super::*;

use crate::netlist::parser::card_binding::{CardBinding, located_error};
use crate::netlist::parser::scopes::LexicalScopes;

#[derive(Debug, Default)]
pub(in crate::netlist::parser) struct AnalysisCardPlan {
    entries: Vec<Entry>,
    /// Published cards' `ACTIMES=`/`CHECKPOINT=` requests, checked against
    /// the deck's `.TRAN` card once the whole deck is read.
    small_signal_states: Vec<super::StagedSmallSignalState>,
    /// The tables published `.AC` and `.NOISE` cards' `LIST`s read.
    frequency_tables: Vec<DataTable>,
    /// Each published `.STEP` card's index in the deck's analysis list, with
    /// the line that authored it.
    step_card_lines: Vec<(usize, usize)>,
    /// The top-level analyses a deck read as Xyce folds its later cards into.
    xyce_deck: XyceDeckAnalyses,
}

#[derive(Debug)]
struct Entry {
    card: Card,
    line: usize,
    origin: NetlistSourceLocation,
    output_position: usize,
    diagnostic_position: usize,
    /// Whether the card sits in the deck's top-level scope, not a
    /// subcircuit's.
    top_level: bool,
}

#[derive(Debug)]
enum Card {
    Ready(Box<ParsedAnalysisCard>),
    Pending(Box<PendingCard>),
}

#[derive(Debug)]
struct PendingCard {
    binding: CardBinding,
    command: String,
    logical_line: String,
    spice_dialect: crate::config::SpiceDialect,
}

impl PendingCard {
    fn capture(
        scope: usize,
        command: &str,
        stream: TokenStream,
        context: AnalysisCardContext<'_>,
    ) -> Self {
        Self {
            binding: CardBinding::capture(scope, stream, context.params),
            command: command.to_owned(),
            logical_line: context.logical_line.to_owned(),
            spice_dialect: context.spice_dialect,
        }
    }
}

impl AnalysisCardPlan {
    pub(in crate::netlist::parser) fn parse(
        &mut self,
        scopes: &mut LexicalScopes,
        command: &str,
        stream: &mut TokenStream,
        context: AnalysisCardContext<'_>,
        sink: AnalysisCardSink<'_>,
    ) -> Result<bool, ParseError> {
        if AnalysisHead::parse(command).is_none() {
            return Ok(false);
        }
        let queued = !self.entries.is_empty();
        let top_level = scopes.current() == 0;
        let mut probe = stream.clone();
        let parsing = AnalysisCardContext {
            lin_exists: !queued && context.lin_exists,
            current_noise: if queued { None } else { context.current_noise },
            ..context
        };
        let card = match ParsedAnalysisCard::parse(command, &mut probe, parsing) {
            Ok(Some(mut card)) if !queued => {
                *stream = probe;
                self.record_step_card_line(&card, sink.analyses.len(), context.line_num);
                self.frequency_tables
                    .extend(card.take_frequency_table(self.frequency_tables.len()));
                self.small_signal_states
                    .extend(card.publish(sink, top_level.then_some(&mut self.xyce_deck)));
                return Ok(true);
            }
            Ok(Some(card)) => Card::Ready(Box::new(card)),
            Ok(None) => unreachable!("recognized analysis head"),
            // Grammar and value errors can be indistinguishable until binding
            // completes (notably optional values and typed periodic fields).
            // Retain the original tokens and run the authoritative grammar
            // again, instead of classifying human-readable error strings.
            Err(error) if !matches!(error, ParseError::ResourceLimit(_)) => {
                Card::Pending(Box::new(PendingCard::capture(
                    scopes.retain(),
                    command,
                    stream.clone(),
                    context,
                )))
            }
            Err(error) => return Err(error),
        };
        self.entries.push(Entry {
            card,
            line: context.line_num,
            origin: context.origin.clone(),
            output_position: sink.output_requests.len(),
            diagnostic_position: sink.diagnostics.len(),
            top_level,
        });
        stream.skip_to_eol();
        Ok(true)
    }

    pub(in crate::netlist::parser) fn complete(
        &mut self,
        scopes: &mut LexicalScopes,
        params: &ParamContext,
        previous_error: Option<ParseWithAbortError>,
        last_temperature_directive: &mut Option<TemperatureDirective>,
        sink: AnalysisCardSink<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        if matches!(
            previous_error,
            Some(
                ParseWithAbortError::Aborted
                    | ParseWithAbortError::Parse(ParseError::ResourceLimit(_))
            )
        ) {
            return Err(previous_error.expect("terminal error"));
        }
        ensure_parse_not_aborted(abort)?;
        let incomplete_parameters = previous_error.is_some();
        let mut lin_exists = sink.lin_analysis.is_some();
        let mut current_noise = sink.options.transient_noise;
        let mut ready = Vec::new();
        let mut first_error = previous_error;
        let last_temperature_position = self.entries.iter().rposition(|entry| match &entry.card {
            Card::Ready(card) => matches!(card.analysis, Some(AnalysisCommand::Temp { .. })),
            Card::Pending(card) => card.command.eq_ignore_ascii_case(".TEMP"),
        });
        if last_temperature_position.is_none()
            && let Some(error) = first_error.take()
        {
            return Err(error);
        }
        for (position, entry) in std::mem::take(&mut self.entries).into_iter().enumerate() {
            ensure_parse_not_aborted(abort)?;
            let bound = (|| -> Result<ParsedAnalysisCard, ParseWithAbortError> {
                Ok(match entry.card {
                    Card::Ready(card) => {
                        card.validate_constraints(entry.line, lin_exists, current_noise)
                            .map_err(|error| located_error(error, entry.line, &entry.origin))?;
                        *card
                    }
                    Card::Pending(pending)
                        if pending.binding.scope != 0 || incomplete_parameters =>
                    {
                        pending.binding.bind(
                            scopes,
                            params,
                            entry.line,
                            &entry.origin,
                            abort,
                            |stream, bound| {
                                ParsedAnalysisCard::stage(
                                    AnalysisHead::parse(&pending.command)
                                        .expect("saved analysis head"),
                                    &pending.command,
                                    stream,
                                    AnalysisCardContext {
                                        line_num: entry.line,
                                        logical_line: &pending.logical_line,
                                        params: bound,
                                        origin: &entry.origin,
                                        spice_dialect: pending.spice_dialect,
                                        lin_exists,
                                        current_noise,
                                    },
                                )
                            },
                        )?
                    }
                    Card::Pending(pending) => {
                        let bound = pending.binding.context(params);
                        let cancellation = NumericParseAbort::new(abort);
                        let mut stream = pending.binding.stream.clone().with_abort(&cancellation);
                        let parsed = ParsedAnalysisCard::parse(
                            &pending.command,
                            &mut stream,
                            AnalysisCardContext {
                                line_num: entry.line,
                                logical_line: &pending.logical_line,
                                params: &bound,
                                origin: &entry.origin,
                                spice_dialect: pending.spice_dialect,
                                lin_exists,
                                current_noise,
                            },
                        )
                        .map_err(|error| located_error(error, entry.line, &entry.origin));
                        cancellation.finish(parsed)?.expect("saved analysis head")
                    }
                })
            })();
            let card = match bound {
                Ok(card) => card,
                Err(
                    error @ (ParseWithAbortError::Aborted
                    | ParseWithAbortError::Parse(ParseError::ResourceLimit(_))),
                ) => return Err(error),
                Err(error) => {
                    first_error.get_or_insert(error);
                    if last_temperature_position.is_none_or(|last| position >= last) {
                        return Err(first_error.take().expect("failed card retained"));
                    }
                    continue;
                }
            };
            if let Some(AnalysisCommand::Temp { temperatures }) = &card.analysis {
                *last_temperature_directive = Some(TemperatureDirective::from_values(temperatures));
            }
            // Continue a failed pass only far enough to discover a later
            // physical temperature. No staged effects from it are published.
            if last_temperature_position.is_some_and(|last| position >= last)
                && let Some(error) = first_error.take()
            {
                return Err(error);
            }
            lin_exists |= card.lin_analysis.is_some();
            current_noise = card.transient_noise.or(current_noise);
            ready.push((
                entry.output_position,
                entry.diagnostic_position,
                entry.line,
                entry.top_level,
                card,
            ));
        }
        ensure_parse_not_aborted(abort)?;
        if let Some(error) = first_error {
            return Err(error);
        }
        // Non-analysis directives have continued to append outputs/warnings.
        // Merge once at their saved boundaries; repeated Vec::insert would be
        // quadratic and scope-close order must not become publication order.
        let mut outputs = std::mem::take(sink.output_requests).into_iter();
        let mut diagnostics = std::mem::take(sink.diagnostics).into_iter();
        let mut output_cursor = 0;
        let mut diagnostic_cursor = 0;
        for (output_position, diagnostic_position, line, top_level, mut card) in ready {
            ensure_parse_not_aborted(abort)?;
            sink.output_requests
                .extend(outputs.by_ref().take(output_position - output_cursor));
            sink.diagnostics.extend(
                diagnostics
                    .by_ref()
                    .take(diagnostic_position - diagnostic_cursor),
            );
            output_cursor = output_position;
            diagnostic_cursor = diagnostic_position;
            self.record_step_card_line(&card, sink.analyses.len(), line);
            self.frequency_tables
                .extend(card.take_frequency_table(self.frequency_tables.len()));
            let staged = card.publish(
                AnalysisCardSink {
                    analyses: sink.analyses,
                    monte_carlo_source_cards: sink.monte_carlo_source_cards,
                    lin_analysis: sink.lin_analysis,
                    fft_analyses: sink.fft_analyses,
                    output_requests: sink.output_requests,
                    diagnostics: sink.diagnostics,
                    options: sink.options,
                },
                top_level.then_some(&mut self.xyce_deck),
            );
            self.small_signal_states.extend(staged);
        }
        sink.output_requests.extend(outputs);
        sink.diagnostics.extend(diagnostics);
        Ok(())
    }

    /// The top-level analyses a deck read as Xyce folds its later cards
    /// into.
    #[cfg(test)]
    pub(in crate::netlist::parser) fn xyce_deck(&mut self) -> &mut XyceDeckAnalyses {
        &mut self.xyce_deck
    }

    fn record_step_card_line(&mut self, card: &ParsedAnalysisCard, index: usize, line: usize) {
        if matches!(card.analysis, Some(AnalysisCommand::Step(_))) {
            self.step_card_lines.push((index, line));
        }
    }

    /// Each published `.STEP` card's index in the analysis list, with its line.
    pub(in crate::netlist::parser) fn frequency_tables(&self) -> &[DataTable] {
        &self.frequency_tables
    }

    pub(in crate::netlist::parser) fn step_card_lines(&self) -> &[(usize, usize)] {
        &self.step_card_lines
    }

    /// Release every published card's small-signal state request, checked
    /// against the finished deck's analysis cards.
    pub(in crate::netlist::parser) fn into_small_signal_states(
        self,
        analyses: &[AnalysisCommand],
    ) -> Result<Vec<SmallSignalStateRequest>, ParseError> {
        super::validate_small_signal_states(self.small_signal_states, analyses)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_scoped_binding_does_not_draw_or_publish_partial_effects() {
        for cancel in [false, true] {
            let mut state = ParseState::new();
            state.params.set_random_seed(73);
            for (index, line) in [
                ".subckt child p",
                ".DC V1 {aunif(0,1)+stop} 100 1 invalid",
                ".param stop={base+aunif(0,1)}",
                ".param base=5",
                ".ends",
            ]
            .into_iter()
            .enumerate()
            {
                process_line(
                    line,
                    index + 2,
                    &NetlistSourceLocation::in_memory(index + 2),
                    &mut state,
                )
                .unwrap();
            }
            let expected = state.params.isolated_random_clone();
            let cancelled = crate::abort_signal::CountingAbort::new(5);
            let abort: &dyn AbortSignal = if cancel { &cancelled } else { &NoAbort };
            let result = state.analysis_cards.complete(
                &mut state.scopes,
                &state.params,
                None,
                &mut None,
                AnalysisCardSink {
                    analyses: &mut state.analyses,
                    monte_carlo_source_cards: &mut state.monte_carlo_source_cards,
                    lin_analysis: &mut state.lin_analysis,
                    fft_analyses: &mut state.fft_analyses,
                    output_requests: &mut state.output_requests,
                    diagnostics: &mut state.diagnostics,
                    options: &mut state.options,
                },
                abort,
            );
            assert!(result.is_err());
            assert_eq!(matches!(result, Err(ParseWithAbortError::Aborted)), cancel);
            assert_eq!(cancelled.polls_after_abort(), 0);
            assert!(state.analyses.is_empty());
            assert!(state.output_requests.is_empty());
            assert_eq!(
                eval_expression("aunif(0,1)", &state.params).unwrap(),
                eval_expression("aunif(0,1)", &expected).unwrap()
            );
        }
    }

    #[test]
    fn cancellation_precedes_deferred_binding_and_publication() {
        let mut state = ParseState::new();
        state.params.set_random_seed(37);
        process_line(
            ".DC V1 {aunif(0,1)} {stop} 1",
            2,
            &NetlistSourceLocation::in_memory(2),
            &mut state,
        )
        .unwrap();
        process_line(
            ".FFT V(out) NP=32",
            3,
            &NetlistSourceLocation::in_memory(3),
            &mut state,
        )
        .unwrap();
        state.params.set("stop", 2.0);
        let expected = state.params.isolated_random_clone();
        let abort = crate::abort_signal::CountingAbort::new(0);
        let result = state.analysis_cards.complete(
            &mut state.scopes,
            &state.params,
            None,
            &mut None,
            AnalysisCardSink {
                analyses: &mut state.analyses,
                monte_carlo_source_cards: &mut state.monte_carlo_source_cards,
                lin_analysis: &mut state.lin_analysis,
                fft_analyses: &mut state.fft_analyses,
                output_requests: &mut state.output_requests,
                diagnostics: &mut state.diagnostics,
                options: &mut state.options,
            },
            &abort,
        );
        assert!(matches!(result, Err(ParseWithAbortError::Aborted)));
        assert_eq!(abort.polls_after_abort(), 0);
        assert!(state.analyses.is_empty());
        assert!(state.output_requests.is_empty());
        assert!(state.fft_analyses.is_empty());
        assert_eq!(
            eval_expression("aunif(0,1)", &state.params).unwrap(),
            eval_expression("aunif(0,1)", &expected).unwrap()
        );
    }
}
