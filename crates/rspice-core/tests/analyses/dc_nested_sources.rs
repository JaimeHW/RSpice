//! A `.DC` card over three or more sources: each source sweeps fully at every
//! value of the next, the first fastest, as Xyce and LTspice order them
//! (LTspice 26.1.1 `-b -ascii` on `.dc V1 0 1 1 V2 0 2 1 V3 0 1 1` runs V1
//! fastest, then V2, then V3).

use rspice_core::engine::DcSweepResult;
use rspice_core::netlist::{AnalysisCommand, DcSecondSweep, DcSweepSpec};
use rspice_core::{Engine, Netlist, NoAbort, SimulationError};

/// Run the deck's sole `.DC` card over every source it names.
fn run_card(netlist: &Netlist) -> Result<DcSweepResult, SimulationError> {
    let [
        AnalysisCommand::Dc {
            source,
            start,
            stop,
            step,
            mode,
            sweep2,
            further_sweeps,
            restart,
        },
    ] = netlist.analyses.as_slice()
    else {
        panic!("expected one .DC card, got {:?}", netlist.analyses);
    };
    let primary = DcSweepSpec {
        start: *start,
        stop: *stop,
        step: *step,
        mode: mode.clone(),
        restart: *restart,
    };
    let outer = DcSecondSweep::nested(sweep2.as_ref(), further_sweeps);
    Engine::default().run_nested_dc_analysis_with_abort(netlist, source, &primary, &outer, &NoAbort)
}

fn node(result: &DcSweepResult, row: usize, name: &str) -> f64 {
    let point = &result.points[row].result;
    let index = point
        .node_names
        .iter()
        .position(|node| node.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("{name} is not a node of {:?}", point.node_names));
    point.node_voltages[index]
}

/// Three ideal amplifiers stack v(out) = v(a) + 10 v(b) + 100 v(c), so each
/// point names its coordinates.
#[test]
fn three_sources_nest_with_the_first_fastest() {
    let netlist = Netlist::parse(
        "three sources\n\
         V1 a 0 0\n\
         V2 b 0 0\n\
         V3 c 0 0\n\
         E1 n1 0 a 0 1\n\
         E2 n2 n1 b 0 10\n\
         E3 out n2 c 0 100\n\
         R1 out 0 1k\n\
         .dc V1 0 1 1 V2 0 2 1 V3 0 1 1\n\
         .end\n",
    )
    .expect("the deck parses");
    let result = run_card(&netlist).expect("the sweep runs");

    let axes = result
        .axes
        .iter()
        .map(|axis| (axis.name.as_str(), axis.values.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        axes,
        [
            ("v3", vec![0.0, 1.0]),
            ("v2", vec![0.0, 1.0, 2.0]),
            ("v1", vec![0.0, 1.0]),
        ]
    );
    let expected = [
        0.0, 1.0, 10.0, 11.0, 20.0, 21.0, 100.0, 101.0, 110.0, 111.0, 120.0, 121.0,
    ];
    assert_eq!(result.points.len(), expected.len());
    for (row, expected) in expected.into_iter().enumerate() {
        let (v1, v2, v3) = (
            result.axis_value(2, row).unwrap(),
            result.axis_value(1, row).unwrap(),
            result.axis_value(0, row).unwrap(),
        );
        assert_eq!(result.points[row].sweep_value, v1, "row {row}");
        assert_eq!(v1 + 10.0 * v2 + 100.0 * v3, expected, "row {row}");
        assert_eq!(
            (
                node(&result, row, "a"),
                node(&result, row, "b"),
                node(&result, row, "c")
            ),
            (v1, v2, v3),
            "row {row}"
        );
        let out = node(&result, row, "out");
        assert!(
            (out - expected).abs() <= 1e-9 * expected.max(1.0),
            "row {row}: {out}"
        );
    }
}

/// An outer parameter and an outer temperature reach every point beside an
/// inner source: v(a) = i * rv * (1 + tc1 (T - 27)).
#[test]
fn an_outer_parameter_and_the_temperature_reach_every_point() {
    let netlist = Netlist::parse(
        "outer parameter and temperature\n\
         .param rv=1k\n\
         I1 0 a 1m\n\
         R1 a 0 {rv} tc1=0.01\n\
         .dc I1 1m 2m 1m rv 1k 2k 1k temp 27 37 10\n\
         .end\n",
    )
    .expect("the deck parses");
    let result = run_card(&netlist).expect("the sweep runs");
    assert_eq!(result.points.len(), 8);
    for row in 0..8 {
        let (temp, rv, i) = (
            result.axis_value(0, row).unwrap(),
            result.axis_value(1, row).unwrap(),
            result.axis_value(2, row).unwrap(),
        );
        let expected = i * rv * (1.0 + 0.01 * (temp - 27.0));
        let actual = node(&result, row, "a");
        assert!(
            (actual - expected).abs() <= 1e-9 * expected,
            "row {row} at T={temp} rv={rv} i={i}: {actual} against {expected}"
        );
    }
}

/// With a parameter as the first source, every outer parameter and the
/// temperature enter that sweep's own parse together.
#[test]
fn outer_parameters_enter_an_inner_parameter_sweep_together() {
    let netlist = Netlist::parse(
        "inner parameter\n\
         .param g=1 rv=1k\n\
         I1 0 a {g*1m}\n\
         R1 a 0 {rv} tc1=0.01\n\
         .dc g 1 2 1 rv 1k 2k 1k temp 27 37 10\n\
         .end\n",
    )
    .expect("the deck parses");
    let result = run_card(&netlist).expect("the sweep runs");
    assert_eq!(result.points.len(), 8);
    for row in 0..8 {
        let (temp, rv, g) = (
            result.axis_value(0, row).unwrap(),
            result.axis_value(1, row).unwrap(),
            result.axis_value(2, row).unwrap(),
        );
        let expected = g * 1e-3 * rv * (1.0 + 0.01 * (temp - 27.0));
        let actual = node(&result, row, "a");
        assert!(
            (actual - expected).abs() <= 1e-9 * expected,
            "row {row} at T={temp} rv={rv} g={g}: {actual} against {expected}"
        );
    }
}

#[test]
fn a_second_outer_temperature_sweep_is_refused() {
    let netlist = Netlist::parse(
        "two temperatures\nV1 a 0 0\nR1 a 0 1k\n.dc V1 0 1 1 temp 0 10 10 temper 0 10 10\n.end\n",
    )
    .expect("the deck parses");
    let error = run_card(&netlist).expect_err("two temperature sweeps");
    assert!(
        error.to_string().contains("temperature only once"),
        "{error}"
    );
}

#[test]
fn an_outer_coordinate_never_evaluates_a_partial_parameter_pair() {
    // b = 1 is invalid with the authored a, and valid at every requested a.
    // Replaying for the outer resistor alone must not evaluate that pair either.
    for (axes, inner_source) in [
        ("V1 1 2 1 a 3 4 1 b 1 2 1", true),
        ("a 3 4 1 R1 1k 2k 1k b 1 2 1", false),
    ] {
        for restart in ["", " restart=yes"] {
            let netlist = Netlist::parse(&format!(
                "all bindings together\n.param a=1 b=2\nV1 in 0 0\n\
                 V2 out 0 {{1/(b-a)}}\nR1 out 0 1k\n.dc {axes}{restart}\n.end\n"
            ))
            .unwrap();
            let result = run_card(&netlist).unwrap();
            assert_eq!(result.points.len(), 8);
            for row in 0..8 {
                let b = result.axis_value(0, row).unwrap();
                let a = result
                    .axis_value(if inner_source { 1 } else { 2 }, row)
                    .unwrap();
                let expected = 1.0 / (b - a);
                assert!((node(&result, row, "out") - expected).abs() < 1e-12);
                if inner_source {
                    assert_eq!(node(&result, row, "in"), result.axis_value(2, row).unwrap());
                } else {
                    let r = result.axis_value(1, row).unwrap();
                    let i = result.points[row]
                        .result
                        .branch_current_named("V2")
                        .unwrap();
                    assert!((i + expected / r).abs() < 1e-12);
                }
            }
        }
    }
}

#[test]
fn an_outer_temperature_enters_the_same_parse_as_outer_parameters() {
    let netlist = Netlist::parse(
        "thermal pair\n.param a=10\nV1 in 0 0\nV2 out 0 {1/(temper-a)}\n\
         R1 out 0 1k\n.dc V1 1 2 1 a 3 4 1 temper 10 20 10\n.end\n",
    )
    .unwrap();
    let result = run_card(&netlist).unwrap();
    assert_eq!(result.points.len(), 8);
    for row in 0..8 {
        let t = result.axis_value(0, row).unwrap();
        let a = result.axis_value(1, row).unwrap();
        assert!((node(&result, row, "out") - 1.0 / (t - a)).abs() < 1e-12);
    }
}

#[test]
fn temperature_aliases_cannot_sweep_the_primary_temperature_again() {
    for axes in [
        "temp 1 2 1 temper 10 20 10",
        "temper 1 2 1 V1 0 1 1 temp 10 20 10",
    ] {
        let netlist = Netlist::parse(&format!(
            "temperature repeated\nV1 in 0 1\nR1 in 0 1k\n.dc {axes}\n.end\n"
        ))
        .unwrap();
        let error = run_card(&netlist).unwrap_err();
        assert!(
            error.to_string().contains("temperature only once"),
            "{error}"
        );
    }
}

#[test]
fn a_hierarchical_voltage_source_sweeps_in_either_order() {
    for (axes, source_axis) in [
        ("R1 1k 2k 1k X1.V1 2 1 -1", 0),
        ("X1.V1 2 1 -1 R1 1k 2k 1k", 1),
    ] {
        for restart in ["", " restart=yes"] {
            let deck = Netlist::parse(&format!(
                "only X1 moves\n.subckt cell a\nV1 a 0 AC 1\n.ends\n\
                 X1 out cell\nX2 ref cell\nR1 out 0 1k\nR2 ref 0 1k\n\
                 .dc {axes}{restart}\n.end\n"
            ))
            .unwrap();
            let result = run_card(&deck).unwrap();
            assert_eq!(result.points.len(), 4);
            for row in 0..4 {
                let v = result.axis_value(source_axis, row).unwrap();
                let r = result.axis_value(1 - source_axis, row).unwrap();
                assert_eq!(node(&result, row, "out"), v);
                assert_eq!(node(&result, row, "ref"), 0.);
                let current = result.points[row]
                    .result
                    .branch_current_named("X1.V1")
                    .unwrap();
                assert!((current + v / r).abs() < 1e-12);
            }
        }
    }
}

#[test]
fn hierarchical_current_sweep_scales_each_instance_after_parameter_replay() {
    let deck = Netlist::parse(
        "inherited source multiplier\n.param copies=1\n\
         .subckt cell p params: n=1\nI1 0 p 1m M={n}\n.ends\n\
         X1 out cell n={copies} M=3\nX2 ref cell n=5\n\
         R1 out 0 1k\nR2 ref 0 1k\n.dc copies 2 4 2 X1.I1 -1m 1m 2m\n.end\n",
    )
    .unwrap();
    let result = run_card(&deck).unwrap();
    assert_eq!(result.points.len(), 4);
    for (row, voltage) in [-6., -12., 6., 12.].into_iter().enumerate() {
        assert!((node(&result, row, "out") - voltage).abs() < 1e-12);
        assert!((node(&result, row, "ref") - 5.).abs() < 1e-12);
    }
}

#[test]
fn a_missing_or_non_source_inside_a_subcircuit_cannot_produce_a_flat_sweep() {
    for name in ["X1.V2", "X1.R1"] {
        let deck = Netlist::parse(&format!(
            "bad target\n.subckt cell a\nR1 a 0 1k\n.ends\n\
             X1 out cell\nV1 out 0 1\n.dc V1 0 1 1 {name} 1 2 1\n.end\n"
        ))
        .unwrap();
        let error = run_card(&deck).unwrap_err();
        assert!(error.to_string().contains(name), "{error}");
    }
}
