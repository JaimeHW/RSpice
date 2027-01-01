//! Independent circuit solve from the device stamp, without the engine.
//! Switching examples are linear for a fixed control voltage.
mod support;

use rspice_veriloga::{CompilerOptions, VerilogACompiler, device::VerilogADevice};

fn solve(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Vec<f64> {
    assert!(a.iter().flatten().chain(&b).all(|v| v.is_finite()));
    for i in 0..b.len() {
        let k = (i..b.len())
            .max_by(|&j, &k| a[j][i].abs().total_cmp(&a[k][i].abs()))
            .unwrap();
        a.swap(i, k);
        b.swap(i, k);
        let pivot = a[i][i];
        assert!(pivot.abs() > 1e-16, "singular at row {i}, matrix {a:?}");
        b[i] /= pivot;
        for x in &mut a[i] {
            *x /= pivot;
        }
        for r in 0..b.len() {
            if r != i {
                let f = a[r][i];
                b[r] -= f * b[i];
                let [row, pivot] = a.get_disjoint_mut([r, i]).unwrap();
                for (value, column) in row.iter_mut().zip(pivot.iter()) {
                    *value -= f * column;
                }
            }
        }
    }
    assert!(b.iter().all(|v| v.is_finite()));
    b
}

struct Circuit {
    device: VerilogADevice,
    size: usize,
    switches: Vec<usize>,
}

impl Circuit {
    fn new(body: &str) -> Self {
        Self::with_nodes(body, &[1, 2])
    }

    fn with_nodes(body: &str, nodes: &[usize]) -> Self {
        let source = format!(
            "module dut(p,g); inout p,g; electrical p,g;
            branch(p) a,b; integer i,j; real k; parameter integer n=1;
            analog begin {body} end endmodule"
        );
        let report = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(&source, None)
            .unwrap_or_else(|error| panic!("{source}\n{error}"));
        let end = 2 + report.model.internal_nodes;
        let size = end + report.model.branch_sources.len();
        let switches = report.model.switch_branch_variables.clone();
        let mut device = VerilogADevice::try_new_with_canonical_ir(
            "X1",
            report.model,
            &report.canonical_ir,
            nodes,
        )
        .unwrap();
        device.set_internal_node_indices(&(3..=end).collect::<Vec<_>>());
        device.set_branch_current_indices(&((end + 1)..=size).collect::<Vec<_>>());
        Self {
            device,
            size,
            switches,
        }
    }

    /// Drive p from a Norton source and clamp g. The remaining rows belong
    /// to the device, including any private branch current unknowns.
    fn stamp(&mut self, gate: f64, conductance: f64, current: f64) -> (Vec<Vec<f64>>, Vec<f64>) {
        let mut a = vec![vec![0.; self.size]; self.size];
        let mut b = vec![0.; self.size];
        let mut point = b.clone();
        point[1] = gate;
        a[0][0] = conductance;
        b[0] = current;
        a[1][1] = 1.;
        b[1] = gate;
        self.device
            .try_stamp(&point, |r, c, v| a[r][c] += v, |r, v| b[r] += v)
            .unwrap();
        (a, b)
    }

    fn pullup(&mut self, gate: f64) -> Vec<f64> {
        let (a, b) = self.stamp(gate, 1e-3, 5e-3);
        solve(a, b)
    }

    fn accepted_kind(&self) -> f64 {
        let checkpoint = self.device.checkpoint_state().unwrap();
        checkpoint.accepted.variables[self.switches[0]]
    }
}

fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-9,
        "got {actual}, expected {expected}"
    );
}

#[test]
fn physical_flow_scales_ignore_shorts_and_switched_off_branch_unknowns() {
    use rspice_veriloga::vm::VerilogAEvaluationMode::{NewtonLimited, StaticDaeProbe};
    let mut circuit = Circuit::new("if (V(g)>0.5) V(p) <+ 0; else I(p) <+ 0.125;");
    assert_eq!(circuit.size, 3);
    circuit.device.set_multiplicity(4.0);
    for mode in [NewtonLimited, StaticDaeProbe] {
        for (gate, expected) in [(1., 8.), (0., 0.5)] {
            let mut peak = 0.0_f64;
            circuit
                .device
                .try_stamp_observing_currents(
                    &[0., gate, -2.],
                    |_, _, _| {},
                    |_, _| {},
                    mode,
                    Some(&mut |node, current| {
                        assert_eq!(node, 1);
                        peak = peak.max(current);
                    }),
                )
                .unwrap();
            assert_eq!(peak, expected, "gate {gate} in {mode:?}");
        }
    }
    for body in ["I(p,g) <+ 2;", "V(p,g) <+ 0;"] {
        let mut device = Circuit::with_nodes(body, &[1, 1]).device;
        device
            .try_stamp_observing_currents(
                &[0., 0., 3.],
                |_, _, _| {},
                |_, _| {},
                NewtonLimited,
                Some(&mut |_, current| assert_eq!(current, 0., "{body}")),
            )
            .unwrap();
    }
}

#[test]
fn branch_matrix_matches_external_load() {
    for body in [
        "if(V(g)>0.5)V(p)<+0;",
        "if(V(g)>0.5)V(p)<+0;else I(p)<+0;",
        "for(i=0;i<V(g);i=i+1)V(p)<+0;",
    ] {
        let mut circuit = Circuit::new(body);
        assert_eq!(circuit.switches.len(), 1, "{body}");
        assert_eq!(circuit.size, 3);
        for gate in [0., 1., 0.] {
            let (a, b) = circuit.stamp(gate, 1e-3, 5e-3);
            // The anonymous branch's canonical direction is ground to p.
            close(a[0][2], -gate);
            close(a[2][0], -gate);
            close(a[2][2], 1. - gate);
            let solved = solve(a, b);
            close(solved[0], 5. * (1. - gate));
            close(-solved[2], 5e-3 * gate);
        }
    }
    for prefix in ["", "for(i=0;i<1;i=i+1)", "for(i=0;i<n;i=i+1)"] {
        let body = format!("{prefix} begin V(a)<+2*I(a); V(b)<+3*I(b); end");
        let mut circuit = Circuit::new(&body);
        assert_eq!(circuit.size, 4, "{body}");
        let (a, b) = circuit.stamp(0., 0., 1.);
        for (row, resistance) in [(2, 2.), (3, 3.)] {
            close(a[0][row], 1.);
            close(a[row][0], 1.);
            close(a[row][row], -resistance);
            close(a[row][5 - row], 0.);
        }
        let solved = solve(a, b);
        close(solved[0], 1.2);
        close(solved[2], 0.6);
        close(solved[3], 0.4);
    }
}

#[test]
fn loop_write_flags_follow_execution_instead_of_the_sum() {
    let mut parameter = Circuit::new("for(i=0;i<n;i=i+1) V(p)<+0;");
    for (count, expected) in [(0., 5.), (1., 0.), (2., 0.), (0., 5.)] {
        assert!(parameter.device.set_parameter("n", count));
        parameter.device.try_resolve_parameter_defaults().unwrap();
        close(parameter.pullup(0.)[0], expected);
    }
    for (body, expected) in [
        ("for(i=0;i<V(g);i=i+1) V(a)<+1;", [5., 1., 2.]),
        ("for(i=0;i<n;i=i+1) if(V(g)>0.5) V(a)<+0;", [5., 0., 0.]),
        ("for(i=0;i<V(g);i=i+1) V(a)<+i==0 ? 1 : -1;", [5., 1., 0.]),
        ("i=0; while(i<V(g)) begin V(a)<+1; i=i+1; end", [5., 1., 2.]),
        (
            "for(i=0;i<V(g);i=i+1) for(j=0;j<n;j=j+1) if(i==0) V(a)<+2;",
            [5., 2., 2.],
        ),
        ("V(a)<+1; for(i=0;i<V(g);i=i+1) I(a)<+1e-3;", [1., 4., 3.]),
        ("I(a)<+1e-3; for(i=0;i<V(g);i=i+1) V(a)<+1;", [4., 1., 2.]),
        ("V(a)<+1; for(i=0;i<V(g);i=i+1) V(a)<+1;", [1., 2., 3.]),
    ] {
        let mut circuit = Circuit::new(body);
        for n in [0, 1, 0, 2, 1, 0] {
            let sample = circuit.pullup(n as f64);
            assert!(
                (sample[0] - expected[n]).abs() < 1e-9,
                "{body}, {n}: {sample:?}"
            );
            // Reject the double pass. Its sum and written flag must both
            // disappear on retry, independent of the accepted kind.
            if n != 2 {
                circuit.device.try_advance_state().unwrap();
            }
        }
    }
    let mut circuit = Circuit::new(
        "for(i=0;i<V(g);i=i+1)
        if(i==0) V(a)<+2*I(a); else V(b)<+3*I(b);",
    );
    for (gate, conductance) in [(0., 0.), (1., 0.5), (2., 5. / 6.), (0., 0.)] {
        close(circuit.pullup(gate)[0], 5e-3 / (1e-3 + conductance));
    }
}

#[test]
fn loop_targets_and_probes_share_identity_and_orientation() {
    // Also check a live bound and a while loop, swapping statement order.
    for (prefix, step) in [
        ("", ""),
        ("for(i=0;i<1;i=i+1)", ""),
        ("for(i=0;i<n;i=i+1)", ""),
        ("for(i=0;i<V(g);i=i+1)", ""),
        ("i=0; while(i<n)", "i=i+1;"),
        ("for(i=0;i<n;i=i+1) for(j=0;j<n;j=j+1)", ""),
    ] {
        for (left, right, voltage) in [
            ("V(a)<+2*I(a);", "V(b)<+3*I(b);", 1.2),
            ("V(a)<+2*I(a);", "V(p)<+3*I(p);", 1.2),
            ("V(a)<+2*I(a);", "I(b)<+V(b)/3;", 1.2),
            ("V(p)<+2*I(p);", "V(0,p)<+3*I(0,p);", 5.),
        ] {
            for (first, second) in [(left, right), (right, left)] {
                let body = format!("{prefix} begin {first} {second} {step} end");
                let mut circuit = Circuit::new(&body);
                let (a, b) = circuit.stamp(1., 0., 1.);
                let solved = solve(a, b);
                assert!((solved[0] - voltage).abs() < 1e-9, "{body}: {solved:?}");
            }
        }
    }
}

#[test]
fn branch_guard_retains_source_order_and_skips_invalid_arithmetic() {
    for (body, off, on, switches) in [
        ("if(V(g)>0.5) V(a)<+ln(V(g))+2;", 5., 2., 1),
        ("if(V(g)>0.5) V(a)<+0; else I(a)<+1e-3;", 4., 0., 1),
        ("if(V(g)>0.5) V(a)<+0; if(V(g)>0.8) V(a)<+0;", 5., 0., 1),
        ("if(abs(V(g))>0.5) V(a)<+2;", 5., 2., 1),
        ("k=V(g); if(k) begin k=0; V(a)<+2; end else k=1;", 5., 2., 1),
        (
            "if (V(g)>0) if(V(p)>-1) V(a)<+2; if(V(g)>0.5) V(a)<+1;",
            5.,
            3.,
            1,
        ),
        ("V(a)<+2; if(V(g)>0.5) V(a)<+1;", 2., 3., 0),
        ("if(V(g)>0.5) V(a)<+1; else V(a)<+2;", 2., 1., 0),
        ("if(n==1) V(a)<+3;", 3., 3., 0),
        ("if(n==0) V(a)<+3;", 5., 5., 0),
        ("i=n; j=i; i=V(g); if(j==2) V(a)<+0;", 5., 5., 0),
        ("i=n; j=i; i=V(g); if(j==1) V(a)<+0;", 0., 0., 0),
        ("k=n; if(k==2) V(a)<+2; k=V(g);", 5., 5., 0),
        ("k=V(g); if(k>0) V(a)<+2; k=n;", 5., 2., 1),
        ("k=n; k=V(g); if(k>0) V(a)<+2;", 5., 2., 1),
        ("k=V(g); k=n; if(k==2) V(a)<+2;", 5., 5., 0),
        ("if(ddt(n)>0) V(a)<+2;", 5., 5., 1),
        ("if($simparam(\"gmin\",0)>1) V(a)<+2;", 5., 5., 1),
        ("if(sqrt(n)>1) V(a)<+2;", 5., 5., 0),
        (
            "if(V(g)>0.5) V(a)<+2; I(a)<+1e-3; if(V(g)>0.5) V(a)<+1;",
            4.,
            1.,
            1,
        ),
    ] {
        let mut circuit = Circuit::new(body);
        assert_eq!(circuit.switches.len(), switches, "{body}");
        close(circuit.pullup(0.)[0], off);
        close(circuit.pullup(1.)[0], on);
    }
}

#[test]
fn branch_guards_follow_solver_phase_and_held_event_state() {
    use rspice_veriloga_runtime::AnalogAnalysisPhase::{Equilibrium, Point};

    let mut phase = Circuit::new("if(analysis(\"static\")) V(a)<+1;");
    assert!(phase.switches.is_empty());
    phase
        .device
        .try_begin_analysis_in_phase(2, Equilibrium)
        .unwrap();
    close(phase.pullup(0.)[0], 1.);
    phase.device.try_set_analysis_phase(Point).unwrap();
    close(phase.pullup(0.)[0], 5.);

    let mut held = Circuit::new("@(initial_step) k=V(g); if(k>0.5) V(a)<+1;");
    for gate in [1., 0.] {
        held.device.try_begin_analysis(2).unwrap();
        held.device.try_set_analysis_step(true, false).unwrap();
        let expected = if gate == 1. { 1. } else { 5. };
        close(held.pullup(gate)[0], expected);
        held.device.try_advance_state().unwrap();
        held.device.try_set_analysis_step(false, false).unwrap();
        close(held.pullup(1. - gate)[0], expected);
    }
}

#[test]
fn checkpoint_rejects_equal_size_solver_rebindings_and_different_multiplicity() {
    let make = || Circuit::new("V(a)<+V(g);").device;
    let original = make().checkpoint_state().unwrap();
    let mut device = make();
    device.validate_checkpoint_state(&original).unwrap();
    device.set_branch_current_indices(&[4]);
    assert!(device.validate_checkpoint_state(&original).is_err());
    device.set_branch_current_indices(&[3]);
    device.validate_checkpoint_state(&original).unwrap();
    device.set_multiplicity(2.0);
    assert!(device.validate_checkpoint_state(&original).is_err());
    device.set_multiplicity(1.0);
    device.validate_checkpoint_state(&original).unwrap();
}

#[test]
fn checkpoint_binds_to_resolved_layout_even_with_unchanged_source_digest() {
    let source = "discipline tiny; potential Voltage; flow Current;
        flow.abstol=1e-20; enddiscipline
        module x(p); inout p; tiny p,mid; parameter real g=1.0;
        analog begin I(p,mid)<+g*V(p,mid); I(mid)<+V(mid); end endmodule";
    let report = VerilogACompiler::default()
        .compile_runtime(source, None)
        .unwrap();
    let model = report.model;
    let make = |model| {
        // Native images check the canonical artifact at load time. Raw
        // bytecode must also reject reuse at the checkpoint boundary.
        let mut d = if cfg!(any(
            feature = "native",
            all(target_arch = "wasm32", feature = "wasm-jit")
        )) {
            VerilogADevice::try_new_with_canonical_ir("X1", model, &report.canonical_ir, &[1])?
        } else {
            VerilogADevice::try_new("X1", model, &[1])?
        };
        d.try_set_internal_node_indices(&[2])?;
        Ok(d)
    };
    let image = make(model.clone()).unwrap().checkpoint_state().unwrap();
    let mut device = make(model.clone()).unwrap();
    device.validate_checkpoint_state(&image).unwrap();
    device.set_internal_node_indices(&[3]);
    assert!(device.validate_checkpoint_state(&image).is_err());
    let reject = |changed| {
        assert!(
            make(changed)
                .and_then(|d| d.validate_checkpoint_state(&image))
                .is_err()
        )
    };
    let mut changed = model.clone();
    changed.node_tolerances[0].1.flow = Some(1e-22);
    reject(changed);
    let mut changed = model.clone();
    changed.terminal_names[0] = "P".into();
    reject(changed);
    let mut changed = model;
    changed.parameters[0].is_integer = true;
    reject(changed);
}

#[test]
fn branch_retry_and_checkpoint_restore_the_accepted_kind() {
    let mut circuit = Circuit::new("if(V(g)>0.5) V(a)<+0;");
    let kind = circuit.switches[0];
    close(circuit.pullup(0.)[0], 5.);
    circuit.device.try_advance_state().unwrap();
    let open = circuit.device.checkpoint_state().unwrap();
    assert_eq!(open.accepted.variables[kind], 0.);
    for _ in 0..2 {
        let closed = circuit.pullup(1.);
        close(closed[0], 0.);
        close(closed[2], 5e-3);
        // Reject the trial and retry at an earlier, open point.
        assert_eq!(circuit.accepted_kind(), 0.);
        close(circuit.pullup(0.)[0], 5.);
    }
    close(circuit.pullup(1.)[0], 0.);
    circuit.device.try_advance_state().unwrap();
    assert_eq!(circuit.accepted_kind(), 1.);
    circuit.device.validate_checkpoint_state(&open).unwrap();
    circuit.device.apply_validated_checkpoint_state(&open);
    close(circuit.pullup(0.)[0], 5.);
    assert_eq!(circuit.accepted_kind(), 0.);
}

// The current and charge laws are independent. Analytic signs are for
// terminal currents entering D, G and S respectively. All three nodes are
// unknowns, so an omitted return stamp cannot disappear into ground.
const CHANNEL: &str = r#"
module channel(d,g,s);
    inout d,g,s; electrical d,g,s;
    parameter real width=1 from (0:inf), conducting=1;
    parameter real weight[0:2]='{0.125,0.375,0.5};
    genvar k;
    real w,vgs,vds;
    analog function real overdrive;
        input x; real x;
        begin overdrive = (x > 0.5) ? x-0.5 : 0; end
    endfunction
    analog begin
        w=0;
        for(k=0;k<3;k=k+1) w=w+width*weight[k];
        vgs=V(g,s); vds=V(d,s);
        I(d,s)<+conducting*w*(300/$temperature)*(2e-4*vds+3e-3*overdrive(vgs)*tanh(vds));
        I(g,s)<+conducting*w*2e-8*(limexp(2*vgs)-1);
        I(d,s)<+ddt(w*0.75e-12*vds);
        I(g,d)<+ddt(w*0.25e-12*V(g,d));
        I(g,s)<+ddt(w*(2e-12+1e-12*vgs*vgs)*vgs);
    end
endmodule
"#;

fn terminals(d: &mut VerilogADevice, v: [f64; 3], transient: bool) -> ([f64; 3], [[f64; 3]; 3]) {
    use rspice_veriloga::vm::VerilogAEvaluationMode as Mode;
    let mut jac = [[0.; 3]; 3];
    let mut rhs = [0.; 3];
    d.try_stamp_with_mode(
        &v,
        |r, c, g| jac[r][c] += g,
        |r, b| rhs[r] += b,
        if transient {
            Mode::NewtonLimited
        } else {
            Mode::StaticProbe
        },
    )
    .unwrap();
    let current = std::array::from_fn(|r| {
        jac[r].into_iter().zip(v).map(|(g, v)| g * v).sum::<f64>() - rhs[r]
    });
    (current, jac)
}

#[test]
fn three_terminal_dc_and_complex_stamps_track_temperature_scale_and_threshold() {
    let fixture = support::DeviceFixture::compile(CHANNEL);
    let check = |quantity: &str, actual: f64, target: f64, floor: f64| {
        let error = (actual - target).abs();
        assert!(
            error <= floor + 2e-12 * target.abs(),
            "{quantity}: {actual:e} vs {target:e}, absolute error {error:e}"
        );
    };
    for (width, m) in [(0.25, 1.), (2., 3.)] {
        let w = width * m;
        let mut d = fixture.device("M", &[1, 2, 3]);
        assert!(d.set_parameter("width", width));
        d.set_multiplicity(m);
        for temp in [233.15, 300., 398.15] {
            d.set_temperature(temp);
            for vds in [-0.25f64, 0., 1e-12, 0.75] {
                for vgs in [0., 0.5 - 1. / 65536., 0.5, 0.5 + 1. / 65536., 1.] {
                    let v = [vds + 0.125, vgs + 0.125, 0.125];
                    let scale = w * 300. / temp;
                    let over = (vgs - 0.5f64).max(0.);
                    let sat = vds.tanh();
                    let id = scale * (2e-4 * vds + 3e-3 * sat * over);
                    let ig = 2e-8 * w * (2. * vgs).exp_m1();
                    let gds = scale * (2e-4 + 3e-3 * over * (1. - sat * sat));
                    let gm = if vgs > 0.5 { scale * 3e-3 * sat } else { 0. };
                    let gg = 4e-8 * w * (2. * vgs).exp();
                    let conductance = [
                        [gds, gm, -gds - gm],
                        [0., gg, -gg],
                        [-gds, -gm - gg, gds + gm + gg],
                    ];
                    let cgs = 2. + 3. * vgs * vgs;
                    let capacitance = [
                        [1., -0.25, -0.75],
                        [-0.25, cgs + 0.25, -cgs],
                        [-0.75, -cgs, cgs + 0.75],
                    ];
                    d.set_analysis_type(0);
                    let (currents, jac) = terminals(&mut d, v, false);
                    check("KCL (A)", currents.iter().sum(), 0., 2e-17);
                    for (actual, expected) in currents.into_iter().zip([id, ig, -id - ig]) {
                        check("terminal current (A)", actual, expected, 2e-17);
                    }
                    for freq in [1., 1.23e6, 9.7e9] {
                        d.set_analysis_type(1);
                        let mut y = [[(0., 0.); 3]; 3];
                        d.try_stamp_small_signal_complex(&v, freq, |r, c, re, im| {
                            y[r][c].0 += re;
                            y[r][c].1 += im;
                        })
                        .unwrap();
                        for r in 0..3 {
                            for c in 0..3 {
                                check("DC tangent (S)", jac[r][c], conductance[r][c], 2e-17);
                                check("AC conductance (S)", y[r][c].0, conductance[r][c], 2e-17);
                                check(
                                    "AC capacitance (F)",
                                    y[r][c].1 / (std::f64::consts::TAU * freq),
                                    w * 1e-12 * capacitance[r][c],
                                    2e-26,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn nonlinear_port_charge_and_work_balance_on_successive_grids() {
    let fixture = support::DeviceFixture::compile(CHANNEL);
    for n in [16, 64, 256] {
        let mut d = fixture.device("C", &[1, 2, 3]);
        assert!(d.set_parameter("conducting", 0.));
        d.set_multiplicity(2.);
        d.try_begin_analysis(2).unwrap();
        let mut charge = [0.; 3];
        let mut work = 0.;
        let h = 1. / n as f64;
        for j in 0..=n {
            let t = j as f64 * h;
            d.set_time(t);
            d.set_timestep(if j == 0 { 0. } else { h });
            let (current, _) = terminals(&mut d, [0.5 * t, t, 0.], true);
            assert!(current.iter().sum::<f64>().abs() < 5e-23);
            if j != 0 {
                for r in 0..3 {
                    charge[r] += h * current[r];
                }
                work += h * (t - 0.5 * h) * (0.5 * current[0] + current[1]);
            }
            d.advance_state();
        }
        let unit = 2e-12;
        for (q, expected) in charge.into_iter().zip([0.25, 3.125, -3.375]) {
            assert!(
                (q - unit * expected).abs() < 5e-23,
                "n={n}: {q:e} vs {expected} pC per copy"
            );
        }
        // Integral v dQ = 1.875 pJ per copy. Midpoint work on the
        // cubic gate charge contributes the sole error, -h²/4 pJ.
        let expected = unit * (1.875 - 0.25 * h * h);
        assert!(
            (work - expected).abs() < 5e-23,
            "n={n}: {work:e} vs {expected:e} J"
        );
    }
}
