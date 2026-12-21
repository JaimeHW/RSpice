//! Coupled branch-source regressions from the December 16 Verilog audit.

use crate::veriloga_source_fixture::Fixture;
use rspice_core::{Engine, Netlist};

const PULLUP: &str = "V1 v 0 DC 5 AC 1\nR1 v p 1k";
const GATE: &str = "Vg g 0 DC 0 PWL(0 0 1n 0 2n 1 3n 1 4n 0 6n 0)";
const FEED: &str = "I1 0 p DC 1 AC 1";

fn close(actual: f64, expected: f64) {
    assert!(
        actual.is_finite()
            && (actual - expected).abs() <= 1e-8_f64.max(1e-7 * expected.abs().max(actual.abs())),
        "got {actual}, expected {expected}"
    );
}

fn deck(source: &str, instances: &str, load: &str) -> (Fixture, Netlist) {
    let fixture = Fixture::new("branches");
    let path = fixture
        .write("dut.vams", source)
        .display()
        .to_string()
        .replace('\\', "/");
    let netlist = Netlist::parse(&format!(
        "* branch-source audit\n.va \"{path}\" module=dut\n{instances}\n{load}\n.end\n"
    ))
    .unwrap();
    (fixture, netlist)
}

fn sweep(netlist: &Netlist, name: &str, start: f64, stop: f64, checks: &[(&str, [f64; 2])]) {
    let points = Engine::default()
        .run_dc_sweep(netlist, name, start, stop, stop - start)
        .unwrap();
    assert_eq!(points.len(), 2);
    for (i, (x, result)) in points.iter().enumerate() {
        close(*x, [start, stop][i]);
        for &(node, expected) in checks {
            close(result.try_voltage_named(node).unwrap(), expected[i]);
        }
    }
}

fn ac(netlist: &Netlist, expected: f64) {
    let points = Engine::default().run_ac(netlist, &[1., 10.]).unwrap();
    assert_eq!(points.len(), 2);
    for point in points {
        let p = point
            .node_names
            .iter()
            .position(|node| node.eq_ignore_ascii_case("p"))
            .unwrap();
        close(point.voltages[p].re, expected);
        close(point.voltages[p].im, 0.);
    }
}

fn transient(netlist: &Netlist, times_ns: [f64; 3]) {
    let result = Engine::default().run_tran(netlist, 6e-9, 0.1e-9).unwrap();
    let p = result
        .node_names
        .iter()
        .position(|node| node.eq_ignore_ascii_case("p"))
        .unwrap();
    for (t, expected) in times_ns.into_iter().zip([5., 0., 5.]) {
        let (i, dt) = result
            .time
            .iter()
            .enumerate()
            .map(|(i, sample)| (i, (sample * 1e9 - t).abs()))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        assert!(dt < 0.051, "no sample near {t} ns");
        close(result.voltages[p][i], expected);
    }
}

#[test]
fn relay_implicit_off_matches_explicit_off() {
    for otherwise in ["", "else I(sw)<+0;"] {
        let relay = format!(
            "module dut(p,n,g);
            inout p,n,g; electrical p,n,g; branch(p,n) sw;
            analog begin
              @(cross(V(g,n)-0.5,0));
              if(V(g,n)>0.5) V(sw)<+0; {otherwise}
            end endmodule"
        );
        let (_files, analog) = deck(&relay, "X1 p 0 g dut", &format!("{GATE}\n{PULLUP}"));
        sweep(&analog, "Vg", 0., 1., &[("p", [5., 0.])]);
        sweep(&analog, "Vg", 1., 0., &[("p", [0., 5.])]);
        ac(&analog, 1.);
        transient(&analog, [0.6, 2.5, 4.5]);

        for (wire, control) in [("", "k"), ("wire w; assign w=k;", "w")] {
            let mixed = format!(
                "`timescale 1ns/1ps
                module dut(p);
                inout p; electrical p; branch(p) sw; reg k=0; {wire}
                initial begin #2 k=1; #2 k=0; end
                analog begin if({control}) V(sw)<+0; {otherwise} end
                endmodule"
            );
            let (_files, digital) = deck(&mixed, "X1 p dut", PULLUP);
            transient(&digital, [1., 3., 5.]);
            ac(&digital, 1.);
        }
    }
}

#[test]
fn parallel_noise_current_needs_its_own_branch_to_preserve_a_short() {
    // VAMS 2023 §§4.6.4, 5.4.1, 5.6.1.3. Reversing terminals still selects the
    // same unnamed branch. Even a zero-valued flow replaces the short.
    for (target, volts) in [("di,d", 0.), ("d,di", 0.), ("parallel", 1.2)] {
        let source = format!(
            "module dut(d); inout d; electrical d,di; branch(di,d) parallel;
            analog begin
                I(di)<+1e-3*V(di);
                V(d,di)<+0;
                I({target})<+white_noise(1e-22,\"rd\");
            end endmodule"
        );
        let (_files, netlist) = deck(&source, "X1 d dut", "Vd d 0 1.2");
        let op = Engine::default().run_dc_op(&netlist).unwrap();
        close(op.try_voltage_named("X1.di").unwrap(), volts);
        close(op.branch_current_named("Vd").unwrap(), -1e-3 * volts);

        // The 1 kΩ feed makes the same branch choice visible in AC and
        // noise. The internal 1 mS contribution has no thermal source.
        // With the short intact the named noise source is bypassed and
        // the feed's voltage noise is divided by two.
        let (_files, loaded) = deck(&source, "X1 p dut", PULLUP);
        let thermal = 4.0 * rspice_core::constants::K_BOLTZMANN * 300.15 * 1e3;
        let (gain, density) = if target == "parallel" {
            (0.5, thermal / 4.0)
        } else {
            (1.0, thermal + 1e-22 * 1e6)
        };
        ac(&loaded, gain);
        let engine = Engine::default();
        let node = engine
            .build_circuit(&loaded)
            .unwrap()
            .get_node_by_name("p")
            .unwrap();
        let noise = engine.run_noise(&loaded, node, &[1e3], 300.15).unwrap();
        close(noise[0].output_noise_density / density, 1.0);
    }
}

#[test]
fn bias_initialization_reaches_ac_and_noise_replays() {
    let source = r#"module dut(p); inout p; electrical p;
        real r;
        analog begin
            @(initial_step) r = 1e3;
            I(p)<+V(p)/r;
            I(p)<+ac_stim("ac",1.0/r);
            I(p)<+white_noise(1e-17/r,"thermal");
        end endmodule"#;
    let (_files, net) = deck(source, "X1 p dut", "V1 v 0 1\nR1 v p 1k");
    let engine = Engine::default();
    let node = engine
        .build_circuit(&net)
        .unwrap()
        .get_node_by_name("p")
        .unwrap();
    let frequencies = [1.0, 1000.0, 1e6];
    let thermal = 4.0 * rspice_core::constants::K_BOLTZMANN * 300.15 * 1e3;
    let expected = (thermal + 1e-20 * 1e6) / 4.0;
    for _ in 0..2 {
        let op = engine.run_dc_op(&net).unwrap();
        close(op.try_voltage_named("p").unwrap(), 0.5);
        let ac = engine.run_ac(&net, &frequencies).unwrap();
        assert_eq!(ac.len(), frequencies.len());
        for point in ac {
            let idx = point
                .node_names
                .iter()
                .position(|n| n.eq_ignore_ascii_case("p"))
                .unwrap();
            close(point.voltages[idx].re, -0.5);
            close(point.voltages[idx].im, 0.);
        }
        let noise = engine.run_noise(&net, node, &frequencies, 300.15).unwrap();
        assert_eq!(noise.len(), frequencies.len());
        for point in noise {
            close(point.output_noise_density / expected, 1.);
        }
    }
}

#[test]
fn empty_loop_keeps_branch_open() {
    for bound in ["0", "n"] {
        let source = format!(
            "module dut(p);
            inout p; electrical p; integer i; parameter integer n=0;
            analog for(i=0;i<{bound};i=i+1) V(p)<+0;
            endmodule"
        );
        let (_files, netlist) = deck(&source, "X1 p dut", PULLUP);
        ac(&netlist, 1.);
        let op = Engine::default().run_dc_op(&netlist).unwrap();
        close(op.try_voltage_named("p").unwrap(), 5.);
        if bound == "n" {
            for override_n in [1, 2] {
                let (_files, closed) = deck(&source, &format!("X1 p dut n={override_n}"), PULLUP);
                ac(&closed, 0.);
                let op = Engine::default().run_dc_op(&closed).unwrap();
                close(op.try_voltage_named("p").unwrap(), 0.);
            }
        }
    }
    let source = "module dut(p,g); inout p,g; electrical p,g; integer i;
        analog begin
          @(cross(V(g)-0.5,0));
          for(i=0;i<(V(g)>0.5);i=i+1) V(p)<+0;
        end endmodule";
    let (_files, live) = deck(source, "X1 p g dut", &format!("{GATE}\n{PULLUP}"));
    transient(&live, [0.6, 2.5, 4.5]);
}

#[test]
fn loop_preserves_branch_identity_and_currents() {
    for prefix in ["", "for(i=0;i<1;i=i+1)", "for(i=0;i<n;i=i+1)"] {
        let parallel = format!(
            "module dut(p);
            inout p; electrical p; branch(p) a,b;
            integer i; parameter integer n=1;
            analog begin {prefix} begin V(a)<+2*I(a); V(b)<+3*I(b); end end
            endmodule"
        );
        let (_files, netlist) = deck(&parallel, "X1 p dut", FEED);
        sweep(&netlist, "I1", 1., 2., &[("p", [1.2, 2.4])]);
        ac(&netlist, 1.2);

        let series = parallel.replace("V(b)<+3*I(b)", "V(a)<+3*I(a)");
        let (_files, netlist) = deck(&series, "X1 p dut", FEED);
        sweep(&netlist, "I1", 1., 2., &[("p", [5., 10.])]);

        let observed = format!(
            "module dut(p,y);
            inout p,y; electrical p,y; branch(p) a,b;
            integer i; parameter integer n=1;
            analog begin {prefix} begin I(a)<+1e-3; I(b)<+2e-3; end
            V(y)<+1000*I(a); end endmodule"
        );
        let load = format!("{FEED}\nRp p 0 1\nRy y 0 1k");
        let (_files, netlist) = deck(&observed, "X1 p y dut", &load);
        sweep(
            &netlist,
            "I1",
            1.,
            2.,
            &[("y", [1., 1.]), ("p", [0.997, 1.997])],
        );
        let reversed = observed
            .replace("I(a)<+1e-3; I(b)<+2e-3;", "I(b)<+2e-3; I(a)<+1e-3;")
            .replace("1000*I(a)", "1000*I(b)");
        let (_files, netlist) = deck(&reversed, "X1 p y dut", &load);
        sweep(
            &netlist,
            "I1",
            1.,
            2.,
            &[("y", [2., 2.]), ("p", [0.997, 1.997])],
        );
    }
}

#[test]
fn hierarchy_keeps_local_loop_totals_and_ground_aliases_separate() {
    let source = "module unit(p);
        inout p; electrical p,earth; ground earth; branch(p) a;
        integer i; parameter integer n=1;
        analog for(i=0;i<n;i=i+1) begin
           V(a)<+2*I(a);
           V(earth,p)<+I(earth,p);
           V(p)<+2*I(p);
        end
        endmodule
        module dut(p,q); inout p,q; electrical p,q;
        unit left(p); unit right(q); endmodule";
    let (_files, netlist) = deck(source, "X1 p q dut", &format!("{FEED}\nI2 0 q 3"));
    sweep(
        &netlist,
        "I1",
        1.,
        2.,
        &[("p", [1.2, 2.4]), ("q", [3.6, 3.6])],
    );
}
