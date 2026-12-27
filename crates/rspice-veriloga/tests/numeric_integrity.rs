#[path = "support/derivative_cases.rs"]
mod derivative_cases;
mod support;

use rspice_veriloga::vm::VmError;
use support::DeviceFixture;

#[test]
fn switched_sources_retain_the_last_kind_and_expose_the_solved_current() {
    for (body, conductance) in [
        ("if (mode) V(p)<+2*I(p); else I(p)<+3*V(p);", 3.0),
        ("if (!mode) V(p)<+2*I(p); else I(p)<+3*V(p);", 0.5),
        ("if (V(p)>0) V(p)<+2*I(p); else I(p)<+3*V(p);", 0.5),
        ("if (V(p)<0) V(p)<+2*I(p); else I(p)<+3*V(p);", 3.0),
        (
            "if (mode>0) V(p)<+2*I(p); else if(mode<0) I(p)<+3*V(p);",
            0.0,
        ),
        (
            "value=gain; V(p)<+value*I(p); value=5; I(p)<+value*V(p); value=3; V(p)<+value*I(p);",
            1.0 / 3.0,
        ),
        ("I(p)<+5*V(p); for(j=0;j<2;j=j+1) V(p)<+gain*I(p);", 0.25),
        (
            "V(p)<+2*I(p); I(p)<+5*V(p); V(p)<+3*I(p); V(p)<+4*I(p);",
            1.0 / 7.0,
        ),
        (
            "I(p)<+2*V(p); V(p)<+3*I(p); I(p)<+4*V(p); I(p)<+5*V(p);",
            9.0,
        ),
        (
            "V(0,p)<+2*I(0,p); I(p)<+5*V(p); V(0,p)<+3*I(0,p); V(p)<+4*I(p);",
            1.0 / 7.0,
        ),
    ] {
        let source = format!(
            "module switched(p,q); inout p,q; electrical p,q; parameter integer mode=0; localparam real gain=mode+2; real value; integer j; analog begin I(q)<+I(p); {body} end endmodule"
        );
        let fixture = DeviceFixture::compile(&source);
        let internal_end = 2 + fixture.internal_nodes;
        let dimension = internal_end + fixture.branch_sources.len();
        let mut device = fixture.device("SWITCHED", &[1, 2]);
        device.set_internal_node_indices(&(3..=internal_end).collect::<Vec<_>>());
        device.set_branch_current_indices(&((internal_end + 1)..=dimension).collect::<Vec<_>>());
        let mut matrix = vec![vec![0.0; dimension]; dimension];
        let mut rhs = vec![0.0; dimension];
        let mut bias = vec![0.0; dimension];
        bias[0] = 1.0;
        device
            .try_stamp(&bias, |r, c, v| matrix[r][c] += v, |r, v| rhs[r] += v)
            .unwrap();
        for pivot in (2..dimension).rev() {
            assert!(matrix[pivot][pivot].abs() > 0.1, "{body}: {matrix:?}");
            let (rows, tail) = matrix.split_at_mut(pivot);
            for (row, coefficients) in rows.iter_mut().enumerate() {
                let factor = coefficients[pivot] / tail[0][pivot];
                for (value, pivot_value) in coefficients[..pivot].iter_mut().zip(&tail[0][..pivot])
                {
                    *value -= factor * pivot_value;
                }
                rhs[row] -= factor * rhs[pivot];
            }
        }
        for row in [0, 1] {
            assert!(
                (matrix[row][0] - conductance).abs() < 1e-12,
                "{body}: row {row}, expected {conductance}, matrix={matrix:?}"
            );
        }
        assert!(
            rhs.iter().all(|value| value.abs() < 1e-12),
            "{body}: {rhs:?}"
        );
    }
}

#[test]
fn switch_branches_preserve_complex_admittance_after_source_replacement() {
    use num_complex::Complex64;
    for potential in [false, true] {
        let source = if potential {
            "I(p)<+3*V(p)+ddt(2*V(p)); V(p)<+2*I(p)+ddt(4*I(p));"
        } else {
            "V(p)<+2*I(p)+ddt(4*I(p)); I(p)<+3*V(p)+ddt(2*V(p));"
        };
        let fixture = DeviceFixture::compile(&format!(
            "module switched(p); inout p; electrical p; analog begin {source} end endmodule"
        ));
        let mut device = fixture.device("AC_SWITCH", &[1]);
        device.set_internal_node_indices(&[2]);
        device.try_begin_analysis(1).unwrap();
        for omega in [0.0, 0.25, 2.0] {
            let mut matrix = [[Complex64::default(); 2]; 2];
            device
                .try_stamp_small_signal_complex(
                    &[1.0, 0.0],
                    omega / std::f64::consts::TAU,
                    |r, c, re, im| matrix[r][c] += Complex64::new(re, im),
                )
                .unwrap();
            let admittance = matrix[0][0] - matrix[0][1] * matrix[1][0] / matrix[1][1];
            let expected = if potential {
                Complex64::new(2.0, 4.0 * omega).inv()
            } else {
                Complex64::new(3.0, 2.0 * omega)
            };
            assert!(
                (admittance - expected).norm() < 1e-12,
                "{source}: omega={omega}, Y={admittance}, expected {expected}, matrix={matrix:?}"
            );
        }
    }
}

#[test]
fn hierarchical_switch_branches_preserve_localparams_and_independent_named_sources() {
    for (branch, declaration) in [("p,n", ""), ("sense", "branch(p,n) sense;")] {
        let source=format!("module child(p,n,q); inout p,n,q; electrical p,n,q; parameter real gain=1; localparam real resistance=2*gain; {declaration}
            analog begin I(q,n)<+I({branch}); I({branch})<+7*V(p,n); V({branch})<+resistance*I({branch}); end endmodule
            module top(p,n,q,r); inout p,n,q,r; electrical p,n,q,r;
            child #(.gain(1)) a(p,n,q); child #(.gain(2)) b(p,n,r); endmodule");
        assert_hierarchy_gains(&source, [0.75, 0.5, 0.25]);
    }
}

#[test]
fn overwritten_switch_contributions_still_validate_their_executed_rhs() {
    let fixture = DeviceFixture::compile(
        "module switched(p); inout p; electrical p; analog begin I(p)<+ln(V(p)); V(p)<+I(p); end endmodule",
    );
    let dimension = 1 + fixture.internal_nodes + fixture.branch_sources.len();
    let mut device = fixture.device("SWITCHED", &[1]);
    device.set_internal_node_indices(&(2..=(1 + fixture.internal_nodes)).collect::<Vec<_>>());
    device.set_branch_current_indices(
        &((2 + fixture.internal_nodes)..=dimension).collect::<Vec<_>>(),
    );
    let mut bias = vec![0.0; dimension];
    bias[0] = -1.0;
    assert!(
        device.try_stamp(&bias, |_, _, _| {}, |_, _| {}).is_err(),
        "changing source kind must not erase a domain error in an executed contribution"
    );
}

#[test]
fn declared_ground_preserves_reference_topology_and_conductance() {
    for (declarations, body) in [
        ("electrical p,g; ground g;", "I(p,g)<+0.5*V(p,g);"),
        ("ground g; electrical p,g;", "I(p,g)<+0.5*V(p,g);"),
        ("electrical p; ground electrical g;", "I(p,g)<+0.5*V(p,g);"),
        ("thermal p,g; ground g;", "Pwr(p,g)<+0.5*Temp(p,g);"),
        (
            "thermal p; ground electrical g; branch(g,p) heat;",
            "Pwr(heat)<+0.5*Temp(heat);",
        ),
    ] {
        assert_potential_conductance(
            &format!(
                "module parallel(p); inout p; {declarations} analog begin {body} end endmodule"
            ),
            0,
            0.5,
        );
    }
    assert_potential_conductance(
        "module resistor(p,n); inout p,n; electrical p,n; analog I(p,n)<+0.5*V(p,n); endmodule
         module parallel(p); inout p; electrical p,g; ground g; resistor r(p,g); endmodule",
        0,
        0.5,
    );
}

#[test]
fn potential_sources_preserve_named_and_instance_branch_identity() {
    for (declarations, body, branches, conductance) in [
        (
            "branch(p) a,b;",
            "V(a)<+2*I(a); V(b)<+3*I(b);",
            2,
            5.0 / 6.0,
        ),
        ("branch(p) a;", "V(a)<+2*I(a); V(p)<+3*I(p);", 2, 5.0 / 6.0),
        (
            "ground g; branch(p) a; branch(g,p) b;",
            "V(a)<+2*I(a); V(b)<+3*I(b);",
            2,
            5.0 / 6.0,
        ),
        (
            "branch(p) a,b;",
            "V(a)<+2*I(a)+I(b); V(b)<+I(a)+3*I(b);",
            2,
            0.6,
        ),
        ("branch(p) a;", "V(a)<+2*I(a); V(a)<+3*I(a);", 1, 0.2),
        ("ground g;", "V(p)<+2*I(p); V(g,p)<+3*I(g,p);", 1, 0.2),
        (
            "ground g; parameter integer enabled=1;",
            "V(p)<+2*I(p); if(enabled) V(g,p)<+3*I(g,p);",
            1,
            0.2,
        ),
        (
            "ground g; parameter integer enabled=0;",
            "V(p)<+2*I(p); if(enabled) V(g,p)<+3*I(g,p);",
            1,
            0.5,
        ),
        (
            "branch(p) a,b;",
            "V(a)<+2*I(a); V(b)<+2*I(b)+I(<p>)-I(a);",
            2,
            5.0 / 6.0,
        ),
        (
            "branch(p) a,b;",
            "V(a): V(p)==2*I(a); V(b): V(p)==3*I(b);",
            2,
            5.0 / 6.0,
        ),
        (
            "branch(p) a,b;",
            "V(a)<+I(a)+ddx(I(a)*I(b),I(b)); V(b)<+3*I(b)+ddx(I(a)*I(a),I(b));",
            2,
            5.0 / 6.0,
        ),
    ] {
        assert_potential_conductance(
            &format!(
                "module parallel(p); inout p; electrical p; {declarations} analog begin {body} end endmodule"
            ),
            branches,
            conductance,
        );
    }
    assert_potential_conductance(
        "module resistor(p); inout p; electrical p; parameter real r=2; analog V(p)<+r*I(p); endmodule
         module parallel(p); inout p; electrical p; resistor #(.r(2)) a(p); resistor #(.r(3)) b(p); endmodule",
        2,
        5.0 / 6.0,
    );
}

fn assert_potential_conductance(source: &str, branches: usize, conductance: f64) {
    let report = rspice_veriloga::VerilogACompiler::default()
        .compile_runtime(source, Some("parallel"))
        .unwrap();
    let fixture = DeviceFixture {
        model: report.model,
        canonical_ir: report.canonical_ir,
    };
    assert_eq!(fixture.branch_sources.len(), branches, "{source}");
    assert_eq!(fixture.internal_nodes, 0, "{source}");
    let dimension = 1 + branches;
    let mut device = fixture.device("PARALLEL", &[1]);
    device.set_branch_current_indices(&(2..=dimension).collect::<Vec<_>>());
    let mut matrix = vec![vec![0.0; dimension]; dimension];
    let mut rhs = vec![0.0; dimension];
    let mut bias = vec![0.0; dimension];
    bias[0] = 1.0;
    device
        .try_stamp(&bias, |r, c, v| matrix[r][c] += v, |r, v| rhs[r] += v)
        .unwrap();
    for pivot in (1..dimension).rev() {
        let (rows, tail) = matrix.split_at_mut(pivot);
        let pivot_row = &tail[0];
        assert!(pivot_row[pivot].abs() > 0.1, "{source}: {pivot_row:?}");
        for (row, coefficients) in rows.iter_mut().enumerate() {
            let factor = coefficients[pivot] / pivot_row[pivot];
            for (value, pivot_value) in coefficients[..pivot].iter_mut().zip(&pivot_row[..pivot]) {
                *value -= factor * pivot_value;
            }
            rhs[row] -= factor * rhs[pivot];
        }
    }
    assert!(
        (matrix[0][0] - conductance).abs() < 1e-12,
        "{source}: {matrix:?}"
    );
    assert!(rhs.iter().all(|v| v.abs() < 1e-12), "{source}: {rhs:?}");
}

#[test]
fn flow_probes_preserve_simultaneous_equations_and_jacobians() {
    for (declarations, body, expected_pp, expected_qp) in [
        ("", "I(p,n)<+2*V(p,n); I(q,n)<+3*I(p,n);", 2.0, 6.0),
        ("", "I(p,n)<+2*V(p,n); I(q,n)<+3*I(<p>);", 2.0, 6.0),
        ("", "I(p,n)<+2*V(p,n); I(q,n)<+3*I(<n>);", 2.0, -1.5),
        (
            "",
            "I(p,n)<+V(p,n)+0.1*I(q,n); I(q,n)<+0.2*I(p,n);",
            1.0 / 0.98,
            0.2 / 0.98,
        ),
        (
            "parameter integer enabled=0;",
            "if(enabled) I(p,n)<+10*V(p,n); I(p,n)<+2*V(p,n); I(q,n)<+3*I(p,n);",
            2.0,
            6.0,
        ),
        (
            "parameter integer enabled=1;",
            "if(enabled) I(p,n)<+10*V(p,n); I(p,n)<+2*V(p,n); I(q,n)<+3*I(p,n);",
            12.0,
            36.0,
        ),
        ("", "I(q,n)<+3*I(p,n); I(p,n)<+2*V(p,n);", 2.0, 6.0),
        ("", "I(p,n)<+V(p,n); I(p,n)<+0.1*I(p,n);", 1.0 / 0.9, 0.0),
        (
            "",
            "I(p,n)<+V(p,n); I(p,n)<+2*V(p,n); I(q,n)<+3*I(p,n);",
            3.0,
            9.0,
        ),
        ("", "I(p,n)<+2*V(p,n); I(q,n)<+3*I(n,p);", 2.0, -6.0),
        (
            "",
            "I(p,n)<+2*V(p,n); I(q,n)<+ddx(I(p,n)*I(p,n),I(p,n));",
            2.0,
            4.0,
        ),
        (
            "",
            "I(p,n)<+2*V(p,n); I(q,n)<+ddx(I(p,n)*I(p,n),I(n,p));",
            2.0,
            -4.0,
        ),
        (
            "branch (p,n) a,b;",
            "I(a)<+2*V(p,n); I(b)<+5*V(p,n); I(q,n)<+3*I(a)-I(b);",
            7.0,
            1.0,
        ),
    ] {
        let fixture = DeviceFixture::compile(&format!(
            "module probes(p,n,q); inout p,n,q; electrical p,n,q; {declarations} analog begin {body} end endmodule"
        ));
        assert!(!fixture.model.internal_state_nodes.is_empty(), "{body}");
        let mut device = fixture.device("PROBES", &[1, 0, 2]);
        let dimension = 2 + fixture.model.internal_nodes;
        device.set_internal_node_indices(&(3..=dimension).collect::<Vec<_>>());
        let mut matrix = vec![vec![0.0; dimension]; dimension];
        let mut rhs = vec![0.0; dimension];
        let mut bias = vec![0.0; dimension];
        bias[0] = 1.0;
        device
            .try_stamp(
                &bias,
                |r, c, value| matrix[r][c] += value,
                |r, value| rhs[r] += value,
            )
            .unwrap();
        // Eliminate the private current unknowns to compare the resulting
        // electrical Jacobian with the analytic source equations.
        for pivot in (2..dimension).rev() {
            assert!(matrix[pivot][pivot].abs() > 0.1, "{body}: {matrix:?}");
            let (rows, tail) = matrix.split_at_mut(pivot);
            let pivot_row = &tail[0];
            for (row, coefficients) in rows.iter_mut().enumerate() {
                let factor = coefficients[pivot] / pivot_row[pivot];
                for (value, pivot_value) in
                    coefficients[..pivot].iter_mut().zip(&pivot_row[..pivot])
                {
                    *value -= factor * pivot_value;
                }
                rhs[row] -= factor * rhs[pivot];
            }
        }
        assert!(
            (matrix[0][0] - expected_pp).abs() < 1e-12,
            "{body}: {matrix:?}"
        );
        assert!(
            (matrix[1][0] - expected_qp).abs() < 1e-12,
            "{body}: {matrix:?}"
        );
        assert!(
            rhs.iter().all(|value| value.abs() < 1e-12),
            "{body}: {rhs:?}"
        );
    }
}

#[test]
fn hierarchical_flow_probes_retain_each_instances_branch() {
    for (declaration, branch, probe, expected_q, expected_r) in [
        ("", "p,n", "I(p,n)", 3.0, 6.0),
        ("", "p,n", "I(<p>)", 3.0, 6.0),
        ("", "p,n", "I(n,p)", -3.0, -6.0),
        ("branch(p,n) sense;", "sense", "I(sense)", 3.0, 6.0),
        ("", "p,n", "ddx(I(p,n)*I(p,n),I(n,p))", -6.0, -12.0),
    ] {
        let source = format!(
            "module child(p,n,q); inout p,n,q; electrical p,n,q; parameter real gain=1; {declaration}
             analog begin if(gain>0) I({branch})<+gain*V(p,n); I(q,n)<+3*({probe}); end endmodule
             module top(p,n,q,r); inout p,n,q,r; electrical p,n,q,r;
             child #(.gain(1)) a(p,n,q); child #(.gain(2)) b(p,n,r); endmodule"
        );
        assert_hierarchy_gains(&source, [3.0, expected_q, expected_r]);
    }
}

fn assert_hierarchy_gains(source: &str, expected_gains: [f64; 3]) {
    let report = rspice_veriloga::VerilogACompiler::default()
        .compile_runtime(source, Some("top"))
        .unwrap();
    let fixture = DeviceFixture {
        model: report.model,
        canonical_ir: report.canonical_ir,
    };
    let dimension = 3 + fixture.model.internal_nodes;
    let mut device = fixture.device("HIERARCHY", &[1, 0, 2, 3]);
    device.set_internal_node_indices(&(4..=dimension).collect::<Vec<_>>());
    let mut matrix = vec![vec![0.0; dimension]; dimension];
    let mut rhs = vec![0.0; dimension];
    let mut bias = vec![0.0; dimension];
    bias[0] = 1.0;
    device
        .try_stamp(&bias, |r, c, v| matrix[r][c] += v, |r, v| rhs[r] += v)
        .unwrap();
    for pivot in (3..dimension).rev() {
        let (rows, tail) = matrix.split_at_mut(pivot);
        let pivot_row = &tail[0];
        assert!(pivot_row[pivot].abs() > 0.1);
        for (row, coefficients) in rows.iter_mut().enumerate() {
            let factor = coefficients[pivot] / pivot_row[pivot];
            for (value, pivot_value) in coefficients[..pivot].iter_mut().zip(&pivot_row[..pivot]) {
                *value -= factor * pivot_value;
            }
            rhs[row] -= factor * rhs[pivot];
        }
    }
    for (row, expected) in expected_gains.into_iter().enumerate() {
        assert!(
            (matrix[row][0] - expected).abs() < 1e-12,
            "{source}: row {row}, matrix={matrix:?}"
        );
    }
    assert!(
        rhs.iter().all(|value| value.abs() < 1e-12),
        "{source}: rhs={rhs:?}"
    );
}

#[test]
fn hierarchical_port_flows_include_children_and_preserve_boundary_identity() {
    for (port, q, r) in [("p", 3.0, 6.0), ("n", -0.75, -1.5)] {
        assert_hierarchy_gains(&format!(
            "module leaf(p,n); inout p,n; electrical p,n; parameter real gain=1; analog I(p,n)<+gain*V(p,n); endmodule
             module child(p,n,q); inout p,n,q; electrical p,n,q; parameter real gain=1;
             leaf #(.gain(gain)) inner(p,n); analog I(q,n)<+3*I(<{port}>); endmodule
             module top(p,n,q,r); inout p,n,q,r; electrical p,n,q,r;
             child #(.gain(1)) a(p,n,q); child #(.gain(2)) b(p,n,r); endmodule"
        ), [3.0, q, r]);
    }
    assert_hierarchy_gains(
        "module child(p,n,r); inout p,n,r; electrical p,n,r; analog begin I(p,n)<+2*V(p,n); I(r,n)<+3*I(p,n); end endmodule
         module top(p,n,q,r); inout p,n,q,r; electrical p,n,q,r; child a(p,n,r);
         analog begin I(p,n)<+4*V(p,n); I(q,n)<+I(p,n); end endmodule",
        [6.0, 4.0, 6.0],
    );
    // A child's distinct ports can connect to one parent net. The child's
    // port probe still measures its own boundary, while the parent's net
    // current sums the two equal and opposite branch endpoints to zero.
    assert_hierarchy_gains(
        "module child(p,n,q); inout p,n,q; electrical p,n,q; analog begin I(p,n)<+V(p); I(q)<+3*I(<p>); end endmodule
         module top(p,n,q,r); inout p,n,q,r; electrical p,n,q,r; child a(p,p,q); analog I(r)<+I(<p>); endmodule",
        [0.0, 3.0, 0.0],
    );
    // Unobserved sources also cancel without discarding their evaluation.
    assert_hierarchy_gains(
        "module child(p,n); inout p,n; electrical p,n; analog I(p,n)<+V(p); endmodule
         module top(p,n,q,r); inout p,n,q,r; electrical p,n,q,r; child a(p,p);
         analog begin I(q)<+V(p); I(r)<+I(<p>); end endmodule",
        [0.0, 1.0, 0.0],
    );
    for probe in ["3*I(<p>)", "3*V(driver)"] {
        assert_hierarchy_gains(
            &format!(
                "module child(p,n,q,driver); inout p,n,q,driver; electrical p,n,q,driver;
                 analog begin I(p,n)<+V(driver); I(q)<+{probe}; end endmodule
                 module top(p,n,q,r); inout p,n,q,r; electrical p,n,q,r;
                 child a(0,0,q,p); analog I(r)<+I(<p>); endmodule"
            ),
            [0.0, 3.0, 0.0],
        );
    }
    assert_hierarchy_gains(
        "module child(p,n,q); inout p,n,q; electrical p,n,q; analog I(q)<+V(p,n); endmodule
         module top(p,n,q,r); inout p,n,q,r; electrical p,n,q,r; child a(p,p,q); endmodule",
        [0.0, 0.0, 0.0],
    );
}

#[test]
fn tied_hierarchy_ports_preserve_cancelled_source_validation() {
    let report = rspice_veriloga::VerilogACompiler::default()
        .compile_runtime(
            "module child(p,n,driver); inout p,n,driver; electrical p,n,driver;
         analog I(p,n)<+1/(V(driver)-V(driver)); endmodule
         module top(p); inout p; electrical p; child a(0,0,p); endmodule",
            Some("top"),
        )
        .unwrap();
    let fixture = DeviceFixture {
        model: report.model,
        canonical_ir: report.canonical_ir,
    };
    assert_eq!(fixture.model.internal_state_nodes.len(), 1);
    let mut device = fixture.device("CANCELLED", &[1]);
    device.set_internal_node_indices(&[2]);
    assert!(
        device
            .try_stamp(&[1.0, 0.0], |_, _, _| {}, |_, _| {})
            .is_err()
    );
}

#[test]
fn hierarchy_keeps_source_free_flow_and_potential_probe_rejection() {
    let error = rspice_veriloga::VerilogACompiler::default().compile_runtime(
        "module child(p,n,q); inout p,n,q; electrical p,n,q; analog I(q,n)<+I(p,n)+V(p,n); endmodule
         module top(p,n,q); inout p,n,q; electrical p,n,q; child a(p,n,q); endmodule", Some("top")
    ).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cannot probe both flow and potential"),
        "{error}"
    );
}

#[test]
fn authored_sources_and_flow_probes_require_distinct_nets() {
    for body in [
        "I(p,p)<+1;",
        "V(p,p)<+1;",
        "I(q)<+I(p,p);",
        "I(q)<+I(g1);",
        "V(0)<+1;",
    ] {
        let error = rspice_veriloga::VerilogACompiler::default().compile_runtime(&format!(
            "module invalid(p,q); inout p,q; electrical p,q; ground g1,g2; analog begin {body} end endmodule"
        ), None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("branch endpoints must name distinct nets"),
            "{body}: {error}"
        );
    }
}

#[test]
fn coincident_potential_reads_retain_compact_model_compatibility() {
    let fixture = DeviceFixture::compile(
        "module compatible(p,q); inout p,q; electrical p,q; ground g1,g2;
         analog I(q)<+V(p,p)+V(g1,g2)+V(g1); endmodule",
    );
    let mut device = fixture.device("COMPATIBLE", &[1, 2]);
    assert_eq!(device.try_evaluate().unwrap(), vec![0.0]);
    let mut matrix = [[0.0; 2]; 2];
    let mut rhs = [0.0; 2];
    device
        .try_stamp(
            &[2.0, 0.0],
            |row, col, value| matrix[row][col] += value,
            |row, value| rhs[row] += value,
        )
        .unwrap();
    assert_eq!(matrix, [[0.0; 2]; 2]);
    assert_eq!(rhs, [0.0; 2]);
}

#[test]
fn pure_flow_probe_enforces_zero_potential_without_inventing_a_current() {
    let fixture = DeviceFixture::compile(
        "module sensor(p,n,q); inout p,n,q; electrical p,n,q; analog I(q,n)<+3*I(p,n); endmodule",
    );
    let mut device = fixture.device("SENSOR", &[1, 0, 2]);
    device.set_internal_node_indices(&[3]);
    let mut matrix = [[0.0; 3]; 3];
    let mut rhs = [0.0; 3];
    device
        .try_stamp(
            &[0.0, 0.0, -2.0],
            |r, c, v| matrix[r][c] += v,
            |r, v| rhs[r] += v,
        )
        .unwrap();
    assert_eq!(
        matrix,
        [[0.0, 0.0, -1.0], [0.0, 0.0, -3.0], [-1.0, 0.0, 0.0]]
    );
    assert_eq!(rhs, [0.0; 3]);
    let error = rspice_veriloga::VerilogACompiler::default().compile_runtime("module illegal(p,n,q); inout p,n,q; electrical p,n,q; analog I(q,n)<+I(p,n)+V(p,n); endmodule", None).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cannot probe both flow and potential")
    );
}

#[test]
fn flow_probe_feedback_preserves_limiter_correction_and_transient_history() {
    for transient in [false, true] {
        let source = if transient {
            "ddt(V(p,n))+0.1*I(p,n)"
        } else {
            "V(p,n)+0.1*pow($limit(I(p,n),0.25),2)"
        };
        let fixture = DeviceFixture::compile(&format!(
            "module feedback(p,n,q); inout p,n,q; electrical p,n,q; analog begin I(q,n)<+3*I(p,n); I(p,n)<+{source}; end endmodule"
        ));
        for multiplicity in [1.0, 3.0] {
            let mut device = fixture.device("FEEDBACK", &[1, 0, 2]);
            device.set_internal_node_indices(&[3]);
            device.set_multiplicity(multiplicity);
            if transient {
                device.set_analysis_type(2);
                device.set_timestep(1.0);
            }
            device
                .try_stamp(&[0.0; 3], |_, _, _| {}, |_, _| {})
                .unwrap();
            if transient {
                device.try_advance_state().unwrap();
                device.set_time(1.0);
                device
                    .try_stamp(&[1.0, 0.0, -1.0 / 0.9], |_, _, _| {}, |_, _| {})
                    .unwrap();
                device.try_advance_state().unwrap();
                device.set_time(2.0);
            }
            let mut matrix = [[0.0; 3]; 3];
            let mut rhs = [0.0; 3];
            device
                .try_stamp(
                    &[if transient { 2.0 } else { 1.0 }, 0.0, -2.0],
                    |r, c, value| matrix[r][c] += value,
                    |r, value| rhs[r] += value,
                )
                .unwrap();
            // Eliminate the current equation to check the physical Newton
            // companion against the analytic feedback equation.
            let denominator = if transient { 0.9 } else { 0.95 };
            let expected_rhs = if transient { 1.0 } else { 0.00625 };
            for (row, gain) in [(0, 1.0), (1, 3.0)] {
                let factor = matrix[row][2] / matrix[2][2];
                let conductance = matrix[row][0] - factor * matrix[2][0];
                let companion = rhs[row] - factor * rhs[2];
                let scale = multiplicity * gain / denominator;
                assert!(
                    (conductance - scale).abs() < 1e-12,
                    "{source}, m={multiplicity}: {matrix:?}"
                );
                assert!(
                    (companion - scale * expected_rhs).abs() < 1e-12,
                    "{source}, m={multiplicity}: {rhs:?}"
                );
            }
        }
    }
}

#[test]
fn tiny_nonzero_conductance_is_retained_in_the_jacobian() {
    let model = DeviceFixture::compile(
        "module tiny(p,n); inout p,n; electrical p,n; analog I(p,n)<+1e-40*V(p,n); endmodule",
    );
    let mut device = model.device("TINY", &[1, 0]);
    let mut conductance = 0.0;
    let mut rhs = 0.0;
    device
        .try_stamp(&[1.0], |_, _, g| conductance += g, |_, v| rhs += v)
        .unwrap();
    assert_eq!(conductance, 1e-40);
    assert_eq!(rhs, 0.0);
}

fn assert_numeric_error(error: VmError, expected_context: &str) {
    match error {
        VmError::InvalidNumericResult(message) => assert!(
            message.contains(expected_context),
            "expected numeric error containing {expected_context:?}, got {message:?}"
        ),
        other => panic!("expected invalid numeric result, got {other:?}"),
    }
}

#[test]
fn nonfinite_contributions_are_reported_instead_of_zeroed() {
    let model = DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module invalid_value(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ sqrt(V(p, n));
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);
    device.update_voltages(&[-1.0]);

    let error = device
        .try_evaluate()
        .expect_err("NaN contribution must be a runtime diagnostic");
    // Named by where it was written and what it says, not only by an index
    // the author never sees. A compile from a string has no document, so
    // the line is the compiled text's; the command line's file and line are
    // pinned by the CLI's a_non_finite_contribution_names_its_source_line.
    assert_numeric_error(error.clone(), "contribution 0 (<input>:");
    assert_numeric_error(error, ": I(p, n) <+ sqrt(V(p, n)))");
}

#[test]
fn nonfinite_jacobians_are_reported_instead_of_dropped() {
    let model = DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module invalid_jacobian(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ sqrt(V(p, n));
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);

    let error = device
        .try_stamp(&[0.0], |_, _, _| {}, |_, _| {})
        .expect_err("infinite derivative must be a runtime diagnostic");
    assert_numeric_error(error, "Jacobian 0:0");
}

#[test]
fn nonfinite_reactive_jacobians_are_reported_instead_of_dropped() {
    let model = DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module invalid_reactive_jacobian(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ ddt(sqrt(V(p, n)));
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);

    let error = device
        .try_stamp_reactive(&[0.0], |_, _, _| {})
        .expect_err("infinite reactive derivative must be a runtime diagnostic");
    // An infinite derivative at this bias is a non-finite model result, not a
    // structural refusal, and a DC solve treats the two oppositely. Both
    // routes refuse it at the entry and name it: this device is not in a
    // transient, so the native image's `ddt` derivative helper returns 0
    // without reading its operands, as a static solve stamps no charge.
    assert_numeric_error(error, "reactive Jacobian 0:0");
}

/// A negative noise power is a model's own sign, not an evaluation fault: it
/// contributes no noise. A power that is not finite is reported, naming the
/// source.
#[test]
fn invalid_noise_power_is_reported_instead_of_suppressed() {
    let model = DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module invalid_noise(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ white_noise(V(p, n) * sqrt(V(p, n) + 2.0), "invalid");
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);

    let sources = device
        .try_noise_sources(&[-1.0])
        .expect("a negative noise power is not a runtime diagnostic");
    assert!(sources.is_empty(), "{sources:?}");

    let error = device
        .try_noise_sources(&[-3.0])
        .expect_err("a NaN noise power must be a runtime diagnostic");
    assert_numeric_error(error, "'invalid'");
}

#[test]
fn nonfinite_noise_exponents_are_reported() {
    let model = DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module invalid_noise_exponent(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ flicker_noise(1.0, sqrt(V(p, n)), "invalid");
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);

    let error = device
        .try_noise_sources(&[-1.0])
        .expect_err("NaN noise exponent must be a runtime diagnostic");
    assert_numeric_error(error, "exponent");
}

mod derivative_domains {
    //! Analytic checks of compiled currents, explicit ddx, Newton and AC slopes.
    //! Run unchanged on the interpreter and on the canonical native backend.

    use super::DeviceFixture;
    use rspice_veriloga::device::VerilogADevice;

    fn model(rhs: &str) -> VerilogADevice {
        DeviceFixture::compile_per_statement(&format!(
            "module dut(a,y); inout a,y; electrical a,y;
         parameter real p=1.001;
         analog I(y)<+{rhs}; endmodule"
        ))
        .device("X", &[1, 2])
    }

    fn close(actual: f64, expected: f64, label: &str) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "{label}: got {actual}, expected {expected}"
        );
    }

    fn check(dev: &mut VerilogADevice, x: f64, value: f64, gain: f64, label: &str) {
        let bias = [x, 0.0];
        dev.set_analysis_type(0);
        dev.update_voltages(&bias);
        close(dev.try_evaluate().unwrap()[0], value, label);
        let mut slope = 0.0;
        dev.try_stamp(
            &bias,
            |r, c, g| {
                if (r, c) == (1, 0) {
                    slope += g;
                }
            },
            |_, _| {},
        )
        .unwrap();
        let check_gain = |actual| {
            if gain == 0.0 {
                close(actual, 0., label);
            } else {
                close(actual / gain, 1., label);
            }
        };
        check_gain(slope);
        dev.set_analysis_type(1);
        for hz in [1.0, 10.0] {
            let mut ac = [0.0; 2];
            dev.try_stamp_small_signal_complex(&bias, hz, |r, c, g, b| {
                if (r, c) == (1, 0) {
                    ac[0] += g;
                    ac[1] += b;
                }
            })
            .unwrap();
            check_gain(ac[0]);
            close(ac[1], 0.0, label);
        }
    }

    #[test]
    fn opposing_alias_gains_retain_the_residual_tangent() {
        for tail in ["", "I(q)<+absdelay(V(p),1u);"] {
            // The delay forces the native postfix route. The ordinary
            // primal must still round (1 + 1e-20) - 1 to zero.
            let device = |input, rhs| {
                DeviceFixture::compile(&format!(
                    "module m(p,q); inout p,q; electrical p,q; real x;
                     analog begin x={input}; I(p)<+{rhs}; {tail} end endmodule"
                ))
                .device("X", &[1, 2])
            };
            for (input, rhs, value, slope) in [
                ("V(p)", "x+1e-20*x-x", 0., 1e-20),
                ("-V(p)", "x+1e-20*x-x", 0., -1e-20),
                ("V(p)", "x*1e300+x*1e200-1e300*x", 0., 1e200),
                ("V(p)*V(p)", "ddx(x+(1e-20*x-x),V(p))/1e-20", 2., 2.),
                (
                    "V(p)*V(p)*V(p)",
                    "ddx(ddx(x+1e-20*x-x,V(p)),V(p))/1e-20",
                    6.,
                    6.,
                ),
            ] {
                let mut dev = device(input, rhs);
                let bias = [1., 0.];
                dev.update_voltages(&bias);
                let actual = dev.try_evaluate().unwrap()[0];
                if value == 0. {
                    assert_eq!(actual, 0., "{rhs}");
                } else {
                    close(actual, value, rhs);
                }
                let mut g = 0.;
                dev.try_stamp(
                    &bias,
                    |r, c, v| {
                        if (r, c) == (0, 0) {
                            g += v
                        }
                    },
                    |_, _| {},
                )
                .unwrap();
                close(g / slope, 1., rhs);
            }
            let mut singular = device("sqrt(V(p))", "x+1e-20*x-x");
            assert!(
                singular
                    .try_stamp(&[0., 0.], |_, _, _| {}, |_, _| {})
                    .is_err()
            );
            let mut overflow = device("V(p)", "1e308*x+1e-20*x-1e308*x");
            overflow.update_voltages(&[2., 0.]);
            assert!(overflow.try_evaluate().is_err());
        }
    }

    #[test]
    fn opposing_alias_gains_preserve_one_shared_frequency_response() {
        for terms in [
            "I(p)<+x+1e-20*x-x;",
            "I(p)<+x; I(p)<+1e-20*x; I(p)<+-x;",
            "I(p)<+x; I(p)<+1e-20*x-x;",
        ] {
            for (input, re, im) in [
                ("ddt(V(p))", 0., 1.),
                ("absdelay(V(p),1u)", 1e-6_f64.cos(), -1e-6_f64.sin()),
            ] {
                let mut dev = DeviceFixture::compile(&format!(
                    "module m(p); inout p; electrical p; real x;
                     analog begin x={input}; {terms} end endmodule"
                ))
                .device("X", &[1]);
                dev.set_analysis_type(1);
                let mut ac = [0.; 2];
                dev.try_stamp_small_signal_complex(
                    &[0.],
                    1. / std::f64::consts::TAU,
                    |_, _, g, b| {
                        ac[0] += g;
                        ac[1] += b;
                    },
                )
                .unwrap();
                close(ac[0] / 1e-20, re, terms);
                close(ac[1] / 1e-20, im, terms);
            }
        }
    }

    #[test]
    fn bounded_exponential_curvature_follows_the_active_piece() {
        use rspice_veriloga_runtime::PortableMath;
        for (rhs, upper_value) in [
            (
                "ddx(__rspice_limited_exp(V(a)),V(a))",
                rspice_veriloga_runtime::LIMEXP_MAX,
            ),
            ("ddx(ddx(__rspice_limited_exp(V(a)),V(a)),V(a))", 0.0),
        ] {
            let mut dev = model(rhs);
            for x in [-81.0_f64, -80.0, 0.0, 1.0, 80.0, 81.0, 900.0] {
                let gain = if x.abs() <= 80.0 { x.va_exp() } else { 0.0 };
                let value = if x > 80.0 { upper_value } else { gain };
                check(&mut dev, x, value, gain, rhs);
            }
        }
    }

    #[test]
    fn zero_bias_power_matches_its_literal_control() {
        // |x|^p has derivative 0 at x=0 for p>1. Its second derivative can
        // be singular there, so only check the value of the explicit ddx.
        for p in ["1.001", "p", "1.001+V(a)"] {
            let rhs = format!("pow(abs(V(a)),{p})");
            check(&mut model(&rhs), 0.0, 0.0, 0.0, &rhs);
            let mut explicit = model(&format!("ddx({rhs},V(a))"));
            explicit.update_voltages(&[0.0, 0.0]);
            close(explicit.try_evaluate().unwrap()[0], 0.0, &rhs);
        }
    }

    #[test]
    fn power_zero_guards_follow_runtime_exponent_and_preserve_integral_powers() {
        for arg in ["V(a)", "abs(V(a))"] {
            let mut dev = model(&format!("pow({arg},p)"));
            // LRM 2.4 §4.3.1 gives abs(x) the negative slope at zero.
            let unit = if arg == "V(a)" { 1.0 } else { -1.0 };
            for (p, value, gain) in [
                (0.0, 1.0, 0.0),
                (1.0, 0.0, unit),
                (1.001, 0.0, 0.0),
                (2.0, 0.0, 0.0),
                (1.0, 0.0, unit),
            ] {
                dev.try_set_parameter("p", p).unwrap();
                check(&mut dev, 0.0, value, gain, arg);
            }
        }
        let mut dev = model("pow(V(a),p)");
        for p in [-3.0, -2.0, -1.0, 0.0, 1.0, 2.0, 3.0] {
            dev.try_set_parameter("p", p).unwrap();
            for x in [-1.25_f64, 1.25] {
                check(
                    &mut dev,
                    x,
                    x.powf(p),
                    p * x.powf(p - 1.0),
                    "integral exponent",
                );
            }
        }
        for (x, p) in [(0.0, -2.0), (-1.0, 0.5)] {
            dev.set_analysis_type(0);
            dev.try_set_parameter("p", p).unwrap();
            dev.update_voltages(&[x, 0.0]);
            assert!(dev.try_evaluate().is_err(), "{x}^{p}");
        }
        let mut dev = model("ddx(pow(V(a),p),V(a))");
        for (p, curvature) in [(2.0, 2.0), (2.001, 0.0), (3.0, 0.0)] {
            dev.try_set_parameter("p", p).unwrap();
            check(&mut dev, 0.0, 0.0, curvature, "power curvature");
        }
        let mut dev = model("pow(abs(V(a)),p)");
        for x in [-0.25_f64, 0.25] {
            check(
                &mut dev,
                x,
                x.abs().powf(1.001),
                x.signum() * 1.001 * x.abs().powf(0.001),
                "either side of zero",
            );
        }
    }

    #[test]
    fn obsolete_writes_and_parameter_arms_are_constant_for_the_current_axis() {
        for expr in ["sqrt(max(p-2.0,0.0))", "sqrt(p>2.0?p-2.0:0.0)", "sqrt(0.0)"] {
            check(&mut model(&format!("V(a)+{expr}")), 0.0, 0.0, 1.0, expr);
        }
        for expr in ["sqrt(t)", "hypot(t,t)", "acosh(1.0+t)", "acos(1.0-t)"] {
            let source = format!(
                "module dut(a,y); inout a,y; electrical a,y;real t;
                analog begin t=V(a); t=0.0; I(y)<+{expr}; end endmodule"
            );
            let mut dev = DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
            check(&mut dev, 1.25, 0.0, 0.0, expr);
        }
        // The earlier read in the first contribution needs its own snapshot.
        let mut dev = DeviceFixture::compile(
            "module dut(a,y); inout a,y; electrical a,y; real t;
            analog begin t=V(a); I(y)<+t; t=0.0; I(y)<+sqrt(t); end endmodule",
        )
        .device("X", &[1, 2]);
        check(&mut dev, -1.25, -1.25, 1.0, "earlier contribution");
    }

    #[test]
    fn selected_constant_operands_do_not_evaluate_singular_factors() {
        for (expr, value) in [
            ("sqrt(max(V(a)-1.0,0.0))", 0.0),
            ("sqrt(V(a)>1.0?V(a)-1.0:0.0)", 0.0),
            ("sqrt(V(a)>1.0?sqrt(V(a)-1.0):0.0)", 0.0),
            ("V(a)>1.0?sqrt(V(a)-1.0):0.0", 0.0),
            ("hypot(max(V(a)-1.0,0.0),0.0)", 0.0),
            ("acosh(max(V(a)-1.0,0.0)+1.0)", 0.0),
            ("asin(1.0-max(V(a)-1.0,0.0))", std::f64::consts::FRAC_PI_2),
            ("acos(1.0-max(V(a)-1.0,0.0))", 0.0),
        ] {
            check(&mut model(expr), 0.0, value, 0.0, expr);
            check(
                &mut model(&format!("ddx({expr},V(a))")),
                0.0,
                0.0,
                0.0,
                expr,
            );
        }
        for expr in ["sqrt(max(V(a)-1.0,0.0))", "sqrt(V(a)>1.0?V(a)-1.0:0.0)"] {
            let mut dev = model(expr);
            for x in [0.0, 1.25, 2.0, 0.75] {
                if x < 1.0 {
                    check(&mut dev, x, 0.0, 0.0, expr);
                } else {
                    let y = (x - 1.0_f64).sqrt();
                    check(&mut dev, x, y, 0.5 / y, expr);
                }
            }
        }
    }

    #[test]
    fn shared_derivative_cases() {
        for (name, body, x, value, gain) in super::derivative_cases::cases() {
            for extra in ["", "analog I(x)<+absdelay(V(y),1e-6);"] {
                let source =
                    format!("module dut(x,y); inout x,y; electrical x,y; {body} {extra} endmodule");
                let mut dev = DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
                check(&mut dev, x, value, gain, name);
            }
        }
    }

    #[test]
    fn flat_clamps_survive_pure_math_before_a_singular_root() {
        for (input, value, slope) in [
            ("abs(max(0,V(a)))", 2., 0.25),
            ("max(0,V(a))**2", 4., 1.),
            ("pow(max(0,V(a)),2)", 4., 1.),
            ("hypot(max(0,V(a)),0)", 2., 0.25),
        ] {
            for extra in ["", "I(a)<+absdelay(V(y),1e-6);"] {
                let source = format!(
                    "module dut(a,y); inout a,y; electrical a,y; real v;
                     analog begin v={input}; I(y)<+sqrt(v); {extra} end endmodule"
                );
                let mut dev = DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
                check(&mut dev, -1., 0., 0., &source);
                check(&mut dev, 4., value, slope, &source);
                dev.set_analysis_type(0);
                assert!(
                    dev.try_stamp(&[0., 0.], |_, _, _| {}, |_, _| {}).is_err(),
                    "masked tie: {source}"
                );
            }
        }
    }

    #[test]
    fn flat_scalar_assignment_and_axis_specific_reads() {
        for expr in ["sqrt(t)", "ddx(sqrt(t),V(a))"] {
            let source = format!(
                "module dut(a,y); inout a,y; electrical a,y; real t;
                analog begin t=max(V(a)-1.0,0.0); I(y)<+{expr}; end endmodule"
            );
            let mut dev = DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
            check(&mut dev, 0.0, 0.0, 0.0, expr);
            let (value, gain) = if expr.starts_with("ddx") {
                (1.0, -2.0)
            } else {
                (0.5, 1.0)
            };
            check(&mut dev, 1.25, value, gain, expr);
        }
        // At the origin the derivative in a is locally zero, even though
        // sqrt's derivative in y would be singular here.
        let mut dev = model("ddx(sqrt(max(V(a)-1.0,0.0)+V(y)),V(a))");
        for (x, value, gain) in [(0.0, 0.0, 0.0), (1.25, 1.0, -2.0)] {
            check(&mut dev, x, value, gain, "mixed-axis");
            dev.set_analysis_type(0);
            let mut dy = 0.0;
            dev.try_stamp(
                &[x, 0.0],
                |r, c, g| {
                    if (r, c) == (1, 1) {
                        dy += g;
                    }
                },
                |_, _| {},
            )
            .unwrap();
            close(dy, gain, "mixed-axis dy");
            dev.set_analysis_type(1);
            let mut ac = [0.0; 2];
            dev.try_stamp_small_signal_complex(&[x, 0.0], 10.0, |r, c, g, b| {
                if (r, c) == (1, 1) {
                    ac[0] += g;
                    ac[1] += b;
                }
            })
            .unwrap();
            close(ac[0], gain, "mixed-axis AC dy");
            close(ac[1], 0.0, "mixed-axis AC imaginary dy");
        }
    }

    #[test]
    fn bracketed_identifiers_and_array_slots_keep_their_own_values_and_axes() {
        for (declarations, assignments, expression, value, gain) in [
            (
                r"real \t[0] ,t[0:1];",
                r"t[0]=V(a); \t[0] =V(a)*V(a);",
                r"t[0]+2*\t[0] ",
                10.,
                9.,
            ),
            (
                "",
                r"real \t[0] ,t[0:1]; t[0]=V(a); \t[0] =4;",
                r"t[0]+2*\t[0] ",
                10.,
                1.,
            ),
            (
                r"real t[0:1]; parameter real \t[0] =5;",
                "t[0]=V(a);",
                r"t[0]+2*\t[0] ",
                12.,
                1.,
            ),
            (
                r"parameter real t[0:1]={5,6}; real \t[0] ;",
                r"\t[0] =V(a);",
                r"t[0]+2*\t[0] ",
                9.,
                2.,
            ),
            (
                r"real \t[index] ;",
                r"\t[index] =V(a);",
                r"\t[index] ",
                2.,
                1.,
            ),
        ] {
            for extra in ["", "I(a)<+absdelay(V(y),1e-6);"] {
                let source = format!(
                    "module dut(a,y); inout a,y; electrical a,y; {declarations}
                     analog begin {assignments} I(y)<+{expression}; {extra} end endmodule"
                );
                let mut dev = DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
                check(&mut dev, 2., value, gain, &source);
            }
        }
    }

    #[test]
    fn conditional_temporaries_use_the_declared_function_result_type() {
        for (name, args, expected, gain) in [
            ("f", "V(a),d", 2.4, 2.),
            ("max", "1,d", 1.25, 0.),
            ("analysis", "1,d", 1.25, 0.),
        ] {
            let result = if name == "f" { "2*r" } else { "1.25*r" };
            let source = format!(
                "module dut(a,y); inout a,y; electrical a,y; real t; integer d;
                 analog function real {name}; input r; output o; real r; integer o;
                   begin o=0; {name}={result}; end endfunction
                 analog begin t=V(a)>0 ? {name}({args}) : 0;
                 I(y)<+t; end endmodule"
            );
            let mut dev = DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
            check(&mut dev, 1.2, expected, gain, &source);
            check(&mut dev, -1., 0., 0., &source);
        }
    }

    #[test]
    fn compiler_temporaries_leave_authored_state_independent() {
        for body in [
            "real __repeat_i1,__repeat_n1,t; integer n;
             analog begin n=2; __repeat_i1=V(a); __repeat_n1=4; t=0;
               repeat(n) t=t+V(a);
               I(y)<+t+__repeat_i1+__repeat_n1; end",
            "real __conditional1,t,d;
             analog function real f; input r; output o; real r,o;
               begin o=r; f=2*r; end endfunction
             analog begin __conditional1=4+V(a); t=V(a)>0 ? f(V(a),d) : 0.0;
               I(y)<+t+__conditional1; end",
            r"real \$rspice$idt_start$4 ,t;
              analog begin \$rspice$idt_start$4 =3*V(a);
                t=idt(V(y),4,V(a)>1);
                I(y)<+\$rspice$idt_start$4 +4; end",
        ] {
            let source = format!("module dut(a,y); inout a,y; electrical a,y; {body} endmodule");
            let mut dev = DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
            check(&mut dev, 2., 10., 3., body);
        }
    }

    #[test]
    fn expanded_function_temporaries_cannot_alias_escaped_identifiers() {
        for extra in ["", "I(a)<+absdelay(V(y),1e-6);"] {
            let source = format!(
                r"module dut(a,y); inout a,y; electrical a,y;
                  real x,d,\__fn1_f@result ,\__fn1_f@local_r ;
                  analog function real f;
                    input r; output o; real r,o;
                    begin o=r; f=2*r; end
                  endfunction
                  analog begin
                    x=f(V(a),d); \__fn1_f@result =5; \__fn1_f@local_r =V(a);
                    I(y)<+x+\__fn1_f@result +\__fn1_f@local_r ;
                    {extra}
                  end endmodule"
            );
            let mut dev = DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
            check(&mut dev, 2., 11., 3., &source);
        }
    }

    #[test]
    fn guarded_clamp_uses_the_comparison_before_the_write() {
        for body in [
            "t=V(a); if(t<0)t=0;",
            "t=V(a); t=t<0 ? 0 : t;",
            "t=V(a); if(t<0)t=max(0,V(a));",
            "s=V(a); t=V(a); if(0>s)t=0; s=1;",
            "s=V(a); t=0; if(V(y)>-1 && s>0)t=s; s=1;",
            "s=max(0,V(a)); t=s; s=V(y);",
            "s=max(0,V(a)); t=abs(s); s=V(y);",
            "s=V(a); t=max(s,0)*(V(y)+1); s=-1;",
            "s=-V(a); t=(V(y)-1)*min(0,s); s=1;",
            "s=V(a); t=s>0 && s<5 ? s : 0; s=1;",
            "s=V(a); t=s<=0 || s>=5 ? 0 : s; s=1;",
            "s=max(0,V(a)); t=(s+0)*(1+V(y)); s=1;",
            "t=max(0,V(a))+V(a)-V(a);",
            "t=V(y)+max(0,V(a))-V(y);",
            "s=V(a); t=max(s,0)+s-s; s=1;",
            "s=V(a); t=max(s,0)+s-s; s=-1;",
            "s=V(a); t=s+max(0,s)-s; s=1;",
            "s=V(a); t=max(0,s)+(s-s); s=1;",
            "s=V(a); t=s-s; t=max(0,V(a))+t;",
            "s=V(a); s=max(0,s); t=s+V(y)-V(y); s=1;",
            "s=max(0,V(a)); t=s+V(y)-V(y); s=1;",
            "s=V(y); t=max(0,V(a))+s-s; s=1;",
            "t=max(0,V(a))+(V(y)-V(y)); t=t*(V(y)+1);",
        ] {
            // The second equation also exercises a plan without a CFG prelude.
            for extra in ["", "I(a)<+absdelay(V(y),1e-6);"] {
                for (read, value, gain) in [
                    ("sqrt(t)", 2.0, 0.25),
                    ("ddx(sqrt(t),V(a))", 0.25, -0.03125),
                ] {
                    let source = format!(
                        "module dut(a,y); inout a,y; electrical a,y; real t,s;
                         analog begin {body} I(y)<+{read}; {extra} end endmodule"
                    );
                    let mut dev =
                        DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
                    check(&mut dev, -1.0, 0.0, 0.0, &source);
                    check(&mut dev, 4.0, value, gain, &source);
                    dev.set_analysis_type(0);
                    assert!(
                        dev.try_stamp(&[0.0, 0.0], |_, _, _| {}, |_, _| {}).is_err(),
                        "singular tie: {source}"
                    );
                    check(&mut dev, -1.0, 0.0, 0.0, &source);
                }
            }
        }
    }

    #[test]
    fn cancellation_proof_preserves_a_rounded_sum() {
        for extra in ["", "I(a)<+absdelay(V(y),1e-6);"] {
            let source = format!(
                "module dut(a,y); inout a,y; electrical a,y;
                 analog begin I(y)<+sqrt(max(0,V(a))+V(y)-V(y)); {extra} end endmodule"
            );
            let mut dev = DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
            check(&mut dev, 4., 2., 0.25, &source);
            // The rounded sum loses 4 here. Retain the singular partial
            // instead of rewriting the radicand to max(0,V(a)).
            dev.set_analysis_type(0);
            assert!(dev.try_stamp(&[4., 1e30], |_, _, _| {}, |_, _| {}).is_err());
        }
    }

    #[test]
    fn compound_guards_protect_only_strictly_flat_sqrt_inputs() {
        for body in [
            "t=0; if(V(a)>0 && V(y)>-1) t=V(a);",
            "t=0; if(V(y)>-1 && V(a)>0) t=V(a);",
            "t=0; if(V(a)>0 || V(y)>1) t=V(a);",
            "t=0; if(V(a)>0) if(V(y)>-1) t=V(a);",
            "t=0; if(V(y)>-1 && V(y)<1 && V(a)>0) t=V(a);",
            "t=0; if(V(y)>-1) if(V(y)<1) if(V(a)>0) t=V(a);",
            "t=(V(y)>-1 && V(a)>0)?V(a):0;",
        ] {
            for extra in ["", "I(a)<+absdelay(V(y),1e-6);"] {
                for (read, value, slope) in [
                    ("sqrt(t)", 2.0, 0.25),
                    ("ddx(sqrt(t),V(a))", 0.25, -0.03125),
                ] {
                    let source = format!(
                        "module dut(a,y); inout a,y; electrical a,y; real t;
                         analog begin {body} I(y)<+{read}; {extra} end endmodule"
                    );
                    let mut dev =
                        DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
                    check(&mut dev, -1., 0., 0., &source);
                    check(&mut dev, 4., value, slope, &source);
                    dev.set_analysis_type(0);
                    assert!(
                        dev.try_stamp(&[0., 0.], |_, _, _| {}, |_, _| {}).is_err(),
                        "masked tie: {source}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_strict_second_guard_can_mask_a_first_comparison_tie() {
        for body in [
            "t=0; if(V(a)>0 && V(y)>1)t=V(a);",
            "t=0; if(V(a)>=0 && V(y)>=1)t=V(a);",
            "t=0; if(V(a)>0 && V(y)>1 && V(y)>-1)t=V(a);",
            "t=0; if(V(a)>0 && V(y)>-1 && V(y)>1)t=V(a);",
            "t=0; if(V(a)>0 && (V(y)>1 && V(y)>-1))t=V(a);",
            "t=(V(a)>0 && V(y)>1)?V(a):0;",
            "t=(V(a)<=0 || V(y)<=1)?0:V(a);",
            "t=(!(V(a)>0) || !(V(y)>1))?0:V(a);",
        ] {
            for extra in ["", "I(a)<+absdelay(V(y),1e-6);"] {
                for read in ["sqrt(t)", "ddx(sqrt(t),V(a))"] {
                    let source = format!(
                        "module dut(a,y); inout a,y; electrical a,y; real t;
                         analog begin {body} I(y)<+{read}*(V(y)-3); {extra} end endmodule"
                    );
                    let mut dev =
                        DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
                    check(&mut dev, 0., 0., 0., &source);
                    dev.set_analysis_type(0);
                    for y in [1., 2.] {
                        assert!(
                            dev.try_stamp(&[0., y], |_, _, _| {}, |_, _| {}).is_err(),
                            "masked singularity at {y}: {source}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_short_circuit_skips_an_unreached_comparison_tie() {
        for guard in ["if(V(a)>0 && V(y)>0)", "if(V(a)>0) if(V(y)>0)"] {
            let source = format!(
                "module dut(a,y); inout a,y; electrical a,y; real t;
                 analog begin t=0; {guard} t=V(a); I(y)<+sqrt(t); end endmodule"
            );
            let mut dev = DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
            check(&mut dev, -1., 0., 0., &source);
            dev.set_analysis_type(0);
            assert!(
                dev.try_stamp(&[1., 0.], |_, _, _| {}, |_, _| {}).is_err(),
                "masked reached tie: {source}"
            );
        }
    }

    #[test]
    fn products_independent_of_the_ddx_axis_preserve_a_flat_partial() {
        for input in ["V(y)*V(y)", "2.0*V(y)", "t"] {
            for extra in ["", "I(a)<+absdelay(V(y),1e-6);"] {
                let source = format!(
                    "module dut(a,y); inout a,y; electrical a,y; real t;
                     analog begin t=V(y)*V(y);
                     I(y)<+ddx(sqrt(max(0,V(a))+{input}),V(a)); {extra} end endmodule"
                );
                let mut dev = DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
                check(&mut dev, -1., 0., 0., &source);
                check(&mut dev, 0.25, 1., -2., &source);
            }
        }
    }

    #[test]
    fn mixed_partials_require_a_locally_flat_direction() {
        for extra in ["", "I(a)<+absdelay(V(y),1e-6);"] {
            let compile = |input: &str| {
                let source = format!(
                    "module dut(a,y); inout a,y; electrical a,y;
                     analog begin I(y)<+ddx(sin(sqrt({input})),V(a)); {extra} end endmodule"
                );
                DeviceFixture::compile_per_statement(&source).device("X", &[1, 2])
            };
            let mut dev = compile("max(0,V(a))+V(y)*V(y)");
            check(&mut dev, -1., 0., 0., "inactive partial");
            let (s, c) = 0.5_f64.sin_cos();
            check(&mut dev, 0.25, c, -s - 2. * c, "active partial");
            dev.set_analysis_type(0);
            assert!(dev.try_stamp(&[0., 0.], |_, _, _| {}, |_, _| {}).is_err());
            for (input, x) in [("V(a)*V(y)", 0.), ("V(a)*V(a)", 0.), ("max(-1,V(a))", -2.)] {
                assert!(
                    compile(input)
                        .try_stamp(&[x, 0.], |_, _, _| {}, |_, _| {})
                        .is_err(),
                    "masked a singular or invalid operand: {input}"
                );
            }
        }
    }

    #[test]
    fn a_zero_coordinate_held_fixed_on_one_axis_is_not_a_flat_factor() {
        for expr in [
            "sqrt(V(a)*V(y))",
            "sqrt(max(0,V(a))*V(y))",
            "sqrt(max(0,V(a))*max(0,V(y)))",
        ] {
            let mut dev = model(expr);
            dev.set_analysis_type(0);
            assert!(
                dev.try_stamp(&[0., 0.], |_, _, _| {}, |_, _| {}).is_err(),
                "masked a joint singularity: {expr}"
            );
        }
    }

    #[test]
    fn a_flat_zero_factor_protects_the_product_but_not_a_cusp() {
        for (body, slope) in [
            ("t=max(0,V(a))*V(a);", 1.),
            ("t=max(0,V(a)); t=t*t;", 1.),
            ("t=max(0,V(a))*(4+V(y));", 0.5),
            ("t=max(0,V(a))*max(0,4+V(y));", 0.5),
        ] {
            let source = format!(
                "module dut(a,y); inout a,y; electrical a,y; real t;
                analog begin {body} I(y)<+sqrt(t); end endmodule"
            );
            let mut dev = DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
            check(&mut dev, -1., 0., 0., &source);
            check(&mut dev, 4., 4., slope, &source);
            dev.set_analysis_type(0);
            assert!(
                dev.try_stamp(&[0., 0.], |_, _, _| {}, |_, _| {}).is_err(),
                "masked cusp: {source}"
            );
        }
    }

    #[test]
    fn selected_array_members_keep_their_reaching_flat_definition() {
        for (before, read, after) in [
            ("i=V(a)>-2?0:1; t[0]=max(V(a),0);", "t[i]", ""),
            ("i=V(a)>-2?0:1; t[i]=max(V(a),0);", "t[0]", "i=1;"),
            ("i=V(a)>-2?0:1; t[i]=max(V(a),0);", "t[i]", ""),
            ("i=0; t[0]=max(V(a),0);", "t[i]", "i=1; t[0]=V(y);"),
        ] {
            for extra in ["", "I(a)<+absdelay(V(y),1e-6);"] {
                let source = format!(
                    "module dut(a,y); inout a,y; electrical a,y; real t[0:1]; integer i;
                     analog begin t[0]=V(a); t[1]=V(y); {before}
                     I(y)<+sqrt({read}); {after} {extra} end endmodule"
                );
                let mut dev = DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
                check(&mut dev, -1.0, 0.0, 0.0, &source);
                check(&mut dev, 4.0, 2.0, 0.25, &source);
                dev.set_analysis_type(0);
                assert!(
                    dev.try_stamp(&[0., 0.], |_, _, _| {}, |_, _| {}).is_err(),
                    "cusp: {source}"
                );
            }
        }
    }

    #[test]
    fn guarded_and_indexed_flat_writes_preserve_selected_slopes() {
        for (expression, kink) in [
            ("max(0,V(a)-2.0)", 2.0),
            ("-min(0,2.0-V(a))", 2.0),
            ("V(a)>1.0?V(a)-1.0:0.0", 1.0),
            ("max(max(-2.0,V(a)-2.0),0.0)", 2.0),
        ] {
            for (declaration, setup, read) in [
                ("real t;", "t=1.0; if(V(a)<0.5) t=", "t"),
                (
                    "real t[0:1]; integer idx;",
                    "t[0]=V(a);t[1]=1;idx=0;t[idx]=",
                    "t[0]",
                ),
            ] {
                for explicit in [false, true] {
                    let output = if explicit {
                        format!("ddx(sqrt({read}),V(a))")
                    } else {
                        format!("sqrt({read})")
                    };
                    let source = format!(
                        "module dut(a,y); inout a,y; electrical a,y; {declaration}
                    analog begin {setup}{expression}; I(y)<+V(a)+{output}; end endmodule"
                    );
                    let mut dev =
                        DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
                    check(&mut dev, 0.0, 0.0, 1.0, &source);
                    let x = kink + 0.25;
                    let (value, gain) = match (read, explicit) {
                        ("t", true) => (0.0, 0.0),
                        ("t", false) => (1.0, 0.0),
                        (_, true) => (1.0, -2.0),
                        (_, false) => (0.5, 1.0),
                    };
                    check(&mut dev, x, x + value, 1.0 + gain, &source);
                    check(&mut dev, 0.0, 0.0, 1.0, &source);
                    if read == "t[0]" && !explicit {
                        dev.set_analysis_type(0);
                        assert!(
                            dev.try_stamp(&[kink, 0.0], |_, _, _| {}, |_, _| {})
                                .is_err(),
                            "masked singular tie: {source}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn guard_pairs_nested_extrema_and_indexed_reads_follow_the_selected_value() {
        for (decl, body, read, low, high, slope) in [
            (
                "real t;",
                "if(V(a)<0.5) t=max(0,V(a)-2.0);else t=1;",
                "t",
                0.0,
                1.0,
                0.0,
            ),
            (
                "real t;",
                "t=V(a); if(V(a)<0.5) t=max(0,V(a)-2.0);",
                "t",
                0.0,
                1.5,
                1.0 / 3.0,
            ),
            (
                "real t;",
                "t=max(max(0,V(a)-2.0),-1.0);",
                "t",
                0.0,
                0.5,
                1.0,
            ),
            (
                "real t;",
                "t=max(0,V(a)-2.0);t=min(t,20);",
                "t",
                0.0,
                0.5,
                1.0,
            ),
            (
                "real t[-1:0];integer i;",
                "t[-1]=V(a);t[0]=1;i=-1;t[i]=max(0,V(a)-2.0);",
                "t[i]",
                0.0,
                0.5,
                1.0,
            ),
            (
                "real t[2:1];integer idx;",
                "t[1]=V(a);t[2]=1;idx=1;t[idx]=max(0,V(a)-2.0);",
                "t[idx]",
                0.0,
                0.5,
                1.0,
            ),
            (
                "real t[2:1];integer idx;",
                "t[1]=V(a);t[2]=1;idx=1;t[idx]=max(0,V(a)-2.0);idx=2;",
                "t[idx]",
                1.0,
                1.0,
                0.0,
            ),
        ] {
            let source = format!(
                "module dut(a,y); inout a,y; electrical a,y; {decl}
                analog begin {body} I(y)<+V(a)+sqrt({read}); end endmodule"
            );
            let mut dev = DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
            check(&mut dev, 0.0, low, 1.0, &source);
            check(&mut dev, 2.25, 2.25 + high, 1.0 + slope, &source);
        }
    }

    #[test]
    fn parameter_subscript_tracks_overrides_and_preserves_a_real_cusp() {
        for read in ["t[0]", "t[idx]"] {
            let source = format!(
                "module dut(a,y); inout a,y; electrical a,y; parameter integer idx=0;
                real t[1:0];analog begin t[0]=V(a)*V(a); t[1]=1; t[idx]=max(0,V(a)-2.0);
                I(y)<+V(a)+sqrt({read}); end endmodule"
            );
            let mut dev = DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
            check(&mut dev, 0.0, 0.0, 1.0, &source);
            dev.try_set_parameter("idx", 1.0).unwrap();
            if read == "t[0]" {
                check(&mut dev, -0.5, 0.0, 0.0, &source);
                dev.set_analysis_type(0);
                assert!(
                    dev.try_stamp(&[0.0, 0.0], |_, _, _| {}, |_, _| {}).is_err(),
                    "masked cusp: {source}"
                );
            } else {
                check(&mut dev, 0.0, 0.0, 1.0, &source);
                check(&mut dev, 2.25, 2.75, 2.0, &source);
            }
            dev.try_set_parameter("idx", 0.0).unwrap();
            check(&mut dev, 0.0, 0.0, 1.0, &source);
        }
    }

    #[test]
    fn later_array_writes_do_not_reuse_a_flat_proof() {
        for setup in [
            "idx=0; t[idx]=V(a)*V(a);",
            "idx=-1; t[idx+1]=V(a)*V(a);",
            "idx=1;idx=0;t[idx]=V(a)*V(a);",
            "idx=V(a)>1?1:0; t[idx]=V(a)*V(a);",
        ] {
            let source = format!(
                "module dut(a,y); inout a,y; electrical a,y;
            real t[0:1];integer idx;
            analog begin t[0]=max(0,V(a)-2.0);t[1]=1;{setup} I(y)<+sqrt(t[0]); end endmodule"
            );
            let mut dev = DeviceFixture::compile_per_statement(&source).device("X", &[1, 2]);
            check(&mut dev, -0.5, 0.5, -1.0, &source);
            dev.set_analysis_type(0);
            assert!(
                dev.try_stamp(&[0.0, 0.0], |_, _, _| {}, |_, _| {}).is_err(),
                "masked cusp: {source}"
            );
        }
    }

    #[test]
    fn guarding_derivatives_keeps_primal_domain_checks() {
        for expr in [
            "sqrt(max(V(a)-2.0,-1.0))",
            "ddx(sqrt(max(V(a)-2.0,-1.0)),V(a))",
        ] {
            let mut dev = model(expr);
            dev.update_voltages(&[0.0, 0.0]);
            assert!(dev.try_evaluate().is_err(), "{expr}");
        }
    }

    #[test]
    fn exponential_and_quotient_tangents_survive_rounded_zero_primals() {
        // Reference values calculated before rounding the primal to f64.
        let exp = "exp(1e200*(V(a)-1.0)-750.0)";
        let ratio = "(1e-200/(1e150+1e300*(V(a)-1.0)))";
        for (rhs, value, gain) in [
            (format!("1e126*{exp}"), 0., 1.9016849634750064),
            (
                format!("1e126*ddx({exp},V(a))"),
                1.9016849634750064,
                1.9016849634750064e200,
            ),
            (format!("1e200*{ratio}"), 0., -1.),
            (format!("1e200*ddx({ratio},V(a))"), -1., 2e150),
            (format!("(ddx({ratio},V(a))<0.0 ? 1.0:2.0)*V(a)"), 1., 1.),
        ] {
            check(&mut model(&rhs), 1., value, gain, &rhs);
        }
    }

    #[test]
    fn scaled_power_terms_preserve_their_base_and_exponent_tangents() {
        for exponent in ["3.0", "p", "p+0.0*V(a)"] {
            for sign in ["", "-"] {
                let rhs = format!("1e100*pow({sign}1e-180+1e260*V(a),{exponent})");
                let mut device = model(&rhs);
                device.try_set_parameter("p", 3.0).unwrap();
                check(&mut device, 0., 0., 3., &rhs);
            }
        }
        let power = "pow(1e-100,4.0+1e300*(V(a)-1.0))";
        let log = std::f64::consts::LN_10;
        let direct = format!("1e98*{power}");
        check(&mut model(&direct), 1., 0., -log, &direct);
        let slope = format!("1e98*ddx({power},V(a))");
        check(&mut model(&slope), 1., -log, 1e302 * log * log, &slope);
        for expr in [
            "pow(V(a),V(a)>0 ? V(a) : 3.0)",
            "pow(V(a),V(a)<0 ? 3.0 : V(a))",
        ] {
            check(&mut model(expr), -2., -8., 12., expr);
        }
    }

    #[test]
    fn tanh_slopes_and_curvatures_survive_saturation() {
        let mut direct = model("tanh(V(a))");
        let mut first = model("ddx(tanh(V(a)),V(a))");
        let mut second = model("ddx(ddx(tanh(V(a)),V(a)),V(a))");
        for x in [-1000.0_f64, -20.0, -1.0, 0.0, 1.0, 20.0, 1000.0] {
            // Independent reference via exp, including tanh'''(0) = -2.
            let z = (-2.0 * x.abs()).exp();
            let slope = 4.0 * z / (1.0 + z).powi(2);
            let curvature = -2.0 * x.tanh() * slope;
            check(&mut direct, x, x.tanh(), slope, "tanh");
            check(&mut first, x, slope, curvature, "tanh slope");
            check(
                &mut second,
                x,
                curvature,
                4.0 * slope - 6.0 * slope * slope,
                "tanh curvature",
            );
        }
        for (scale, x) in [
            (1e16_f64, 18.0_f64),
            (1e16, 20.0),
            (1e42, 50.0),
            (1e308, 357.0),
        ] {
            for x in [x, -x] {
                let z = (-2.0 * x.abs()).exp();
                let slope = scale * (4.0 * z / (1.0 + z).powi(2));
                let expr = format!("{scale:e}*ddx(tanh(V(a)),V(a))");
                check(&mut model(&expr), x, slope, -2.0 * x.tanh() * slope, &expr);
            }
        }
    }

    #[test]
    fn fractional_power_curvature_tracks_runtime_overrides_and_scale() {
        for scale in [1e-309_f64, 1e-307, 1.0, 1e307] {
            for exponent in ["0.25", "p"] {
                let expr = format!(
                    "ddx(pow((1.25+V(a))*{scale:e},{exponent})/pow({scale:e},{exponent}),V(a))"
                );
                let mut dev = model(&expr);
                for p in [0.25_f64, 0.5, 1.0, 0.0, 0.25] {
                    if exponent != "p" && p != 0.25 {
                        continue;
                    }
                    dev.try_set_parameter("p", p).unwrap();
                    check(
                        &mut dev,
                        0.0,
                        p * 1.25_f64.powf(p - 1.0),
                        p * (p - 1.0) * 1.25_f64.powf(p - 2.0),
                        &expr,
                    );
                }
            }
        }
        let mut dev = model("ddx(pow(V(a),p),V(a))");
        for p in [-2.0_f64, 0.0, 1.0, 2.0, 3.0] {
            dev.try_set_parameter("p", p).unwrap();
            let x = -1.25_f64;
            check(
                &mut dev,
                x,
                p * x.powf(p - 1.0),
                p * (p - 1.0) * x.powf(p - 2.0),
                "integral power curvature",
            );
        }
    }

    #[test]
    fn logarithms_and_roots_preserve_finite_scaled_ratios() {
        // Here dx/x or dx/sqrt(x) would overflow before division
        // by the change-of-base constant or by two.
        for (expr, gain) in [
            (
                "1e-308*log(0.5+1e308*V(a))",
                2.0 * std::f64::consts::LOG10_E,
            ),
            ("1e-308*pow(0.25+1e308*V(a),0.5)", 1.0),
        ] {
            check(&mut model(expr), 0.0, 0.0, gain, expr);
        }
        for scale in [
            1e-311_f64, 1e-309, 1e-308, 1e-307, 1e-100, 1.0, 1e100, 1e307, 1e308,
        ] {
            for (op, change) in [("ln", 1.0), ("log", std::f64::consts::LN_10)] {
                let value = (1.25_f64.ln() + scale.ln()) / change;
                for expr in [
                    format!("{op}((1.25+V(a))*{scale:e})"),
                    format!("{op}(1.25+V(a))+{op}({scale:e})"),
                ] {
                    check(&mut model(&expr), 0.0, value, 0.8 / change, &expr);
                    check(
                        &mut model(&format!("ddx({expr},V(a))")),
                        0.0,
                        0.8 / change,
                        -0.64 / change,
                        &expr,
                    );
                }
            }
            for root in [
                format!("pow((1.25+V(a))*{scale:e},0.5)"),
                format!("sqrt((1.25+V(a))*{scale:e})"),
            ] {
                let expr = format!("{root}/sqrt({scale:e})");
                let value = 1.25_f64.sqrt();
                check(&mut model(&expr), 0.0, value, 0.5 / value, &expr);
                check(
                    &mut model(&format!("ddx({expr},V(a))")),
                    0.0,
                    0.5 / value,
                    -0.25 / value.powi(3),
                    &expr,
                );
            }
        }
    }

    #[test]
    fn zero_tangents_and_ties_alone_never_hide_a_singular_slope() {
        for expr in [
            "sqrt(V(a))",
            "sqrt(V(a)*V(a))",
            "sqrt(max(V(a),0.0))",
            "sqrt(V(a)>0.0?V(a):0.0)",
        ] {
            let mut dev = model(expr);
            assert!(
                dev.try_stamp(&[0.0, 0.0], |_, _, _| {}, |_, _| {}).is_err(),
                "{expr}"
            );
        }
    }
}
