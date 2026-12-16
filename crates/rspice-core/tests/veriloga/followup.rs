//! Measurement side of tools/ci/veriloga_audit.py --followup.
//! Requests contain model inputs and sampling instructions only. The
//! independent expected values and comparisons stay in the Python suite.

use rspice_core::{Engine, Netlist, backends::BackendRecorder};
use rspice_veriloga::{CompilerOptions, VerilogACompiler, device::VerilogADevice};
use serde_json::{Value, json};
use std::path::Path;

fn device(source: &str) -> VerilogADevice {
    let options = CompilerOptions {
        equation_per_statement: true,
        ..CompilerOptions::default()
    };
    let report = VerilogACompiler::new(options)
        .compile_runtime(source, None)
        .unwrap();
    VerilogADevice::try_new_with_canonical_ir("X1", report.model, &report.canonical_ir, &[1, 2])
        .unwrap()
}

fn measure(request: &Value) -> Vec<f64> {
    let source = request["source"].as_str().unwrap();
    let x = request["bias"].as_f64().unwrap();
    let kind = request["kind"].as_str().unwrap();
    if kind == "matrix" {
        return vec![matrix(source, x, request["pullup"].as_bool().unwrap())];
    }
    let mut dev = device(source);
    let point = [x, 0.0];
    dev.begin_analysis(0);
    dev.set_analysis_step(true, false);
    dev.update_voltages(&point);
    let values = dev.try_evaluate().unwrap();
    assert_eq!(values.len(), 1);
    let mut got = vec![values[0]];
    if kind == "output" {
        return got;
    }
    if kind != "dynamic" {
        let mut jacobian = 0.0;
        dev.try_stamp(
            &point,
            |r, c, g| {
                if (r, c) == (1, 0) {
                    jacobian += g
                }
            },
            |_, _| {},
        )
        .unwrap();
        if kind == "slope" {
            return vec![got[0], jacobian];
        }
        assert_eq!(kind, "jacobian");
        got[0] = jacobian;
    }
    dev.set_analysis_type(1);
    for hz in [1.0, 10.0] {
        let mut ac = [0.0; 2];
        dev.try_stamp_small_signal_complex(&point, hz, |r, c, g, b| {
            if (r, c) == (1, 0) {
                ac[0] += g;
                ac[1] += b;
            }
        })
        .unwrap();
        got.extend(ac);
        if kind == "dynamic" {
            break;
        }
    }
    got
}

// Independent dense elimination. No production matrix or circuit solver.
fn solve(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> f64 {
    for i in 0..b.len() {
        let k = (i..b.len())
            .max_by(|&j, &k| a[j][i].abs().total_cmp(&a[k][i].abs()))
            .unwrap();
        a.swap(i, k);
        b.swap(i, k);
        assert!(a[i][i].abs() > 1e-16, "singular matrix at row {i}");
        let p = a[i][i];
        b[i] /= p;
        for x in &mut a[i] {
            *x /= p
        }
        let (above, rest) = a.split_at_mut(i);
        let (pivot, below) = rest.split_first_mut().unwrap();
        for (r, row) in above.iter_mut().enumerate().chain((i + 1..).zip(below)) {
            let f = row[i];
            b[r] -= f * b[i];
            for (value, &coefficient) in row.iter_mut().zip(pivot.iter()) {
                *value -= f * coefficient;
            }
        }
    }
    b[0]
}
fn matrix(src: &str, gate: f64, pullup: bool) -> f64 {
    let report = VerilogACompiler::new(CompilerOptions::default())
        .compile_runtime(src, None)
        .unwrap();
    let end = 2 + report.model.internal_nodes;
    let size = end + report.model.branch_sources.len();
    let mut dev = VerilogADevice::try_new_with_canonical_ir(
        "X1",
        report.model,
        &report.canonical_ir,
        &[1, 2],
    )
    .unwrap();
    dev.set_internal_node_indices(&(3..=end).collect::<Vec<_>>());
    dev.set_branch_current_indices(&((end + 1)..=size).collect::<Vec<_>>());
    let mut a = vec![vec![0.; size]; size];
    let mut b = vec![0.; size];
    let mut point = b.clone();
    point[1] = gate;
    if pullup {
        a[0][0] = 1e-3;
        b[0] = 5e-3;
    } else {
        b[0] = 1.;
    }
    a[1][1] = 1.;
    b[1] = gate;
    dev.try_stamp(&point, |r, c, v| a[r][c] += v, |r, v| b[r] += v)
        .unwrap();
    solve(a, b)
}

fn coupled(request: &Value, folder: &Path, index: usize) -> (String, Vec<f64>) {
    let path = folder.parent().unwrap().join(format!("model-{index}.vams"));
    let source = request["source"].as_str().unwrap();
    if path.exists() {
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
    } else {
        std::fs::write(&path, source).unwrap();
    }
    let recorder = BackendRecorder::new();
    let _guard = recorder.install();
    let kind = request["kind"].as_str().unwrap();
    let load = if kind.starts_with("cap") {
        "R1 p 0 1G\nC1 p 0 1p"
    } else {
        "R1 p 0 1k"
    };
    let deck = Netlist::parse(&format!(
        "* coupled\n.va \"{}\" module=dut\nX1 a p dut\nVa a 0 DC 0 AC 1\n{load}\n.end\n",
        path.display().to_string().replace('\\', "/")
    ))
    .unwrap();
    let engine = Engine::default();
    let got = match kind {
        "op" => vec![
            engine
                .run_dc_op(&deck)
                .unwrap()
                .try_voltage_named("p")
                .unwrap(),
        ],
        "ac" => {
            let points = engine.run_ac(&deck, &[1.0, 10.0]).unwrap();
            assert_eq!(points.len(), 2);
            let mut values = Vec::new();
            for (point, hz) in points.into_iter().zip([1.0_f64, 10.0]) {
                assert_eq!(point.frequency.to_bits(), hz.to_bits());
                let p = point
                    .node_names
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case("p"))
                    .unwrap();
                values.extend([point.voltages[p].re, point.voltages[p].im]);
            }
            values
        }
        "cap_rise" | "cap_end" | "idt_rise" | "idt_end" => {
            let result = engine.run_tran(&deck, 6e-9, 0.5e-9).unwrap();
            let p = result
                .node_names
                .iter()
                .position(|n| n.eq_ignore_ascii_case("p"))
                .unwrap();
            let index = result
                .time
                .iter()
                .position(|t| (*t - 2e-9).abs() < 1e-18)
                .expect("missing rising edge");
            assert!((result.time.last().unwrap() - 6e-9).abs() < 1e-18);
            vec![if kind.ends_with("rise") {
                result.voltages[p][index]
            } else {
                *result.voltages[p].last().unwrap()
            }]
        }
        _ => panic!("unknown analysis {kind}"),
    };
    (
        recorder
            .snapshot()
            .expect("missing backend evidence")
            .to_string(),
        got,
    )
}

#[test]
fn numerical_probes() {
    let Some(folder) = std::env::var_os("RSPICE_FOLLOWUP_PROBES") else {
        // Exercise the bridge, including its independent solve, during a
        // normal cargo test run without an external manifest.
        let src = "module dut(p,g); inout p,g; electrical p,g; analog I(p)<+V(p)/2; endmodule";
        assert!((matrix(src, 0.0, false) - 2.0).abs() < 1e-12);
        return;
    };
    let folder = Path::new(&folder);
    let input: Value =
        serde_json::from_slice(&std::fs::read(folder.join("requests.json")).unwrap()).unwrap();
    let mut rows = Vec::new();
    for (i, request) in input["requests"].as_array().unwrap().iter().enumerate() {
        let key = request["key"].as_str().unwrap();
        let (backend, values) = if key.starts_with("coupled/") {
            coupled(request, folder, i)
        } else {
            (
                format!("{:?}", VerilogADevice::RUNTIME_BACKEND),
                measure(request),
            )
        };
        assert!(values.iter().all(|v| v.is_finite()), "{key}: {values:?}");
        rows.push(json!({"key":key,"backend":backend,"values":values}));
    }
    let result = json!({"run":input["run"],"rows":rows});
    serde_json::to_writer(
        std::fs::File::create_new(folder.join("samples.json")).unwrap(),
        &result,
    )
    .unwrap();
}
