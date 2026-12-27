//! The loaded PWM from the CLI regression, with its two duty conductors
//! wired through schematic bus taps to independent DC sources.

use super::super::test_support::{PWM_SV, PWM_SVH};
use super::*;
use crate::simulation::execution::EngineRefusalKind;
use rspice_design::schematic::bus::{Bus, BusDeclaration, BusSlice, BusTap, BusTapOrientation};

fn project() -> RunTestHost {
    let mut d = Drawing::new("power");
    let pwm = d.compile_view(
        "pwm",
        ViewType::SystemVerilog,
        "pwm.sv",
        PWM_SV,
        &[("width.svh", PWM_SVH)],
    );
    let library = d.state.model.library_manager.get_library("power").unwrap();
    let cell = library.get_cell("pwm").unwrap();
    let view = cell.get_view("systemverilog").unwrap();
    let ports = rspice_design::hierarchy::source_view_ports(cell, view).unwrap();
    assert_eq!(
        ports
            .iter()
            .map(|p| (p.name.as_str(), p.direction.keyword(), p.width()))
            .collect::<Vec<_>>(),
        [
            ("clk", "in", 1),
            ("rst", "in", 1),
            ("duty[1:0]", "in", 2),
            ("gate", "out", 1)
        ]
    );
    let pins = d.instance(
        &pwm,
        "X1",
        (600, 240),
        &[("clk", "clk"), ("rst", "rst"), ("gate", "gate")],
    );
    let pin = Drawing::pin_of(&pins, "duty[1:0]");
    let bus = Bus::segment(
        1000,
        pin,
        at(pin.x - 220, pin.y),
        Some(BusDeclaration::parse("duty[1:0]").unwrap()),
    )
    .unwrap();
    for (bit, x, value) in [(1, pin.x - 200, "1.8"), (0, pin.x - 100, "0")] {
        let point = at(x, pin.y + 20);
        let tap = BusTap::new(
            1001 + bit,
            &bus,
            at(x, pin.y),
            point,
            BusSlice::parse(&format!("duty[{bit}]")).unwrap(),
            BusTapOrientation::Down,
        )
        .unwrap();
        d.state
            .model
            .schematic
            .document_mut_for_test()
            .bus_taps
            .push(tap);
        let source = d.part(
            ComponentType::VoltageSource,
            &format!("V{bit}"),
            value,
            "",
            (x, pin.y + 100),
            UPRIGHT,
        );
        d.wire(&[point, source[0]]);
        d.earth(source[1]);
    }
    d.state
        .model
        .schematic
        .document_mut_for_test()
        .buses
        .push(bus);
    for (net, y, pulse) in [
        ("clk", 120, "v1=0 v2=1.8 td=4.5n tr=1n tf=1n pw=4n per=10n"),
        (
            "rst",
            320,
            "v1=1.8 v2=0 td=9.5n tr=1n tf=1n pw=100n per=200n",
        ),
    ] {
        let source = d.part(
            ComponentType::VoltageSourcePulse,
            &format!("V{net}"),
            "",
            pulse,
            (100, y),
            UPRIGHT,
        );
        d.tag(source[0], Out::Up, net);
        d.earth(source[1]);
    }
    let load = d.part(ComponentType::Resistor, "R1", "1k", "", (900, 240), TURNED);
    d.tag(load[0], Out::Up, "gate");
    d.earth(load[1]);
    d.variable("vcc", "1.8");
    d.transient("20p", "62n");
    d.finish()
}

#[test]
fn sv_pwm_width_edit_undo_and_reopen_preserve_the_loaded_waveform() {
    let mut state = project();
    let instance = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|c| c.name == "X1")
        .unwrap()
        .clone();
    let mut wider = instance.clone();
    wider.params = "WIDTH=3".into();
    assert!(
        state
            .model
            .edit_component_transaction(&instance, wider, "change duty width")
            .unwrap()
    );
    let (_, verdict) = check_deck(&mut state);
    let error = match verdict {
        PreflightVerdict::NotPrepared(error) => error.message().to_owned(),
        PreflightVerdict::Checked { refusals, .. } => match &refusals[0].kind {
            EngineRefusalKind::Build { message, .. } => message.clone(),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    assert!(
        error.contains("connects 5 nodes") && error.contains("needing 6 nodes"),
        "{error}"
    );
    assert!(state.model.simulation.retained.runs.is_empty());
    assert!(state.model.schematic.undo());
    state.sync_active_schematic_to_workspace();

    run_reopen_rerun(
        state,
        "pwm-sv",
        &["clk", "rst", "duty[1]", "duty[0]"],
        &["gate"],
        verify_loaded_pwm,
    );
}

fn verify_loaded_pwm(run: &SimulationRun) {
    assert_eq!(events(run, "duty#1"), [(0., 1)]);
    assert_eq!(events(run, "duty#0"), [(0., 0)]);
    let gate = events(run, "gate");
    assert_eq!(gate.len(), 4);
    for ((time, value), (ns, want)) in gate.iter().zip([(0., 0), (10., 1), (25., 0), (45., 1)]) {
        assert!((time - ns * 1e-9).abs() < 1e-12, "{gate:?}");
        assert_eq!(*value, want);
    }
    for ns in [5., 12., 20., 30., 40., 50., 61.] {
        let high = (10.0..25.0).contains(&ns) || ns >= 45.;
        let expected = if high { 1.8 * 1000. / 1020. } else { 0. };
        let measured = held_at(run, "gate", ns * 1e-9);
        assert!((measured - expected).abs() < 1e-9, "{ns} ns: {measured}");
    }
}
