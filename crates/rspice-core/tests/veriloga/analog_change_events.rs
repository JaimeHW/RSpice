//! `@(d)` in an analog block on a discrete signal: Verilog-AMS LRM 2.4
//! section 5.10.5's state change event. Section 7.3.4 puts the operand of a
//! discrete event in the discrete context, so the event is IEEE 1364-2005
//! section 9.7.1's: any change of the value, into or out of `x` or `z`
//! included, and never an analog read of the value that could find `x`.
use rspice_core::engine::{TransientCheckpoint, TransientResult, TransientStartupMode};
use rspice_core::{Engine, Netlist, SimulationConfig};

struct Source(std::path::PathBuf);
impl Source {
    fn new(text: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rspice-analog-change-events-{}-{id}.vams",
            std::process::id()
        ));
        std::fs::write(&path, text).unwrap();
        Self(path)
    }
    fn path(&self) -> String {
        self.0.to_string_lossy().replace('\\', "/")
    }
}
impl Drop for Source {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn voltage(result: &TransientResult, name: &str, time: f64) -> f64 {
    let node = result
        .node_names
        .iter()
        .position(|node| node.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("node {name} missing from {:?}", result.node_names));
    let sample = result.time.iter().position(|value| *value >= time).unwrap();
    result
        .try_voltage_waveform(node + 1)
        .expect("node index in range")[sample]
}

/// A driver stepping 0, x, z, 1, 1 again and 0, ten nanoseconds apart: a
/// change into `x`, one from `x` to `z`, one out of `z`, an assignment that
/// changes nothing, and a known change.
const DRIVER: &str = r#"
`timescale 1ns/1ps
discipline ddiscrete; domain discrete; enddiscipline
`default_discipline ddiscrete
module drv(o); output o; reg o;
  initial begin
    o = 1'b0; #10 o = 1'bx; #10 o = 1'bz; #10 o = 1'b1; #10 o = 1'b1; #10 o = 1'b0;
  end
endmodule
`default_discipline
"#;

/// The driver's port converted by `body`, a connect module from `ddiscrete`.
fn deck(source: &Source) -> String {
    format!(
        "* analog change events\nXD y drv\nRY y 0 1k\n.va \"{}\" drv module=drv\n.end\n",
        source.path()
    )
}

fn converter(body: &str) -> String {
    format!(
        r#"{DRIVER}
connectmodule a2d(d, a); input d; ddiscrete d; output a; electrical a;
{body}
endmodule
connectrules ev; connect a2d input ddiscrete, output electrical; endconnectrules
"#
    )
}

/// A connect module counting its input's changes, as its output level.
fn counter() -> String {
    converter(
        "  real n;
  analog begin
    @(d) n = n + 1;
    V(a) <+ n;
  end",
    )
}

/// Each change fires once. The driver's register starts at x, so its first
/// assignment, 0 at time 0, is a change already counted at the operating
/// point; then 0 to x, x to z, z to 1 and 1 to 0 each add one, and the
/// assignment of 1 over 1 adds nothing. The run reads `d` only as the
/// event, so the x and z it holds are no error.
#[test]
fn each_change_of_value_fires_once_x_and_z_included() {
    let source = Source::new(&counter());
    let netlist = Netlist::parse(&deck(&source)).unwrap();
    let result = Engine::default().run_tran(&netlist, 60e-9, 0.1e-9).unwrap();
    for (time, changes) in [
        (0.0, 1.0),
        (5e-9, 1.0),
        (15e-9, 2.0),
        (25e-9, 3.0),
        (35e-9, 4.0),
        (45e-9, 4.0),
        (55e-9, 5.0),
    ] {
        let actual = voltage(&result, "y", time);
        assert!(
            (actual - changes).abs() < 1e-9,
            "changes by {time}: {actual} != {changes}"
        );
    }
}

/// The body runs because of the change and reads the value it settled, as
/// every discrete read in an event body does: x maps to 1, z to 2.5, 1 to 5
/// and 0 to 0 from the change itself. Read at the left limit instead, each
/// level would trail the driver by one change: 0 at 15 ns, 1 at 25 ns, 2.5
/// at 35 ns and 5 at 55 ns.
#[test]
fn the_body_reads_the_value_the_change_settled() {
    let source = Source::new(&converter(
        "  real lv;
  analog begin
    @(d) begin
      if (d === 1'bx) lv = 1;
      else if (d === 1'bz) lv = 2.5;
      else if (d === 1'b1) lv = 5;
      else lv = 0;
    end
    V(a) <+ lv;
  end",
    ));
    let netlist = Netlist::parse(&deck(&source)).unwrap();
    let result = Engine::default().run_tran(&netlist, 60e-9, 0.1e-9).unwrap();
    for (time, expected) in [
        (5e-9, 0.0),
        (15e-9, 1.0),
        (25e-9, 2.5),
        (35e-9, 5.0),
        (45e-9, 5.0),
        (55e-9, 0.0),
    ] {
        let actual = voltage(&result, "y", time);
        assert!(
            (actual - expected).abs() < 1e-9,
            "v(y)@{time}: {actual} != {expected}"
        );
    }
}

/// A checkpoint taken while the net is z resumes onto the unbroken run's
/// accepted points bit for bit: the count crosses the seam, and the changes
/// after it fire once each in the resumed run as in the unbroken one.
#[test]
fn a_checkpoint_between_changes_resumes_exactly() {
    let source = Source::new(&counter());
    let netlist = Netlist::parse(&deck(&source)).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let (baseline, scheduled) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            60e-9,
            0.1e-9,
            TransientStartupMode::OperatingPoint,
            &[25e-9],
            &rspice_core::NoAbort,
        )
        .unwrap();
    let saved = &scheduled[0].checkpoint;
    let bytes = saved
        .to_bytes(rspice_core::engine::TransientCheckpointEncoding::Packed)
        .unwrap();
    let restored = TransientCheckpoint::from_bytes(&bytes).unwrap();
    let (resumed, _) = engine
        .run_tran_resume_with_abort(&netlist, &restored, 60e-9, 0.1e-9, &rspice_core::NoAbort)
        .unwrap();
    let after = |result: &TransientResult| {
        let node = result
            .node_names
            .iter()
            .position(|node| node.eq_ignore_ascii_case("y"))
            .unwrap();
        let values = result.try_voltage_waveform(node + 1).unwrap();
        result
            .time
            .iter()
            .zip(values)
            .filter(|(time, _)| **time > saved.time)
            .map(|(time, value)| (time.to_bits(), value.to_bits()))
            .collect::<Vec<_>>()
    };
    let expected = after(&baseline);
    assert!(expected.len() > 10, "the run continues after the seam");
    assert_eq!(after(&resumed), expected);
    assert!((voltage(&resumed, "y", 55e-9) - 5.0).abs() < 1e-9);
}

/// A real variable's value changes and a named event's triggers are state
/// change events too (LRM sections 3.7 and 5.10.4): the real fires at 10 and
/// 30 ns but not at 20, where it is assigned the value it holds, and the
/// event fires at each trigger, 15 and 25 ns. Counted from 5 ns, after the
/// real's own first assignment at time 0.
#[test]
fn a_real_value_change_and_a_named_event_each_fire() {
    let source = Source::new(
        r#"
`timescale 1ns/1ps
module watch(o); output o; electrical o;
  real level;
  event ev;
  initial begin level = 0.5; #10 level = 1.5; #10 level = 1.5; #10 level = 2.5; end
  initial begin #15 -> ev; #10 -> ev; end
  real n, m;
  analog begin
    @(level) n = n + 1;
    @(ev) m = m + 1;
    V(o) <+ n + 100 * m;
  end
endmodule
"#,
    );
    let netlist = Netlist::parse(&format!(
        "* real and event changes\nXW y watch\nRY y 0 1k\n.va \"{}\" watch module=watch\n.end\n",
        source.path()
    ))
    .unwrap();
    let result = Engine::default().run_tran(&netlist, 40e-9, 0.1e-9).unwrap();
    let start = voltage(&result, "y", 5e-9);
    for (time, expected) in [
        (12e-9, 1.0),
        (17e-9, 101.0),
        (22e-9, 101.0),
        (27e-9, 201.0),
        (35e-9, 202.0),
    ] {
        let actual = voltage(&result, "y", time) - start;
        assert!(
            (actual - expected).abs() < 1e-9,
            "v(y)@{time} - v(y)@5ns: {actual} != {expected}"
        );
    }
}

#[test]
fn indexed_and_compound_events_match_digital_processes_in_a_child() {
    check_indexed_and_compound_events("", "data[pick]", "(data[0] && data[1])");
}

#[test]
fn pure_function_events_match_inline_digital_processes_in_a_child() {
    check_indexed_and_compound_events(
        "function automatic pick_bit(input enabled); pick_bit=enabled ? data[pick] : 0; endfunction
         function automatic both_bits(input [0:1] pair); both_bits=pair[0] && pair[1]; endfunction",
        "pick_bit(1'b1)",
        "both_bits(data[0:1])",
    );
}

fn check_indexed_and_compound_events(functions: &str, indexed: &str, rising: &str) {
    let source = Source::new(&format!(
        r#"`timescale 1ns/1ps
module observe(p,q);
 inout p,q; electrical p,q;
 reg [0:1] data=0;
 reg pick=0;
 {functions}
 integer ref_changes=0, ref_pos=0, ref_neg=0, ref_both=0, ref_list=0;
 real changes=0, pos=0, neg=0, both=0, list=0;
 initial begin
   #1 data<=2'b01; #1 pick<=1; #1 data<=2'b0x; #1 data<=2'b0z;
   #1 data<=2'b10; #1 pick<=0; #1 data<=2'b11; #1 data<=2'b10;
 end
 always @(data[pick]) ref_changes=ref_changes+1;
 always @(posedge data[pick]) ref_pos=ref_pos+1;
 always @(negedge data[pick]) ref_neg=ref_neg+1;
 always @(posedge (data[0] && data[1])) ref_both=ref_both+1;
 always @(posedge data[pick] or negedge data[1]) ref_list=ref_list+1;
 analog begin
    @({indexed}) changes=changes+1;
    @(posedge {indexed}) pos=pos+1;
    @(negedge {indexed}) neg=neg+1;
    @(posedge {rising}) both=both+1;
    @(posedge {indexed} or negedge data[1]) list=list+1;
    V(p)<+changes*10000+pos*1000+neg*100+both*10+list;
    V(q)<+ref_changes*10000+ref_pos*1000+ref_neg*100+ref_both*10+ref_list;
 end
endmodule
module wrapper(p,q);
 inout p,q; electrical p,q;
 observe child(p,q);
endmodule"#
    ));
    let netlist=Netlist::parse(&format!("* expression events\nX1 p q wrapper\nRp p 0 1k\nRq q 0 1k\n.va \"{}\" wrapper module=wrapper\n.end\n",source.path())).unwrap();
    let result = Engine::default().run_tran(&netlist, 9e-9, 0.1e-9).unwrap();
    // Selected values 0,0,1,x,z,0,1,1,1. A change x -> z has no edge.
    // The index alone changes at 2 and 6 ns. The compound rises at 7 ns.
    for (tick, expected) in [
        0., 0., 11001., 21102., 31102., 41203., 52204., 52214., 52215.,
    ]
    .into_iter()
    .enumerate()
    {
        for node in ["p", "q"] {
            let actual = voltage(&result, node, (tick as f64 + 0.5) * 1e-9);
            assert!(
                (actual - expected).abs() < 1e-7,
                "{node} at {tick}.5 ns: {actual} != {expected}"
            );
        }
    }
}

#[test]
fn sampled_real_array_elements_keep_their_type_for_constant_and_variable_indices() {
    let source = Source::new(
        r#"`timescale 1ns/1ps
module sample(p,r,t);
 inout p,r,t; electrical p,r,t;
 real d[0:1]; reg clk; integer i; real a=0,b=0,c=0;
 initial begin d[0]=0.5; i=0; clk=0; #1 clk=1; d[0]<=1.5; end
 analog begin
   @(posedge clk) begin a=d[0]/2; b=d[i]/2; end
   @(timer(1.5n)) c=d[0]*3;
   V(p)<+a; V(r)<+b; V(t)<+c;
 end
endmodule"#,
    );
    let deck = Netlist::parse(&format!(
        "* sampled real array\nX1 p r t sample\n.va \"{}\" sample module=sample\n.end\n",
        source.path()
    ))
    .unwrap();
    let result = Engine::default().run_tran(&deck, 2e-9, 0.1e-9).unwrap();
    for (node, expected) in [("p", 0.25), ("r", 0.25), ("t", 4.5)] {
        let value = voltage(&result, node, 1.8e-9);
        assert!((value - expected).abs() < 1e-8, "{node} = {value}");
    }
}

#[test]
fn analog_itor_preserves_packed_width_and_signedness_as_in_the_digital_profile() {
    let source = Source::new(
        r#"module convert(x,y,z,xi,yi,zi);
            inout x,y,z,xi,yi,zi; electrical x,y,z,xi,yi,zi;
            reg [31:0] a; reg [63:0] b; reg signed [7:0] c;
            integer ai,bi,ci;
            initial begin
                a=32'hffffffff; b=64'h0000000100000003; c=-5;
                ai=a; bi=b; ci=c;
            end
            analog begin
                V(x)<+$itor(a)-4294967295.0;
                V(y)<+$itor(b)-4294967299.0;
                V(z)<+$itor(c);
                V(xi)<+$itor(ai); V(yi)<+$itor(bi); V(zi)<+$itor(ci);
            end
        endmodule"#,
    );
    let deck = Netlist::parse(&format!(
        "* packed conversion\nX1 x y z xi yi zi convert\n.va \"{}\" convert module=convert\n.end\n",
        source.path()
    ))
    .unwrap();
    let result = Engine::default().run_tran(&deck, 1e-9, 0.1e-9).unwrap();
    for (node, expected) in [
        ("x", 0.),
        ("y", 0.),
        ("z", -5.),
        ("xi", -1.),
        ("yi", 3.),
        ("zi", -5.),
    ] {
        let actual = voltage(&result, node, 0.5e-9);
        assert!((actual - expected).abs() < 1e-7, "{node} = {actual}");
    }
}

#[test]
fn analog_clog2_observes_every_bit_of_a_wide_digital_signal() {
    let source = Source::new(
        r#"`timescale 1ns/1ps
module wide(p);
 inout p; electrical p;
 reg [0:63] data=64'h8000_0000_0000_0000;
 reg signed [7:0] signed_byte=-1;
 initial begin
    #1 data<=64'h8000_0000_0000_0001;
    #1 data<=64'h0020_0000_0000_0000;
    #1 data<=64'h0020_0000_0000_0001;
    #1 data<=0;
 end
 analog V(p)<+$clog2(data)+100*$clog2(signed_byte)+$itor(signed_byte);
endmodule"#,
    );
    let netlist = Netlist::parse(&format!(
        "* exact log\nX1 p wide\nRp p 0 1k\n.va \"{}\" wide module=wide\n.end\n",
        source.path()
    ))
    .unwrap();
    let result = Engine::default().run_tran(&netlist, 5e-9, 0.1e-9).unwrap();
    for (tick, bits) in [63., 64., 53., 54., 0.].into_iter().enumerate() {
        let actual = voltage(&result, "p", (tick as f64 + 0.5) * 1e-9);
        assert!(
            (actual - (799. + bits)).abs() < 1e-8,
            "at {tick}.5ns: {actual}"
        );
    }
}

#[test]
fn analog_clog2_refuses_unknown_bits_even_below_the_highest_one() {
    for bit in ['x', 'z'] {
        let source = Source::new(&format!(
            "module unknown_log(p); inout p; electrical p;
             reg [63:0] data=64'h8000_0000_0000_000{bit};
             analog V(p)<+$clog2(data); endmodule"
        ));
        let netlist = Netlist::parse(&format!(
            "* unknown log\nX1 p unknown_log\nRp p 0 1k\n.va \"{}\" unknown_log module=unknown_log\n.end\n",
            source.path()
        )).unwrap();
        let error = Engine::default()
            .run_tran(&netlist, 1e-9, 0.1e-9)
            .expect_err("an X or Z logarithm has no analog value")
            .to_string();
        assert!(
            error.contains("data") && error.contains("section 7.3.2"),
            "{error}"
        );
    }
}

fn endpoint(result: &TransientResult, node: &str, time: f64) -> f64 {
    let node = result
        .node_names
        .iter()
        .position(|n| n.eq_ignore_ascii_case(node))
        .unwrap();
    let sample = result
        .time
        .iter()
        .position(|t| (*t - time).abs() < 1e-18)
        .unwrap_or_else(|| panic!("missing endpoint at {time:e} in {:?}", result.time));
    result.voltages[node][sample]
}

/// 1 mA for 10 ps delivers 10 fC. Integrating the newly settled value
/// backwards over the step that reached a digital edge would add charge
/// before the pulse and lose charge on the step onto the falling edge.
#[test]
fn digital_pulse_charge_depends_on_duration_only() {
    use rspice_core::backends::{AnalogBackend, BackendRecorder, DigitalBackend};
    let runtime = if cfg!(feature = "veriloga-native") {
        AnalogBackend::NativeJit
    } else {
        AnalogBackend::Interpreter
    };
    let pulse = 10e-12;
    let tau: f64 = 1e9 * 1e-12;
    let charged = -1e-3 * 1e9 * (-pulse / tau).exp_m1();
    for (digital, assign) in [
        ("", "@(k) s=k;"),
        ("", "@(posedge k) s=1; @(negedge k) s=0;"),
        ("", "@(k==1) s=k;"),
        ("", "s=k;"),
        ("always @(k) s=k;", ""),
        ("", "@(timer(2n)) s=1; @(timer(2.01n)) s=0;"),
    ] {
        for (contribution, load, high, end) in [
            ("V(p)<+idt(s*1e9,0.0);", "Rp p 0 1k", 0.01, 0.01),
            (
                "I(p)<+-s*1e-3;",
                "Rp p 0 1G\nCp p 0 1p",
                charged,
                charged * (-(6e-9 - 2.01e-9) / tau).exp(),
            ),
        ] {
            let source = Source::new(&format!(
                "`timescale 1ns/1ps\nmodule pulse(p);
                 inout p; electrical p;
                 reg k=0; real s=0;
                 initial begin #2 k=1; #0.010 k=0; end
                 {digital}
                 analog begin {assign} {contribution} end
                 endmodule"
            ));
            let netlist = Netlist::parse(&format!(
                "* pulse charge\n.va \"{}\" module=pulse\nX1 p pulse\n{load}\n.end\n",
                source.path()
            ))
            .unwrap();
            for step in [500e-12, 100e-12, 37e-12] {
                let recorder = BackendRecorder::new();
                let _recording = recorder.install();
                let result = Engine::default().run_tran(&netlist, 6e-9, step).unwrap();
                let backends = recorder.snapshot().unwrap();
                assert_eq!(backends.analog, [runtime]);
                assert_eq!(backends.digital, [DigitalBackend::VerilogHost]);
                for (time, expected, tolerance) in
                    [(2e-9, 0., 1e-8), (2.01e-9, high, 1e-7), (6e-9, end, 1e-7)]
                {
                    let observed = endpoint(&result, "p", time);
                    assert!(
                        (observed - expected).abs() < tolerance,
                        "{digital} {assign} {contribution} step {step:e} t={time:e}: {observed} vs {expected}"
                    );
                }
            }
        }
    }
}

#[test]
fn delayed_discrete_read_and_coincident_assignment_keep_both_edges_on_resume() {
    let source = Source::new(
        r#"`timescale 1ps/1ps
module held(y,z,c);
 inout y,z,c; electrical y,z,c;
 reg k=0; real s=0; integer count=0;
 initial begin #2000 k<=1; #10 k<=0; end
 analog begin
   @(k) begin s=k; count=count+1; end
   V(c)<+count;
   I(y)<+-1m*absdelay(k,1n);
   V(z)<+absdelay((s+k)/2.0,1n);
 end
endmodule"#,
    );
    let deck = Netlist::parse(&format!(
        "* simultaneous delay inputs\n.va \"{}\" module=held\nX1 y z c held\nRy y 0 1G\nCy y 0 1p\nRz z 0 1k\nRc c 0 1k\n.end\n",
        source.path()
    )).unwrap();
    let engine = Engine::default();
    let (result, saved) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &deck,
            6e-9,
            500e-12,
            TransientStartupMode::OperatingPoint,
            &[2e-9, 2.01e-9],
            &rspice_core::NoAbort,
        )
        .unwrap();
    let check = |result: &TransientResult| {
        assert!(endpoint(result, "y", 3e-9).abs() < 1e-8);
        assert!((endpoint(result, "y", 3.01e-9) - 0.01).abs() < 1e-7);
        assert!((endpoint(result, "y", 6e-9) - 0.00999997005).abs() < 1e-7);
        assert!((endpoint(result, "c", 6e-9) - 2.0).abs() < 1e-8);
        assert!(endpoint(result, "z", 3e-9).abs() < 1e-8);
        assert!((endpoint(result, "z", 3.01e-9) - 1.0).abs() < 1e-8);
        let mut previous = false;
        let mut changes = 0;
        for &value in &result.voltages[1] {
            let high = value > 0.5;
            changes += usize::from(high != previous);
            previous = high;
        }
        assert_eq!(changes, 2);
    };
    check(&result);
    assert_eq!(saved.len(), 2);
    for item in saved {
        let bytes = item
            .checkpoint
            .to_bytes(rspice_core::engine::TransientCheckpointEncoding::Packed)
            .unwrap();
        let checkpoint = TransientCheckpoint::from_bytes(&bytes).unwrap();
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&deck, &checkpoint, 6e-9, 500e-12, &rspice_core::NoAbort)
            .unwrap();
        check(&resumed);
    }
}

#[test]
fn delayed_nested_pulse_and_independent_source_reach_mixed_hosts() {
    let source = Source::new(
        r#"`timescale 1ps/1ps
module chain(a,y,z);
 inout a,y,z; electrical a,y,z;
 reg k=0;
 initial begin #2000 k<=1; #10 k<=0; end
 analog begin
   V(y)<+absdelay(absdelay(k,531p),469p);
   V(z)<+absdelay(absdelay(V(a),500p),500p);
 end
endmodule"#,
    );
    let deck = Netlist::parse(&format!(
        "* chained delays\n.va \"{}\" module=chain\nX1 a y z chain\nVa a 0 PWL(0 0 1.999n 0 2.001n 1 2.009n 1 2.011n 0)\nRy y 0 1k\nRz z 0 1k\n.end\n",
        source.path()
    )).unwrap();
    let result = Engine::default().run_tran(&deck, 6e-9, 500e-12).unwrap();
    for (t, expected) in [(3e-9, 0.), (3.01e-9, 1.), (6e-9, 0.)] {
        assert!((endpoint(&result, "y", t) - expected).abs() < 1e-8);
    }
    for (t, expected) in [
        (2.999e-9, 0.),
        (3.001e-9, 1.),
        (3.009e-9, 1.),
        (3.011e-9, 0.),
    ] {
        assert!((endpoint(&result, "z", t) - expected).abs() < 1e-8);
    }
}

#[test]
fn delayed_parameter_with_explicit_bound_clips_and_replans_per_instance() {
    let source = Source::new(
        r#"module bounded(a,y);
 inout a,y; electrical a,y;
 parameter real tr=1n;
 analog V(y)<+absdelay(V(a),tr,2n);
endmodule"#,
    );
    let deck=Netlist::parse(&format!(
        "* bounded delays\n.va \"{}\" module=bounded\nX1 a y bounded\nX2 a z bounded tr=3n\nVa a 0 PWL(0 0 1.999n 0 2.001n 1 2.009n 1 2.011n 0)\nRy y 0 1k\nRz z 0 1k\n.end\n",
        source.path()
    )).unwrap();
    let result = Engine::default().run_tran(&deck, 6e-9, 500e-12).unwrap();
    for (node, duration) in [("y", 1e-9), ("z", 2e-9)] {
        for (t, expected) in [
            (1.999e-9, 0.),
            (2.001e-9, 1.),
            (2.009e-9, 1.),
            (2.011e-9, 0.),
        ] {
            assert!((endpoint(&result, node, t + duration) - expected).abs() < 1e-8);
        }
    }
}

#[test]
fn delayed_moving_read_head_crosses_the_same_pulse_in_both_directions() {
    let source = Source::new(
        r#"`timescale 1ps/1ps
module moving(d,y,z);
 inout d,y,z; electrical d,y,z;
 reg k=0;
 initial begin #2400 k=1; #100 k=0; end
 analog begin
   V(y)<+absdelay(k,V(d)*1n,4n);
   V(z)<+absdelay(k,1n+0.25*$abstime,4n);
 end
endmodule"#,
    );
    let deck=Netlist::parse(&format!(
        "* nonmonotonic transport\n.va \"{}\" module=moving\nX1 d y z moving\nVd d 0 PWL(0 1 4n 1 5n 3 7n 3)\nRy y 0 1k\nRz z 0 1k\n.end\n",
        source.path()
    )).unwrap();
    let result = Engine::default().run_tran(&deck, 7e-9, 500e-12).unwrap();
    // t - td runs through 2.4..2.5 ns forwards, backwards, then forwards.
    for (t, value) in [
        (3.4, 0.),
        (3.5, 1.),
        (4.5, 0.),
        (4.6, 1.),
        (5.4, 0.),
        (5.5, 1.),
    ] {
        let v = endpoint(&result, "y", t * 1e-9);
        assert!((v - value).abs() < 1e-8, "at {t} ns y={v}");
    }
    for (t, value) in [(3.4 / 0.75, 0.), (3.5 / 0.75, 1.)] {
        assert!((endpoint(&result, "z", t * 1e-9) - value).abs() < 1e-8);
    }
}

#[test]
fn delayed_pinned_inputs_ignore_unrelated_sources_but_track_reconnected_corners() {
    let run = |step, node| {
        let terms = (0..8)
            .map(|i| format!("absdelay(V(a)+{i},{}p)", 4000 + i * step))
            .collect::<Vec<_>>()
            .join("+");
        let source = Source::new(&format!(
            "module delays(a,y); inout a,y; electrical a,y;
             analog V(y)<+({terms})/36; endmodule"
        ));
        let deck = Netlist::parse(&format!(
            "* disjoint source\n.va \"{}\" module=delays\nX1 {node} y delays
             Va a 0 1\nVb b 0 PWL(0 0 500p 0 600p 1 700p 0)
             Vc c 0 PWL(0 1 7n 1 7.5n 0)\nVd d 0 PWL(0 0 500p 1)\nRy y 0 1k\n.end\n",
            source.path()
        ))
        .unwrap();
        Engine::default().run_tran(&deck, 8e-9, 500e-12).unwrap()
    };
    let staggered = run(3, "a");
    assert_eq!(staggered.time, run(0, "a").time);
    // The first transition on c arrives beyond TSTOP. Events on b and d
    // must not force extra samples in the delayed waveform.
    let remote = run(3, "c");
    assert_eq!(remote.time, staggered.time);
    for &time in &staggered.time {
        assert!((endpoint(&staggered, "y", time) - 1.).abs() < 1e-8);
        assert!((endpoint(&remote, "y", time) - 1.).abs() < 1e-8);
    }
    let connected = run(3, "b");
    let startup = run(3, "d");
    for i in 0..8 {
        let _ = endpoint(&startup, "y", f64::from(4000 + 3 * i) * 1e-12);
        for t in [4500, 4600, 4700] {
            let ps = t + 3 * i;
            let value = endpoint(&connected, "y", f64::from(ps) * 1e-12);
            let sum: f64 = (0..8)
                .map(|j| (1. - f64::from(ps - 4600 - 3 * j).abs() / 100.).max(0.))
                .sum();
            assert!((value - (28. + sum) / 36.).abs() < 1e-8, "{ps} ps {value}");
        }
    }
}

#[test]
fn delayed_feedback_keeps_real_echoes_and_rejects_a_zero_clock() {
    let run = |td| {
        let source = Source::new(&format!(
            "module echo(a,y); inout a,y; electrical a,y;
             analog V(y)<+absdelay(V(a)+0.5*V(y),{td}); endmodule"
        ));
        let deck = Netlist::parse(&format!(
            "* feedback\n.va \"{}\" module=echo\nX1 a y echo
             Va a 0 PWL(0 0 500p 0 600p 1 700p 0)\nRy y 0 1k\n.end\n",
            source.path()
        ))
        .unwrap();
        Engine::default().run_tran(&deck, 32e-9, 500e-12)
    };
    let echoes = run("1n").unwrap();
    for i in 1..=31 {
        let peak = endpoint(&echoes, "y", (f64::from(i) + 0.6) * 1e-9);
        assert!((peak - 0.5_f64.powi(i - 1)).abs() < 1e-8);
    }
    assert!(echoes.time.len() < 5000, "{}", echoes.time.len());
    let error = run("0").unwrap_err().to_string();
    assert!(
        error.contains("absdelay") && error.contains("positive"),
        "{error}"
    );
}

#[test]
fn delayed_uncertified_trajectory_is_diagnosed() {
    let source = Source::new(
        r#"module uncertain(d,y);
 inout d,y; electrical d,y;
 analog V(y)<+absdelay(V(d),1n+1p*V(d)*V(d),4n);
endmodule"#,
    );
    let deck=Netlist::parse(&format!(
        "* nonlinear duration\n.va \"{}\" module=uncertain\nX1 d y uncertain\nVd d 0 PWL(0 1 4n 2)\nRy y 0 1k\n.end\n",
        source.path()
    )).unwrap();
    let message = Engine::default()
        .run_tran(&deck, 7e-9, 500e-12)
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("absdelay") && message.contains("trajectory"),
        "{message}"
    );
}

/// Save immediately at each edge with a pending right limit. The restart
/// must keep the integral up to the edge and the event assignment after it.
#[test]
fn digital_pulse_charge_and_count_survive_a_checkpoint_on_either_edge() {
    for start_ps in [1987, 2000, 2013] {
        let source = Source::new(&format!(
            "`timescale 1ps/1ps\nmodule pulse(p,q);
             inout p,q; electrical p,q;
             reg k=0; real s=0, count=0;
             initial begin #{start_ps} k<=1; #10 k<=0; end
             analog begin
               @(k) begin s=k; count=count+1; end
               V(p)<+idt(s*1e9,0);
               V(q)<+count;
             end endmodule"
        ));
        let netlist = Netlist::parse(&format!(
            "* pulse resume\n.va \"{}\" module=pulse\nX1 p q pulse\nRp p 0 1k\nRq q 0 1k\n.end\n",
            source.path()
        ))
        .unwrap();
        let edges = [start_ps, start_ps + 10].map(|ps| f64::from(ps) * 1e-12);
        let engine = Engine::default();
        let (result, saved) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &netlist,
                6e-9,
                0.5e-9,
                TransientStartupMode::OperatingPoint,
                &edges,
                &rspice_core::NoAbort,
            )
            .unwrap();
        assert_eq!(saved.len(), 2);
        assert_eq!(endpoint(&result, "p", edges[0]), 0.);
        assert!((endpoint(&result, "p", edges[1]) - 0.01).abs() < 1e-8);
        assert_eq!(endpoint(&result, "q", edges[0]), 0.);
        assert_eq!(endpoint(&result, "q", edges[1]), 1.);
        assert_eq!(endpoint(&result, "q", 6e-9), 2.);
        for (at, point) in edges.into_iter().zip(saved) {
            let checkpoint = &point.checkpoint;
            assert!((checkpoint.time - at).abs() < 1e-18);
            let bytes = checkpoint
                .to_bytes(rspice_core::engine::TransientCheckpointEncoding::Packed)
                .unwrap();
            let restored = TransientCheckpoint::from_bytes(&bytes).unwrap();
            let (resumed, _) = engine
                .run_tran_resume_with_abort(
                    &netlist,
                    &restored,
                    6e-9,
                    0.5e-9,
                    &rspice_core::NoAbort,
                )
                .unwrap();
            assert!((endpoint(&resumed, "p", 6e-9) - 0.01).abs() < 1e-8);
            assert_eq!(endpoint(&resumed, "q", 6e-9), 2.);
            assert_eq!(endpoint(&resumed, "q", edges[1]), 1.);
            assert!((endpoint(&resumed, "p", edges[1]) - 0.01).abs() < 1e-8);
            for (index, &time) in resumed.time.iter().enumerate() {
                let integral = (time - edges[0]).clamp(0., 10e-12) * 1e9;
                let count = edges.iter().filter(|&&edge| edge < time - 1e-18).count();
                assert!((resumed.voltages[0][index] - integral).abs() < 1e-8);
                assert_eq!(resumed.voltages[1][index], count as f64);
            }
            let baseline = result
                .time
                .iter()
                .position(|&t| t == checkpoint.time)
                .unwrap();
            assert_eq!(resumed.time.len(), result.time.len() - baseline);
            for i in 0..resumed.time.len() {
                assert_eq!(resumed.time[i], result.time[baseline + i]);
                for node in 0..2 {
                    assert_eq!(
                        resumed.voltages[node][i],
                        result.voltages[node][baseline + i]
                    );
                }
            }
        }
    }
}
