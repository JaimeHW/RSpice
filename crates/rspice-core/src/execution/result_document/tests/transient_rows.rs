//! A transient document written from its rows a column at a time is the document a run held in
//! memory would serialize to, over the rows its table formats write.

use super::*;
use crate::execution::{
    HeldColumns, HeldEvents, TransientDocumentStream, TransientRows, WindowedEvents,
};
use crate::xspice::{DigitalState, DigitalStrength, DigitalValue};

/// The fixture with every node kept, so its in-memory document names no signal without samples.
fn kept_result() -> TransientResult {
    let mut result = transient_result();
    result.voltages[1] = vec![0.0, 0.25, 0.5];
    result
}

/// The columns of `result` the stream reads, each over `rows`: time, step sizes, the node
/// voltages, the branch current, the device trace and the store trace.
fn columns(result: &TransientResult, rows: std::ops::Range<usize>) -> Vec<Vec<f64>> {
    let mut columns = vec![
        result.time[rows.clone()].to_vec(),
        result.step_sizes[rows.clone()].to_vec(),
    ];
    // A node the run did not keep has no column values to read.
    columns.extend(
        result
            .voltages
            .iter()
            .map(|v| v.get(rows.clone()).unwrap_or_default().to_vec()),
    );
    columns.extend(
        result
            .branch_currents
            .iter()
            .map(|i| i[rows.clone()].to_vec()),
    );
    columns.push(result.device_op_traces[0].values[rows.clone()].to_vec());
    columns.push(result.store_traces[0].values[rows].to_vec());
    columns
}

fn stream(
    result: &TransientResult,
    count: usize,
    saved: Vec<(SignalDescriptor, usize)>,
) -> TransientDocumentStream {
    let (builder, plan) = AnalysisResultDocument::from_transient_rows(
        instance(AnalysisKind::Tran),
        result,
        TransientRows {
            count,
            time: 0,
            step_sizes: 1,
            saved,
            device_traces: vec![5],
            store_traces: vec![6],
            module_units: Default::default(),
        },
        None,
        Vec::new(),
    )
    .expect("the rows lay out");
    builder
        .into_transient_stream(plan, &crate::ResourceLimits::default(), &NoAbort)
        .expect("the stream is admitted")
}

fn written(
    stream: &TransientDocumentStream,
    columns: &[Vec<f64>],
    events: &dyn crate::execution::EventSource,
) -> String {
    let columns = columns.iter().map(Vec::as_slice).collect::<Vec<_>>();
    let mut out = Vec::new();
    stream
        .write_json(&mut HeldColumns(&columns), events, &mut out, &NoAbort)
        .expect("the document is written");
    String::from_utf8(out).expect("JSON is UTF-8")
}

fn digital(state: DigitalState) -> DigitalValue {
    DigitalValue {
        state,
        strength: DigitalStrength::Strong,
    }
}

#[test]
fn finite_ramp_limits_are_private_in_both_documents_and_probe_lookup() {
    let mut result = kept_result();
    let mut limits = crate::engine::TransientStoreTrace::outgoing_limit("I(V1)");
    limits.values = vec![0.0, 2.0, 0.0];
    let private = limits.name.clone();
    result.store_traces[0] = limits;
    let signals = crate::analysis::measure_signals::transient_signal_map(&result);
    assert!(!signals.contains_key(&private));
    assert!(result.try_store_waveform_named(&private).is_none());
    let held = AnalysisResultDocument::from_transient(
        instance(AnalysisKind::Tran),
        &result,
        None,
        Vec::new(),
    )
    .unwrap()
    .build()
    .unwrap();
    let saved = held
        .signals()
        .iter()
        .zip(2..)
        .map(|(signal, column)| (signal.descriptor().clone(), column))
        .collect();
    let events = HeldEvents {
        digital: &result.digital_traces,
        real: &result.real_traces,
    };
    let document = written(&stream(&result, 3, saved), &columns(&result, 0..3), &events);
    assert_eq!(document, serde_json::to_string(&held).unwrap());
    assert!(!document.contains(&private));
    // An authored store whose name merely starts with the prefix is public.
    let ordinary = format!("{private}:R");
    result.store_traces[0].name = ordinary.clone();
    assert!(result.try_store_waveform_named(&ordinary).is_some());
    assert!(
        crate::analysis::measure_signals::transient_signal_map(&result).contains_key(&ordinary)
    );
}

#[test]
fn a_document_written_from_its_rows_is_the_held_document_byte_for_byte() {
    let mut result = kept_result();
    result.digital_traces = vec![crate::analysis::transient::DigitalTrace {
        node_name: "clk".to_owned(),
        points: vec![
            crate::analysis::transient::DigitalTracePoint {
                time: 0.0,
                value: digital(DigitalState::Zero),
            },
            crate::analysis::transient::DigitalTracePoint {
                time: 1.5e-6,
                value: digital(DigitalState::One),
            },
        ],
        hdl_time_precision: None,
    }];
    result.real_traces = vec![crate::analysis::transient::RealTrace {
        node_name: "level".to_owned(),
        points: vec![crate::analysis::transient::RealTracePoint {
            time: 0.5e-6,
            value: 2.5,
        }],
    }];
    let held = AnalysisResultDocument::from_transient(
        instance(AnalysisKind::Tran),
        &result,
        None,
        Vec::new(),
    )
    .expect("the result projects")
    .build()
    .expect("the document is valid");
    // Each kept signal in the in-memory document's order, read from its own column.
    let saved = held
        .signals()
        .iter()
        .zip(2..)
        .map(|(signal, column)| (signal.descriptor().clone(), column))
        .collect();
    let stream = stream(&result, 3, saved);
    let events = HeldEvents {
        digital: &result.digital_traces,
        real: &result.real_traces,
    };
    assert_eq!(
        written(&stream, &columns(&result, 0..3), &events),
        serde_json::to_string(&held).expect("the document serializes")
    );
}

#[test]
fn rows_after_the_start_carry_their_own_steps_and_name_what_the_output_left_out() {
    let result = transient_result();
    let held = AnalysisResultDocument::from_transient(
        instance(AnalysisKind::Tran),
        &result,
        None,
        Vec::new(),
    )
    .expect("the result projects")
    .build()
    .expect("the document is valid");
    let out = held
        .signals()
        .iter()
        .find(|signal| signal.descriptor().canonical_name() == "v(out)")
        .expect("v(out) is kept")
        .descriptor()
        .clone();
    let stream = stream(&result, 2, vec![(out, 2)]);
    assert_eq!(stream.sample_presence(), vec![true, false, false]);
    let events = HeldEvents {
        digital: &[],
        real: &[],
    };
    let json = written(&stream, &columns(&result, 1..3), &events);
    let document = AnalysisResultDocument::from_json_with_limits_and_abort(
        &json,
        &crate::ResourceLimits::default(),
        &NoAbort,
        u64::MAX,
    )
    .expect("the written document reads back");
    assert_eq!(document.point_count(), 2);
    let names = document
        .signals()
        .iter()
        .map(|signal| {
            (
                signal.descriptor().canonical_name().to_owned(),
                signal.availability(),
                signal.values().len(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        vec![
            ("v(out)".to_owned(), SeriesAvailability::Available, 2),
            ("v(mid)".to_owned(), SeriesAvailability::NotProjected, 0),
            ("i(v1)".to_owned(), SeriesAvailability::NotProjected, 0),
        ]
    );
    let ResultPayload::Tran(payload) = document.payload() else {
        panic!("a transient payload");
    };
    assert_eq!(payload.step_sizes, vec![1.0e-6, 1.0e-6]);
    assert_eq!(
        document.window(0, 2).expect("a window").signals[1].values,
        SeriesWindowValues::Real {
            values: vec![0.0, 0.0],
            validity: vec![0, 0],
        }
    );
}

#[test]
fn a_non_finite_row_is_refused_with_its_series_and_row() {
    let result = kept_result();
    let held = AnalysisResultDocument::from_transient(
        instance(AnalysisKind::Tran),
        &result,
        None,
        Vec::new(),
    )
    .expect("the result projects")
    .build()
    .expect("the document is valid");
    let saved = held
        .signals()
        .iter()
        .zip(2..)
        .map(|(signal, column)| (signal.descriptor().clone(), column))
        .collect();
    let stream = stream(&result, 3, saved);
    let mut columns = columns(&result, 0..3);
    columns[3][2] = f64::NAN;
    let columns = columns.iter().map(Vec::as_slice).collect::<Vec<_>>();
    let events = HeldEvents {
        digital: &[],
        real: &[],
    };
    let error = stream
        .write_json(
            &mut HeldColumns(&columns),
            &events,
            &mut Vec::new(),
            &NoAbort,
        )
        .expect_err("a NaN has no JSON spelling");
    assert!(
        matches!(
            &error,
            crate::execution::TransientStreamError::NotFinite { series, column: 3, row: 2, .. }
                if series == "V(mid)"
        ),
        "{error:?}"
    );
}

#[test]
fn a_streamed_document_counts_every_row_against_the_value_limit() {
    let result = kept_result();
    let (builder, plan) = AnalysisResultDocument::from_transient_rows(
        instance(AnalysisKind::Tran),
        &result,
        TransientRows {
            count: 1_000_000,
            time: 0,
            step_sizes: 1,
            saved: Vec::new(),
            device_traces: vec![5],
            store_traces: vec![6],
            module_units: Default::default(),
        },
        None,
        Vec::new(),
    )
    .expect("the rows lay out");
    let mut limits = crate::ResourceLimits::default();
    limits.max_result_values = 3_999_999;
    // Time, step sizes, the device trace and the store trace: four values a row.
    let error = builder
        .into_transient_stream(plan, &limits, &NoAbort)
        .expect_err("four million values exceed the limit");
    assert!(
        matches!(error, ResultDocumentError::ResourceLimit(_)),
        "{error:?}"
    );
}

#[test]
fn windowed_events_start_with_the_value_held_at_the_start() {
    let traces = vec![crate::analysis::transient::DigitalTrace {
        node_name: "clk".to_owned(),
        points: [
            (0.0, DigitalState::Zero),
            (1.0, DigitalState::One),
            (2.0, DigitalState::Zero),
            (3.0, DigitalState::One),
            (4.0, DigitalState::Zero),
        ]
        .into_iter()
        .map(
            |(time, state)| crate::analysis::transient::DigitalTracePoint {
                time,
                value: digital(state),
            },
        )
        .collect(),
        hdl_time_precision: None,
    }];
    let real = vec![crate::analysis::transient::RealTrace {
        node_name: "level".to_owned(),
        points: vec![
            crate::analysis::transient::RealTracePoint {
                time: 2.0,
                value: 1.0,
            },
            crate::analysis::transient::RealTracePoint {
                time: 5.0,
                value: 2.0,
            },
        ],
    }];
    let held = HeldEvents {
        digital: &traces,
        real: &real,
    };
    let times = |start, stop| {
        let windowed = WindowedEvents::new(held, start, stop);
        let digital = windowed
            .digital(0)
            .map(|point| point.map(|(time, value)| (time, value.state)))
            .collect::<Result<Vec<_>, _>>()
            .expect("held points read");
        let real = windowed
            .real(0)
            .collect::<Result<Vec<_>, _>>()
            .expect("held points read");
        (digital, real)
    };
    use crate::execution::EventSource as _;
    assert_eq!(
        times(1.5, 3.5),
        (
            vec![
                (1.5, DigitalState::One),
                (2.0, DigitalState::Zero),
                (3.0, DigitalState::One),
            ],
            vec![(2.0, 1.0)],
        )
    );
    // A point at the start is the trace's own; a trace that starts later starts there.
    assert_eq!(
        times(2.0, 10.0),
        (
            vec![
                (2.0, DigitalState::Zero),
                (3.0, DigitalState::One),
                (4.0, DigitalState::Zero),
            ],
            vec![(2.0, 1.0), (5.0, 2.0)],
        )
    );
    assert_eq!(
        times(0.5, 0.7),
        (vec![(0.5, DigitalState::Zero)], Vec::new())
    );
}
