use super::super::shared::SharedTrialCursor;
use super::super::standalone::StandaloneInputs;
use super::*;

const SOURCE: &str = "module bridge(p,n,adc,dac); inout p,n; electrical p,n;
    input adc; wire adc; output dac; reg dac;
    initial dac=0;
    always @(posedge adc) begin dac<=1; #2 dac<=0; end
    real integrated;
    analog begin integrated=idt(V(p,n),0.0);
      I(p,n)<+V(p,n)/1000.0 + integrated*1e-6 + ddt(1e-12*V(p,n));
    end endmodule";

fn fixture() -> (MixedDigitalCoordinator, MixedSignalHost) {
    started(SOURCE)
}

/// `source`'s module with `dac` on an event net of its own, where the
/// converter to the electrical node 3 reads it, and a root on node 2 for the
/// converter that drives `adc`.
fn started(source: &str) -> (MixedDigitalCoordinator, MixedSignalHost) {
    use rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection;
    let compiled = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    })
    .compile_runtime(source, None)
    .unwrap();
    let mut host = MixedSignalHost::from_compiled(
        "dut",
        Arc::new(compiled.model),
        &compiled.canonical_ir,
        &[1, 0],
        SchedulerLimits::default(),
        &rspice_veriloga::NoPipelineControl,
    )
    .unwrap();
    host.declare_event_port("dac", Some(0), 3, DigitalLinkDirection::Output)
        .unwrap();
    host.rebind_event_port(0, 5).unwrap();
    super::super::tests::add_root(&mut host, 0.4, 0.6);
    let mut coordinator = MixedDigitalCoordinator::enroll(
        std::slice::from_mut(&mut host),
        &[5].into(),
        &rspice_veriloga::NoPipelineControl,
    )
    .unwrap();
    host.begin_analog_analysis(2).unwrap();
    host.start_digital_execution().unwrap();
    coordinator.start().unwrap();
    (coordinator, host)
}

/// Matrix `(row, column, bits)` and right-hand-side `(row, bits)` stamps.
type StampBits = (Vec<(usize, usize, u64)>, Vec<(usize, u64)>);

/// Accept `solution` at `time`. The converter on `adc` drives it from node 2.
fn step(
    coordinator: &mut MixedDigitalCoordinator,
    host: &mut MixedSignalHost,
    time: f64,
    solution: &[f64],
) -> StampBits {
    let dt = time - host.state.accepted_time;
    let mut cursor = coordinator.open_trial(time, false).unwrap();
    host.begin_trial(
        time,
        dt,
        IntegrationCoefficients::backward_euler(dt).unwrap(),
        time == 0.0,
        false,
    )
    .unwrap();
    if cursor.opened_on_scheduled_activation() {
        host.note_scheduled_activation();
    }
    let mut converter = converter(coordinator, host, time, solution);
    let mut stamp = None;
    for _ in 0..8 {
        let (changed, latest) = iterate(coordinator, host, &mut cursor, &mut converter, solution);
        if !changed {
            stamp = Some(latest);
            break;
        }
    }
    let stamp = stamp.expect("the step settles");
    host.accept_trial().unwrap();
    coordinator.commit_trial(cursor);
    stamp
}

/// What the converter on `adc` drives at `time` under `solution`, where that
/// changes it.
fn converter(
    coordinator: &MixedDigitalCoordinator,
    host: &MixedSignalHost,
    time: f64,
    solution: &[f64],
) -> Option<StandaloneInputs> {
    let converted = if solution[1] > 0.6 { "1" } else { "0" };
    (host.read_digital("adc").unwrap() != converted).then(|| {
        let level = super::super::super::parse_four_state(converted).unwrap();
        let bank = coordinator
            .standalone_input_bank(&[(host.state.digital.signal("adc").unwrap(), level)])
            .unwrap();
        StandaloneInputs::at(time, bank)
    })
}

/// One iteration of an open trial at `solution`: whether it changed anything,
/// and what it stamped.
fn iterate(
    coordinator: &mut MixedDigitalCoordinator,
    host: &mut MixedSignalHost,
    cursor: &mut SharedTrialCursor,
    converter: &mut Option<StandaloneInputs>,
    solution: &[f64],
) -> (bool, StampBits) {
    let hosts = std::slice::from_mut(host);
    coordinator
        .advance_with(
            cursor,
            hosts,
            solution,
            converter.as_mut().map(|converter| converter as _),
        )
        .unwrap();
    let mut changed = coordinator.synchronize(hosts).unwrap();
    let mut stamp = (Vec::new(), Vec::new());
    hosts[0]
        .stamp(
            solution,
            |r, c, v| stamp.0.push((r, c, v.to_bits())),
            |r, v| stamp.1.push((r, v.to_bits())),
        )
        .unwrap();
    hosts[0]
        .sample_converter_inputs(|_, _, _, _| Some(solution[1]))
        .unwrap();
    changed |= hosts[0].settle_analog_bridges(solution).unwrap();
    changed |= coordinator
        .publish_analog_events(&crate::abort_signal::NoAbort, cursor, hosts, solution, None)
        .unwrap();
    changed |= coordinator.synchronize(hosts).unwrap();
    (changed, stamp)
}

#[test]
fn participant_checkpoint_resumes_analog_operators_and_adc_dac_histories_in_a_rebuilt_module() {
    let (mut coordinator, mut host) = fixture();
    step(&mut coordinator, &mut host, 0.0, &[0.0; 3]);
    step(&mut coordinator, &mut host, 1e-9, &[1.0, 1.0, 0.0]);
    let saved = host.participant_checkpoint(Default::default()).unwrap();
    let digital = coordinator.checkpoint(Default::default()).unwrap();
    let transported: ParticipantCheckpoint =
        serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
    let (template, receiving) = fixture();
    let mut resumed_coordinator = template
        .restored_checkpoint(&digital, Default::default())
        .unwrap();
    let mut resumed = receiving
        .restored_participant_checkpoint(&transported, &resumed_coordinator, Default::default())
        .unwrap();
    assert_eq!(
        saved,
        resumed.participant_checkpoint(Default::default()).unwrap()
    );
    assert_eq!(host.read_digital("dac").unwrap(), "1");
    assert_eq!(resumed.read_digital("dac").unwrap(), "1");
    let timer_time = coordinator.next_event_time().unwrap().unwrap().1;
    for (time, solution) in [
        (2e-9, [0.7, 1.0, 5.0]),
        (timer_time, [0.5, 1.0, 5.0]),
        (4e-9, [0.1, 0.0, 0.0]),
    ] {
        assert_eq!(
            step(&mut coordinator, &mut host, time, &solution),
            step(&mut resumed_coordinator, &mut resumed, time, &solution)
        );
        assert_eq!(
            host.participant_checkpoint(Default::default()).unwrap(),
            resumed.participant_checkpoint(Default::default()).unwrap()
        );
        assert_eq!(
            coordinator.checkpoint(Default::default()).unwrap(),
            resumed_coordinator.checkpoint(Default::default()).unwrap()
        );
    }
    assert_eq!(resumed.read_digital("dac").unwrap(), "0");
}

#[test]
fn participant_checkpoint_rejects_corrupt_boundaries_and_incompatible_configuration_atomically() {
    let (mut coordinator, mut host) = fixture();
    step(&mut coordinator, &mut host, 0.0, &[0.0; 3]);
    step(&mut coordinator, &mut host, 1e-9, &[1.0, 1.0, 0.0]);
    let good = host.participant_checkpoint(Default::default()).unwrap();
    let mut corrupt = Vec::new();
    let mut bad = good.clone();
    bad.version += 1;
    corrupt.push(bad);
    let mut bad = good.clone();
    bad.topology[0] ^= 1;
    corrupt.push(bad);
    let mut bad = good.clone();
    bad.analog_identity[3].push('x');
    corrupt.push(bad);
    let mut bad = good.clone();
    bad.analog.pop();
    corrupt.push(bad);
    let mut bad = good.clone();
    bad.tick += 1;
    corrupt.push(bad);
    let mut bad = good.clone();
    bad.time = 2e-9f64.to_bits();
    corrupt.push(bad);
    let mut bad = good.clone();
    bad.inputs.integration[0] = 2;
    corrupt.push(bad);
    let mut bad = good.clone();
    bad.inputs.state_integration = [0; 5];
    corrupt.push(bad);
    let mut bad = good.clone();
    bad.inputs.timestep = f64::NAN.to_bits();
    corrupt.push(bad);
    let mut bad = good.clone();
    bad.adc_voltages[0] = f64::INFINITY.to_bits();
    corrupt.push(bad);
    let mut bad = good.clone();
    bad.adc_decisions[0] = Some(3);
    corrupt.push(bad);
    let mut bad = good.clone();
    bad.adc_transitions[0] = Some(2e-9f64.to_bits());
    corrupt.push(bad);
    let mut bad = good.clone();
    bad.port_history[0].recent ^= 1;
    corrupt.push(bad);
    let mut bad = good.clone();
    bad.adc_history[0].filled = 0;
    corrupt.push(bad);
    let mut bad = good.clone();
    bad.adc_history[0].filled = 9;
    corrupt.push(bad);
    let mut bad = good.clone();
    bad.adc_history[0].run = u32::MAX;
    corrupt.push(bad);
    let mut bad = good.clone();
    bad.adc_transitions.clear();
    corrupt.push(bad);
    for bad in corrupt {
        assert!(
            host.restored_participant_checkpoint(&bad, &coordinator, Default::default())
                .is_err()
        );
        assert_eq!(
            good,
            host.participant_checkpoint(Default::default()).unwrap()
        );
    }
    for limits in [
        ParticipantCheckpointLimits {
            max_items: 0,
            ..Default::default()
        },
        ParticipantCheckpointLimits {
            max_analog_words: 0,
            ..Default::default()
        },
    ] {
        assert!(
            host.restored_participant_checkpoint(&good, &coordinator, limits)
                .is_err()
        );
    }
    let mut other = host.clone();
    other.state.bridges.make_mut().adc[0].high *= 2.0;
    assert!(
        other
            .restored_participant_checkpoint(&good, &coordinator, Default::default())
            .is_err()
    );
    let cursor = coordinator.open_trial(2e-9, false).unwrap();
    assert!(
        host.restored_participant_checkpoint(&good, &coordinator, Default::default())
            .is_err()
    );
    coordinator.rollback_trial(cursor);
    host.begin_trial(
        2e-9,
        1e-9,
        IntegrationCoefficients::inactive(),
        false,
        false,
    )
    .unwrap();
    assert!(host.participant_checkpoint(Default::default()).is_err());
    assert!(
        host.restored_participant_checkpoint(&good, &coordinator, Default::default())
            .is_err()
    );
    host.reject_trial().unwrap();
    assert_eq!(
        good,
        host.participant_checkpoint(Default::default()).unwrap()
    );
}

/// An analog block reading the digital half four ways: `adc`'s rising edge
/// as an event control, `code` inside that event body, and `dac` and `held`
/// in its contribution, at their left limits. `dac` drives a D/A converter, so
/// its history shows whether it moved at an accepted point; `held` has no
/// history.
const READER: &str = "module reader(p,n,adc,dac); inout p,n; electrical p,n;
    input adc; wire adc; output dac; reg dac;
    integer code, held; real g;
    initial begin code=1; held=3; dac=0; end
    always @(posedge adc) begin code=code+1; dac=~dac; end
    analog begin
      @(posedge adc) g=code;
      I(p,n)<+V(p,n)*(g+dac+held)/1000.0;
    end endmodule";

fn reader_fixture() -> (MixedDigitalCoordinator, MixedSignalHost) {
    started(READER)
}

/// `host`'s accepted state written to a checkpoint and restored into a
/// freshly built reader, as a resumed run restores it.
fn restored_reader(
    coordinator: &MixedDigitalCoordinator,
    host: &MixedSignalHost,
) -> MixedSignalHost {
    let saved = host.participant_checkpoint(Default::default()).unwrap();
    let digital = coordinator.checkpoint(Default::default()).unwrap();
    let (template, receiving) = reader_fixture();
    let coordinator = template
        .restored_checkpoint(&digital, Default::default())
        .unwrap();
    receiving
        .restored_participant_checkpoint(&saved, &coordinator, Default::default())
        .unwrap()
}

/// The analog read of `name` that `read` picks out, as the compiled module
/// declared it.
fn reader_input(
    host: &MixedSignalHost,
    name: &str,
    read: impl Fn(&DiscreteAnalogInput) -> bool,
) -> DiscreteAnalogInput {
    host.discrete_inputs
        .iter()
        .find(|input| input.name == name && read(input))
        .cloned()
        .unwrap_or_else(|| {
            panic!(
                "a read of `{name}` among {:?}",
                host.discrete_inputs
                    .iter()
                    .map(|input| (&input.name, input.event_read, input.edge.is_some()))
                    .collect::<Vec<_>>()
            )
        })
}

/// `host` with `input`'s value slot overwritten, as a corrupted image would
/// restore it.
fn with_slot(host: &MixedSignalHost, input: &DiscreteAnalogInput, value: f64) -> MixedSignalHost {
    let mut corrupt = host.clone();
    corrupt
        .analog
        .make_mut()
        .sample_discrete_state(input.variable, value)
        .unwrap();
    corrupt
}

fn assert_refused(host: &MixedSignalHost, what: &str) {
    let refusal = host
        .restored_discrete_input_refusal()
        .unwrap_or_else(|| panic!("{what} is refused"));
    assert_eq!(
        refusal.capability,
        "analysis.small_signal.checkpoint_inconsistent"
    );
    assert_eq!(refusal.instance.as_deref(), Some("dut"));
}

/// A checkpoint taken at the tick of an edge restores slots the view does
/// not give — the edge flag, and the left limits of the values the edge
/// moved — and is accepted; a slot the view does give, corrupted, is
/// refused.
#[test]
fn restored_discrete_inputs_are_checked_where_the_restored_view_determines_them() {
    let (mut coordinator, mut host) = reader_fixture();
    step(&mut coordinator, &mut host, 0.0, &[0.0; 3]);
    // `adc` rises at 1 ns: the edge fires, `code` steps to 2 and the event
    // body reads it, `dac` toggles, and the contribution reads `dac` at its
    // left limit, 0.
    step(&mut coordinator, &mut host, 1e-9, &[1.0, 1.0, 0.0]);
    let at_edge = restored_reader(&coordinator, &host);
    let dac = reader_input(&at_edge, "dac", DiscreteAnalogInput::reads_left_limit);
    assert_eq!(
        (
            at_edge.analog.discrete_state_value(dac.variable),
            read_discrete_input(&at_edge.state, &dac)
        ),
        (Some(0.0), Some(1.0)),
        "the checkpoint holds `dac` at its left limit and the view after the edge"
    );
    assert!(
        at_edge.restored_discrete_input_refusal().is_none(),
        "a checkpoint at an edge is one accepted state"
    );
    let code = reader_input(&at_edge, "code", |input| input.event_read);
    assert_refused(
        &with_slot(&at_edge, &code, 7.0),
        "an event body's read the view does not give",
    );
    // `dac` moved at the edge, so its left limit is no value of the view.
    assert!(
        with_slot(&at_edge, &dac, 0.5)
            .restored_discrete_input_refusal()
            .is_none()
    );

    // At 2 ns `dac` holds still, and its port's history says so: its left limit
    // there is the view's value, and a corrupted one is refused.
    step(&mut coordinator, &mut host, 2e-9, &[1.0, 1.0, 5.0]);
    let still = restored_reader(&coordinator, &host);
    assert!(still.restored_discrete_input_refusal().is_none());
    assert_refused(
        &with_slot(&still, &dac, 0.5),
        "a left limit the history shows held still",
    );
    // `held` has no history to show it held still, so its left limit is
    // never checked.
    let held = reader_input(&still, "held", DiscreteAnalogInput::reads_left_limit);
    assert!(
        with_slot(&still, &held, 9.0)
            .restored_discrete_input_refusal()
            .is_none()
    );
}

/// The last edge of a module's own drive is accepted state. The acceptance
/// whose settle stepped a value the equations read records it, at that timepoint; a
/// rejected trial and an acceptance that moves no drive leave it; a failure
/// no more than two steps after it names it; and a checkpoint carries it.
#[test]
fn a_drive_edge_is_accepted_state_that_crosses_a_checkpoint() {
    let (mut coordinator, mut host) = reader_fixture();
    step(&mut coordinator, &mut host, 0.0, &[0.0; 3]);
    assert_eq!(host.state.accepted_drive_edge, None, "time zero is no edge");
    step(&mut coordinator, &mut host, 1e-9, &[1.0, 1.0, 0.0]);
    let read = host
        .discrete_inputs
        .iter()
        .position(|input| input.name == "dac" && input.reads_left_limit())
        .expect("the equations read `dac`");
    let edge = super::super::drive_edges::DriveEdge {
        read,
        time: 1e-9,
        before: "0".into(),
        after: "1".into(),
    };
    assert_eq!(host.state.accepted_drive_edge.as_ref(), Some(&edge));

    let cursor = coordinator.open_trial(1.5e-9, false).unwrap();
    host.begin_trial(
        1.5e-9,
        0.5e-9,
        IntegrationCoefficients::backward_euler(0.5e-9).unwrap(),
        false,
        false,
    )
    .unwrap();
    host.reject_trial().unwrap();
    coordinator.rollback_trial(cursor);
    assert_eq!(host.state.accepted_drive_edge.as_ref(), Some(&edge));
    step(&mut coordinator, &mut host, 1.5e-9, &[1.0, 1.0, 5.0]);
    assert_eq!(host.state.accepted_drive_edge.as_ref(), Some(&edge));

    let report = host
        .drive_edge_before_failure(1e-9 + 1.5e-12, 1e-12)
        .expect("a failure within two steps after the edge names it");
    assert_eq!(
        (
            report.net.as_str(),
            report.before.as_str(),
            report.after.as_str()
        ),
        ("dut.dac", "0", "1")
    );
    assert_eq!(report.time, 1e-9);
    assert_eq!(report.into, "the analog block of dut, which reads it");
    // The `initial` and the `always` both write `dac`.
    assert!(
        report.drivers.len() == 2
            && report.drivers[0].starts_with("dut.initial#")
            && report.drivers[1].starts_with("dut.always#"),
        "{:?}",
        report.drivers
    );
    assert_eq!(host.drive_edge_before_failure(1e-9 + 3e-12, 1e-12), None);
    assert_eq!(host.drive_edge_before_failure(1e-9, 1e-12), None);

    let saved = host.participant_checkpoint(Default::default()).unwrap();
    let digital = coordinator.checkpoint(Default::default()).unwrap();
    let transported: ParticipantCheckpoint =
        serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
    let (template, receiving) = reader_fixture();
    let resumed_coordinator = template
        .restored_checkpoint(&digital, Default::default())
        .unwrap();
    let resumed = receiving
        .restored_participant_checkpoint(&transported, &resumed_coordinator, Default::default())
        .unwrap();
    assert_eq!(resumed.state.accepted_drive_edge.as_ref(), Some(&edge));
    assert_eq!(
        resumed.drive_edge_before_failure(1e-9 + 1.5e-12, 1e-12),
        Some(report),
        "the resumed run names the edge as the saved one does"
    );

    // An image without the section, as an earlier build wrote it, resumes
    // with no edge; one naming a read the module lacks is refused.
    let mut without = transported.clone();
    without.drive_edge = None;
    let resumed = receiving
        .restored_participant_checkpoint(&without, &resumed_coordinator, Default::default())
        .unwrap();
    assert_eq!(resumed.state.accepted_drive_edge, None);
    let mut foreign = transported;
    if let Some(section) = foreign.drive_edge.as_mut() {
        section.read = 99;
    }
    assert!(
        receiving
            .restored_participant_checkpoint(&foreign, &resumed_coordinator, Default::default())
            .is_err()
    );
}

/// A trial the solver rejects, however far it went, leaves neither half of a
/// mixed module different from one that never saw it.
///
/// The module has no `$limit`: a mixed trial hands its last iterate on to the
/// next as one Newton iteration does to another, rejected or not (see
/// [`MixedSignalHost::reject_trial`]). A crossing that a rejected trial located
/// at a converter's input also outlives it (see [`CandidateLedger`]), and with
/// it the date of the edge it becomes, which is not compared.
#[test]
fn a_rejected_trial_leaves_no_trace_in_a_mixed_module() {
    const MODULE: &str = "module mixed(p,n,adc,dac); inout p,n; electrical p,n;
        input adc; wire adc; output dac; reg dac;
        integer code; real held, rises;
        initial begin code=1; dac=0; end
        always @(posedge adc) begin code=code+1; #1 dac=~dac; end
        analog begin
          @(posedge adc) held=code;
          @(cross(V(p,n)-0.5,1)) rises=rises+1;
          I(p,n)<+1e-14*(limexp(V(p,n)/0.026)-1);
          I(p,n)<+ddt(1e-12*V(p,n)*V(p,n))+1e-3*laplace_nd(V(p,n),{1.0},{1.0,1e-9});
          I(p,n)<+1e-3*absdelay(V(p,n),0.3n)+1e-3*transition(rises,0,0.5n);
          I(p,n)<+V(p,n)*(held+dac)/1000.0+white_noise(1e-20*held,\"code\");
        end endmodule";
    let (mut coordinator, mut host) = started(MODULE);
    let (mut undisturbed_coordinator, mut undisturbed) = started(MODULE);
    let (mut completed, mut refused) = (0, 0);
    for point in 0..16 {
        let time = f64::from(point) * 1e-9;
        for (reach, trial) in [(2.6e-9, 2.5), (0.3e-9, -1.5), (1e-9, 0.7)] {
            if point == 0 {
                break;
            }
            let from = host.state.accepted_time;
            // The longest one is refused where it passes a digital event.
            let Ok(mut cursor) = coordinator.open_trial(from + reach, false) else {
                refused += 1;
                continue;
            };
            completed += 1;
            host.begin_trial(
                from + reach,
                reach,
                IntegrationCoefficients::backward_euler(reach).unwrap(),
                false,
                false,
            )
            .unwrap();
            for solution in [[trial, 1.0, 0.0], [0.5 * trial, 0.0, 5.0]] {
                let mut converter = converter(&coordinator, &host, from + reach, &solution);
                iterate(
                    &mut coordinator,
                    &mut host,
                    &mut cursor,
                    &mut converter,
                    &solution,
                );
            }
            coordinator.rollback_trial(cursor);
            host.reject_trial().unwrap();
        }
        let voltage = 0.6 - 0.6 * (f64::from(point) * 0.55).cos();
        let adc = f64::from(u8::from(point % 4 > 1));
        let solution = [voltage, adc, 0.0];
        assert_eq!(
            step(&mut coordinator, &mut host, time, &solution),
            step(
                &mut undisturbed_coordinator,
                &mut undisturbed,
                time,
                &solution
            ),
            "point {point}"
        );
        let [left, right] = [&host, &undisturbed].map(|host| {
            let mut image = host.participant_checkpoint(Default::default()).unwrap();
            image.adc_transitions.clear();
            image
        });
        assert_eq!(left, right, "point {point}");
    }
    assert!(completed > 30 && refused > 0, "{completed}, {refused}");
}
