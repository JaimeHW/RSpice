//! Model tests on the closed-form mixed fixture: `q` toggles every 10 ns
//! from 0, `p` every 7 ns from 0, and the 4-bit `b` counts on each rising
//! edge of `q`. Every expected instant is the fixture's own, so equality is
//! exact: a lane never computes a time, it only keeps the ones it was given.

use super::*;
use rspice_results::events::{
    DigitalBusEvidence, DigitalBusSourceEvidence, DigitalEventPointEvidence,
    DigitalEventTraceEvidence, RealEventTraceEvidence,
};
use rspice_results::result_presentation::ResultPart;
use rspice_ui_kit::raster::HeadlessContext as _;

pub(super) const NS: f64 = 1.0e-9;

#[test]
fn digital_row_fit_uses_spare_height_without_hiding_traces_or_squeezing_analog_panes() {
    let wanted = 7.0 * LOGIC_ROW_HEIGHT + BUS_ROW_HEIGHT;
    let fit = LaneSpacing::Fit;
    assert_eq!(fit.scale(wanted, wanted * 2.0, true), 2.0);
    assert_eq!(fit.scale(wanted, wanted * 5.0, true), 5.0);
    let levels = LaneLevels::of(Rect::from_min_size(pos2(0., 0.), vec2(200., 600.)));
    assert_eq!(levels.mid(), 300.0);
    assert_eq!(levels.low - levels.high, 64.0);
    assert_eq!(fit.scale(wanted, wanted / 2.0, true), 1.0);
    assert_eq!(fit.scale(wanted, wanted * 2.0, false), 1.0);
    assert_eq!(LaneSpacing::Tall.scale(wanted, wanted * 1.5, true), 1.5);
    assert_eq!(LaneSpacing::Compact.scale(wanted, wanted * 3.0, true), 1.0);
    assert_eq!(fit.scale(0.0, 100.0, true), 1.0);
}

#[test]
fn declared_enums_show_exact_names_and_values_and_honor_reader_overrides() {
    use rspice_results::events::WordCoding;
    use rspice_results::events::packed_word::{PackedKind, PackedLabel, PackedWordLayout};
    let (digital, mut buses) = fixture();
    buses[0].coding = WordCoding::Unsigned;
    let load = |name: &str| {
        let mut bus = buses[0].clone();
        bus.layout = Some(
            PackedWordLayout {
                kind: PackedKind::Enumeration(0),
                fields: Vec::new(),
                enumerations: vec![vec![
                    PackedLabel {
                        name: name.into(),
                        bits: "0011".into(),
                    },
                    PackedLabel {
                        name: "IDLE".into(),
                        bits: "0000".into(),
                    },
                ]],
            }
            .into(),
        );
        EventLanes::from_evidence(&digital, &[], &[bus])
    };
    for name in ["SHIFT", "READY"] {
        let lanes = load(name);
        let lane = lanes.bus("b").unwrap();
        let word = |t: f64, radix, names: &[BusValueName]| {
            EventLane::Bus(lane, radix, names)
                .readout_at(t * NS, 4)
                .unwrap()
                .text
        };
        assert_eq!(word(0.0, BusRadix::Hex, &[]), "IDLE (0x0)");
        assert_eq!(word(49.0, BusRadix::Unsigned, &[]), "2");
        assert_eq!(word(50.0, BusRadix::Unsigned, &[]), format!("{name} (3)"));
        assert_eq!(word(51.0, BusRadix::Binary, &[]), format!("{name} (0011)"));
        let custom = [BusValueName {
            value: 3,
            name: "MY_PHASE".into(),
        }];
        assert_eq!(word(55.0, BusRadix::Unsigned, &custom), "MY_PHASE");
        assert_eq!(word(0.0, BusRadix::Unsigned, &custom), "IDLE (0)");
        assert_eq!(lane.value_at(50.0 * NS), Some(3));
    }
}

#[test]
fn enum_lookup_preserves_x_and_z_and_never_labels_an_unobserved_bit() {
    use rspice_results::events::packed_word::{PackedKind, PackedLabel, PackedWordLayout};
    let mut digital = vec![trace("a", [(0.0, 1)]), trace("b", [(1.0, 2), (2.0, 12)])];
    let mut bus = fixture().1.remove(0);
    bus.msb = 1;
    bus.members = vec!["a".into(), "b".into()];
    let layout = |bits: &str| PackedWordLayout {
        kind: PackedKind::Enumeration(0),
        fields: Vec::new(),
        enumerations: vec![vec![PackedLabel {
            name: "ERROR".into(),
            bits: bits.into(),
        }]],
    };
    bus.layout = Some(layout("1x").into());
    let lanes = EventLanes::from_evidence(&digital, &[], &[bus.clone()]);
    let row = EventLane::Bus(lanes.bus("b").unwrap(), BusRadix::Unsigned, &[]);
    assert_eq!(row.readout_at(0.0, 4).unwrap().text, "1x");
    let error = row.readout_at(1.0, 4).unwrap();
    assert_eq!(error.text, "ERROR (1x)");
    assert!(error.fallback.is_some());
    assert_eq!(row.readout_at(2.0, 4).unwrap().text, "1z");

    let wide = "1".repeat(65);
    bus.msb = 64;
    bus.layout = Some(layout(&wide).into());
    bus.members = (0..65).map(|i| format!("d{i}")).collect();
    digital = bus
        .members
        .iter()
        .map(|bit| trace(bit, [(0.0, 1)]))
        .collect();
    let lanes = EventLanes::from_evidence(&digital, &[], &[bus]);
    let row = EventLane::Bus(lanes.bus("b").unwrap(), BusRadix::Binary, &[]);
    assert_eq!(
        row.readout_at(0.0, 4).unwrap().text,
        format!("ERROR ({wide})")
    );
}

fn trace(name: &str, points: impl IntoIterator<Item = (f64, u8)>) -> DigitalEventTraceEvidence {
    DigitalEventTraceEvidence {
        node_name: name.to_owned(),
        points: points
            .into_iter()
            .map(|(time_s, value_code)| DigitalEventPointEvidence { time_s, value_code })
            .collect(),
    }
}

/// `q`, `p` and the four bits of `b` over a 100 ns run, plus `b`'s
/// declaration.
pub(super) fn fixture() -> (Vec<DigitalEventTraceEvidence>, Vec<DigitalBusEvidence>) {
    let q = trace(
        "q",
        (0..=10).map(|k| (f64::from(k) * 10.0 * NS, (k % 2) as u8)),
    );
    let p = trace(
        "p",
        (0..=14).map(|k| (f64::from(k) * 7.0 * NS, (k % 2) as u8)),
    );
    // `b` counts on q's rising edges at 10, 30, 50, 70 and 90 ns.
    let count_at = |k: u32| (0..k).filter(|edge| edge % 2 == 0).count() as u8;
    let bits = (0..4u8).rev().map(|bit| {
        trace(
            &format!("b[{bit}]"),
            (0..=10u32).map(|k| (f64::from(k) * 10.0 * NS, (count_at(k) >> bit) & 1)),
        )
    });
    let mut digital = vec![q, p];
    digital.extend(bits);
    let bus = DigitalBusEvidence {
        name: "b".to_owned(),
        msb: 3,
        lsb: 0,
        members: (0..4).rev().map(|bit| format!("b[{bit}]")).collect(),
        source: DigitalBusSourceEvidence::Engine,
        coding: Default::default(),
        layout: None,
    };
    (digital, vec![bus])
}

pub(super) fn fixture_lanes() -> EventLanes {
    let (digital, buses) = fixture();
    EventLanes::from_evidence(&digital, &[] as &[RealEventTraceEvidence], &buses)
}

#[test]
fn logic_transitions_land_on_the_exact_event_instants() {
    let lanes = fixture_lanes();
    let q = lanes.logic("q").expect("q is a logic lane");
    let expected: Vec<f64> = (0..=10).map(|k| f64::from(k) * 10.0 * NS).collect();
    assert_eq!(q.times(), expected, "q changes at 0, 10, 20, … ns exactly");
    assert_eq!(q.levels()[0], LogicLevel::Low);
    assert_eq!(q.levels()[1], LogicLevel::High);

    // Drawn, each change after the first is one edge at exactly the mapped
    // instant: nothing is snapped or resampled on the way to the screen.
    let map = TimeMapping {
        t0: 0.0,
        t1: 100.0 * NS,
        left: 50.0,
        right: 1050.0,
    };
    let edges: Vec<(f32, usize)> = plan_lane(q.times(), q.unknown(), &map)
        .into_iter()
        .filter_map(|stroke| match stroke {
            LaneStroke::Edge { x, index } => Some((x, index)),
            _ => None,
        })
        .collect();
    assert_eq!(edges.len(), 10, "{edges:?}");
    for (x, index) in edges {
        assert_eq!(x, map.x(q.times()[index]));
        assert!((x - (50.0 + 100.0 * index as f32)).abs() <= 0.5, "{x}");
    }
}

#[test]
fn the_bus_word_from_fifty_to_seventy_nanoseconds_is_three_in_every_radix() {
    let lanes = fixture_lanes();
    let bus = lanes.bus("b").expect("b is a declared bus");
    assert_eq!(bus.name(), "b[3:0]");
    assert_eq!(bus.members(), ["b[3]", "b[2]", "b[1]", "b[0]"]);
    let index = bus
        .times()
        .iter()
        .position(|time| *time == 50.0 * NS)
        .expect("the word changes at 50 ns");
    assert_eq!(bus.times()[index + 1], 70.0 * NS, "segment [50n, 70n)");
    for (radix, spelled) in [
        (BusRadix::Binary, "0011"),
        (BusRadix::Octal, "0o03"),
        (BusRadix::Hex, "0x3"),
        (BusRadix::Unsigned, "3"),
        (BusRadix::Signed, "3"),
        (BusRadix::Ascii, "\"\\x03\""),
    ] {
        let word = bus.spell(index, radix).unwrap();
        assert_eq!(word.text(), spelled, "{radix:?}");
        assert_eq!(word.fallback(), None, "{radix:?}");
        assert_eq!(bus.spell_at(55.0 * NS, radix).unwrap().text(), spelled);
    }
}

#[test]
fn a_word_with_an_unknown_bit_falls_back_to_binary_and_says_why() {
    let (mut digital, buses) = fixture();
    // b[1] goes unknown (strong X, code 2) from 80 ns.
    let b1 = digital
        .iter_mut()
        .find(|trace| trace.node_name == "b[1]")
        .unwrap();
    b1.points
        .make_mut()
        .retain(|point| point.time_s < 80.0 * NS);
    b1.points.make_mut().push(DigitalEventPointEvidence {
        time_s: 80.0 * NS,
        value_code: 2,
    });
    let lanes = EventLanes::from_evidence(&digital, &[], &buses);
    let bus = lanes.bus("b").unwrap();
    let index = bus
        .times()
        .iter()
        .position(|time| *time == 80.0 * NS)
        .unwrap();
    assert!(bus.word_is_unresolved(index));
    assert!(!bus.word_is_unresolved(index - 1));
    let word = bus.spell(index, BusRadix::Hex).unwrap();
    assert_eq!(word.text(), "01x0");
    let reason = word.fallback().expect("hexadecimal cannot spell an x bit");
    assert!(reason.contains("unknown (x)"), "{reason}");
    assert_eq!(bus.spell(index, BusRadix::Binary).unwrap().fallback(), None);
}

#[test]
fn grouped_logic_lanes_read_the_same_words_as_the_declared_bus() {
    let lanes = fixture_lanes();
    let user = lanes
        .user_bus("mine", &["b[3]", "b[2]", "b[1]", "b[0]"])
        .expect("every member is a logic lane");
    let declared = lanes.bus("b").unwrap();
    assert_eq!(user.origin(), BusOrigin::User);
    assert_eq!(user.times(), declared.times());
    for index in 0..user.times().len() {
        assert_eq!(user.word(index), declared.word(index));
    }
    assert!(lanes.user_bus("bad", &["q", "nope"]).is_none());
}

#[test]
fn repeated_values_and_same_instant_points_are_not_transitions() {
    let lane = LogicLane::from_events(
        "n",
        [(0.0, 0), (1.0, 0), (2.0, 1), (2.0, 0), (2.0, 1), (3.0, 4)],
    );
    // 0 holds through 1.0; at 2.0 the net settles on 1; a resistive 1 at
    // 3.0 is the same level.
    assert_eq!(lane.times(), [0.0, 2.0]);
    assert_eq!(lane.levels(), [LogicLevel::Low, LogicLevel::High]);
    let z = LogicLane::from_events("z", [(0.0, 12), (1.0, 2)]);
    assert_eq!(z.levels(), [LogicLevel::HighImpedance, LogicLevel::Unknown]);
}

/// Several changes inside one pixel column draw as one activity block, and a
/// lane's plan is bounded by its columns, not by its changes: a million
/// transitions across 400 columns plan in at most a few strokes per column.
#[test]
fn a_million_transitions_plan_in_work_proportional_to_the_pixel_columns() {
    let count = 1_000_000_u32;
    let lane = LogicLane::from_events(
        "fast",
        (0..count).map(|k| (f64::from(k) * NS, (k % 2) as u8)),
    );
    assert_eq!(lane.times().len(), count as usize);
    let columns = 400.0;
    let map = TimeMapping {
        t0: 0.0,
        t1: f64::from(count) * NS,
        left: 0.0,
        right: columns,
    };
    let strokes = plan_lane(lane.times(), lane.unknown(), &map);
    // Each step of the plan emits at least one stroke and runs at most two
    // bisections, so the stroke count bounds the work done.
    assert!(
        strokes.len() <= 3 * columns as usize,
        "{} strokes for {columns} columns",
        strokes.len()
    );
    assert!(
        matches!(
            strokes.as_slice(),
            [LaneStroke::Activity { x0, x1 }] if *x0 == 0.0 && *x1 == columns
        ),
        "{:?}",
        &strokes[..strokes.len().min(6)]
    );

    // Zoomed in to a window of 40 changes over 400 columns, every change is
    // an exact edge again.
    let zoom = TimeMapping {
        t0: 500_000.0 * NS,
        t1: 500_040.0 * NS,
        ..map
    };
    let edges = plan_lane(lane.times(), lane.unknown(), &zoom)
        .into_iter()
        .filter(|stroke| matches!(stroke, LaneStroke::Edge { .. }))
        .count();
    assert_eq!(edges, 40);
}

#[test]
fn a_dense_column_between_sparse_edges_is_one_block_and_the_held_value_resumes() {
    // Edges at 10 and 90; a burst of five changes inside column 50.
    let mut points = vec![(0.0, 0), (10.0, 1)];
    points.extend((0..5).map(|k| (50.0 + f64::from(k) * 0.1, (k % 2) as u8)));
    points.push((90.0, 1));
    let lane = LogicLane::from_events("burst", points);
    let map = TimeMapping {
        t0: 0.0,
        t1: 100.0,
        left: 0.0,
        right: 100.0,
    };
    let strokes = plan_lane(lane.times(), lane.unknown(), &map);
    assert_eq!(
        strokes,
        [
            LaneStroke::Hold {
                x0: 0.0,
                x1: 10.0,
                index: 0
            },
            LaneStroke::Edge { x: 10.0, index: 1 },
            LaneStroke::Hold {
                x0: 10.0,
                x1: 50.0,
                index: 1
            },
            LaneStroke::Activity { x0: 50.0, x1: 51.0 },
            LaneStroke::Hold {
                x0: 51.0,
                x1: 90.0,
                index: 6
            },
            LaneStroke::Edge { x: 90.0, index: 7 },
            LaneStroke::Hold {
                x0: 90.0,
                x1: 100.0,
                index: 7
            },
        ]
    );
}

/// An unknown value inside a dense block is drawn as unknown across the
/// columns it reaches and the rest of the block as activity, and one held
/// into a block's first column from before the block counts as inside it.
/// Before, a block was activity whole and the unknown inside it was lost.
#[test]
fn an_unknown_inside_a_dense_block_keeps_its_columns() {
    let points = [
        (0.0, 0),
        // Five changes in column 20 and four in column 21, unknown from
        // 21.2 to 21.3.
        (20.0, 1),
        (20.1, 0),
        (20.2, 1),
        (20.3, 0),
        (20.4, 1),
        (21.1, 0),
        (21.2, 2),
        (21.3, 1),
        (21.4, 0),
        // Unknown from 55 into the burst in column 60.
        (55.0, 2),
        (60.0, 1),
        (60.2, 0),
        (60.4, 1),
        (60.6, 0),
    ];
    let lane = LogicLane::from_events("burst", points);
    assert_eq!(lane.unknown(), [7, 10]);
    let map = TimeMapping {
        t0: 0.0,
        t1: 100.0,
        left: 0.0,
        right: 100.0,
    };
    assert_eq!(
        plan_lane(lane.times(), lane.unknown(), &map),
        [
            LaneStroke::Hold {
                x0: 0.0,
                x1: 20.0,
                index: 0
            },
            LaneStroke::Activity { x0: 20.0, x1: 21.0 },
            LaneStroke::Unknown { x0: 21.0, x1: 22.0 },
            LaneStroke::Hold {
                x0: 22.0,
                x1: 55.0,
                index: 9
            },
            LaneStroke::Edge { x: 55.0, index: 10 },
            LaneStroke::Hold {
                x0: 55.0,
                x1: 60.0,
                index: 10
            },
            LaneStroke::Unknown { x0: 60.0, x1: 61.0 },
            LaneStroke::Hold {
                x0: 61.0,
                x1: 100.0,
                index: 14
            },
        ]
    );
}

/// A lane `digital()` reads off an analog signal indexes its holes, the X
/// stretches, as a simulated lane does, so the plan keeps them visible at any
/// zoom.
#[test]
fn a_digital_conversion_indexes_its_unknown_stretches() {
    let x = [0.0, 1.0, 1.0, 2.0, 2.0, 3.0, 3.0, 4.0];
    let y = [0.0, 0.0, f64::NAN, f64::NAN, 1.0, 1.0, 0.5, 0.5];
    let lane = LogicLane::from_levels("d", &x, &y);
    let unknown: Vec<usize> = (0..lane.levels().len())
        .filter(|index| lane.levels()[*index] == LogicLevel::Unknown)
        .collect();
    assert_eq!(unknown.len(), 2, "the hole and the half level read as X");
    assert_eq!(lane.unknown(), unknown.as_slice());
}

/// A lone unknown narrower than a pixel is drawn across the whole pixels it
/// touches rather than as a sliver of one, and never as a hold.
#[test]
fn an_unknown_narrower_than_a_pixel_is_drawn_a_whole_pixel_wide() {
    let lane = LogicLane::from_events(
        "glitch",
        [(0.0, 0), (10.9, 2), (11.2, 1), (40.95, 2), (41.05, 0)],
    );
    let map = TimeMapping {
        t0: 0.0,
        t1: 100.0,
        left: 0.0,
        right: 100.0,
    };
    let strokes = plan_lane(lane.times(), lane.unknown(), &map);
    let unknown: Vec<_> = strokes
        .iter()
        .filter(|stroke| matches!(stroke, LaneStroke::Unknown { .. }))
        .copied()
        .collect();
    assert_eq!(
        unknown,
        [
            LaneStroke::Unknown { x0: 10.0, x1: 12.0 },
            LaneStroke::Unknown { x0: 40.0, x1: 42.0 },
        ]
    );
    assert!(
        !strokes
            .iter()
            .any(|stroke| matches!(stroke, LaneStroke::Hold { index: 1 | 3, .. })),
        "{strokes:?}"
    );
}

/// A real net stepping to 0.25 at 5 ns and to 0.75 at 9 ns: each step adds
/// `(t_k, v_{k-1})` then `(t_k, v_k)`, so every segment is horizontal or
/// vertical and none is sloped.
#[test]
fn the_real_step_holds_then_steps_and_never_slopes() {
    let lane = RealLane::from_events("w", [(0.0, 0.0), (5.0 * NS, 0.25), (9.0 * NS, 0.75)]);
    let (x, y) = lane.step_polyline(13.0 * NS);
    assert_eq!(x, [0.0, 5.0 * NS, 5.0 * NS, 9.0 * NS, 9.0 * NS, 13.0 * NS]);
    assert_eq!(y, [0.0, 0.0, 0.25, 0.25, 0.75, 0.75]);
    for k in 1..lane.times().len() {
        let (t, before, after) = (lane.times()[k], lane.values()[k - 1], lane.values()[k]);
        let vertex = x
            .iter()
            .zip(&y)
            .position(|vertex| vertex == (&t, &before))
            .expect("the held value reaches the instant");
        assert_eq!((x[vertex + 1], y[vertex + 1]), (t, after));
    }
    for segment in 0..x.len() - 1 {
        assert!(
            x[segment] == x[segment + 1] || y[segment] == y[segment + 1],
            "segment {segment} is sloped"
        );
    }

    let trace = real_step_trace(&lane, 13.0 * NS, Color32::WHITE, ResultPart::fixture(9));
    assert_eq!(trace.label, "E(w)");
    assert_eq!(trace.y_extremes, Some((0.0, 0.75)));
    assert_eq!(trace.x.in_memory().unwrap(), x);
    assert_eq!(lane.value_at(9.0 * NS), Some(0.75), "right-continuous");
    assert_eq!(lane.value_at(8.999 * NS), Some(0.25));
}

/// `p` toggles every 7 ns from 0: at 21 ns it has just risen, so it reads 1,
/// and the next edge from there is 28 ns exactly.
#[test]
fn the_cursor_reads_right_continuously_and_steps_onto_event_instants() {
    let lanes = fixture_lanes();
    let p = EventLane::Logic(lanes.logic("p").unwrap());
    let read = |t: f64| p.readout_at(t, 4).map(|readout| readout.text);
    assert_eq!(read(21.0 * NS).as_deref(), Some("1"));
    assert_eq!(read(20.0 * NS).as_deref(), Some("0"));
    assert_eq!(read(14.0 * NS).as_deref(), Some("0"));
    assert_eq!(read(-NS), None, "not yet observed");
    assert_eq!(p.step_from(21.0 * NS, EdgeStep::Next), Some(28.0 * NS));
    assert_eq!(p.step_from(21.0 * NS, EdgeStep::Previous), Some(14.0 * NS));

    // Stepping from instant to instant visits every recorded edge, exactly.
    let mut visited = Vec::new();
    let mut t = 0.0;
    while let Some(next) = p.step_from(t, EdgeStep::Next) {
        visited.push(next);
        t = next;
    }
    assert_eq!(visited, lanes.logic("p").unwrap().times()[1..]);

    let b = EventLane::Bus(lanes.bus("b").unwrap(), BusRadix::Unsigned, &[]);
    assert_eq!(
        b.readout_at(55.0 * NS, 4),
        Some(LaneReadout {
            text: "3".to_owned(),
            fallback: None
        })
    );
    assert_eq!(b.step_from(55.0 * NS, EdgeStep::Next), Some(70.0 * NS));
    assert_eq!(b.step_from(55.0 * NS, EdgeStep::Previous), Some(50.0 * NS));
}

fn lane_frame(
    ctx: &egui::Context,
    rows: &[LaneRow<'_>],
    cursor: Option<f64>,
    events: Vec<egui::Event>,
) -> LaneStackResponse {
    let mut response = None;
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(
            egui::Pos2::ZERO,
            vec2(400.0, stack_height(rows).max(60.0)),
        )),
        events,
        ..Default::default()
    };
    let _ = ctx.run_headless(input, |ui| {
        response = Some(show_lanes(
            ui,
            &LaneStackInput {
                rows,
                x_range: (0.0, 100.0 * NS),
                left_margin: 64.0,
                name_width: 40.0,
                right_margin: 14.0,
                selected: &[0],
                cursor,
                cursor_b: None,
                significant_digits: 4,
                violations: &[],
                source_probes: true,
                expression_rows: &[],
                display_name: &|name| Cow::Borrowed(name),
            },
        ));
    });
    response.expect("the lanes were shown")
}

/// A lane names its net as the host shows it — the drawing's spelling of the
/// result's name — in its gutter, while what it asks of the host still
/// carries the result's own name.
#[test]
fn a_lane_names_its_net_as_the_host_shows_it() {
    let lanes = fixture_lanes();
    let rows = [LaneRow::Logic {
        lane: lanes.logic("q").unwrap(),
        color: Color32::WHITE,
    }];
    let ctx = egui::Context::default();
    rspice_ui_kit::Theme::default().apply(&ctx);
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 60.0))),
        ..Default::default()
    };
    let output = ctx.run_headless(input, |ui| {
        show_lanes(
            ui,
            &LaneStackInput {
                rows: &rows,
                x_range: (0.0, 100.0 * NS),
                left_margin: 64.0,
                name_width: 40.0,
                right_margin: 14.0,
                selected: &[],
                cursor: None,
                cursor_b: None,
                significant_digits: 4,
                violations: &[],
                source_probes: true,
                expression_rows: &[],
                display_name: &|name| Cow::Owned(name.to_ascii_uppercase()),
            },
        );
    });
    let painted: Vec<String> = output
        .shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
            _ => None,
        })
        .collect();
    assert!(painted.iter().any(|text| text == "Q"), "{painted:?}");
    assert!(!painted.iter().any(|text| text == "q"), "{painted:?}");
    assert_eq!(lane_signal(&rows[0], None).as_deref(), Some("D(q)"));
}

#[test]
fn lane_clicks_place_time_between_edges_without_stealing_gutter_or_drag_gestures() {
    use egui::{Event, Modifiers, PointerButton, pos2};
    let lanes = fixture_lanes();
    let rows = [
        LaneRow::Logic {
            lane: lanes.logic("q").unwrap(),
            color: Color32::WHITE,
        },
        LaneRow::Bus {
            lane: lanes.bus("b").unwrap(),
            radix: BusRadix::Hex,
            names: &[],
            expanded: true,
            members: vec![lanes.logic("b[3]").unwrap()],
            color: Color32::WHITE,
        },
    ];
    let gesture = |at, end, button| {
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let press = |pos, pressed| Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let frame = |events| lane_frame(&ctx, &rows, None, events);
        frame(vec![Event::PointerMoved(at)]);
        frame(vec![press(at, true)]);
        if at != end {
            frame(vec![Event::PointerMoved(end)]);
        }
        frame(vec![press(end, false)])
    };
    let click = |at| gesture(at, at, PointerButton::Primary);
    let bus = LOGIC_ROW_HEIGHT + 6.0;
    // The plot runs from x=64 to 386. One quarter through lies between
    // changes and well away from the logic-level stroke.
    for (y, row, net) in [
        (9.0, 0, "D(q)"),
        (bus, 1, "D(b)"),
        (bus + BUS_ROW_HEIGHT, 1, "D(b[3])"),
    ] {
        let response = click(pos2(144.5, y));
        assert_eq!(response.clicked_time, Some(25.0 * NS));
        assert_eq!(response.select, Some((row, false)));
        assert_eq!(
            response.probe,
            Some(LaneProbe::SelectNet {
                signal: net.to_owned()
            })
        );
    }
    let name = click(pos2(24.0, 9.0));
    assert_eq!(name.select, Some((0, false)));
    assert_eq!(name.clicked_time, None);
    let chevron = click(pos2(8.0, bus));
    assert_eq!(chevron.toggle_expanded, Some(1));
    assert_eq!(chevron.clicked_time, None);
    assert_eq!(click(pos2(390.0, bus)).clicked_time, None);
    let at = pos2(150.0, bus);
    assert_eq!(gesture(at, at, PointerButton::Secondary).clicked_time, None);
    assert_eq!(
        gesture(at, pos2(240.0, bus), PointerButton::Primary).clicked_time,
        None
    );
}

#[test]
fn right_and_left_on_the_focused_lanes_step_the_cursor_along_the_selected_lane() {
    let lanes = fixture_lanes();
    let rows = [LaneRow::Logic {
        lane: lanes.logic("p").unwrap(),
        color: Color32::WHITE,
    }];
    let ctx = egui::Context::default();
    rspice_ui_kit::Theme::default().apply(&ctx);
    let at = egui::pos2(200.0, 9.0);
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::default(),
    };
    let key = |key| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::default(),
    };
    let cursor = Some(21.0 * NS);
    // egui hit-tests against the previous frame's widgets, so the lanes are
    // laid out once before the pointer reaches them.
    lane_frame(&ctx, &rows, cursor, vec![egui::Event::PointerMoved(at)]);
    lane_frame(&ctx, &rows, cursor, vec![button(true)]);
    let clicked = lane_frame(&ctx, &rows, cursor, vec![button(false)]);
    assert_eq!(clicked.select, Some((0, false)));
    assert_eq!(
        clicked.probe,
        Some(LaneProbe::SelectNet {
            signal: "D(p)".to_owned()
        }),
        "selecting a lane highlights its net"
    );
    let right = lane_frame(&ctx, &rows, cursor, vec![key(egui::Key::ArrowRight)]);
    assert_eq!(right.cursor_to, Some(28.0 * NS));
    let left = lane_frame(&ctx, &rows, cursor, vec![key(egui::Key::ArrowLeft)]);
    assert_eq!(left.cursor_to, Some(14.0 * NS));
}

/// Cross-probes name the digital quantity of the lane's net: a bus by its
/// name without its range, an expanded bus's member row by its member.
#[test]
fn a_lane_names_the_digital_quantity_of_its_net_for_cross_probing() {
    let lanes = fixture_lanes();
    let q = LaneRow::Logic {
        lane: lanes.logic("q").unwrap(),
        color: Color32::WHITE,
    };
    assert_eq!(lane_signal(&q, None).as_deref(), Some("D(q)"));
    let bus = LaneRow::Bus {
        lane: lanes.bus("b").unwrap(),
        radix: BusRadix::Hex,
        names: &[],
        expanded: true,
        members: ["b[3]", "b[2]", "b[1]", "b[0]"]
            .into_iter()
            .map(|member| lanes.logic(member).unwrap())
            .collect(),
        color: Color32::WHITE,
    };
    assert_eq!(lane_signal(&bus, None).as_deref(), Some("D(b)"));
    assert_eq!(lane_signal(&bus, Some(1)).as_deref(), Some("D(b[2])"));
    assert_eq!(lane_signal(&bus, Some(9)), None);
}

fn hdl_diagnostic(
    point: rspice_results::engine_evidence::HdlPoint,
    severity: rspice_results::engine_evidence::HdlSeverity,
    text: &str,
) -> rspice_results::analysis_result::HdlDiagnostic {
    rspice_results::analysis_result::HdlDiagnostic {
        severity,
        text: text.to_owned(),
        point,
        origin: rspice_results::engine_evidence::HdlOrigin {
            scope: "tb".to_owned(),
            file: "tb_ldo_full.vams".to_owned(),
            line: 40,
            card: None,
        },
    }
}

/// Severity records are markers; `$info` stays in the Console.
#[test]
fn hdl_severity_records_make_markers_and_info_does_not() {
    use rspice_results::engine_evidence::{HdlPoint, HdlSeverity};
    let at = HdlPoint::Transient { time: 99.0e-6 };
    let cases = [
        (HdlSeverity::Fatal, Some(MarkerSeverity::Fatal)),
        (HdlSeverity::Error, Some(MarkerSeverity::Error)),
        (HdlSeverity::Warning, Some(MarkerSeverity::Warning)),
        (HdlSeverity::Info, None),
    ];
    for (severity, expected) in cases {
        let marker = HdlMarker::from_diagnostic(&hdl_diagnostic(at, severity, "mismatch\n"), 0.0);
        assert_eq!(
            marker.as_ref().map(|marker| marker.severity),
            expected,
            "{severity:?}"
        );
    }
    let marker =
        HdlMarker::from_diagnostic(&hdl_diagnostic(at, HdlSeverity::Error, "mismatch\n"), 0.0)
            .unwrap();
    assert_eq!(marker.time, 99.0e-6);
    assert_eq!(marker.text, "mismatch");
    assert_eq!(
        marker.source,
        Some(SourceLine {
            file: "tb_ldo_full.vams".to_owned(),
            line: 40
        })
    );
    let described = marker.describe("99 µs");
    assert!(
        described.contains("Error at 99 µs: mismatch"),
        "{described}"
    );
    assert!(described.contains("tb_ldo_full.vams:40"), "{described}");
    let before_the_axis = HdlMarker::from_diagnostic(
        &hdl_diagnostic(HdlPoint::OperatingPoint, HdlSeverity::Warning, "early"),
        5.0e-9,
    )
    .unwrap();
    assert_eq!(before_the_axis.time, 5.0e-9);
}

#[test]
fn records_sharing_a_pixel_column_draw_one_glyph_the_most_severe() {
    let map = TimeMapping {
        t0: 0.0,
        t1: 100.0,
        left: 0.0,
        right: 100.0,
    };
    let marker = |time, severity| HdlMarker {
        time,
        severity,
        text: String::new(),
        scope: String::new(),
        source: None,
    };
    let mut markers: Vec<_> = (0..1000)
        .map(|k| marker(50.0 + f64::from(k) * 1.0e-4, MarkerSeverity::Warning))
        .collect();
    markers[700].severity = MarkerSeverity::Fatal;
    markers.push(marker(80.0, MarkerSeverity::Finish));
    let glyphs = markers::marker_glyphs(&markers, &map);
    assert_eq!(glyphs.len(), 2, "{glyphs:?}");
    assert_eq!(glyphs[0].1, 700);
    assert_eq!(glyphs[1].1, 1000);
    assert!((glyphs[1].0 - 80.0).abs() < 1.0e-3);
    let none = MarkerStripInput {
        markers: &RunMarkers::default(),
        x_range: (0.0, 1.0),
        left_margin: 64.0,
        name_width: 0.0,
        right_margin: 14.0,
        cursor: None,
        cursor_b: None,
    };
    assert_eq!(marker_strip_height(&none), 0.0, "no markers, no strip");
}

#[test]
fn clicking_a_marker_moves_the_cursor_and_asks_for_its_source_line() {
    let ctx = egui::Context::default();
    rspice_ui_kit::Theme::default().apply(&ctx);
    let hdl = [HdlMarker {
        time: 50.0 * NS,
        severity: MarkerSeverity::Error,
        text: "mismatch".to_owned(),
        scope: "tb".to_owned(),
        source: Some(SourceLine {
            file: "tb.v".to_owned(),
            line: 40,
        }),
    }];
    let assertions = [AssertionSpan {
        start: 70.0 * NS,
        end: 90.0 * NS,
        operand: "D(q)".to_owned(),
        label: "q_settled".to_owned(),
        error: true,
        check: "D(q)==1".to_owned(),
        message: None,
        source: Some(SourceLine {
            file: String::new(),
            line: 9,
        }),
    }];
    let markers = RunMarkers {
        hdl: hdl.to_vec(),
        assertions: assertions.to_vec(),
        stop: None,
    };
    let frame = |events: Vec<egui::Event>| {
        let mut response = None;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 40.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run_headless(input, |ui| {
            response = Some(show_marker_strip(
                ui,
                &MarkerStripInput {
                    markers: &markers,
                    x_range: (0.0, 100.0 * NS),
                    left_margin: 64.0,
                    name_width: 0.0,
                    right_margin: 14.0,
                    cursor: None,
                    cursor_b: None,
                },
                &|t| format!("{t}"),
            ));
        });
        response.unwrap()
    };
    let click = |x: f32| {
        let at = egui::pos2(x, 7.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        frame(vec![egui::Event::PointerMoved(at)]);
        frame(vec![button(true)]);
        frame(vec![button(false)])
    };
    // The plot area spans 64..386, so 50 ns is at x = 225 and 80 ns at 321.6.
    // A click moves the cursor; only a double click leaves for the source.
    let marker = click(225.0);
    assert_eq!(marker.cursor_to, Some(50.0 * NS));
    assert_eq!(marker.open_source, None);
    let again = click(225.0);
    assert_eq!(
        again.open_source,
        Some(SourceLine {
            file: "tb.v".to_owned(),
            line: 40
        })
    );
    // Clear of the double click's window.
    for _ in 0..40 {
        frame(Vec::new());
    }
    let span = click(321.6);
    assert_eq!(span.select_assertion, Some(0));
    assert_eq!(span.cursor_to, Some(70.0 * NS));
    assert_eq!(span.open_source, None);
}

/// A word the reader types for a value name reads in any radix's own
/// spelling, and one wider than the bus is no word of it.
#[test]
fn a_typed_word_reads_in_the_buses_spellings() {
    use super::{parse_word, spell_value};
    assert_eq!(parse_word("0x2a", 8, BusRadix::Hex), Some(42));
    assert_eq!(parse_word("0o52", 8, BusRadix::Unsigned), Some(42));
    assert_eq!(parse_word("0b0010_1010", 8, BusRadix::Hex), Some(42));
    assert_eq!(parse_word("00101010", 8, BusRadix::Binary), Some(42));
    assert_eq!(parse_word("42", 8, BusRadix::Binary), Some(42));
    assert_eq!(parse_word("-1", 8, BusRadix::Signed), Some(255));
    assert_eq!(parse_word("-128", 8, BusRadix::Signed), Some(128));
    assert_eq!(parse_word("-129", 8, BusRadix::Signed), None);
    assert_eq!(parse_word("-1", 8, BusRadix::Unsigned), None);
    assert_eq!(parse_word("256", 8, BusRadix::Unsigned), None);
    assert_eq!(parse_word("IDLE", 8, BusRadix::Hex), None);
    assert_eq!(spell_value(42, 8, BusRadix::Hex), "0x2a");
    assert_eq!(spell_value(42, 8, BusRadix::Octal), "0o052");
    assert_eq!(spell_value(255, 8, BusRadix::Signed), "-1");
    assert_eq!(spell_value(42, 8, BusRadix::Ascii), "0x2a");
    for radix in BusRadix::ALL {
        let spelled = spell_value(200, 8, radix);
        assert_eq!(
            parse_word(&spelled, 8, radix),
            Some(200),
            "{radix:?} {spelled}"
        );
    }
}

/// A history kept in a run's store, read through the store's window queries.
struct StoredHistory(Vec<rspice_results::events::points::EventChange>);

impl rspice_results::events::points::EventHistorySource for StoredHistory {
    fn name(&self) -> &str {
        "stored"
    }

    fn store(&self) -> String {
        "run.rsr".to_owned()
    }

    fn count(&self) -> Result<u64, String> {
        Ok(self.0.len() as u64)
    }

    fn before(&self, t: f64) -> Result<u64, String> {
        Ok(self.0.iter().filter(|change| change.time < t).count() as u64)
    }

    fn span(&self, t0: f64, t1: f64) -> Result<rspice_results::events::points::EventSpan, String> {
        Ok(rspice_results::events::points::EventSpan {
            before: self.0.iter().rev().find(|c| c.time < t0).cloned(),
            within: self
                .0
                .iter()
                .filter(|c| c.time >= t0 && c.time <= t1)
                .cloned()
                .collect(),
            after: self.0.iter().find(|c| c.time > t1).cloned(),
        })
    }
}

/// `trace` as its run's store keeps it.
fn stored(trace: &DigitalEventTraceEvidence) -> DigitalEventTraceEvidence {
    use rspice_results::events::points::{EventChange, EventPoint, EventPoints, EventValue, Logic};
    let change = |time_s: f64, strength: u8| EventChange {
        signal: 0,
        time: time_s,
        sequence: 0,
        value: EventValue::Logic(Logic::X),
        strength,
    };
    // The strength byte the store writes for an event code, found through the store's own
    // reading of it.
    let strength = |code: u8| {
        (0..=u8::MAX)
            .find(|&strength| {
                DigitalEventPointEvidence::from_change(&change(0.0, strength))
                    .is_some_and(|point| point.value_code == code)
            })
            .expect("every event code has a stored strength")
    };
    let changes = trace
        .points
        .iter()
        .map(|point| change(point.time_s, strength(point.value_code)))
        .collect();
    DigitalEventTraceEvidence {
        node_name: trace.node_name.clone(),
        points: EventPoints::stored(
            std::sync::Arc::new(StoredHistory(changes)),
            f64::NEG_INFINITY,
        )
        .unwrap(),
    }
}

#[test]
fn a_stored_runs_lanes_hold_nothing_until_a_window_reads_them_as_the_whole_lanes_read_there() {
    use std::sync::Arc;
    let (digital, buses) = fixture();
    let whole = EventLanes::from_evidence(&digital, &[], &buses);
    let kept: Vec<_> = digital.iter().map(stored).collect();
    let lanes = Arc::new(EventLanes::from_evidence(&kept, &[], &buses));
    assert!(lanes.reads_windows() && !whole.reads_windows());
    assert_eq!(lanes.logic.len(), whole.logic.len());
    assert!(lanes.logic.iter().all(|lane| lane.times().is_empty()));
    for (t0, t1) in [
        (0.0, 100.0 * NS),
        (25.0 * NS, 55.0 * NS),
        (31.0 * NS, 31.0 * NS),
        (-5.0 * NS, -NS),
        (95.0 * NS, 300.0 * NS),
    ] {
        let window = lanes.over(t0, t1);
        assert!(
            Arc::ptr_eq(&window, &lanes.over(t0, t1)),
            "a window is read once"
        );
        assert_eq!(window.window(), Some((t0, t1)));
        let instants = (0..=40).map(|step| t0 + (t1 - t0) * f64::from(step) / 40.0);
        for t in instants {
            for lane in &whole.logic {
                let read = window.logic(lane.name()).unwrap();
                assert_eq!(read.level_at(t), lane.level_at(t), "{} at {t}", lane.name());
                assert_eq!(
                    read.next_edge(t),
                    lane.next_edge(t),
                    "{} after {t}",
                    lane.name()
                );
                assert_eq!(
                    read.previous_edge(t),
                    lane.previous_edge(t),
                    "{} before {t}",
                    lane.name()
                );
            }
            for bus in &whole.buses {
                let read = window.bus(bus.name()).unwrap();
                assert_eq!(read.value_at(t), bus.value_at(t), "{} at {t}", bus.name());
                assert_eq!(
                    read.next_edge(t),
                    bus.next_edge(t),
                    "{} after {t}",
                    bus.name()
                );
            }
        }
    }
}
