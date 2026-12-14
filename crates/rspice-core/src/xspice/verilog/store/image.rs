//! The store as part of a trial image; see `host/image.rs`.
//!
//! Both methods destructure the store, so a field added to it does not
//! compile until it has been placed here.

use super::*;

impl Clone for DigitalSignalStore {
    fn clone(&self) -> Self {
        let Self {
            plan,
            connected,
            external_reals,
            connected_reals,
            external_changes,
            external_batch,
            frame_wakes,
            expression_waits,
            expression_inputs,
            expression_scratch,
            evaluator,
            real_resolvers,
            resolver_failure,
            expression_error,
            expression_captures,
            values,
            reals,
            kinds,
            widths,
            variables,
            contributions,
            spans,
            deferred,
            deferred_ordered,
            event_captures,
            sequence,
            delayed,
            transitions,
            watchers,
            queue_every_change,
            queue_activation,
            analog_samples,
            analog_variable_probes,
            analog_variable_inputs,
            activation_clock,
            traces,
            analog_edges,
            overrides,
            strengths,
            passed,
            bridged,
            charge,
            delays,
            external_writes,
            linked_changes,
        } = self;
        Self {
            external_writes: *external_writes,
            linked_changes: linked_changes.clone(),
            strengths: Arc::clone(strengths),
            passed: passed.clone(),
            bridged: bridged.clone(),
            charge: charge.clone(),
            delays: delays.clone(),
            plan: Arc::clone(plan),
            connected: connected.clone(),
            external_reals: external_reals.clone(),
            connected_reals: connected_reals.clone(),
            external_changes: external_changes.clone(),
            external_batch: external_batch.clone(),
            frame_wakes: frame_wakes.clone(),
            expression_waits: expression_waits.clone(),
            expression_inputs: expression_inputs.clone(),
            expression_scratch: expression_scratch.clone(),
            evaluator: evaluator.clone(),
            real_resolvers: Arc::clone(real_resolvers),
            resolver_failure: resolver_failure.clone(),
            expression_error: expression_error.clone(),
            expression_captures: expression_captures.clone(),
            values: values.clone(),
            reals: reals.clone(),
            kinds: kinds.clone(),
            widths: widths.clone(),
            variables: variables.clone(),
            contributions: contributions.clone(),
            spans: spans.clone(),
            deferred: deferred.clone(),
            deferred_ordered: *deferred_ordered,
            event_captures: event_captures.clone(),
            sequence: *sequence,
            delayed: delayed.clone(),
            transitions: transitions.clone(),
            watchers: watchers.clone(),
            queue_every_change: *queue_every_change,
            queue_activation: *queue_activation,
            analog_samples: analog_samples.clone(),
            analog_variable_probes: analog_variable_probes.clone(),
            analog_variable_inputs: analog_variable_inputs.clone(),
            activation_clock: *activation_clock,
            traces: traces.clone(),
            analog_edges: analog_edges.clone(),
            overrides: overrides.clone(),
        }
    }

    /// Every field is overwritten with `source`'s, reusing what this store
    /// already holds — except the expression evaluator's scratch, which is
    /// storage rather than state for the reason `DigitalHost::clone_from`
    /// keeps the interpreter's.
    fn clone_from(&mut self, source: &Self) {
        let Self {
            plan,
            connected,
            external_reals,
            connected_reals,
            external_changes,
            external_batch,
            frame_wakes,
            expression_waits,
            expression_inputs,
            expression_scratch: _,
            evaluator,
            real_resolvers,
            resolver_failure,
            expression_error,
            expression_captures,
            values,
            reals,
            kinds,
            widths,
            variables,
            contributions,
            spans,
            deferred,
            deferred_ordered,
            event_captures,
            sequence,
            delayed,
            transitions,
            watchers,
            queue_every_change,
            queue_activation,
            analog_samples,
            analog_variable_probes,
            analog_variable_inputs,
            activation_clock,
            traces,
            analog_edges,
            overrides,
            strengths,
            passed,
            bridged,
            charge,
            delays,
            external_writes,
            linked_changes,
        } = self;
        let Self {
            plan: source_plan,
            connected: source_connected,
            external_reals: source_external_reals,
            connected_reals: source_connected_reals,
            external_changes: source_external_changes,
            external_batch: source_external_batch,
            frame_wakes: source_frame_wakes,
            expression_waits: source_expression_waits,
            expression_inputs: source_expression_inputs,
            expression_scratch: _,
            evaluator: source_evaluator,
            real_resolvers: source_real_resolvers,
            resolver_failure: source_resolver_failure,
            expression_error: source_expression_error,
            expression_captures: source_expression_captures,
            values: source_values,
            reals: source_reals,
            kinds: source_kinds,
            widths: source_widths,
            variables: source_variables,
            contributions: source_contributions,
            spans: source_spans,
            deferred: source_deferred,
            deferred_ordered: source_deferred_ordered,
            event_captures: source_event_captures,
            sequence: source_sequence,
            delayed: source_delayed,
            transitions: source_transitions,
            watchers: source_watchers,
            queue_every_change: source_queue_every_change,
            queue_activation: source_queue_activation,
            analog_samples: source_analog_samples,
            analog_variable_probes: source_analog_variable_probes,
            analog_variable_inputs: source_analog_variable_inputs,
            activation_clock: source_activation_clock,
            traces: source_traces,
            analog_edges: source_analog_edges,
            overrides: source_overrides,
            strengths: source_strengths,
            passed: source_passed,
            bridged: source_bridged,
            charge: source_charge,
            delays: source_delays,
            external_writes: source_external_writes,
            linked_changes: source_linked_changes,
        } = source;
        *external_writes = *source_external_writes;
        linked_changes.clone_from(source_linked_changes);
        delays.clone_from(source_delays);
        *strengths = Arc::clone(source_strengths);
        passed.clone_from(source_passed);
        bridged.clone_from(source_bridged);
        charge.clone_from(source_charge);
        plan.clone_from(source_plan);
        // Derived from the plan, so it travels with it; the recorded failure
        // is state and is replaced outright, a `OnceLock` having no way to
        // be set twice.
        *real_resolvers = Arc::clone(source_real_resolvers);
        evaluator.clone_from(source_evaluator);
        *resolver_failure = source_resolver_failure.clone();
        connected.clone_from(source_connected);
        external_reals.clone_from(source_external_reals);
        connected_reals.clone_from(source_connected_reals);
        external_changes.clone_from(source_external_changes);
        external_batch.clone_from(source_external_batch);
        frame_wakes.clone_from(source_frame_wakes);
        expression_waits.clone_from(source_expression_waits);
        expression_inputs.clone_from(source_expression_inputs);
        expression_error.clone_from(source_expression_error);
        expression_captures.clone_from(source_expression_captures);
        values.clone_from(source_values);
        reals.clone_from(source_reals);
        kinds.clone_from(source_kinds);
        widths.clone_from(source_widths);
        variables.clone_from(source_variables);
        contributions.clone_from(source_contributions);
        spans.clone_from(source_spans);
        deferred.clone_from(source_deferred);
        *deferred_ordered = *source_deferred_ordered;
        event_captures.clone_from(source_event_captures);
        *sequence = *source_sequence;
        delayed.clone_from(source_delayed);
        transitions.clone_from(source_transitions);
        watchers.clone_from(source_watchers);
        *queue_every_change = *source_queue_every_change;
        *queue_activation = *source_queue_activation;
        analog_samples.clone_from(source_analog_samples);
        analog_variable_probes.clone_from(source_analog_variable_probes);
        analog_variable_inputs.clone_from(source_analog_variable_inputs);
        *activation_clock = *source_activation_clock;
        traces.clone_from(source_traces);
        analog_edges.clone_from(source_analog_edges);
        overrides.clone_from(source_overrides);
    }
}
