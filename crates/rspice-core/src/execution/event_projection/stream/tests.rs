use super::*;
use crate::engine::{DigitalTracePoint, RealTracePoint};
use crate::io::{VcdError, write_vcd, write_vcd_streamed};

#[derive(Debug)]
enum Failure {
    Projection(EventProjectionError),
    Vcd(String),
}

impl From<VcdError> for Failure {
    fn from(error: VcdError) -> Self {
        Self::Vcd(error.to_string())
    }
}

fn level(state: DigitalState) -> DigitalValue {
    DigitalValue::new(state, DigitalStrength::Strong)
}

fn digital(node: &str, precision: Option<Value>, points: &[(Value, DigitalState)]) -> DigitalTrace {
    DigitalTrace {
        node_name: node.to_string(),
        points: points
            .iter()
            .map(|&(time, state)| DigitalTracePoint {
                time,
                value: level(state),
            })
            .collect(),
        hdl_time_precision: precision,
    }
}

fn real(node: &str, points: &[(Value, Value)]) -> RealTrace {
    RealTrace {
        node_name: node.to_string(),
        points: points
            .iter()
            .map(|&(time, value)| RealTracePoint { time, value })
            .collect(),
    }
}

fn bus(name: &str, msb: i64, lsb: i64, members: &[&str]) -> DigitalBusDeclaration {
    DigitalBusDeclaration::new(
        name,
        msb,
        lsb,
        members.iter().map(|member| (*member).to_string()).collect(),
        DigitalBusSource::Schematic,
    )
    .expect("the fixture bus is well formed")
}

/// The dump written from the document, and the one written from the stream.
fn both(
    digital: &[DigitalTrace],
    real: &[RealTrace],
    buses: &[DigitalBusDeclaration],
) -> (Result<String, String>, Result<String, String>) {
    let held = event_vcd_document("events", digital, real, buses)
        .map_err(|error| format!("{error:?}"))
        .map(|document| {
            let mut bytes = Vec::new();
            write_vcd(&mut bytes, &document).expect("the document writes");
            String::from_utf8(bytes).expect("a dump is text")
        });
    let streamed = event_vcd_stream("events", digital, real, buses, HeldEvents { digital, real })
        .map_err(|error| format!("{error:?}"))
        .and_then(|stream| {
            let mut bytes = Vec::new();
            write_vcd_streamed(
                &mut bytes,
                stream.header(),
                stream
                    .changes()
                    .map(|change| change.map_err(Failure::Projection)),
            )
            .map_err(|failure| match failure {
                Failure::Projection(error) => format!("{error:?}"),
                Failure::Vcd(error) => error,
            })?;
            Ok(String::from_utf8(bytes).expect("a dump is text"))
        });
    (held, streamed)
}

use DigitalState::{One, Unknown, Zero};

#[test]
fn numeric_coding_alone_changes_only_the_vcd_header() {
    use crate::engine::WordCoding;
    let traces = [
        digital("a", None, &[(0.0, One), (2e-9, Zero)]),
        digital("b", None, &[(0.0, Zero), (1e-9, One)]),
    ];
    let mut buses = [bus("data", -2, -1, &["a", "b"])];
    let (held, streamed) = both(&traces, &[], &buses);
    let plain = held.unwrap();
    assert_eq!(plain, streamed.unwrap());
    assert!(!plain.contains("rspice.word"));
    buses[0].coding = WordCoding::TwosComplement;
    let (held, streamed) = both(&traces, &[], &buses);
    let text = held.unwrap();
    assert_eq!(text, streamed.unwrap());
    assert_eq!(
        text.split_once("$timescale").unwrap().1,
        plain.split_once("$timescale").unwrap().1
    );
    let parse = |text: &str| {
        crate::io::vcd::parse_vcd_bytes_with_limits(text.as_bytes(), Default::default())
    };
    let parsed = parse(&text).unwrap();
    let read = vcd_event_histories(&parsed).unwrap();
    let data = &read.digital_buses[0];
    assert_eq!(data.coding, WordCoding::TwosComplement);
    assert_eq!((data.msb, data.lsb), (-2, -1));
    assert!(data.layout.is_none());
    let duplicate = format!("$comment {} $end\n{text}", parsed.words[0].comment());
    assert!(parse(&duplicate).is_err());
    let external = parse(&text.replace("rspice.word.v1", "other.word.v1")).unwrap();
    assert!(external.words.is_empty());
    assert_eq!(external.comments.len(), 1);
}

#[test]
fn packed_fields_and_enum_encodings_follow_identifiers_when_rewritten_or_expanded() {
    use crate::engine::WordCoding;
    use crate::engine::packed_word::{PackedField, PackedKind, PackedLabel, PackedWordLayout};
    let layout = PackedWordLayout {
        kind: PackedKind::Union,
        fields: vec![
            PackedField {
                parent: None,
                name: "flags".into(),
                offset: 0,
                range: Some((3, 4)),
                signed: true,
                kind: PackedKind::Bits,
            },
            PackedField {
                parent: None,
                name: "status".into(),
                offset: 0,
                range: Some((1, 0)),
                signed: false,
                kind: PackedKind::Enumeration(0),
            },
        ],
        enumerations: vec![vec![PackedLabel {
            name: "A$end".into(),
            bits: "1x".into(),
        }]],
    };
    let bits = [
        digital("lo", None, &[(0.0, One), (1e-9, Zero)]),
        digital("hi", None, &[(0.0, Unknown), (1e-9, One)]),
    ];
    let buses = [bus("x.q", 2, 1, &["hi", "lo"])
        .with_coding(WordCoding::Unsigned)
        .with_layout(Some(layout.into()))];
    let parse = |bytes: &[u8]| {
        crate::io::vcd::parse_vcd_bytes_with_limits(
            bytes,
            crate::resource::ResourceLimits::default(),
        )
    };
    let (held, streamed) = both(&bits, &[], &buses);
    let text = held.unwrap();
    assert_eq!(text, streamed.unwrap());
    assert_eq!(text.matches("rspice.word.v1").count(), 1);
    assert!(!text.contains("A$end"));
    let document = parse(text.as_bytes()).unwrap();
    assert_eq!(document.signals.len(), 1);
    let imported = vcd_event_histories(&document).unwrap();
    let q = &imported.digital_buses[0];
    assert_eq!(q.layout, buses[0].layout);
    assert_eq!(q.coding, WordCoding::Unsigned);
    assert_eq!(q.members, ["x.q[2]", "x.q[1]"]);
    for (from, to) in [
        ("\"1x\"", "\"1q\""),
        ("\"offset\":0", "\"offset\":1"),
        ("\"ids\":[\"!\"]", "\"ids\":[\"?\"]"),
        ("\"range\":[2,1]", "\"range\":[1,2]"),
    ] {
        let invalid = text.replace(from, to);
        assert_ne!(invalid, text);
        assert!(parse(invalid.as_bytes()).is_err());
    }
    let source = HeldEvents {
        digital: &bits,
        real: &[],
    };
    let stream = event_vcd_stream("events", &bits, &[], &[], source)
        .unwrap()
        .with_expanded_buses(&buses)
        .unwrap();
    let mut bytes = Vec::new();
    write_vcd_streamed(
        &mut bytes,
        stream.header(),
        stream
            .changes()
            .map(|change| change.map_err(Failure::Projection)),
    )
    .unwrap();
    let mut expanded = parse(&bytes).unwrap();
    assert_eq!(expanded.signals.len(), 2);
    assert_eq!(expanded.signals[1].variables[1].name, "\\x.q.flags [3]");
    assert_eq!(expanded.signals[0].variables[2].name, "\\x.q.status [0]");
    let imported = vcd_event_histories(&expanded).unwrap();
    assert_eq!(imported.digital_buses[0].members, ["hi", "lo"]);
    assert_eq!(imported.digital_buses[0].layout, q.layout);
    assert_eq!(imported.digital_traces, bits);
    expanded.retain_signals(&[false, true]);
    assert!(expanded.words.is_empty());
    assert_eq!(expanded.signals.len(), 1);
}

#[test]
fn case_distinct_hdl_vectors_keep_their_own_bits_through_vcd_and_raw_export() {
    let bits = [
        digital("X1.data[1]", None, &[(0.0, Zero)]),
        digital("X1.data[0]", None, &[(0.0, One)]),
        digital("X1.Data[1]", None, &[(0.0, One)]),
        digital("X1.Data[0]", None, &[(0.0, Zero)]),
        digital("X1.state", None, &[(0.0, Zero)]),
        digital("X1.State", None, &[(0.0, One)]),
    ];
    let values = [
        real("X1.temp", &[(0.0, 0.25)]),
        real("X1.Temp", &[(0.0, 0.5)]),
    ];
    let buses = ["X1.data", "X1.Data"].map(|name| {
        DigitalBusDeclaration::new(
            name,
            1,
            0,
            vec![format!("{name}[1]"), format!("{name}[0]")],
            DigitalBusSource::Engine,
        )
        .unwrap()
    });
    let (held, streamed) = both(&bits, &values, &buses);
    assert_eq!(held.unwrap(), streamed.unwrap());
    let document = event_vcd_document("events", &bits, &values, &buses).unwrap();
    let read = vcd_event_histories(&document).unwrap();
    assert_eq!(read.digital_traces, bits);
    assert_eq!(read.real_traces, values);
    let plots = crate::execution::transient_bus_plots(&bits, &buses).unwrap();
    assert_eq!(plots.len(), 2);
    assert_eq!(plots[0].values[0], plots[1].values[1]);
    assert_ne!(plots[0].values[0], plots[1].values[0]);
}

/// A dump written while its changes are read, a signal at a time and merged by tick, is the
/// dump the document gives, byte for byte: femtosecond and HDL grids, delta changes on one
/// instant and on one HDL tick, a value a later tick settles back to, real events, and a bus
/// folded from members on an HDL's grid, one of which has no point yet.
#[test]
fn a_streamed_dump_is_the_document_s_dump() {
    let digital = [
        digital(
            "clk",
            None,
            &[
                (0.0, Zero),
                (1e-9, One),
                (2e-9, Zero),
                (2e-9, One),
                (3.5e-9, Zero),
            ],
        ),
        digital(
            "hdl",
            Some(1e-12),
            &[
                (0.0, Zero),
                (1.0001e-9, One),
                (1.0002e-9, Zero),
                (1.4e-9, One),
                (2e-9, One),
                (2.0003e-9, Zero),
                (2.0004e-9 + 1e-16, One),
            ],
        ),
        digital("b0", Some(1e-9), &[(0.0, Zero), (2e-9, One), (4e-9, Zero)]),
        digital(
            "b1",
            Some(1e-9),
            &[(1e-9, One), (2e-9, Unknown), (2e-9, Zero)],
        ),
        digital("b2", Some(1e-9), &[]),
        digital("quiet", None, &[]),
    ];
    let real = [
        real("level", &[(0.0, 0.5), (1e-9, 0.5), (2.5e-9, -1.25)]),
        real("never", &[]),
    ];
    let buses = [bus("word", 2, 0, &["b2", "b1", "b0"])];
    for buses in [&buses[..], &[]] {
        let (held, streamed) = both(&digital, &real, buses);
        let held = held.expect("the document holds the histories");
        assert!(held.contains("$dumpvars"), "{held}");
        assert_eq!(streamed.as_deref(), Ok(held.as_str()));
    }
    // With no event, the dump is declarations alone.
    let (held, streamed) = both(&digital[5..], &real[1..], &[]);
    assert_eq!(streamed, held);
}

/// What the document refuses, the stream refuses with the same error.
#[test]
fn a_history_the_document_refuses_the_stream_refuses_alike() {
    let cases: [(
        Vec<DigitalTrace>,
        Vec<RealTrace>,
        Vec<DigitalBusDeclaration>,
    ); 5] = [
        // Two values one signal held at different times on one femtosecond.
        (
            vec![digital("a", None, &[(1e-9, Zero), (1e-9 + 1e-17, One)])],
            vec![],
            vec![],
        ),
        // A time before the one recorded before it.
        (
            vec![digital("a", None, &[(2e-9, Zero), (1e-9, One)])],
            vec![],
            vec![],
        ),
        // A real value that is not finite, after a signal that is fine.
        (
            vec![digital("a", None, &[(1e-9, Zero)])],
            vec![real("r", &[(0.0, 1.0), (1e-9, Value::NAN)])],
            vec![],
        ),
        // A precision no timescale names.
        (
            vec![digital("a", Some(3e-9), &[(1e-9, Zero)])],
            vec![],
            vec![],
        ),
        // A bus member out of order.
        (
            vec![
                digital("m0", None, &[(2e-9, Zero), (1e-9, One)]),
                digital("m1", None, &[]),
            ],
            vec![],
            vec![bus("w", 1, 0, &["m1", "m0"])],
        ),
    ];
    for (digital, real, buses) in &cases {
        let (held, streamed) = both(digital, real, buses);
        let held = held.expect_err("the document refuses the history");
        assert_eq!(streamed, Err(held));
    }
}
