//! The canonical backend produces a device, and the device compiles.
//!
//! A generator test that only inspects the emitted text proves the text looks
//! right, which is not the property anyone needs. What matters is that the two
//! files fit together and fit the runtime: that `stamp.rs` names fields
//! `state.rs` actually declares, that the borrows inside a stamp are disjoint,
//! and that every stamper call matches a real signature with the right arity.
//! Only `rustc` can answer those, so this hands them to `rustc`.
//!
//! Most fixtures use a stub because linking `rspice-core`
//! would mean writing the device into its source tree. The stub carries the
//! exact signatures the emitted code calls and nothing else — if a call shape
//! drifts, this fails at the call site with the same message the real build
//! would give. Filter histories also run against the real standalone runtime
//! in a single shared host executable.

use rspice_veriloga::rust_backend::{
    RustBackendErrorKind, RustTranspileOptions, RustTranspiler, canonical,
};
use rspice_veriloga::{PipelineControl, PipelinePhase, VerilogACompiler};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[path = "canonical_device/filter_cases.rs"]
mod filter_cases;
#[path = "support/portable_math.rs"]
mod portable_math;
#[path = "support/portable_vectors.rs"]
mod portable_vectors;
#[path = "canonical_device/regressions.rs"]
mod regressions;
#[path = "canonical_device/runtime_host.rs"]
mod runtime_host;
mod support;
#[path = "canonical_device/tasks.rs"]
mod tasks;

use support::model_root;

#[test]
fn both_generation_apis_finalize_the_same_checkpoint_identity() {
    let identity = |gain| {
        let source =
            format!("module m(p); inout p; electrical p; analog I(p)<+{gain}.0*V(p); endmodule");
        let ir = VerilogACompiler::default()
            .compile_canonical_ir(&source)
            .unwrap();
        let device = canonical::generate_device(&ir, &options()).unwrap();
        let measured = RustTranspiler::new(options())
            .transpile_measured(&ir)
            .unwrap();
        assert_eq!(device, measured.output);
        let state = device
            .files
            .iter()
            .find(|f| f.relative_path == "state.rs")
            .unwrap();
        let line = state
            .contents
            .lines()
            .find(|s| s.contains("const CHECKPOINT_MODEL_IDENTITY:"))
            .unwrap();
        let id = line.split('"').nth(1).unwrap();
        assert_eq!(id.len(), 64);
        assert_ne!(id, "0".repeat(64));
        id.to_owned()
    };
    assert_eq!(identity(2), identity(2));
    assert_ne!(identity(2), identity(3));
}

#[test]
fn generated_indirect_sources_preserve_constraint_precision_and_noise() {
    let (state, stamp, noise) = generated_parts(
        "module constraint(p,q); inout p,q; electrical p,q; parameter integer enabled=1;
         analog if(enabled) V(p): V(q)==1e-20*V(p)+white_noise(4,\"input\"); endmodule",
        "indirect constraint",
    );
    run_generated_main("indirect constraint", &state, &stamp, &noise, r#"
#[derive(Default)] struct Capture(Vec<runtime::GeneratedNoiseComplex>);
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self, _:usize, process:runtime::GeneratedNoiseProcessEvaluationRef<'_>)->bool {
        if process.active {
            assert_eq!(process.psd,4.0);
            assert_eq!(process.injections.len(),1);
            self.0.push(process.injections[0].gain);
        }
        true
    }
}
let mut instance=device::state::Instance::new(&[0,1]);
assert_eq!(device::state::Instance::BRANCH_COUNT,1);
instance.set_branch_indices(&[2]);
instance.multiplicity=4.0;
let bias=[0.0,2.0,0.0];
let ctx=runtime::GeneratedEvalContext {voltages:&bias,temperature:300.15};
for enabled in [1.0,0.0,1.0] {
    instance.set_parameter("enabled",enabled).unwrap();
    instance.finalize_parameters().unwrap();
    let mut sink=[0.0;10];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
    assert_eq!(sink[0],-4.0*enabled,"KCL-only source coupling");
    assert_eq!(sink[1],1.0-enabled,"inactive source has one identity row");
    assert_eq!(sink[2],-2.0*enabled,"constraint companion input");
    assert_eq!(sink[3],1e-20*enabled,"tiny self derivative must survive");
    let mut capture=Capture::default();
    instance.evaluate_noise_processes_at_frequency(&ctx,1.0,&mut capture).unwrap();
    assert_eq!(capture.0.len(),enabled as usize);
    if enabled!=0.0 {
        assert_eq!((capture.0[0].re,capture.0[0].im),(0.5,0.0));
    }
    assert!(!ctx.evaluation_failed());
}
"#).unwrap_or_else(|report|panic!("{report}"));
}

#[test]
fn generated_indirect_sources_preserve_dynamic_constraint_signs_and_history() {
    for (index, lhs, rhs, imaginary, real) in [
        (0, "ddt(V(p,n))", "2*I(a)", "-w", "0.0"),
        (
            1,
            "V(p,n)",
            "sin(ddt(I(a)))+ddt(ddt(V(p,n)))",
            "0.0",
            "-w*w",
        ),
        (2, "idt(V(p,n),0.0)", "I(a)", "1.0/w", "0.0"),
    ] {
        let source = format!(
            "module constraint(p,n); inout p,n; electrical p,n;
            branch(n,p) a; analog V(a): {lhs}=={rhs}; endmodule"
        );
        let name = format!("indirect frequency {index}");
        let (state, stamp, noise) = generated_parts(&source, &name);
        run_generated_main(&name, &state, &stamp, &noise, &format!(r#"
let mut instance=device::state::Instance::new(&[0,1]);
assert_eq!(device::state::Instance::BRANCH_COUNT,1);
instance.set_branch_indices(&[2]);
instance.finalize_parameters().unwrap();
runtime::set_dynamic_operators_enabled(false);
let ctx=runtime::GeneratedEvalContext {{voltages:&[0.5,0.0,0.25],temperature:300.15}};
instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
let history=instance.capture_rollback_state();
for w in [0.125_f64,1.0,8.0] {{
    runtime::FREQUENCY_OMEGA.store(w.to_bits(),std::sync::atomic::Ordering::SeqCst);
    let mut response=[0.0;6];
    instance.stamp_reactive(&ctx,&mut runtime::GeneratedReactiveStamper {{sink:Some(&mut response)}});
    assert_eq!(response[0],if {index}==0 {{1.0}} else {{{imaginary}}},"node imaginary input: {{response:?}}");
    assert_eq!(response[3],{real},"node real input: {{response:?}}");
    // A single linear ddt uses the cached charge row; its capture records
    // branch ordinal + 1 and unscaled charge derivative. Operator chains
    // use frequency coefficients instead.
    assert_eq!(response[1],if {index}==0 {{-1.0}} else if {index}==1 {{w}} else {{0.0}},"dynamic coefficient input: {{response:?}}");
    assert_eq!(instance.capture_rollback_state(),history);
    assert!(!ctx.evaluation_failed());
}}
"#)).unwrap_or_else(|report|panic!("{report}"));
    }

    let (state, stamp, noise) = generated_parts(
        "module constraint(p,q); inout p,q; electrical p,q;
         analog V(p): ddt(V(q))==2*I(p); endmodule",
        "indirect transient",
    );
    run_generated_main(
        "indirect transient",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.set_branch_indices(&[2]);
instance.finalize_parameters().unwrap();
instance.set_timepoint(0.0,0.0,runtime::GeneratedDdtCoefficients::inactive());
let initial=runtime::GeneratedEvalContext {voltages:&[0.0,2.0,0.0],temperature:300.15};
instance.stamp(&initial,&mut runtime::GeneratedStamper::default());
instance.set_timepoint(0.5,0.5,runtime::GeneratedDdtCoefficients {
    active:true,derivative_scale:2.0,previous_value_scale:2.0,
    older_value_scale:0.0,previous_derivative_scale:0.0,
});
let accepted=instance.capture_rollback_state();
for _ in 0..2 {
    instance.begin_stateful_evaluation();
    let ctx=runtime::GeneratedEvalContext {voltages:&[0.0,4.0,0.5],temperature:300.15};
    let mut sink=[0.0;10];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
    assert_eq!(sink[0],-1.0);
    assert_eq!(sink[2],-3.0,"negative constraint residual");
    assert_eq!(sink[3],-2.0,"negative ddt Jacobian");
    assert_eq!(sink[4],2.0,"positive feedback Jacobian input");
    // The branch row integrates its own charge, with the row's sign.
    assert_eq!(instance.capture_persistent_state().ddt_previous,vec![-2.0]);
    instance.restore_rollback_state(&accepted);
    assert!(!ctx.evaluation_failed());
}
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn module_time_queries_execute_in_generated_hierarchy() {
    let (state, stamp, noise) = generated_parts_selected(
        include_str!("testdata/module_time_queries.va"),
        "module time queries",
        Some("top"),
    );
    let main = r#"
use runtime::{GeneratedSimulationParameters,SimulationParameter};
let mut environment=GeneratedSimulationParameters::default();
environment.try_set(SimulationParameter::TimeUnit,Some(17.0)).unwrap();
environment.try_set(SimulationParameter::TimePrecision,Some(23.0)).unwrap();
let mut instance=device::state::Instance::try_new_with_simulation_parameters(&[0],&[],&environment).unwrap();
let bias=[1.0];
let ctx=runtime::GeneratedEvalContext {voltages:&bias,temperature:300.15};
for time in [0.0,2e-9,7.25e-9] {
    instance.time=time;
    let mut sink=[0.0;32];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
    let expected=4.0+time/1e-9+time/1e-8;
    // The extended capture applies each branch's reference direction to KCL.
    for actual in [sink[12],sink[28]] {
        assert!((actual-expected).abs()<1e-12,"t={time:e}: {actual}, expected {expected}");
    }
    assert!(!ctx.evaluation_failed());
}
"#;
    run_generated_main("module time queries", &state, &stamp, &noise, main)
        .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_potential_sources_preserve_parallel_branch_identity() {
    for (source, active, sum) in [
        (
            "module parallel(p); inout p; thermal p,g; ground g; branch(p,g) a,b; analog begin Temp(a)<+2*Pwr(a); Temp(b)<+3*Pwr(b); end endmodule",
            2,
            8.0,
        ),
        (
            "module parallel(p); inout p; electrical p; branch(p) a,b; analog begin V(a)<+2*I(a); V(b)<+3*I(b); end endmodule",
            2,
            8.0,
        ),
        (
            "module parallel(p); inout p; electrical p; branch(p) a; analog begin V(a)<+2*I(a); V(a)<+3*I(a); end endmodule",
            1,
            5.0,
        ),
        (
            "module resistor(p); inout p; electrical p; parameter real r=2; analog V(p)<+r*I(p); endmodule module parallel(p); inout p; electrical p; resistor #(.r(2)) a(p); resistor #(.r(3)) b(p); endmodule",
            2,
            8.0,
        ),
    ] {
        let (state, stamp, noise) =
            generated_parts_selected(source, "parallel potential branches", Some("parallel"));
        let main = format!(
            r#"
let mut instance=device::state::Instance::new(&[0]);
assert_eq!(device::state::Instance::BRANCH_COUNT,{active});
instance.set_branch_indices(&(1..={active}).collect::<Vec<_>>());
instance.finalize_parameters().unwrap();
let bias=[0.0,1.0,2.0];
let ctx=runtime::GeneratedEvalContext {{ voltages:&bias, temperature:300.15 }};
let mut sink=[0.0;10];
instance.stamp(&ctx,&mut runtime::GeneratedStamper {{ sink:Some(&mut sink) }});
assert_eq!(sink[0],{active}.0,"each branch has its own structural coupling: {{sink:?}}");
assert_eq!(sink[1],0.0,"no unused solver rows: {{sink:?}}");
assert_eq!(sink[2],{sum:?},"each source reads its own current: {{sink:?}}");
assert_eq!(sink[4],5.0,"sum of source derivatives: {{sink:?}}");
assert_eq!(sink[9],{sum:?},"derivative columns retain branch identity: {{sink:?}}");
assert!(!ctx.evaluation_failed());
"#
        );
        run_generated_main("parallel potential branches", &state, &stamp, &noise, &main)
            .unwrap_or_else(|report| panic!("{report}"));
    }
}

#[test]
fn generated_parallel_potential_noise_preserves_branch_currents_and_destinations() {
    let (state, stamp, noise) = generated_parts(
        "module parallel(p); inout p; electrical p; branch(p) a,b; analog begin
         V(a)<+2*I(a)+white_noise(abs(I(a))+1,\"a\");
         V(b)<+3*I(b)+white_noise(abs(I(b))+2,\"b\"); end endmodule",
        "parallel potential noise",
    );
    run_generated_main(
        "parallel potential noise",
        &state,
        &stamp,
        &noise,
        r#"
#[derive(Default)] struct Capture(Vec<f64>);
impl runtime::GeneratedNoiseVisitor for Capture {
    fn visit(&mut self, _index:usize, value:runtime::GeneratedNoiseEvaluationRef<'_>)->bool {
        assert!(value.active); self.0.push(value.psd); true
    }
}
assert_eq!(device::noise::NOISE_SOURCES[0].branch_ordinal,Some(0));
assert_eq!(device::noise::NOISE_SOURCES[1].branch_ordinal,Some(1));
let mut instance=device::state::Instance::new(&[0]);
instance.set_branch_indices(&[1,2]);
instance.finalize_parameters().unwrap();
let bias=[0.0,1.0,2.0];
let ctx=runtime::GeneratedEvalContext { voltages:&bias, temperature:300.15 };
let mut capture=Capture::default();
instance.evaluate_noise_sources(&ctx,&mut capture).unwrap();
assert_eq!(capture.0,vec![2.0,4.0]);
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_hierarchy_preserves_instance_port_currents() {
    let (state, stamp, noise) = generated_parts_selected(
        "module child(p,q); inout p,q; electrical p,q; parameter real gain=1;
         analog begin if(gain>0) I(p)<+gain*V(p); I(q)<+3*I(<p>); end endmodule
         module top(p,q); inout p,q; electrical p,q;
         child #(.gain(1)) a(p,q); child #(.gain(2)) b(p,q); endmodule",
        "hierarchical port currents",
        Some("top"),
    );
    run_generated_main(
        "hierarchical port currents",
        &state,
        &stamp,
        &noise,
        r#"
assert_eq!(device::state::Instance::INTERNAL_STATE_NODES.len(), 2);
let mut instance=device::state::Instance::new(&[0,1,2,3]);
instance.finalize_parameters().unwrap();
let bias=[1.0,0.0,0.0,0.0];
let ctx=runtime::GeneratedEvalContext { voltages:&bias, temperature:300.15 };
let mut sink=[0.0;32];
instance.stamp(&ctx,&mut runtime::GeneratedStamper { sink:Some(&mut sink) });
let mut matrix=[[0.0;4];4];
for row in 0..4 {
    for col in 0..4 { matrix[row][col]=sink[12+4*row+col]; }
    let rhs=(0..4).map(|col| matrix[row][col]*bias[col]).sum::<f64>()-sink[28+row];
    assert!(rhs.abs()<1e-12,"{row}: {rhs}");
}
for pivot in (2..4).rev() {
    assert!((matrix[pivot][pivot]-1.0).abs()<1e-12);
    for row in 0..pivot {
        for col in 0..pivot {
            matrix[row][col]-=matrix[row][pivot]*matrix[pivot][col]/matrix[pivot][pivot];
        }
    }
}
assert!((matrix[0][0]-3.0).abs()<1e-12,"{matrix:?}");
assert!((matrix[1][0]-9.0).abs()<1e-12,"{matrix:?}");
assert!(!ctx.evaluation_failed());
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_flow_probes_preserve_simultaneous_jacobians() {
    let (state, stamp, noise) = generated_parts(
        "module flow(p,q); inout p,q; electrical p,q; analog begin I(q)<+3*I(p); I(p)<+2*V(p)+0.1*I(p); end endmodule",
        "simultaneous flow probes",
    );
    run_generated_main(
        "simultaneous flow probes",
        &state,
        &stamp,
        &noise,
        r#"
assert_eq!(device::state::Instance::INTERNAL_STATE_NODES, &[0]);
let mut instance=device::state::Instance::new(&[0,1,2]);
instance.finalize_parameters().unwrap();
let bias=[1.0,0.0,-2.0/0.9];
let ctx=runtime::GeneratedEvalContext { voltages:&bias, temperature:300.15 };
let mut sink=[0.0;32];
instance.stamp(&ctx,&mut runtime::GeneratedStamper { sink:Some(&mut sink) });
let matrix=|row:usize,col:usize| sink[12+4*row+col];
let pivot=matrix(2,2);
assert!((pivot-0.9).abs()<1e-12);
for (row,expected) in [(0,2.0/0.9),(1,6.0/0.9)] {
    let reduced=matrix(row,0)-matrix(row,2)*matrix(2,0)/pivot;
    assert!((reduced-expected).abs()<1e-12,"{row}: {reduced}");
}

for row in 0..3 {
    let rhs=(0..3).map(|col| matrix(row,col)*bias[col]).sum::<f64>()-sink[28+row];
    assert!(rhs.abs()<1e-12,"{row}: {rhs}");
}
assert!(!ctx.evaluation_failed());
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_switch_sources_preserve_current_and_parameter_restaging() {
    let (state, stamp, noise) = generated_parts(
        "module switched(p,q); inout p,q; electrical p,q; parameter integer mode=0; analog begin I(q)<+I(p); if(mode==0) I(p)<+3*V(p); else V(p)<+2*I(p); if(mode==2) begin I(p)<+5*V(p); V(p)<+3*I(p); V(p)<+4*I(p); end end endmodule",
        "switched source retention",
    );
    run_generated_main(
        "switched source retention",
        &state,
        &stamp,
        &noise,
        r#"
assert_eq!(device::state::Instance::INTERNAL_STATE_NODES,&[0]);
assert_eq!(device::state::Instance::BRANCH_COUNT,0);
let mut instance=device::state::Instance::new(&[0,1,2]);
for (mode,gain) in [(0.0,3.0),(1.0,0.5),(2.0,1.0/7.0),(0.0,3.0)] {
    instance.set_parameter("mode",mode).unwrap();
    instance.finalize_parameters().unwrap();
    let bias=[1.0,0.0,-gain];
    let ctx=runtime::GeneratedEvalContext{voltages:&bias,temperature:300.15};
    let mut sink=[0.0;32];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper{sink:Some(&mut sink)});
    let matrix=|row:usize,col:usize|sink[12+4*row+col];
    let pivot=matrix(2,2);
    assert!(pivot.abs()>0.1,"mode={mode}: {sink:?}");
    for row in [0,1] {
        let reduced=matrix(row,0)-matrix(row,2)*matrix(2,0)/pivot;
        assert!((reduced-gain).abs()<1e-12,"mode={mode},row={row}: {sink:?}");
    }
    assert!(!ctx.evaluation_failed());
}
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

/// `$port_connected` is the instance's own flag on the generated route too.
///
/// It used to fold to `1.0` there, so a card that left `opt` out took the
/// connected arm on the generated route and the other one on the `.va` route.
/// The flag is an instance-stage input, so changing it must also discard the
/// staged conductance.
#[test]
fn generated_port_connected_reads_the_cards_terminals() {
    let (state, stamp, noise) = generated_parts(
        "module optional_port(p, n, opt); inout p, n, opt; electrical p, n, opt;
         analog I(p, n) <+ ($port_connected(opt) ? 10.0 : 1.0) * V(p, n); endmodule",
        "port connected",
    );
    run_generated_main(
        "port connected",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1,2]);
instance.finalize_parameters().unwrap();
let bias=[1.0,0.0,0.0];
let ctx=runtime::GeneratedEvalContext{voltages:&bias,temperature:300.15};
for (connected,conductance) in [(3,10.0),(2,1.0),(0,1.0),(3,10.0)] {
    instance.set_connected_terminals(connected).unwrap();
    assert_eq!(instance.port_connected(2),Some(connected==3));
    let mut sink=[0.0;32];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper{sink:Some(&mut sink)});
    assert_eq!(sink[12],conductance,"{connected} connected terminals: {sink:?}");
    assert!(!ctx.evaluation_failed());
}
assert!(instance.set_connected_terminals(4).is_err());
assert_eq!(instance.port_connected(3),None);
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_switch_discontinuities_follow_acceptance_and_rollback() {
    let (state, stamp, noise) = generated_parts(
        "module switched(p); inout p; electrical p; analog if(V(p)>0) V(p)<+2*I(p); else I(p)<+3*V(p); endmodule",
        "switch discontinuity lifecycle",
    );
    run_generated_main(
        "switch discontinuity lifecycle",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let evaluate=|instance:&mut device::state::Instance,voltage:f64| {
    let ctx=runtime::GeneratedEvalContext {voltages:&[voltage,0.0],temperature:300.0};
    instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
    assert!(!ctx.evaluation_failed());
};
evaluate(&mut instance,-1.0);
assert!(!instance.discontinuity_rising());
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
let rollback=instance.capture_rollback_state();
for _ in 0..3 {
    evaluate(&mut instance,1.0);
    assert!(instance.discontinuity_rising());
}
instance.restore_rollback_state(&rollback);
evaluate(&mut instance,-1.0);
assert!(!instance.discontinuity_rising());
evaluate(&mut instance,1.0);
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
let checkpoint=instance.capture_persistent_state();
assert!(!instance.discontinuity_rising());
evaluate(&mut instance,-1.0);
assert!(instance.discontinuity_rising());
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
instance.restore_persistent_state(&checkpoint).unwrap();
evaluate(&mut instance,1.0);
assert!(!instance.discontinuity_rising());
let mut invalid=checkpoint;
invalid.event_variables[0]=2.0;
assert!(instance.restore_persistent_state(&invalid).unwrap_err().contains("switch-branch"));
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_switch_sources_preserve_noise_and_discarded_rhs_validation() {
    let (state, stamp, noise) = generated_parts(
        "module switched(p); inout p; electrical p; real process;
        analog begin process=white_noise(1,\"shared\"); V(p)<+2*process; I(p)<+5*process; V(p)<+3*process; V(p)<+4*process; end endmodule",
        "switch noise retention",
    );
    run_generated_main("switch noise retention", &state, &stamp, &noise, r#"
struct Capture(usize);
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self,_:usize,process:runtime::GeneratedNoiseProcessEvaluationRef<'_>)->bool {
        assert!(process.active);
        assert_eq!(process.psd,1.0);
        // The discarded flow arm's injection stays listed at zero gain.
        let live:Vec<_>=process.injections.iter().filter(|i|i.gain.re!=0.0||i.gain.im!=0.0).collect();
        assert_eq!(live.len(),1);
        assert_eq!(live[0].gain.re,-7.0);
        assert_eq!(live[0].gain.im,0.0);
        self.0+=1;
        true
    }
}
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let ctx=runtime::GeneratedEvalContext{voltages:&[0.0,0.0],temperature:300.0};
let mut capture=Capture(0);
instance.evaluate_noise_processes_at_frequency(&ctx,1.0,&mut capture).unwrap();
assert_eq!(capture.0,1);
assert!(!ctx.evaluation_failed());
"#).unwrap_or_else(|report|panic!("{report}"));
    let (state, stamp, noise) = generated_parts(
        "module switched(p); inout p; electrical p; analog begin I(p)<+ln(V(p)); V(p)<+I(p); end endmodule",
        "switch discarded RHS validation",
    );
    run_generated_main(
        "switch discarded RHS validation",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let ctx=runtime::GeneratedEvalContext{voltages:&[-1.0,0.0],temperature:300.0};
instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
assert!(ctx.evaluation_failed());
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_limexp_reports_and_converges_to_the_selected_equation() {
    use rspice_veriloga::LimexpMode;
    // A disabled branch has no valid proposal at the default enable=0.
    let source = "module diode(p); inout p; electrical p; parameter real enable=0.0; real i;
        analog begin
          if(enable>0.0) i=limexp(V(p)/enable); else i=limexp(V(p));
          I(p)<+i;
        end endmodule";
    for mode in [LimexpMode::Strict, LimexpMode::Legacy] {
        let (state, stamp, noise) = generated_parts_with_limexp(source, "diode", None, mode);
        let main = r#"
assert_eq!(device::state::Instance::LIMEXP_MODE, "MODE");
let mut d = device::state::Instance::new(&[0]);
d.finalize_parameters().unwrap();
let ctx = runtime::GeneratedEvalContext {voltages:&[81.0],temperature:300.15};
let strict = device::state::Instance::LIMEXP_MODE == "strict";
for i in 1..=6 {
    let mut sink=[0.0;12];
    d.stamp(&ctx,&mut runtime::GeneratedStamper{sink:Some(&mut sink)});
    assert!(!ctx.evaluation_failed());
    assert_eq!(d.limiter_converged(),!strict || i==6);
    if d.limiter_converged() {
        let slope = if strict {81.0_f64.exp()} else {80.0_f64.exp()};
        let value = if strict {slope} else {2.0*slope};
        assert!((sink[9]/value-1.0).abs()<1e-10);
        assert!((sink[10]/slope-1.0).abs()<1e-10);
    }
}
"#
        .replace("\"MODE\"", &format!("{:?}", mode.keyword()));
        run_generated_main(mode.keyword(), &state, &stamp, &noise, &main)
            .unwrap_or_else(|report| panic!("{report}"));
    }
}

#[test]
fn generated_limit_function_identifiers_preserve_state_and_unit_slope() {
    let source = r#"
module callback(p);
 inout p; electrical p;
 analog function real pnjlim;
  input real proposed,previous;
  input integer increment;
  pnjlim=min(proposed,previous+0.25*increment);
 endfunction
 analog I(p)<+$limit(V(p),pnjlim,1.6);
endmodule
"#;
    for typed in [false, true] {
        let source = if typed {
            source
                .replace("pnjlim", "clip")
                .replace("clip,1.6", "\"clip\",\"typed\",-1.0,1.6")
        } else {
            source.into()
        };
        let (state, stamp, noise) = generated_parts(&source, "limiter callback");
        let main = r#"
let mut instance=device::state::Instance::new(&[0]);
instance.finalize_parameters().unwrap();
for (proposed,expected) in [(0.0,0.0),(2.0,0.5),(2.0,1.0),(2.0,1.5),(2.0,2.0)] {
 let voltages=[proposed];
 let ctx=runtime::GeneratedEvalContext {voltages:&voltages,temperature:300.0};
 let mut sink=[0.0;12];
 instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
 assert_eq!(instance.canonical_limit.previous.as_slice(),[expected]);
 assert_eq!(instance.limiter_converged(),proposed==expected);
 assert_eq!(sink[10],1.0,"limiter callback slope must not replace the proposed-value Jacobian");
 assert!(!ctx.evaluation_failed());
}

"#;
        let main = if typed {
            main.replace("voltages=[proposed]", "voltages=[-proposed]")
                .replace("sink[10],1.0", "sink[10],-1.0")
        } else {
            main.into()
        };
        run_generated_main("limiter callback", &state, &stamp, &noise, &main)
            .unwrap_or_else(|report| panic!("{report}"));
    }
}

#[test]
fn generated_noise_evaluators_read_a_limited_voltage_as_proposed() {
    // Noise runs at a fixed operating point, not a Newton step, so both noise
    // evaluators bind the limiting-disabled forms of a built-in and a
    // function limiter.
    let source = r#"
module limited_noise(p);
 inout p; electrical p;
 real v,w;
 analog function real clip;
  input real proposed,previous;
  input integer increment;
  clip=min(proposed,previous+0.25*increment);
 endfunction
 analog begin
  v=$limit(V(p),"pnjlim",0.025,0.6);
  w=$limit(V(p),clip,1.6);
  I(p)<+V(p)+white_noise(4.0*v*w,"shot");
 end
endmodule
"#;
    let name = "limited noise";
    let (state, stamp, noise) = generated_parts(source, name);
    run_generated_main(name, &state, &stamp, &noise, r#"
struct Capture(f64);
impl runtime::GeneratedNoiseVisitor for Capture {
    fn visit(&mut self,_index:usize,value:runtime::GeneratedNoiseEvaluationRef<'_>)->bool { self.0=value.psd; true }
}
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self,_index:usize,value:runtime::GeneratedNoiseProcessEvaluationRef<'_>)->bool { self.0=value.psd; true }
}
let mut instance=device::state::Instance::new(&[0]);
instance.finalize_parameters().unwrap();
for proposed in [0.3_f64,2.0] {
    let voltages=[proposed];
    let ctx=runtime::GeneratedEvalContext { voltages:&voltages,temperature:300.0 };
    let mut source=Capture(-1.0);
    instance.evaluate_noise_sources(&ctx,&mut source).unwrap();
    let mut process=Capture(-1.0);
    instance.evaluate_noise_processes_at_frequency(&ctx,1.0,&mut process).unwrap();
    assert_eq!(source.0,4.0*proposed*proposed,"source at {proposed}");
    assert_eq!(process.0,4.0*proposed*proposed,"process at {proposed}");
    assert!(!ctx.evaluation_failed());
}
"#).unwrap_or_else(|report|panic!("{report}"));
}

#[test]
fn a_shared_noise_body_keeps_source_scaling_separate_from_process_gain() {
    let source = r#"
module shared_noise(p);
 inout p; electrical p;
 analog I(p)<+white_noise(V(p)*V(p),"shot");
endmodule
"#;
    let name = "shared noise";
    let (state, stamp, noise) = generated_parts(source, name);
    assert!(noise.contains("fn evaluate_noise("), "{noise}");
    run_generated_main(
        name,
        &state,
        &stamp,
        &noise,
        r#"
struct Capture(f64);
impl runtime::GeneratedNoiseVisitor for Capture {
    fn visit(&mut self,i:usize,v:runtime::GeneratedNoiseEvaluationRef<'_>)->bool {
        assert!(v.active); assert_eq!(i,0); self.0=v.psd; false
    }
}
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self,i:usize,v:runtime::GeneratedNoiseProcessEvaluationRef<'_>)->bool {
        assert_eq!(i,0); assert!(v.active);
        assert_eq!(v.injections[0].gain.re.abs(),2.0); self.0=v.psd; false
    }
}
let mut instance=device::state::Instance::new(&[0]);
instance.finalize_parameters().unwrap();
instance.multiplicity=4.0;
let ctx=runtime::GeneratedEvalContext { voltages:&[3.0],temperature:300.0 };
let mut capture=Capture(-1.);
instance.evaluate_noise_sources(&ctx,&mut capture).unwrap();
assert_eq!(capture.0,36.);
instance.evaluate_noise_processes_at_frequency(&ctx,1.0,&mut capture).unwrap();
assert_eq!(capture.0,9.);
assert!(instance.evaluate_noise_processes_at_frequency(&ctx,-1.0,&mut capture).is_err());
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

/// A noise process whose power depends on an operator harmonic balance
/// carries as an unknown of its own reads that operator's output from the
/// periodic frame, so periodic noise sampled over an orbit sees the orbit's
/// value there; without a frame it is the operating point's, a `ddt` zero
/// and an `idt` its initial condition.
#[test]
fn generated_grouped_noise_reads_a_carried_operators_output_from_the_periodic_frame() {
    let (state, stamp, noise) = generated_parts(
        "module carried_noise(p,n); inout p,n; electrical p,n; real r, q;
         analog begin
           r = ddt(V(p,n)); q = idt(V(p,n), 0.5);
           I(p,n) <+ V(p,n) + 1e-3*r*r + 1e-3*q;
           I(p,n) <+ white_noise(1.0 + abs(r), \"rate\");
           I(p,n) <+ white_noise(1.0 + abs(q), \"integral\");
         end endmodule",
        "carried noise",
    );
    assert!(
        state.contains(
            "HB_PERIODIC_SITES: &'static [crate::runtime::GeneratedPeriodicKind] = \
             &[crate::runtime::GeneratedPeriodicKind::Derivative, \
             crate::runtime::GeneratedPeriodicKind::Integral];"
        ),
        "the ddt and the idt must both be carried:\n{state}"
    );
    run_generated_main("carried noise", &state, &stamp, &noise, r#"
#[derive(Default)] struct Capture(Vec<f64>);
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self,_index:usize,value:runtime::GeneratedNoiseProcessEvaluationRef<'_>)->bool { self.0.push(value.psd); true }
}
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let voltages=[0.25,0.0];
let ctx=runtime::GeneratedEvalContext { voltages:&voltages,temperature:300.0 };
let mut held=Capture::default();
instance.evaluate_noise_processes_at_frequency(&ctx,1.0,&mut held).unwrap();
assert_eq!(held.0,vec![1.0,1.5],"operating point: ddt 0, idt its initial condition");
let frame:&'static runtime::GeneratedPeriodicFrame={
    let frame=Box::leak(Box::new(runtime::GeneratedPeriodicFrame::new(2)));
    frame.prepare(&[-3.0,2.0],&[]);
    frame
};
runtime::install_periodic_frame(Some(frame));
let mut orbit=Capture::default();
instance.evaluate_noise_processes_at_frequency(&ctx,1.0,&mut orbit).unwrap();
runtime::install_periodic_frame(None);
assert_eq!(orbit.0,vec![4.0,3.0],"orbit sample: each carried output as the frame supplies it");
assert!(!ctx.evaluation_failed());
"#).unwrap_or_else(|report|panic!("{report}"));
}

#[test]
fn generated_default_limit_preserves_state_unit_slope_and_affine_correction() {
    for (suffix, step) in [(",0.25", 0.25), ("", 0.7)] {
        let source = format!(
            "module bounded(p); inout p; electrical p;
            analog I(p)<+$limit(V(p){suffix}); endmodule"
        );
        let (state, stamp, noise) = generated_parts(&source, "default limiter");
        let main = format!(
            r#"
let mut instance=device::state::Instance::new(&[0]);
instance.finalize_parameters().unwrap();
for (proposed,expected) in [(0.0,0.0),(2.0,{step}),(2.0,2.0*{step})] {{
 let voltages=[proposed];
 let ctx=runtime::GeneratedEvalContext {{voltages:&voltages,temperature:300.0}};
 let mut sink=[0.0;12];
 instance.stamp(&ctx,&mut runtime::GeneratedStamper {{sink:Some(&mut sink)}});
 assert_eq!(instance.canonical_limit.previous.as_slice(),[expected]);
 assert_eq!(instance.limiter_converged(),proposed==expected);
 assert_eq!(sink[10],1.0,"limiting must preserve a unit Jacobian");
 assert_eq!(sink[9],proposed,"the corrected linear residual must equal its proposal");
 assert!(!ctx.evaluation_failed());
}}
"#
        );
        run_generated_main("default limiter", &state, &stamp, &noise, &main)
            .unwrap_or_else(|report| panic!("{report}"));
    }
}

#[test]
fn generated_default_limit_rejects_invalid_steps_and_preserves_extreme_proposals() {
    let source = "module bounded(p); inout p; electrical p; parameter real maxstep=0.25;
        analog I(p)<+$limit(V(p),maxstep); endmodule";
    let (state, stamp, noise) = generated_parts(source, "default limiter validation");
    run_generated_main(
        "default limiter validation",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0]);
instance.finalize_parameters().unwrap();
let voltage=[0.0];
let ctx=runtime::GeneratedEvalContext {voltages:&voltage,temperature:300.0};
instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
instance.set_parameter("maxstep",-1.0).unwrap();
instance.finalize_parameters().unwrap();
let voltage=[1.0];
let ctx=runtime::GeneratedEvalContext {voltages:&voltage,temperature:300.0};
instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
assert!(ctx.evaluation_failed());
assert_eq!(instance.canonical_limit.previous.as_slice(),[0.0]);
runtime::clear_evaluation_error();
instance.set_parameter("maxstep",0.25).unwrap();
instance.finalize_parameters().unwrap();
instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
assert!(!ctx.evaluation_failed());
assert_eq!(instance.canonical_limit.previous.as_slice(),[0.25]);
instance.set_parameter("maxstep",2.0_f64.powi(54)).unwrap();
instance.finalize_parameters().unwrap();
instance.canonical_limit.previous[0]=2.0_f64.powi(54);
instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
assert!(!ctx.evaluation_failed());
assert_eq!(instance.canonical_limit.previous.as_slice(),[1.0]);
assert!(instance.limiter_converged());
instance.set_parameter("maxstep",f64::MAX).unwrap();
instance.finalize_parameters().unwrap();
for proposed in [-f64::MAX,f64::MAX] {
 instance.canonical_limit.previous[0]=-proposed;
 let voltage=[proposed];
 let ctx=runtime::GeneratedEvalContext {voltages:&voltage,temperature:300.0};
 instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
 assert!(!ctx.evaluation_failed());
 assert_eq!(instance.canonical_limit.previous.as_slice(),[0.0]);
 assert!(!instance.limiter_converged());
}
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_quotient_range_preserves_higher_derivatives() {
    for (expression, bias, expected) in [
        ("ddx(1e308/(1e308*V(p)),V(p))", 0.01, [-1e4, 2e6]),
        ("ddx(ddx(1e308/(1e308*V(p)),V(p)),V(p))", 0.01, [2e6, -6e8]),
        ("ddx(1.6e308*V(p)/(3*V(p)-1),V(p))", 1.0, [-4e307, 1.2e308]),
        ("ddx(V(p)/V(p),V(p))", 1e-309, [0.0, 0.0]),
        ("ddx((2*V(p))/(3*V(p)),V(p))", 1e-309, [0.0, 0.0]),
        ("ddx((5*V(p))/(7*V(p)),V(p))", -1e-309, [0.0, 0.0]),
        ("ddx(ddx((2*V(p))/(3*V(p)),V(p)),V(p))", 1e-100, [0.0, 0.0]),
        ("ddx(1e308/(1e200+1e-200*V(p)),V(p))", 0.0, [-1e-292, 0.0]),
    ] {
        let source = format!(
            "module quotient(p); inout p; electrical p; analog I(p)<+{expression}; endmodule"
        );
        let (state, stamp, noise) = generated_parts(&source, expression);
        let main = format!(
            r#"
let mut instance=device::state::Instance::new(&[0]);
instance.finalize_parameters().unwrap();
let bias=[{bias:e}];
let ctx=runtime::GeneratedEvalContext {{voltages:&bias,temperature:300.0}};
let mut sink=[0.0;12];
instance.stamp(&ctx,&mut runtime::GeneratedStamper {{sink:Some(&mut sink)}});
for (actual,expected) in [sink[9],sink[10]].into_iter().zip([{:e},{:e}]) {{
    if expected==0.0 {{assert_eq!(actual,expected);}}
    else {{assert!((actual/expected-1.0).abs()<1e-12,"{{actual:e}} != {{expected:e}}");}}
}}
assert!(!ctx.evaluation_failed());
"#,
            expected[0], expected[1]
        );
        run_generated_main("quotient range", &state, &stamp, &noise, &main)
            .unwrap_or_else(|report| panic!("{report}"));
    }
}

#[test]
fn generated_packed_quotients_preserve_independent_tangents() {
    for (expression, bias, expected) in [
        (
            "1e308/(1e308*(V(p)+0.5*V(q)))",
            [0.005, 0.01],
            [100.0, -1e4, -5e3],
        ),
        (
            "ddx(1e308/(1e308*(V(p)+0.5*V(q))),V(p))",
            [0.005, 0.01],
            [-1e4, 2e6, 1e6],
        ),
        (
            "1.6e308*V(p)/(3*V(p)+V(q)-1)",
            [1.0, 0.0],
            [8e307, -4e307, -4e307],
        ),
    ] {
        let source = format!(
            "module packed_quotient(p,q); inout p,q; electrical p,q; analog I(p)<+{expression}; endmodule"
        );
        let (state, stamp, noise) = generated_parts(&source, expression);
        let main = format!(
            r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let bias=[{:e},{:e}];
let ctx=runtime::GeneratedEvalContext {{voltages:&bias,temperature:300.0}};
let mut sink=[0.0;12];
instance.stamp(&ctx,&mut runtime::GeneratedStamper {{sink:Some(&mut sink)}});
for (actual,expected) in sink[9..12].iter().copied().zip([{:e},{:e},{:e}]) {{
    assert!((actual/expected-1.0).abs()<1e-12,"{{actual:e}} != {{expected:e}}");
}}
assert!(!ctx.evaluation_failed());
"#,
            bias[0], bias[1], expected[0], expected[1], expected[2]
        );
        run_generated_main("packed quotient", &state, &stamp, &noise, &main)
            .unwrap_or_else(|report| panic!("{report}"));
    }
}

#[test]
fn generated_simparam_noise_apis_preserve_values_and_required_query_errors() {
    let source = r#"module query_noise(p); inout p; electrical p;
analog I(p)<+white_noise($simparam("pnjmaxi",1/V(p))+$simparam("tnom",1000)+$simparam("unavailable",25),"query");
endmodule"#;
    let (state, stamp, noise) = generated_parts(source, "query noise values");
    let capture = r#"
struct Capture(f64);
impl runtime::GeneratedNoiseVisitor for Capture {
    fn visit(&mut self,_:usize,value:runtime::GeneratedNoiseEvaluationRef<'_>)->bool { self.0=value.psd; true }
}
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self,_:usize,value:runtime::GeneratedNoiseProcessEvaluationRef<'_>)->bool { self.0=value.psd; true }
}
"#;
    let values = format!(
        r#"{capture}
let instance=device::state::Instance::new(&[0]);
for value in [None,Some(0.0),Some(3.0)] {{
    runtime::set_simparam_override(value);
    for voltage in [0.0,2.0] {{
        let ctx=runtime::GeneratedEvalContext {{voltages:&[voltage],temperature:300.15}};
        let expected=52.0+value.unwrap_or(1.0/voltage);
        for grouped in [false,true] {{
            runtime::clear_evaluation_error();
            let mut actual=Capture(-1.0);
            let result=if grouped {{instance.evaluate_noise_processes_at_frequency(&ctx,1.0,&mut actual)}}
                else {{instance.evaluate_noise_sources(&ctx,&mut actual)}};
            assert_eq!(result.is_ok(),expected.is_finite(),"grouped={{grouped}}, value={{value:?}}, voltage={{voltage}}");
            if expected.is_finite() {{ assert_eq!(actual.0,expected); assert!(!ctx.evaluation_failed()); }}
        }}
    }}
}}
"#
    );
    run_generated_main("query noise values", &state, &stamp, &noise, &values).unwrap();
    let source = r#"module query_guard(p); inout p; electrical p;
analog if ($simparam("imax")>0) I(p)<+white_noise(1,"guard"); endmodule"#;
    let (state, stamp, noise) = generated_parts(source, "required noise query");
    let required = format!(
        r#"{capture}
let instance=device::state::Instance::new(&[0]);
let ctx=runtime::GeneratedEvalContext {{voltages:&[0.0],temperature:300.15}};
for grouped in [false,true] {{
    runtime::clear_evaluation_error();
    let mut actual=Capture(-1.0);
    let result=if grouped {{instance.evaluate_noise_processes_at_frequency(&ctx,1.0,&mut actual)}}
        else {{instance.evaluate_noise_sources(&ctx,&mut actual)}};
    assert!(result.is_err(),"missing query hidden in noise predicate: grouped={{grouped}}");
    assert_eq!(actual.0,-1.0,"an invalid evaluation must not publish noise");
}}
"#
    );
    run_generated_main("required noise query", &state, &stamp, &noise, &required).unwrap();
}

#[test]
fn generated_simparam_defaults_capture_environment_and_validate_ranges() {
    let source = r#"module queries(p); inout p; electrical p;
parameter real supplied=0.0;
parameter real x=$simparam("imax",1.0/supplied);
parameter real y=2*x from [0:x*3];
analog I(p)<+x+y;
endmodule"#;
    let (state, stamp, noise) = generated_parts(source, "parameter query capture");
    let main = r#"
use runtime::{GeneratedSimulationParameters,SimulationParameter,GeneratedParameterAssignment as Assignment};
let mut environment=GeneratedSimulationParameters::default();
assert!(device::state::Instance::try_new_with_simulation_parameters(&[0],&[],&environment).is_err());
environment.try_set(SimulationParameter::Imax,Some(2.0)).unwrap();
let mut instance=device::state::Instance::try_new_with_simulation_parameters(&[0],&[],&environment).unwrap();
let bias=[0.0];
let ctx=runtime::GeneratedEvalContext {voltages:&bias,temperature:300.15};
let mut sink=[0.0;12];
instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
assert_eq!(sink[9],6.0);
environment.try_set(SimulationParameter::Imax,Some(9.0)).unwrap();
instance.finalize_parameters().unwrap();
assert_eq!(instance.params.values[1],2.0);
let before=instance.params.values;
assert!(instance.apply_parameters(&[Assignment::for_declared_scope("y",7.0)]).is_err());
assert_eq!(instance.params.values,before);
instance.apply_parameters(&[Assignment::for_declared_scope("y",5.0)]).unwrap();
let mut cloned=instance.clone();
cloned.finalize_parameters().unwrap();
assert_eq!(cloned.params.values,[0.0,2.0,5.0]);
let next=device::state::Instance::try_new_with_simulation_parameters(&[0],&[],&environment).unwrap();
assert_eq!(next.params.values,[0.0,9.0,18.0]);
"#;
    run_generated_main("parameter query capture", &state, &stamp, &noise, main)
        .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_simparam_required_defaults_respect_explicit_parameter_overrides() {
    let source = "module required(p); inout p; electrical p; parameter real x=$simparam(\"imax\"); analog I(p)<+x; endmodule";
    let (state, stamp, noise) = generated_parts(source, "required parameter query");
    let main = r#"
use runtime::{GeneratedSimulationParameters,SimulationParameter,GeneratedParameterAssignment as Assignment};
let mut environment=GeneratedSimulationParameters::default();
let error=device::state::Instance::try_new_with_simulation_parameters(&[0],&[],&environment).err().unwrap();
assert!(error.contains("imax"));
let mut given=device::state::Instance::try_new_with_simulation_parameters(&[0],&[Assignment::for_declared_scope("x",4.0)],&environment).unwrap();
given.finalize_parameters().unwrap();
assert_eq!(given.params.values,[4.0]);
environment.try_set(SimulationParameter::Imax,Some(0.0)).unwrap();
let zero=device::state::Instance::try_new_with_simulation_parameters(&[0],&[],&environment).unwrap();
assert_eq!(zero.params.values,[0.0]);
"#;
    run_generated_main("required parameter query", &state, &stamp, &noise, main)
        .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_simparams_preserve_selected_values_derivatives_and_missing_errors() {
    for order in 0..=2 {
        let mut expression = "$simparam(\"pnjmaxi\",V(p)*V(p)*V(p))".to_owned();
        for _ in 0..order {
            expression = format!("ddx({expression},V(p))");
        }
        let source = format!(
            "module queries(p); inout p; electrical p; analog I(p)<+{expression}; endmodule"
        );
        let (state, stamp, noise) = generated_parts(&source, "simulation parameter fallback");
        let main = r#"
let mut instance=device::state::Instance::new(&[0]);
instance.finalize_parameters().unwrap();
for configured in [f64::NAN,0.0,9.0,f64::NAN] {
    runtime::set_simparam_override((!configured.is_nan()).then_some(configured));
    for v in [0.25_f64,2.0,-3.0] {
        runtime::clear_evaluation_error();
        let bias=[v];
        let ctx=runtime::GeneratedEvalContext {voltages:&bias,temperature:300.15};
        let (expected,slope)=if configured.is_nan() {
            match ORDER {0=>(v.powi(3),3.0*v*v),1=>(3.0*v*v,6.0*v),_=>(6.0*v,6.0)}
        } else { (if ORDER==0 {configured} else {0.0},0.0) };
        let mut sink=[0.0;12];
        instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
        assert_eq!(sink[9],expected,"value at {v}");
        assert_eq!(sink[10],slope,"derivative at {v}");
        assert!(!ctx.evaluation_failed());
    }
}
"#
        .replace("ORDER", &order.to_string());
        run_generated_main(
            "simulation parameter fallback",
            &state,
            &stamp,
            &noise,
            &main,
        )
        .unwrap_or_else(|report| panic!("{report}"));
    }
    for (expression, expected, failed) in [
        ("$simparam(\"gmin\",1.0/V(p))", 1e-12, false),
        ("$simparam(\"tnom\")", 27.0, false),
        ("$simparam(\"imax\")", 0.0, true),
    ] {
        let source = format!(
            "module queries(p); inout p; electrical p; analog I(p)<+{expression}; endmodule"
        );
        let (state, stamp, noise) = generated_parts(&source, "required simulation parameter");
        let main = format!(
            r#"
let mut instance=device::state::Instance::new(&[0]);
instance.finalize_parameters().unwrap();
let bias=[0.0];
let ctx=runtime::GeneratedEvalContext {{voltages:&bias,temperature:300.15}};
runtime::clear_evaluation_error();
let mut sink=[0.0;12];
instance.stamp(&ctx,&mut runtime::GeneratedStamper {{sink:Some(&mut sink)}});
assert_eq!(ctx.evaluation_failed(),{failed});
if !{failed} {{ assert_eq!(sink[9],{expected:?}); }}
"#
        );
        run_generated_main(
            "required simulation parameter",
            &state,
            &stamp,
            &noise,
            &main,
        )
        .unwrap_or_else(|report| panic!("{report}"));
    }
}

#[test]
fn generated_homogeneous_math_preserves_values_and_derivatives_across_scales() {
    for op in ["hypot", "atan2"] {
        for derivative in 0..3 {
            let expression = format!("{op}(V(p),V(q))");
            let expression = match derivative {
                1 => format!("ddx({expression},V(p))"),
                2 => format!("ddx({expression},V(q))"),
                _ => expression,
            };
            let source = format!(
                "module planar(p,q); inout p,q; electrical p,q; analog I(p)<+{expression}; endmodule"
            );
            let (state, stamp, noise) = generated_parts(&source, &expression);
            let main=r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let scales=if DERIVATIVE==0 { [1e-200,1.0,1e200] } else { [1e-100,1.0,1e100] };
for scale in scales {
    for (a,b) in [(-1.0_f64,2.0_f64),(0.0,-2.0),(1.0,-1.0),(1.0,1.0)] {
        let (p,q)=(a*scale,b*scale);
        let expected=if HYPOT { let r=a.hypot(b); [p.hypot(q),a/r,b/r] }
                     else { let d=a*a+b*b; [p.atan2(q),(b/d)/scale,(-a/d)/scale] };
        let bias=[p,q];
        let ctx=runtime::GeneratedEvalContext {voltages:&bias,temperature:300.0};
        let mut sink=[0.0;12];
        instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
        let pairs=if DERIVATIVE==0 {vec![(sink[9],expected[0]),(sink[10],expected[1]),(sink[11],expected[2])]}
                  else {vec![(sink[9],expected[DERIVATIVE])]};
        for (actual,expected) in pairs {
            if expected==0.0 {assert_eq!(actual,expected);} else {assert!((actual/expected-1.0).abs()<1e-12,"{p},{q}: expected {expected}, got {actual}");}
        }
        assert!(!ctx.evaluation_failed());
    }
}
"#.replace("DERIVATIVE",&derivative.to_string()).replace("HYPOT",if op=="hypot" {"true"} else {"false"});
            run_generated_main(&expression, &state, &stamp, &noise, &main)
                .unwrap_or_else(|report| panic!("{report}"));
        }
    }
}

#[test]
fn generated_extrema_select_values_tangents_and_noise() {
    for (expression, p) in [
        ("max(V(p),sqrt(V(q)))", 1.0),
        ("max(sqrt(V(q)),V(p))", 1.0),
        ("min(V(p),sqrt(V(q)))", -1.0),
        ("min(sqrt(V(q)),V(p))", -1.0),
    ] {
        let source = format!(
            "module extrema(p,q); inout p,q; electrical p,q; parameter integer derivative=0; real a; analog begin a={expression}; if (derivative==1) a=ddx(a,V(p)); else if (derivative==2) a=ddx(a,V(q)); else if (derivative==3) a=ddx(ddx(a,V(q)),V(q)); I(p)<+a+white_noise(4.0+a,\"selected\"); end endmodule"
        );
        let (state, stamp, noise) = generated_parts(&source, "extrema device");
        let main = r#"
struct Capture(f64);
impl runtime::GeneratedNoiseVisitor for Capture {
    fn visit(&mut self,_index:usize,value:runtime::GeneratedNoiseEvaluationRef<'_>)->bool { self.0=value.psd; true }
}
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for derivative in 0..4 {
    instance.set_parameter("derivative",f64::from(derivative)).unwrap();
    let expected=match derivative {0=>P,1=>1.0,_=>0.0};
    for q in [-1.0,0.0] {
        runtime::clear_evaluation_error();
        let bias=[P,q];
        let ctx=runtime::GeneratedEvalContext {voltages:&bias,temperature:300.0};
        let mut sink=[0.0;12];
        instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
        assert_eq!(sink[9],expected,"value, derivative={derivative}, q={q}");
        assert_eq!(sink[10],if derivative==0 {1.0} else {0.0},"p tangent, derivative={derivative}, q={q}");
        assert_eq!(sink[11],0.0,"q tangent, derivative={derivative}, q={q}");
        let mut capture=Capture(-1.0);
        instance.evaluate_noise_sources(&ctx,&mut capture).unwrap();
        assert_eq!(capture.0,4.0+expected);
        assert!(!ctx.evaluation_failed());
    }
}
"#.replace("P", &format!("{p:.1}"));
        run_generated_main("extrema device", &state, &stamp, &noise, &main)
            .unwrap_or_else(|report| panic!("{report}"));
    }
}

/// Verilog-AMS LRM 2.4 section 4.3.2: `log` is the decimal logarithm, in the
/// generated device's value and in each derivative order it stamps.
#[test]
fn generated_log_is_the_decimal_logarithm() {
    for (order, expression) in [
        "log(V(p))",
        "ddx(log(V(p)),V(p))",
        "ddx(ddx(log(V(p)),V(p)),V(p))",
    ]
    .into_iter()
    .enumerate()
    {
        let source = format!(
            "module decimal_log(p,q); inout p,q; electrical p,q; analog I(p)<+{expression}; endmodule"
        );
        let (state, stamp, noise) = generated_parts(&source, expression);
        let main = r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let (x,l)=(100.0_f64,std::f64::consts::LN_10);
let expected=[[x.log10(),1.0/(x*l)],[1.0/(x*l),-1.0/(x*x*l)],[-1.0/(x*x*l),2.0/(x*x*x*l)]][ORDER];
let bias=[x,0.0];
let ctx=runtime::GeneratedEvalContext {voltages:&bias,temperature:300.0};
let mut sink=[0.0;12];
instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
if ORDER==0 { assert_eq!(sink[9],2.0); }
for (actual,expected) in [(sink[9],expected[0]),(sink[10],expected[1])] {
    assert!((actual/expected-1.0).abs()<=4.0*f64::EPSILON,"expected {expected}, got {actual}");
}
assert_eq!(sink[11],0.0);
assert!(!ctx.evaluation_failed());
"#
        .replace("ORDER", &order.to_string());
        run_generated_main(expression, &state, &stamp, &noise, &main)
            .unwrap_or_else(|report| panic!("{report}"));
    }
}

#[test]
fn generated_portable_transcendentals_preserve_default_and_stamp_bits() {
    let mut params = String::new();
    let mut body = String::new();
    let mut expected = Vec::new();
    for (i, &(op, arg, bits)) in portable_vectors::INPUTS.iter().enumerate() {
        params.push_str(&format!("parameter real y{i}={op}({arg});"));
        body.push_str(&format!("if (mode=={i}) I(x)<+{op}({arg}+V(x));"));
        expected.push(bits);
    }
    // MPFR-256 at exact binary64 inputs. Multiplying rounded intermediate
    // products, including x*sqrt(x), changes the final bit on these cases.
    for (x, p, bits) in [
        ("0.05", "1.5", 0x3f86_e5b7_d166_57e2),
        ("0.03", "3", 0x3efc_4fc1_df33_00dd),
        ("0.01", "4", 0x3e45_798e_e230_8c3a),
        ("0.03", "5", 0x3e5a_1788_7bc7_c917),
        ("0.03", "6", 0x3e09_0c5a_106d_dfc4),
        ("0.03", "7", 0x3db8_0bdb_94e4_5bef),
        ("0.03", "8", 0x3d67_159f_992d_250e),
    ] {
        let i = expected.len();
        params.push_str(&format!("parameter real y{i}=pow({x},{p});"));
        body.push_str(&format!("if (mode=={i}) I(x)<+pow(abs({x}+V(x)),{p});"));
        expected.push(bits);
    }
    let source = format!(
        "module t(x); inout x; electrical x;
        parameter integer mode=0; {params}
        analog begin {body} end endmodule"
    );
    let name = "portable math";
    let (state, stamp, noise) = generated_parts(&source, name);
    let main = format!(
        r#"
        let mut instance=device::state::Instance::new(&[0]);
        instance.finalize_parameters().unwrap();
        let ctx=runtime::GeneratedEvalContext {{ voltages:&[0.0],temperature:300.0 }};
        for (i,bits) in {expected:?}.into_iter().enumerate() {{
            instance.set_parameter("mode",i as f64).unwrap();
            assert_eq!(instance.params.values[i+1].to_bits(),bits,"default {{i}}");
            let mut sink=[0.0;12];
            instance.stamp(&ctx,&mut runtime::GeneratedStamper {{sink:Some(&mut sink)}});
            assert_eq!(sink[9].to_bits(),bits,"stamp {{i}}");
        }}"#
    );
    run_generated_main(name, &state, &stamp, &noise, &main)
        .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_mathematical_parameter_defaults_follow_overrides_atomically() {
    let expressions = [
        ("abs(-x)", "(-x).abs()"),
        ("fabs(-x)", "(-x).abs()"),
        ("sqrt(x)", "x.sqrt()"),
        ("exp(x)", "x.exp()"),
        ("ln(x)", "x.ln()"),
        ("log(x)", "x.log10()"),
        ("log10(x)", "x.log10()"),
        ("sin(x)", "x.sin()"),
        ("cos(x)", "x.cos()"),
        ("tan(x)", "x.tan()"),
        ("asin(x/4.0)", "(x/4.0).asin()"),
        ("acos(x/4.0)", "(x/4.0).acos()"),
        ("atan(x)", "x.atan()"),
        ("sinh(x)", "x.sinh()"),
        ("cosh(x)", "x.cosh()"),
        ("tanh(x)", "x.tanh()"),
        ("asinh(x)", "x.asinh()"),
        ("acosh(x)", "x.acosh()"),
        ("atanh(x/4.0)", "(x/4.0).atanh()"),
        ("floor(x/2.0)", "(x/2.0).floor()"),
        ("ceil(x/2.0)", "(x/2.0).ceil()"),
        ("pow(x,0.5)", "x.powf(0.5)"),
        ("x**1.5", "x.powf(1.5)"),
        ("hypot(x,2.0)", "x.hypot(2.0)"),
        ("atan2(x,-1.0)", "x.atan2(-1.0)"),
        ("min(x,2.0)", "x.min(2.0)"),
        ("max(x,2.0)", "x.max(2.0)"),
        ("min(x,sqrt(-1.0))", "x"),
        ("min(sqrt(-1.0),x)", "x"),
        ("max(x,sqrt(-1.0))", "x"),
        ("max(sqrt(-1.0),x)", "x"),
        (
            "x>1.0 ? ln(x-1.0) : 0.0",
            "if x>1.0 { (x-1.0).ln() } else {0.0}",
        ),
    ];
    let declarations = expressions
        .iter()
        .enumerate()
        .map(|(i, (expression, _))| format!("parameter real p{i}={expression};"))
        .collect::<String>();
    let source = format!(
        "module math_defaults(p); inout p; electrical p; parameter real x=2.0; {declarations} analog I(p)<+p0*V(p); endmodule"
    );
    let expected = expressions
        .iter()
        .map(|(_, expected)| *expected)
        .collect::<Vec<_>>()
        .join(",");
    let main = format!(
        r#"
let mut instance=device::state::Instance::new(&[0]);
instance.finalize_parameters().unwrap();
for x in [1.0_f64, 1.25, 2.0, 3.0] {{
    instance.set_parameter("x",x).unwrap();
    let expected=[{expected}];
    for (i,expected) in expected.into_iter().enumerate() {{
        let actual=instance.params.values[i+1];
        assert!((actual-expected).abs() <= 1e-14*expected.abs().max(1.0),"parameter {{i}}, x={{x}}, expected {{expected}}, got {{actual}}");
    }}
}}
let before=instance.params.values;
let given=instance.param_given.clone();
assert!(instance.set_parameter("x",0.0).is_err());
assert_eq!(instance.params.values,before);
assert_eq!(instance.param_given,given);
"#
    );
    let name = "mathematical defaults";
    let (state, stamp, noise) = generated_parts(&source, name);
    run_generated_main(name, &state, &stamp, &noise, &main)
        .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_signed_zero_factors_preserve_stamps_defaults_and_noise() {
    let source = r#"
module signed_zero(p,q);
inout p,q; electrical p,q;
parameter integer mode=0;
parameter real sign=-1, zero=0.0/sign;
parameter real minimum=min(zero,0.0), maximum=max(zero,0.0);
real z,a;
analog begin
    if (mode==0) z=0.0*V(q);
    else if (mode==1) z=0.0/V(q);
    else if (mode==2) z=0.0+V(q);
    else if (mode==3) z=V(q)-(-0.0);
    else if (mode==4) z=pow(0.0*V(q),0.5);
    else if (mode==5) z=pow(sqrt(0.0*V(q)),0.5);
    else if (mode==6) z=min(0.0*V(q),-0.0);
    else z=max(0.0*V(q),-0.0);
    a=atan2(z,-1.0);
    I(p)<+V(p)*a+white_noise(4.0+a,"branch_cut");
end
endmodule
"#;
    let name = "signed zero device";
    let (state, stamp, noise) = generated_parts(source, name);
    run_generated_main(name, &state, &stamp, &noise, r#"
struct Capture(f64);
impl runtime::GeneratedNoiseVisitor for Capture {
    fn visit(&mut self,_index:usize,value:runtime::GeneratedNoiseEvaluationRef<'_>)->bool { self.0=value.psd; true }
}
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self,_index:usize,value:runtime::GeneratedNoiseProcessEvaluationRef<'_>)->bool { self.0=value.psd; true }
}
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for sign in [-1.0_f64,1.0] {
    instance.set_parameter("sign",sign).unwrap();
    assert_eq!(instance.params.values[2].to_bits(), (0.0/sign).to_bits());
    assert_eq!(instance.params.values[3].to_bits(), (0.0/sign).to_bits());
    assert_eq!(instance.params.values[4].to_bits(), (0.0/sign).to_bits());
}
for mode in 0..8 {
    instance.set_parameter("mode",f64::from(mode)).unwrap();
    for q in if mode==2 || mode==3 {[-0.0_f64,0.0]} else {[-2.0,2.0]} {
        let z:f64=match mode {0|6|7=>0.0*q,1=>0.0/q,2=>0.0+q,3=>q-(-0.0),4=>(0.0*q).powf(0.5),_=>(0.0*q).sqrt().powf(0.5)};
        let expected=z.atan2(-1.0);
        let bias=[1.0,q];
        let ctx=runtime::GeneratedEvalContext { voltages:&bias,temperature:300.0 };
        let mut sink=[0.0;12];
        instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
        assert_eq!(sink[9],expected,"value mode={mode}, q={q:?}");
        assert_eq!(sink[10],expected,"Jacobian mode={mode}, q={q:?}");
        let mut source=Capture(-1.0);
        instance.evaluate_noise_sources(&ctx,&mut source).unwrap();
        let mut process=Capture(-1.0);
        instance.evaluate_noise_processes_at_frequency(&ctx,1.0,&mut process).unwrap();
        assert_eq!(source.0,4.0+expected,"source mode={mode}, q={q:?}");
        assert_eq!(process.0,4.0+expected,"process mode={mode}, q={q:?}");
        assert!(!ctx.evaluation_failed());
    }
}
"#).unwrap_or_else(|report|panic!("{report}"));
}

#[test]
fn generated_ddx_preserves_domain_errors_in_stamps_and_noise() {
    for (expression, valid_psd) in [
        ("ddx(V(p)%V(q),V(p))", "1.0"),
        ("ddx(ddx(V(p)%V(q),V(p)),V(p))", "2.0"),
        ("min(ddx(0.0/V(q),V(p))+V(p),V(p))", "1.0"),
        ("max(ddx(0.0/V(q),V(p))+V(p),V(p))", "1.0"),
    ] {
        let source = format!(
            "module derivative_domain(p,q); inout p,q; electrical p,q; real d; analog begin
             d=V(q)<0 ? 3 : {expression};
             I(p)<+(d>0 ? 1 : 0)+white_noise(d>0 ? 1 : 2,\"checked\"); end endmodule"
        );
        let name = "checked derivative device";
        let (state, stamp, noise) = generated_parts(&source, name);
        let main = r#"
struct Capture(f64);
impl runtime::GeneratedNoiseVisitor for Capture {
    fn visit(&mut self,_index:usize,value:runtime::GeneratedNoiseEvaluationRef<'_>)->bool { self.0=value.psd; true }
}
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self,_index:usize,value:runtime::GeneratedNoiseProcessEvaluationRef<'_>)->bool { self.0=value.psd; true }
}
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for (q,fails) in [(-1.0,false),(0.0,true),(2.0,false)] {
    let bias=[5.0,q];
    let ctx=runtime::GeneratedEvalContext { voltages:&bias,temperature:300.0 };
    runtime::clear_evaluation_error();
    instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
    assert_eq!(ctx.evaluation_failed(),fails,"stamp at {q}");
    runtime::clear_evaluation_error();
    let mut source=Capture(-1.0);
    assert_eq!(instance.evaluate_noise_sources(&ctx,&mut source).is_err(),fails,"noise at {q}");
    runtime::clear_evaluation_error();
    let mut process=Capture(-1.0);
    assert_eq!(instance.evaluate_noise_processes_at_frequency(&ctx,1.0,&mut process).is_err(),fails,"noise process at {q}");
    if !fails {
        let expected=if q<0.0 {1.0} else {VALID_PSD};
        assert_eq!(source.0,expected,"noise at {q}");
        assert_eq!(process.0,expected,"noise process at {q}");
    }
}
"#.replace("VALID_PSD", valid_psd);
        run_generated_main(name, &state, &stamp, &noise, &main)
            .unwrap_or_else(|report| panic!("{report}"));
    }
}

#[test]
fn generated_ddx_preprocessing_does_not_cache_failed_operands() {
    let work = "g=g+sin(g);".repeat(12);
    let source = format!(
        "module derivative_stage(p); inout p; electrical p; real g,d; analog begin
         g=$temperature; {work} d=ddx(g%$temperature,V(p)); I(p)<+(d>0 ? 1 : 2)*V(p); end endmodule"
    );
    let name = "checked derivative preprocessing";
    let (state, stamp, noise) = generated_parts(&source, name);
    assert!(
        stamp.contains("_preprocess("),
        "fixture must use cached preprocessing"
    );
    run_generated_main(
        name,
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0]);
instance.finalize_parameters().unwrap();
for (temperature,fails) in [(0.0,true),(300.0,false),(0.0,true)] {
    for _ in 0..2 {
        runtime::clear_evaluation_error();
        let ctx=runtime::GeneratedEvalContext { voltages:&[1.0],temperature };
        instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
        assert_eq!(ctx.evaluation_failed(),fails,"at {temperature}");
    }
}
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_integer_arithmetic_finalizes_defaults_before_evaluation() {
    let (state, stamp, noise) = generated_parts(
        "module integer_defaults(p,n); inout p,n; electrical p,n; parameter integer numerator=5, denominator=2; parameter real quotient=numerator/denominator; parameter real overflow=2147483647+1; localparam real reciprocal=2**-1; integer q; analog begin q=V(p,n); I(p,n)<+quotient+(q/denominator)+0.25*V(p,n)+reciprocal; end endmodule",
        "integer arithmetic defaults",
    );
    run_generated_main(
        "integer arithmetic defaults",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
assert_eq!(instance.params.values, [5.0,2.0,2.0,-2147483648.0]);
instance.set_parameter("numerator", -5.0).unwrap();
assert_eq!(instance.params.values[2], -2.0);
let bias=[5.0,0.0];
let ctx=runtime::GeneratedEvalContext { voltages:&bias,temperature:300.0 };
let mut sink=[0.0;12];
instance.stamp(&ctx,&mut runtime::GeneratedStamper { sink:Some(&mut sink) });
assert_eq!(sink[9],1.25);
assert_eq!(sink[10],0.25);
let valid=instance.params.values;
assert!(instance.set_parameter("denominator",0.0).is_err());
assert_eq!(instance.params.values, valid);
assert!(!ctx.evaluation_failed());
"#,
    )
    .unwrap();
}

#[test]
fn generated_analog_conversions_match_runtime_and_keep_zero_slope() {
    let name = "generated analog conversions";
    let source = "module convert(p,n); inout p,n; electrical p,n; integer q; analog begin q=$rtoi(V(p,n)); I(p,n)<+$itor(q)/2+$clog2(q)+0.25*V(p,n); end endmodule";
    let (state, stamp, noise) = generated_parts(source, name);
    run_generated_main(
        name,
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for (v, converted) in [(-2.8,31.),(0.2,0.),(1.1,0.5),(8.1,7.),(9.2,8.5)] {
    let bias=[v,0.0];
    let ctx=runtime::GeneratedEvalContext { voltages:&bias,temperature:300.0 };
    let mut real=[0.0;12];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper { sink:Some(&mut real) });
    assert_eq!(real[9],converted+0.25*v,"at {v}: {real:?}");
    assert_eq!(real[10],0.25);
    assert!(!ctx.evaluation_failed());
}
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_integer_assignments_and_bitwise_operations_execute_shared_semantics() {
    let source = r#"
module integer_generated(p,n);
inout p,n; electrical p,n;
parameter integer mask=3;
parameter integer shifted=mask<<1;
integer q, a[0:1];
analog function integer round_input;
    input x; real x;
    round_input=x;
endfunction
analog begin
    q=V(p,n); a[0]=V(p,n); a[1]=-V(p,n);
    I(p,n)<+q+a[0]-a[1]+round_input(V(p,n))+0.25*V(p,n)+shifted+(q&3)+(q^2)+(q|4)+~q+(q<<1)+(q>>1)
             + (q ? (^a[0])/2 : 0);
end
endmodule
"#;
    let name = "generated checked integers";
    let (state, stamp, noise) = generated_parts(source, name);
    run_generated_main(name,&state,&stamp,&noise,r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for v in [-2.5_f64,-1.5,-0.5,0.49,0.5,1.25,1.5,2.5] {
    let q=v.round() as i32;
    let expected=4.0*f64::from(q)+0.25*v+6.0+f64::from((q&3)+(q^2)+(q|4)+!q+(q<<1))+f64::from(((q as u32)>>1) as i32);
    let bias=[v,0.0];
    let ctx=runtime::GeneratedEvalContext { voltages:&bias,temperature:300.0 };
    let mut real=[0.0;12];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper { sink:Some(&mut real) });
    assert_eq!(real[9],expected,"at {v}: {real:?}");
    assert_eq!(real[10],0.25);
    assert!(!ctx.evaluation_failed());
}
"#).unwrap_or_else(|report|panic!("{report}"));
}

#[test]
fn generated_integer_noise_conditions_cannot_hide_conversion_errors() {
    let source = r#"module bad_integer_noise(p,n); inout p,n; electrical p,n; integer q; analog begin q=V(p,n); I(p,n)<+white_noise(q ? 1.0 : 2.0,"integer"); end endmodule"#;
    let name = "checked integer noise condition";
    let (state, stamp, noise) = generated_parts(source, name);
    run_generated_main(name,&state,&stamp,&noise,r#"
struct Capture;
impl runtime::GeneratedNoiseVisitor for Capture {
    fn visit(&mut self,_index:usize,_value:runtime::GeneratedNoiseEvaluationRef<'_>)->bool { true }
}
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self,_index:usize,_value:runtime::GeneratedNoiseProcessEvaluationRef<'_>)->bool { true }
}
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for (v,fails) in [(1.5,false),(2147483647.5,true)] {
    let bias=[v,0.0];
    let ctx=runtime::GeneratedEvalContext { voltages:&bias,temperature:300.0 };
    runtime::clear_evaluation_error();
    assert_eq!(instance.evaluate_noise_sources(&ctx,&mut Capture).is_err(),fails);
    runtime::clear_evaluation_error();
    assert_eq!(instance.evaluate_noise_processes_at_frequency(&ctx,1.0,&mut Capture).is_err(),fails);
}
"#).unwrap_or_else(|report|panic!("{report}"));
}

#[test]
fn generated_integer_preprocessing_does_not_cache_failed_conversions() {
    for (name, declaration, rhs, configure) in [
        (
            "integer_model_stage",
            "parameter real bias=2.5;",
            "bias",
            "instance.set_parameter(\"bias\",input).unwrap(); instance.finalize_parameters().unwrap();",
        ),
        ("integer_temperature_stage", "", "$temperature", ""),
    ] {
        let work = "g=g+sin(g);".repeat(12);
        let source = format!(
            "module {name}(p,n); inout p,n; electrical p,n; {declaration} integer q; real g; analog begin g={rhs}; {work} q=g; I(p,n)<+(q ? g : 2.0)*V(p,n); end endmodule"
        );
        let (state, stamp, noise) = generated_parts(&source, name);
        assert!(
            stamp.contains("_preprocess("),
            "fixture must execute cached preprocessing"
        );
        run_generated_main(
            name,
            &state,
            &stamp,
            &noise,
            &format!(
                r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for input in [3000000000.0,0.49] {{
    {configure}
    for _ in 0..2 {{
        runtime::clear_evaluation_error();
        let ctx=runtime::GeneratedEvalContext {{ voltages:&[1.0,0.0],temperature:input }};
        instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
        assert_eq!(ctx.evaluation_failed(),input>1e9,"input {{input}}");
    }}
}}
"#
            ),
        )
        .unwrap_or_else(|report| panic!("{name}: {report}"));
    }
}

#[test]
fn generated_integer_initializers_import_the_shared_conversion() {
    let name = "generated integer initializer";
    let (state, stamp, noise) = generated_parts(
        "module init_integer(p,n); inout p,n; electrical p,n; integer q=1.5; analog I(p,n)<+q+0.25*V(p,n); endmodule",
        name,
    );
    run_generated_main(
        name,
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let ctx=runtime::GeneratedEvalContext { voltages:&[1.0,0.0],temperature:300.0 };
let mut values=[0.0;12];
instance.stamp(&ctx,&mut runtime::GeneratedStamper { sink:Some(&mut values) });
assert_eq!(values[9],2.25);
assert_eq!(values[10],0.25);
assert!(!ctx.evaluation_failed());
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_integer_noise_metadata_uses_finalized_parameters_and_rounded_assignments() {
    let source = r#"module integer_noise(p,n); inout p,n; electrical p,n; parameter integer shift=1; parameter integer mask=1<<shift; integer q; analog begin q=V(p,n); I(p,n)<+white_noise((q&3)+mask,"integer"); end endmodule"#;
    let name = "generated integer noise";
    let (state, stamp, noise) = generated_parts(source, name);
    run_generated_main(name,&state,&stamp,&noise,r#"
struct Capture(f64);
impl runtime::GeneratedNoiseVisitor for Capture {
    fn visit(&mut self,_index:usize,value:runtime::GeneratedNoiseEvaluationRef<'_>)->bool { self.0=value.psd; true }
}
let mut instance=device::state::Instance::new(&[0,1]);
for (shift,mask) in [(1.0,2.0),(32.0,0.0)] {
    instance.set_parameter("shift",shift).unwrap();
    instance.finalize_parameters().unwrap();
    for v in [-1.5_f64,0.5,2.5] {
        let bias=[v,0.0];
        let ctx=runtime::GeneratedEvalContext { voltages:&bias,temperature:300.0 };
        let mut capture=Capture(f64::NAN);
        instance.evaluate_noise_sources(&ctx,&mut capture).unwrap();
        assert_eq!(capture.0,f64::from((v.round() as i32)&3)+mask);
        assert!(!ctx.evaluation_failed());
    }
}
"#).unwrap_or_else(|report|panic!("{report}"));
}

#[test]
fn generated_integer_failures_survive_boolean_control_flow() {
    let source = "module checked_integer(p,n); inout p,n; electrical p,n; integer q; analog begin q=0; if(V(p,n)>0.0) q=V(p,n); if(q) I(p,n)<+1.0; else I(p,n)<+2.0; end endmodule";
    let name = "generated invalid integer condition";
    let (state, stamp, noise) = generated_parts(source, name);
    run_generated_main(
        name,
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for (v,fails) in [(-2147483649.0,false),(1.5,false),(2147483647.5,true)] {
    let bias=[v,0.0];
    let ctx=runtime::GeneratedEvalContext { voltages:&bias,temperature:300.0 };
    runtime::clear_evaluation_error();
    instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
    assert_eq!(ctx.evaluation_failed(),fails,"at {v}");
}
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_real_modulo_does_not_erase_invalid_noise_metadata() {
    let source = "module invalid_remainder(p,n); inout p,n; electrical p,n; analog I(p,n)<+white_noise(0.0%V(p,n),\"source\"); endmodule";
    let name = "zero numerator remainder noise metadata";
    let (state, stamp, noise) = generated_parts(source, name);
    run_generated_main(
        name,
        &state,
        &stamp,
        &noise,
        r#"
struct Capture;
impl runtime::GeneratedNoiseVisitor for Capture {
    fn visit(&mut self,_index:usize,_value:runtime::GeneratedNoiseEvaluationRef<'_>)->bool { true }
}
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for v in [1.0,0.0] {
    let bias=[v,0.0];
    let ctx=runtime::GeneratedEvalContext { voltages:&bias,temperature:300.0 };
    let result=instance.evaluate_noise_sources(&ctx,&mut Capture);
    assert_eq!(result.is_err(),v==0.0,"0 % {v}: {result:?}");
}
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_real_modulo_preserves_reactive_jacobians() {
    let source = "module reactive_remainder(p,n); inout p,n; electrical p,n; analog I(p,n)<+ddt(V(p,n)%(2.0+V(p,n))); endmodule";
    let name = "generated reactive real modulo";
    let (state, stamp, noise) = generated_parts(source, name);
    run_generated_main(name,&state,&stamp,&noise,r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
runtime::set_dynamic_operators_enabled(false);
for v in [-2.75_f64,-0.75,0.5,1.25] {
    let bias=[v,0.0];
    let ctx=runtime::GeneratedEvalContext { voltages:&bias,temperature:300.0 };
    instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
    let mut reactive=[0.0;6];
    instance.stamp_reactive(&ctx,&mut runtime::GeneratedReactiveStamper { sink:Some(&mut reactive) });
    // This first-order interface reports capacitance; the solver applies j*w.
    assert_eq!(reactive[0],1.0-(v/(2.0+v)).trunc());
    assert!(!ctx.evaluation_failed());
}
"#).unwrap_or_else(|report|panic!("{report}"));
}

#[test]
fn generated_real_modulo_preserves_values_and_derivatives() {
    for (index, (expression, expected_value, expected_slope)) in [
        (
            "(10.0+V(p,n)*V(p,n)*V(p,n))%(2.0+V(p,n)*V(p,n)*V(p,n))",
            "a%b",
            "(1.0-q)*3.0*v*v",
        ),
        (
            "ddx((10.0+V(p,n)*V(p,n)*V(p,n))%(2.0+V(p,n)*V(p,n)*V(p,n)),V(p,n))",
            "(1.0-q)*3.0*v*v",
            "(1.0-q)*6.0*v",
        ),
        (
            "ddx(ddx((10.0+V(p,n)*V(p,n)*V(p,n))%(2.0+V(p,n)*V(p,n)*V(p,n)),V(p,n)),V(p,n))",
            "(1.0-q)*6.0*v",
            "(1.0-q)*6.0",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("generated real modulo {index}");
        let source = format!(
            "module remainder(p,n); inout p,n; electrical p,n; analog I(p,n)<+{expression}; endmodule"
        );
        let (state, stamp, noise) = generated_parts(&source, &name);
        run_generated_main(
            &name,
            &state,
            &stamp,
            &noise,
            &format!(
                r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for v in [-3.0_f64,-0.75,0.5,1.25] {{
    let bias=[v,0.0];
    let a=10.0+v*v*v;
    let b=2.0+v*v*v;
    let q=(a/b).trunc();
    let ctx=runtime::GeneratedEvalContext {{ voltages:&bias,temperature:300.0 }};
    let mut real=[0.0;12];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper {{ sink:Some(&mut real) }});
    assert!((real[9]-({expected_value})).abs()<1e-10,"value: {{real:?}}");
    assert!((real[10]-({expected_slope})).abs()<1e-10,"Jacobian: {{real:?}}");
    assert!(!ctx.evaluation_failed());
}}
"#
            ),
        )
        .unwrap_or_else(|report| panic!("{expression}: {report}"));
    }
}

#[test]
fn generated_derivative_domains() {
    for (label, expression, x, current, gain) in [
        (
            "bounded exponential curvature",
            "ddx(__rspice_limited_exp(V(p,n)),V(p,n))",
            1.0,
            std::f64::consts::E,
            std::f64::consts::E,
        ),
        (
            "nested bounded exponential curvature",
            "ddx(ddx(__rspice_limited_exp(V(p,n)),V(p,n)),V(p,n))",
            0.0,
            1.0,
            1.0,
        ),
        (
            "tanh gain",
            "1e16*ddx(tanh(V(p,n)),V(p,n))",
            20.0,
            0.16993417021166356,
            -0.3398683404233271,
        ),
        ("zero power", "pow(abs(V(p,n)),exponent)", 0.0, 0.0, 0.0),
        ("flat sqrt", "sqrt(max(V(p,n)-1.0,0.0))", 0.0, 0.0, 0.0),
        (
            "flat ddx",
            "ddx(sqrt(V(p,n)>1.0?V(p,n)-1.0:0.0),V(p,n))",
            0.0,
            0.0,
            0.0,
        ),
        (
            "large log",
            "ddx(log((1.25+V(p,n))*1e308),V(p,n))",
            0.0,
            0.34743558552260145,
            -0.27794846841808113,
        ),
        (
            "tiny ln",
            "ddx(ln((1.25+V(p,n))*1e-309),V(p,n))",
            0.0,
            0.8,
            -0.64,
        ),
        (
            "large root",
            "ddx(pow((1.25+V(p,n))*1e307,0.5)/sqrt(1e307),V(p,n))",
            0.0,
            0.4472135954999579,
            -0.17888543819998318,
        ),
        (
            "fractional power",
            "ddx(pow((1.25+V(p,n))*1e307,fraction)/pow(1e307,fraction),V(p,n))",
            0.0,
            0.21147425268811282,
            -0.1268845516128677,
        ),
    ] {
        let source = format!(
            "module gain(p,n); inout p,n; electrical p,n; parameter real exponent=1.001; parameter real fraction=0.25; analog I(p,n)<+{expression}; endmodule"
        );
        let (state, stamp, noise) = generated_parts(&source, label);
        let main = format!(
            r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let ctx=runtime::GeneratedEvalContext {{voltages:&[{x:?},0.0],temperature:300.0}};
let mut sink=[0.0;12];
instance.stamp(&ctx,&mut runtime::GeneratedStamper {{sink:Some(&mut sink)}});
assert!((sink[9]-({current:?})).abs()<1e-9 && (sink[10]-({gain:?})).abs()<1e-9, "{{sink:?}}");
assert!(!ctx.evaluation_failed());
"#
        );
        run_generated_main(label, &state, &stamp, &noise, &main)
            .unwrap_or_else(|report| panic!("{label}: {report}"));
    }
}

#[test]
fn generated_inverse_hyperbolic_gain_keeps_finite_curvature() {
    for op in ["asinh", "acosh"] {
        let source = format!(
            "module gain(p,n); inout p,n; electrical p,n; analog I(p,n)<+ddx({op}(1e200*V(p,n)),V(p,n)); endmodule"
        );
        let (state, stamp, noise) = generated_parts(&source, op);
        run_generated_main(
            op,
            &state,
            &stamp,
            &noise,
            r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let ctx=runtime::GeneratedEvalContext {voltages:&[1.25,0.0],temperature:300.0};
let mut sink=[0.0;12];
instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
assert!((sink[9]-0.8).abs()<1e-12 && (sink[10]+0.64).abs()<1e-12, "{sink:?}");
assert!(!ctx.evaluation_failed());
"#,
        )
        .unwrap_or_else(|report| panic!("{op}: {report}"));
    }
}

#[test]
fn generated_nested_ddx_mathematical_jacobians_include_both_operands() {
    for (op, second, third) in [
        ("hypot", "9.0/d.powf(1.5)", "-27.0*(2.0*v+3.0)/d.powf(2.5)"),
        (
            "atan2",
            "-3.0*dp/d.powi(2)",
            "6.0*dp*dp/d.powi(3)-12.0/d.powi(2)",
        ),
    ] {
        let source = format!(
            "module nested_math(p,n); inout p,n; electrical p,n; analog I(p,n)<+ddx(ddx({op}(V(p,n),V(p,n)+3.0),V(p,n)),V(p,n)); endmodule"
        );
        let (state, stamp, noise) = generated_parts(&source, op);
        let main = format!(
            r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for v in [0.25_f64,0.75,1.25,3.0,5.0] {{
    let d=2.0*v*v+6.0*v+9.0;
    let dp=4.0*v+6.0;
    let bias=[v,0.0];
    let ctx=runtime::GeneratedEvalContext {{voltages:&bias,temperature:300.0}};
    let mut sink=[0.0;12];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper {{sink:Some(&mut sink)}});
    for (actual,expected) in [(sink[9],{second}),(sink[10],{third})] {{
        assert!((actual/expected-1.0).abs()<1e-11,"V={{v}}: expected {{expected}}, got {{actual}}");
    }}
    assert!(!ctx.evaluation_failed());
}}
"#
        );
        run_generated_main(op, &state, &stamp, &noise, &main)
            .unwrap_or_else(|report| panic!("{report}"));
    }
}

#[test]
fn generated_nested_ddx_stamps_higher_order_jacobians() {
    for (index, body) in [
        "analog I(p,n)<+ddx(ddx(V(p,n)*V(p,n)*V(p,n),V(p,n)),V(p,n));",
        "real x,y; analog begin x=V(p,n)*V(p,n)*V(p,n); y=ddx(x,V(p,n)); I(p,n)<+ddx(y,V(p,n)); end",
        "parameter integer count=3; real x; integer k; analog begin x=0; for(k=0;k<count;k=k+1) x=x+V(p,n)*V(p,n)*V(p,n); I(p,n)<+ddx(ddx(x,V(p,n)),V(p,n))/3; end",
    ].into_iter().enumerate() {
        let source=format!("module nested(p,n); inout p,n; electrical p,n; {body} endmodule");
        let name=format!("generated nested ddx {index}");
        let (state,stamp,noise)=generated_parts(&source,&name);
        run_generated_main(&name,&state,&stamp,&noise,r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for v in [-0.8,0.0,1.3] {
    let bias=[v,0.0];
    let ctx=runtime::GeneratedEvalContext { voltages:&bias,temperature:300.0 };
    let mut real=[0.0;12];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper { sink:Some(&mut real) });
    assert!((real[10]-6.0).abs()<1e-10,"Jacobian: {real:?}");
    assert!(!ctx.evaluation_failed());
}
"#).unwrap_or_else(|report|panic!("{body}: {report}"));
    }
}

#[test]
fn generated_index_checks_keep_dead_reads_guarded_and_retryable() {
    let source = "module indexed(p,n); inout p,n; electrical p,n; real a[-1:1],x;
        analog begin if(V(p,n)>0) x=a[10+V(p,n)]; I(p,n)<+0; end endmodule";
    let (state, stamp, noise) = generated_parts(source, "guarded index checks");
    run_generated_main(
        "guarded index checks",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for (v,failed) in [(-0.5,false),(0.5,true),(-0.5,false),(0.5,true)] {
    runtime::clear_evaluation_error();
    instance.begin_stateful_evaluation();
    let bias=[v,0.0];
    let ctx=runtime::GeneratedEvalContext{voltages:&bias,temperature:300.15};
    let mut sink=[0.0;32];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper{sink:Some(&mut sink)});
    assert_eq!(ctx.evaluation_failed(),failed);
}
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_indexed_arrays_preserve_higher_derivatives() {
    let source = "module indexed(p,n); inout p,n; electrical p,n;
        parameter real slot=-0.5; real a[-1:1]; integer k;
        analog begin a[slot]=pow(V(p,n),4);
        for(k=0;k<3;k=k+1) a[slot]=ddx(a[slot],V(p,n));
        I(p,n)<+a[slot]; end endmodule";
    let (state, stamp, noise) = generated_parts(source, "indexed higher derivatives");
    run_generated_main(
        "indexed higher derivatives",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for v in [-0.75_f64,0.0,1.25] {
    instance.begin_stateful_evaluation();
    let bias=[v,0.0];
    let ctx=runtime::GeneratedEvalContext{voltages:&bias,temperature:300.15};
    let mut sink=[0.0;32];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper{sink:Some(&mut sink)});
    assert!((sink[10]-24.0).abs()<1e-12,"Jacobian: {sink:?}");
    assert!((sink[20]+sink[10]*v-24.0*v).abs()<1e-12,"current: {sink:?}");
    assert!(!ctx.evaluation_failed());
}
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_defaults_capture_context_and_roll_back_invalid_changes() {
    let (state, stamp, noise) = generated_parts(
        "module setup(p,n); inout p,n; electrical p,n;
         parameter real g=2;
         parameter real a=$temperature+g;
         parameter real b=$vt(g);
         parameter real c=$vt;
         parameter real d=$mfactor+g from [0:10];
         parameter real e=$port_connected(n)?g:1;
         analog I(p,n)<+(a+b+c+d+e)*V(p,n); endmodule",
        "instance defaults",
    );
    run_generated_main(
        "instance defaults",
        &state,
        &stamp,
        &noise,
        r#"
use device::state::{Instance,ParameterContext};
let mut instance=Instance::new(&[1,0]);
assert_eq!(instance.parameter_state("d"),Some((3.0,false)));
assert_eq!(instance.parameter_state("e"),Some((2.0,false)));
let context=ParameterContext {
    temperature:360.0, thermal_voltage_per_kelvin:0.125,
    multiplicity:5.0, connected_terminals:1,
};
let other=Instance::try_new_with_parameter_context(&[1,0],&[],&Default::default(),context).unwrap();
instance.set_parameter_context(context).unwrap();
assert_eq!(instance.params.values,other.params.values);
instance.set_parameter("g",3.0).unwrap();
assert_eq!(instance.params.values,[3.0,363.0,0.375,45.0,8.0,1.0]);
assert!(instance.set_multiplicity(8.0).is_err());
assert!(instance.set_connected_terminals(3).is_err());
instance.finalize_parameters().unwrap();
assert_eq!(instance.params.values,[3.0,363.0,0.375,45.0,8.0,1.0]);
assert_eq!(instance.port_connected(1),Some(false));
instance.set_connected_terminals(2).unwrap();
instance.set_multiplicity(7.0).unwrap();
assert_eq!(instance.params.values,[3.0,363.0,0.375,45.0,10.0,3.0]);
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_environment_precedes_instance_validation() {
    let (state, stamp, noise) = generated_parts(
        r#"module configured(p,n); inout p,n; electrical p,n;
           parameter real t=$temperature from [330:450];
           parameter real scaled=t*$mfactor from [700:1100];
           parameter real vt=$vt from [40:50];
           parameter real pin=$port_connected(n)?1:0 from [0:0.5];
           analog I(p,n)<+($simparam$str("instance")=="X1" ? scaled : vt)*V(p,n);
           endmodule"#,
        "configured",
    );
    run_generated_main(
        "generated setup environment",
        &state,
        &stamp,
        &noise,
        r#"
use device::state::Instance;
use runtime::GeneratedInstanceEnvironment;
let env=GeneratedInstanceEnvironment {
    instance_name:"X1", temperature:360.0, thermal_voltage_per_kelvin:0.125,
    multiplicity:3.0, connected_terminals:Some(1),
};
let build=|environment| Instance::try_new_with_environment(&[1,0], &[], &Default::default(), environment);
assert!(build(GeneratedInstanceEnvironment{multiplicity:1.0, ..env}).is_err());
assert!(build(GeneratedInstanceEnvironment{connected_terminals:None, ..env}).is_err());
assert!(build(GeneratedInstanceEnvironment{instance_name:"", ..env}).is_err());
let mut instance=build(env).unwrap();
assert_eq!(instance.parameter_state("scaled"), Some((1080.0,false)));
assert_eq!(instance.parameter_state("vt"), Some((45.0,false)));
assert_eq!(instance.port_connected(1), Some(false));
assert!(instance.set_thermal_context(370.0, 0.125).is_err());
assert_eq!(instance.parameter_state("t"), Some((360.0,false)));
instance.set_thermal_context(350.0, 0.125).unwrap();
assert_eq!(instance.parameter_state("scaled"), Some((1050.0,false)));
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_setup_checks_array_selectors_and_limexp_bounds_after_overrides() {
    let (state, stamp, noise) = generated_parts(
        "module setup(p); inout p; electrical p;
         parameter real gain=2;
         parameter real taps[1:2]={gain,4};
         parameter integer k=2;
         parameter real selected=taps[k]+1;
         parameter real scaled=limexp(gain);
         parameter real y=2.0 from [0:limexp(gain)];
         analog I(p)<+(scaled+selected+y)*V(p); endmodule",
        "array and limexp defaults",
    );
    run_generated_main(
        "array and limexp defaults",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance = device::state::Instance::new(&[0]);
assert_eq!(instance.parameter_state("selected"), Some((5.0,false)));
assert_eq!(instance.parameter_state("scaled"), Some((runtime::rspice_limexp(2.0),false)));
instance.set_parameter("k",1.0).unwrap();
instance.set_parameter("gain",85.0).unwrap();
assert_eq!(instance.parameter_state("scaled"), Some((runtime::rspice_limexp(85.0),false)));
assert_eq!(instance.parameter_state("selected"), Some((86.0,false)));
let before=instance.params.values;
assert!(instance.set_parameter("gain",0.0).unwrap_err().contains("y"));
assert_eq!(instance.params.values,before);
assert!(instance.set_parameter("k",3.0).unwrap_err().contains("array index"));
assert_eq!(instance.params.values,before);
instance.set_parameter("k",2.0).unwrap();
assert_eq!(instance.parameter_state("selected"), Some((5.0,false)));
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_parameter_arrays_validate_environment_dependent_elements() {
    let name = "temperature dependent arrays";
    let (state, stamp, noise) = generated_parts(
        "module m(p,n); inout p,n; electrical p,n;
         parameter real t=$temperature;
         parameter real a[1:0]='{t,2*t} from [0:750];
         parameter real coeff=1.0;
         parameter integer hidden[0:0]='{coeff*1e7};
         localparam integer taps[0:0]='{t/100.0};
         analog I(p,n)<+a[0]+a[1]+taps[0]; endmodule",
        name,
    );
    run_generated_main(
        name,
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
for (temperature, expected) in [(300.0,903.0),(360.0,1084.0)] {
    instance.set_thermal_context(temperature,8.62e-5).unwrap();
    let ctx=runtime::GeneratedEvalContext{voltages:&[0.,0.],temperature};
    let mut sink=[0.0;32];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper{sink:Some(&mut sink)});
    assert_eq!(sink[28],expected);
    assert!(!ctx.evaluation_failed());
}
assert!(instance.set_thermal_context(400.0,8.62e-5).is_err());
assert_eq!(instance.parameter_state("t"),Some((360.0,false)));
assert!(instance.set_parameter("coeff",300.0).is_err());
assert_eq!(instance.parameter_state("coeff"),Some((1.0,false)));
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_parameter_array_values_preserve_initialization_jacobians_and_atomic_updates() {
    let (state, stamp, noise) = generated_parts(
        r#"
module coefficients(p,n); inout p,n; electrical p,n;
 parameter real gain=2.0;
 parameter real taps[2:1][0:1]='{'{gain,gain+1.0},'{gain+2.0,gain+3.0}};
 parameter real offset[0:0]='{8'd255+8'd2};
 parameter integer weights[3:2]='{1.5,-1.5};
 aliasparam tuning=taps;
 real copied[4:5][-1:0];
 integer index;
 analog begin
   copied=taps;
   index=1;
   I(p,n)<+taps[index][0]*V(p,n)*V(p,n)+copied[4][-1]*V(p,n)+weights[3]+offset[0];
 end
endmodule
"#,
        "generated parameter arrays",
    );
    run_generated_main(
        "generated parameter arrays",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
let taps=device::state::Instance::PARAMETER_DESCRIPTORS.iter().find(|parameter| parameter.name=="taps").unwrap();
assert!(taps.is_array);
assert_eq!(taps.default, None);
assert_eq!(taps.aliases, &["tuning"]);
assert!(!device::state::Instance::PARAMETER_DESCRIPTORS[0].is_array);
for gain in [2.0_f64,4.0] {
    instance.set_parameter("gain",gain).unwrap();
    for v in [0.5_f64,-0.25] {
        let bias=[v,0.0];
        let ctx=runtime::GeneratedEvalContext{voltages:&bias,temperature:300.15};
        let mut sink=[0.0;32];
        instance.stamp(&ctx,&mut runtime::GeneratedStamper{sink:Some(&mut sink)});
        assert!(!ctx.evaluation_failed());
        assert!((sink[10]-(2.0*(gain+2.0)*v+gain)).abs()<1e-12,"Jacobian: {sink:?}");
        let expected_current=(gain+2.0)*v*v+gain*v+3.0;
        assert!((sink[28]-expected_current).abs()<1e-12,"positive terminal current: {sink:?}");
        assert!((sink[29]+expected_current).abs()<1e-12,"negative terminal current: {sink:?}");
        let before=instance.capture_rollback_state();
        let error=instance.apply_parameters(&[
            runtime::GeneratedParameterAssignment::for_declared_scope("gain",99.0),
            runtime::GeneratedParameterAssignment::for_declared_scope("tuning",0.0),
        ]).unwrap_err();
        assert!(error.contains("is an array"),"{error}");
        assert_eq!(instance.params[0],gain);
        assert_eq!(instance.capture_rollback_state(),before);
    }
}
"#,
    )
    .expect("generated parameter arrays compile and execute");
}

#[test]
fn generated_dynamic_expressions_preserve_small_signal_chain_rules() {
    for (index, (expression, static_real, dynamic_real, imaginary)) in [
        (
            "max(V(p,n)+ddt(V(p,n)),0.0)",
            "if v>0.0 {1.0} else {0.0}",
            "0.0",
            "if v>0.0 {w} else {0.0}",
        ),
        (
            "min(V(p,n)+idt(V(p,n),0.0),0.0)",
            "if v<0.0 {1.0} else {0.0}",
            "0.0",
            "if v<0.0 {-1.0/w} else {0.0}",
        ),
        (
            "ddx(max(V(p,n)*V(p,n)*V(p,n)+ddt(V(p,n)*V(p,n)*V(p,n)),1.0),V(p,n))",
            "if v>1.0 {6.0*v} else {0.0}",
            "0.0",
            "if v>1.0 {6.0*v*w} else {0.0}",
        ),
        (
            "ddx(ddx(ddt(V(p,n)*V(p,n)*V(p,n)),V(p,n)),V(p,n))",
            "0.0",
            "0.0",
            "6.0*w",
        ),
        (
            "hypot(V(p,n)+ddt(V(p,n)),2.0)",
            "v/v.hypot(2.0)",
            "0.0",
            "v/v.hypot(2.0)*w",
        ),
        (
            "atan2(V(p,n)+idt(V(p,n),0.0),2.0)",
            "2.0/(v*v+4.0)",
            "0.0",
            "-2.0/(v*v+4.0)/w",
        ),
        // ddx(f(V+ddt(V)),V)=f'(V+ddt(V))*(1+s). Linearizing the
        // remaining f' adds another (1+s), giving f''*(1+2s+s*s).
        (
            "ddx(hypot(V(p,n)+ddt(V(p,n)),2.0),V(p,n))",
            "4.0/(v*v+4.0).powf(1.5)",
            "-4.0/(v*v+4.0).powf(1.5)*w*w",
            "8.0/(v*v+4.0).powf(1.5)*w",
        ),
        (
            "ddx(atan2(V(p,n)+ddt(V(p,n)),2.0),V(p,n))",
            "-4.0*v/(v*v+4.0).powi(2)",
            "4.0*v/(v*v+4.0).powi(2)*w*w",
            "-8.0*v/(v*v+4.0).powi(2)*w",
        ),
        (
            "ddx(1e308/(1e308*(V(p,n)+ddt(V(p,n)))),V(p,n))",
            "2.0/v.powi(3)",
            "-2.0/v.powi(3)*w*w",
            "4.0/v.powi(3)*w",
        ),
        ("sin(ddt(V(p,n)))", "0.0", "0.0", "w"),
        ("exp(ddt(V(p,n)))", "0.0", "0.0", "w"),
        ("sin(V(p,n)+ddt(V(p,n)))", "v.cos()", "0.0", "v.cos()*w"),
        ("(V(p,n)+ddt(V(p,n)))*ddt(V(p,n))", "0.0", "0.0", "v*w"),
        ("ddt(ddt(V(p,n)))", "0.0", "-w*w", "0.0"),
        ("idt(V(p,n),0.0)", "0.0", "0.0", "-1.0/w"),
        ("idt(idt(V(p,n),0.0),0.0)", "0.0", "-1.0/(w*w)", "0.0"),
        ("ddt(idt(V(p,n),0.0))", "0.0", "1.0", "0.0"),
        ("idt(ddt(V(p,n)),0.0)", "0.0", "1.0", "0.0"),
        ("ddt(ddt(ddt(V(p,n))))", "0.0", "0.0", "-w*w*w"),
        (
            "sin(V(p,n)+idt(V(p,n),0.25))",
            "(v+0.25).cos()",
            "0.0",
            "-(v+0.25).cos()/w",
        ),
        ("exp(ddt(ddt(V(p,n))))", "0.0", "-w*w", "0.0"),
        (
            "ddt(sin(V(p,n)+ddt(V(p,n))))",
            "0.0",
            "-v.cos()*w*w",
            "v.cos()*w",
        ),
        ("ddx(ddt(V(p,n)*V(p,n)),V(p,n))", "0.0", "0.0", "2.0*w"),
        (
            "ddx(ddt(V(p,n)*V(p,n)),V(p,n))*V(p,n)",
            "0.0",
            "0.0",
            "2.0*v*w",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let source = format!(
            "module nonlinear_dynamic(p,n); inout p,n; electrical p,n; analog I(p,n)<+{expression}; endmodule"
        );
        let name = format!("nonlinear dynamic chain {index}");
        let (state, stamp, noise) = generated_parts(&source, &name);
        let body = format!(
            r#"
let mut instance = device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
runtime::set_dynamic_operators_enabled(false);
for v in [0.5_f64, -0.75, 1.25] {{
let bias = [v,0.0];
let ctx = runtime::GeneratedEvalContext {{ voltages: &bias, temperature: 123.0 }};
let mut real = [0.0;12];
instance.stamp(&ctx, &mut runtime::GeneratedStamper {{ sink: Some(&mut real) }});
assert!((real[10]-({static_real})).abs()<1e-12, "static derivative: {{real:?}}");
let history = instance.capture_rollback_state();
for w in [0.125_f64, 1.0, 3.5, 100.0] {{
runtime::FREQUENCY_OMEGA.store(w.to_bits(), std::sync::atomic::Ordering::SeqCst);
let mut reactive = [0.0;6];
instance.stamp_reactive(&ctx, &mut runtime::GeneratedReactiveStamper {{ sink: Some(&mut reactive) }});
let expected_imaginary: f64 = {imaginary};
let expected_real: f64 = {dynamic_real};
assert!((reactive[0]-expected_imaginary).abs()<1e-12*(1.0+expected_imaginary.abs()), "imaginary derivative at {{v}}, {{w}}: {{reactive:?}}");
assert!((reactive[3]-expected_real).abs()<1e-12*(1.0+expected_real.abs()), "real correction at {{v}}, {{w}}: {{reactive:?}}");
assert_eq!(instance.capture_rollback_state(), history, "frequency evaluation changed operator history");
assert!(!ctx.evaluation_failed());
}}
}}
assert!(!device::state::Instance::ONE_STEP_DAE_SPLIT_SAFE);
"#
        );
        run_generated_main(&name, &state, &stamp, &noise, &body)
            .unwrap_or_else(|report| panic!("{expression}: {report}"));
    }
}

#[test]
fn generated_frequency_keeps_gain_products_and_cancelling_charge_terms() {
    for (index, (statements, omega, expected, imaginary)) in [
        (
            "I(p,n)<+1e-250*ddt(1e-250*ddt(V(p,n)))",
            1e150,
            -1e-200,
            false,
        ),
        (
            "I(p,n)<+1e250*ddt(1e250*ddt(V(p,n)))",
            1e-100,
            -1e300,
            false,
        ),
        ("I(p,n)<+a*ddt(b*ddt(V(p,n)))", 1e150, -1e-200, false),
        // At bias the two inputs are 1 and 2. Both tangents reach the
        // same lane, so the product rule is a sum with a common divisor.
        (
            "x=1+ddt(a*ddt(V(p,n))); I(p,n)<+b*(x*(2+3*ddt(a*ddt(V(p,n)))))",
            1e150,
            -5e-200,
            false,
        ),
        (
            "x=ddt(ddt(V(p,n))); I(p,n)<+(a+a*x)*(a-a*k*x)",
            1e150,
            -1e50 * (1e-250 - 1e-250 * 0.9999999999999999),
            false,
        ),
        (
            "x=1+ddt(a*ddt(V(p,n))); I(p,n)<+b*max(x,0.0)",
            1e150,
            -1e-200,
            false,
        ),
        (
            "x=1+b*ddt(a*ddt(V(p,n))); I(p,n)<+max(x,0.0)",
            1e150,
            -1e-200,
            false,
        ),
        (
            "x=1+b*ddt(a*ddt(V(p,n))); I(p,n)<+min(x,0.0)",
            1e150,
            0.,
            false,
        ),
        (
            "x=-1+ddt(a*ddt(V(p,n))); I(p,n)<+b*abs(x)",
            1e150,
            1e-200,
            false,
        ),
        // In a linear AC row the gain outside ddt must survive until
        // stamping. An authored product inside ddt still rounds as a real.
        (
            "I(p,n)<+b*ddt((1+a*V(p,n))*(2+3*a*V(p,n)))",
            1e300,
            5e-200,
            true,
        ),
        (
            "I(p,n)<+ddt((a*b)*((1+V(p,n))*(2+3*V(p,n))))",
            1e300,
            0.,
            true,
        ),
        ("I(p,n)<+b*ddt(abs(a*V(p,n)))", 1e300, 1e-200, true),
        ("I(p,n)<+ddt((a*b)*abs(V(p,n)))", 1e300, 0., true),
        (
            "if(a>0) I(p,n)<+b*ddt(max(1+a*V(p,n),0.0))",
            1e300,
            1e-200,
            true,
        ),
        (
            "if(a<0) I(p,n)<+b*ddt(max(1+a*V(p,n),0.0))",
            1e300,
            0.,
            true,
        ),
        (
            "I(p,n)<+1e-250*ddt(max(1+a*V(p,n),0.0))",
            1e300,
            1e-200,
            true,
        ),
        // Linearizing ddx(f(x),V) yields f''(1) * (1e-170 s)^2.
        // At this frequency the full stamp is -f''(1).
        (
            "x=1+1e-170*ddt(V(p,n)); I(p,n)<+1e300*ddx(atan(x),V(p,n))",
            1e20,
            0.5,
            false,
        ),
        (
            "x=1+1e-170*ddt(V(p,n)); I(p,n)<+1e300*ddx(tanh(x),V(p,n))",
            1e20,
            2.0 * 1.0_f64.tanh() / 1.0_f64.cosh().powi(2),
            false,
        ),
        ("I(p,n)<+ddt(V(p,n))/1e-310", 1e-300, 1e-300 / 1e-310, true),
        ("I(p,n)<+ddt(V(p,n))*1e250*1e250", 1e-300, 1e200, true),
        ("I(p,n)<+1e250*ddt(1e250*V(p,n))", 1e-300, 1e200, true),
        ("I(p,n)<+ddt(V(p,n))/1e-250/1e-250", 1e-300, 1e200, true),
        (
            "I(p,n)<+(a>0 ? ddt(V(p,n)) : 0)/1e-310",
            1e-300,
            1e-300 / 1e-310,
            true,
        ),
        ("I(p,n)<+a*(a>0 ? ddt(b*V(p,n)) : 0)", 1e300, 1e-200, true),
        ("I(p,n)<+(a<0 ? 0 : ddt(b*V(p,n)))*a", 1e300, 1e-200, true),
        (
            "I(p,n)<+a*ddt(a>0 ? b*ddt(V(p,n)) : 0)",
            1e150,
            -1e-200,
            false,
        ),
        (
            "if(a>0) I(p,n)<+a*ddt(b*ddt(V(p,n)))",
            1e150,
            -1e-200,
            false,
        ),
        ("if(a>0) I(p,n)<+a*ddt(b*V(p,n))", 1e300, 1e-200, true),
        (
            "if(a>0) begin if(b>0) I(p,n)<+a*ddt(b*ddt(V(p,n))); end",
            1e150,
            -1e-200,
            false,
        ),
        (
            "I(p,n)<+(a>0 ? (b>0 ? a*ddt(b*ddt(V(p,n))) : 0) : 0)",
            1e150,
            -1e-200,
            false,
        ),
        (
            "if(a<0) begin if(b>0) I(p,n)<+a*ddt(b*ddt(V(p,n))); end",
            1e150,
            0.,
            false,
        ),
        (
            "if(a>0) begin if(b<0) I(p,n)<+a*ddt(b*ddt(V(p,n))); end",
            1e150,
            0.,
            false,
        ),
        (
            "I(p,n)<+a*ddt((a>0?b:0)*ddt(V(p,n)))",
            1e150,
            -1e-200,
            false,
        ),
        (
            "if(a<0) I(p,n)<+a*ddt(b*ddt(V(p,n))); else I(p,n)<+-2*ddt(ddt(V(p,n)))",
            2.,
            8.,
            false,
        ),
        (
            "I(p,n)<+3.0*(1.0-k)*ddt(V(p,n))",
            1.,
            3. * (1.0 - 0.9999999999999999),
            true,
        ),
        (
            "I(p,n)<+a*ddt(b*ddt(sin(V(p))))",
            1e150,
            -1e-200 * 0.25_f64.cos(),
            false,
        ),
        (
            "I(p,n)<+ddt(1e10*V(p,n))+ddt(1e-18*V(p,n))-ddt(1e10*V(p,n))",
            1e9,
            1e-9,
            true,
        ),
        (
            "x=ddt(V(p,n)); I(p,n)<+x; I(p,n)<+1e-20*x; I(p,n)<+-x",
            1e9,
            1e-11,
            true,
        ),
        (
            "x=ddt(V(p,n)); I(p,n)<+x; I(p,n)<+1e-20*x-x",
            1e9,
            1e-11,
            true,
        ),
        ("I(p,n)<+(a+b)*ddt(a*V(p,n))", 1e300, 2e-200, true),
        // These are two independently applied derivative factors.
        ("I(p,n)<+ddt(a*(b*V(p,n)))", 1e300, 1e-200, true),
        // A separately evaluated real gain underflows before its use.
        ("I(p,n)<+a*(a+b)*ddt(V(p,n))", 1e300, 0., true),
        ("I(p,n)<+ddt(a*(a+b)*V(p,n))", 1e300, 0., true),
        (
            "x=ddt(V(p,n)); I(p,n)<+x; I(p,n)<+a*x; I(n,p)<+x",
            1e9,
            1e-241,
            true,
        ),
        (
            "x=ddt(ddt(V(p))); I(p,n)<+x/(a>0?4.0:2.0); I(p,n)<+x; I(p,n)<+-x",
            2.,
            -1.,
            false,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("nested gain {index}");
        let source = format!(
            "module m(p,n); inout p,n; electrical p,n;
            parameter real a=1e-250,b=1e-250,k=0.9999999999999999; real x;
            analog begin {statements}; end endmodule"
        );
        let (state, stamp, noise) = generated_parts(&source, &name);
        let body = format!(
            r#"
let mut instance=device::state::Instance::new(&[0,1]);
runtime::set_dynamic_operators_enabled(false);
let ctx=runtime::GeneratedEvalContext{{voltages:&[0.25,0.],temperature:300.15}};
instance.stamp(&ctx,&mut runtime::GeneratedStamper{{sink:None}});
runtime::FREQUENCY_OMEGA.store(({omega:?}f64).to_bits(), std::sync::atomic::Ordering::SeqCst);
let mut response=[0.;6];
instance.stamp_reactive(&ctx,&mut runtime::GeneratedReactiveStamper{{sink:Some(&mut response)}});
assert!(!ctx.evaluation_failed());
let actual=response[{}];
assert!((actual-({expected:?}f64)).abs()<=1e-14*({expected:?}f64).abs(),"{{response:?}}");
"#,
            if imaginary { 0 } else { 3 }
        );
        run_generated_main(&name, &state, &stamp, &noise, &body)
            .unwrap_or_else(|report| panic!("{statements}: {report}"));
    }
}

#[test]
fn generated_ac_distinguishes_independent_input_scales_from_a_rounded_gain() {
    for (index, (operator, samples)) in [
        (
            "ddt(a*(b*V(p,n)))",
            [
                (1e-250, 1e300, 1e-200),
                (1e250, 1e-300, 1e200),
                (1e-160, 1e300, 1e-20),
            ],
        ),
        (
            "idt(a*(b*V(p,n)),0)",
            [
                (1e-250, 1e-300, -1e-200),
                (1e250, 1e300, -1e200),
                (0., 1., 0.),
            ],
        ),
        (
            "idt(V(p,n)/b/a,0)",
            [
                (1e250, 1e-300, -1e-200),
                (1e-250, 1e300, -1e200),
                (1., 2., -0.5),
            ],
        ),
        (
            "idt(a*b*V(p,n),0)",
            [
                (1e-250, 1e-300, 0.),
                (1e-160, 1e-300, -(1e-160 * 1e-160) / 1e-300),
                (1., 2., -0.5),
            ],
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("scaled operator input {index}");
        let source = format!(
            "module m(p,n); inout p,n; electrical p,n;
            parameter real a=1,b=1; real x;
            analog begin x={operator}; I(p,n)<+x; end endmodule"
        );
        let (state, stamp, noise) = generated_parts(&source, &name);
        let integral = operator.starts_with("idt");
        let main = format!(
            r#"
runtime::set_dynamic_operators_enabled(false);
let mut instance=device::state::Instance::new(&[0,1]);
for (gain,omega,expected) in {samples:?} {{
    runtime::clear_evaluation_error();
    instance.set_parameter("a",gain).unwrap();
    instance.set_parameter("b",gain).unwrap();
    instance.finalize_parameters().unwrap();
    let ctx=runtime::GeneratedEvalContext{{voltages:&[0.,0.],temperature:123.}};
    instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
    runtime::FREQUENCY_OMEGA.store((omega as f64).to_bits(), std::sync::atomic::Ordering::SeqCst);
    let mut response=[0.;6];
    instance.stamp_reactive(&ctx,&mut runtime::GeneratedReactiveStamper{{sink:Some(&mut response)}});
    assert!(!ctx.evaluation_failed());
    assert!((response[0]-expected).abs()<=1e-14*expected.abs(),"{{gain}} {{response:?}}");
    if {integral} {{
        runtime::FREQUENCY_OMEGA.store(0, std::sync::atomic::Ordering::SeqCst);
        instance.stamp_reactive(&ctx,&mut runtime::GeneratedReactiveStamper::default());
        assert_eq!(ctx.evaluation_failed(),expected!=0.,"integral drive at gain {{gain}}");
    }} else if gain>1. {{
        let invalid=runtime::GeneratedEvalContext{{voltages:&[1.,0.],temperature:123.}};
        instance.stamp(&invalid,&mut runtime::GeneratedStamper::default());
        assert!(invalid.evaluation_failed(),"overflow of the authored charge must still fail");
    }}
}}
"#
        );
        run_generated_main(&name, &state, &stamp, &noise, &main)
            .unwrap_or_else(|report| panic!("{operator}: {report}"));
    }
}

#[test]
fn generated_integral_drive_survives_rounded_joins_without_enabling_dead_paths() {
    for (index, (route, factor, always_executed)) in [
        (
            "if (en) z=a*(b*V(p)); else z=0; I(p,n)<+idt(z,0);",
            1.,
            false,
        ),
        ("z=a*(b*V(p)); I(p,n)<+idt(z+(en ? z : -z),0);", 2., false),
        ("if (en) I(p,n)<+idt(a*(b*V(p)),0);", 1., false),
        ("z=idt(a*(b*V(p)),0); if (en) I(p,n)<+z;", 1., true),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("integral input route {index}");
        let source = format!(
            "module m(p,n); inout p,n; electrical p,n;
            parameter real a=1e-250,b=1e-250; parameter integer en=0;
            real z; analog begin {route} end endmodule"
        );
        let (state, stamp, noise) = generated_parts(&source, &name);
        let main = format!(
            r#"
runtime::set_dynamic_operators_enabled(false);
let mut instance=device::state::Instance::new(&[0,1]);
for enabled in [0.,1.,0.] {{
    runtime::clear_evaluation_error();
    instance.set_parameter("en",enabled).unwrap();
    instance.finalize_parameters().unwrap();
    let ctx=runtime::GeneratedEvalContext{{voltages:&[0.,0.],temperature:123.}};
    instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
    runtime::FREQUENCY_OMEGA.store(1e-300f64.to_bits(), std::sync::atomic::Ordering::SeqCst);
    let mut response=[0.;6];
    instance.stamp_reactive(&ctx,&mut runtime::GeneratedReactiveStamper{{sink:Some(&mut response)}});
    assert!(!ctx.evaluation_failed());
    let expected=-1e-200*enabled*{factor:?};
    assert!((response[0]-expected).abs()<=1e-14*expected.abs(),"{{enabled}} {{response:?}}");
    runtime::FREQUENCY_OMEGA.store(0, std::sync::atomic::Ordering::SeqCst);
    instance.stamp_reactive(&ctx,&mut runtime::GeneratedReactiveStamper::default());
    assert_eq!(ctx.evaluation_failed(),{always_executed} || enabled!=0.,"DC at enable {{enabled}}");
}}
"#
        );
        run_generated_main(&name, &state, &stamp, &noise, &main)
            .unwrap_or_else(|report| panic!("{route}: {report}"));
    }
}

#[test]
fn generated_deep_product_rules_reuse_the_last_bias_in_ac() {
    // At bias each update maps zero to zero with slope one. Shared product
    // rules therefore leave a*b*s² intact even when a*b underflows in f64.
    let source = format!(
        "module m(p,n); inout p,n; electrical p,n;
        parameter real a=1e-250,b=1e-250; real x;
        analog begin x=a*ddt(b*ddt(V(p,n))); {}
        I(p,n)<+(1+V(p,n))*x; end endmodule",
        "x=x*(1+x);".repeat(18)
    );
    let name = "deep product rules";
    let (state, stamp, noise) = generated_parts(&source, name);
    run_generated_main(
        name,
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
runtime::set_dynamic_operators_enabled(false);
let ac=runtime::GeneratedEvalContext{voltages:&[7.,0.],temperature:123.};
for v in [0.,1.,0.] {
    let dc=runtime::GeneratedEvalContext{voltages:&[v,0.],temperature:300.15};
    instance.stamp(&dc,&mut runtime::GeneratedStamper{sink:None});
    assert!(!dc.evaluation_failed());
    for (omega,expected) in [(1e150_f64,-1e-200_f64),(2e150,-4e-200),(1e150,-1e-200)] {
        runtime::FREQUENCY_OMEGA.store(omega.to_bits(), std::sync::atomic::Ordering::SeqCst);
        let mut response=[0.;6];
        instance.stamp_reactive(&ac,&mut runtime::GeneratedReactiveStamper{sink:Some(&mut response)});
        assert!(!ac.evaluation_failed());
        assert!((response[3]/(expected*(1.+v))-1.).abs()<1e-13,"{response:?}");
    }
}
"#,
    )
    .unwrap();
}

#[test]
fn generated_scaled_rates_keep_extreme_gains_out_of_charge_history() {
    for (name, expression, inverse) in [
        ("scaled rate", "ddt(V(p,n))*g*g", false),
        ("divided rate", "ddt(V(p,n))/g/g", true),
    ] {
        let source = format!(
            "module rate(p,n); inout p,n; electrical p,n; parameter real g=1.0;
            analog I(p,n)<+{expression}; endmodule"
        );
        let (state, stamp, noise) = generated_parts(&source, name);
        let main = r#"
for (g, scale, expected) in [(1e250_f64,1e-300_f64,1e200_f64),(1e-250,1e300,1e-200),(2.,4.,16.)] {
    let mut instance=device::state::Instance::new(&[0,1]);
    instance.set_parameter("g",if INVERSE {g.recip()} else {g}).unwrap();
    instance.finalize_parameters().unwrap();
    runtime::set_dynamic_operators_enabled(false);
    let ctx=runtime::GeneratedEvalContext {voltages:&[0.5,0.],temperature:300.15};
    instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
    runtime::FREQUENCY_OMEGA.store(scale.to_bits(),std::sync::atomic::Ordering::SeqCst);
    let mut response=[0.;6];
    instance.stamp_reactive(&ctx,&mut runtime::GeneratedReactiveStamper {sink:Some(&mut response)});
    assert!(!ctx.evaluation_failed());
    assert!((response[0]/expected-1.).abs()<1e-14,"{response:?}");

    runtime::set_dynamic_operators_enabled(true);
    let be=runtime::GeneratedDdtCoefficients {
        active:true, derivative_scale:scale, previous_value_scale:scale,
        older_value_scale:0., previous_derivative_scale:0.,
    };
    for (time,v) in [(1.,0.),(2.,0.5)] {
        instance.set_timepoint(time/scale,1./scale,be);
        instance.begin_stateful_evaluation();
        let ctx=runtime::GeneratedEvalContext {voltages:&[v,0.],temperature:300.15};
        let mut dc=[0.;32];
        instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut dc)});
        assert!(!ctx.evaluation_failed());
        if v!=0. {
            assert!((dc[9]/expected-v).abs()<1e-14,"{dc:?}");
            assert!((dc[12]/expected-1.).abs()<1e-14,"{dc:?}");
            assert_eq!(dc[13],-dc[12]);
        }
        instance.validate_advance_state().unwrap();
        instance.apply_validated_advance_state();
    }
}
"#
        .replace("INVERSE", &inverse.to_string());
        run_generated_main(name, &state, &stamp, &noise, &main)
            .unwrap_or_else(|report| panic!("{name}: {report}"));
    }
}

#[test]
fn generated_tiny_divisor_preserves_the_authored_derivative_history() {
    for (default, divisor) in [("2.0", "r"), ("1e-310", "r"), ("2.0", "(r+0.0)")] {
        let source = format!(
            "module rate(p,n); inout p,n; electrical p,n; parameter real r={default};
            analog I(p,n)<+ddt(V(p,n))/{divisor}; endmodule"
        );
        let name = format!("divided rate {default} {divisor}");
        let (state, stamp, noise) = generated_parts(&source, &name);
        let main = r#"
for divisor in [None, Some(1e-310), Some(2.0)] {
    let mut instance=device::state::Instance::new(&[0,1]);
    if let Some(value)=divisor { instance.set_parameter("r",value).unwrap(); }
    instance.finalize_parameters().unwrap();
    runtime::set_dynamic_operators_enabled(false);
    let w=1e-300_f64;
    runtime::FREQUENCY_OMEGA.store(w.to_bits(), std::sync::atomic::Ordering::SeqCst);
    let r=divisor.unwrap_or(DEFAULT);
    for v in [0.0,0.5] {
        let ctx=runtime::GeneratedEvalContext {voltages:&[v,0.0],temperature:300.15};
        let mut dc=[0.;32];
        instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut dc)});
        assert!(dc.iter().all(|&x| x==0.0),"{dc:?}");
        let mut response=[0.;6];
        instance.stamp_reactive(&ctx,&mut runtime::GeneratedReactiveStamper {sink:Some(&mut response)});
        assert!(!ctx.evaluation_failed());
        assert!((response[0]/(w/r)-1.0).abs()<1e-14,"{r} {response:?}");
        assert_eq!(response[3],0.0);
    }
    if r==2.0 {
        runtime::set_dynamic_operators_enabled(true);
        let be=runtime::GeneratedDdtCoefficients {
            active:true, derivative_scale:4., previous_value_scale:4.,
            older_value_scale:0., previous_derivative_scale:0.,
        };
        for (time,v,current,slope) in [(0.25,0.5,0.,0.),(0.5,1.,1.,2.)] {
            instance.set_timepoint(time,0.25,be);
            instance.begin_stateful_evaluation();
            let ctx=runtime::GeneratedEvalContext {voltages:&[v,0.0],temperature:300.15};
            let mut dc=[0.;32];
            instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut dc)});
            assert!(!ctx.evaluation_failed());
            assert_eq!((dc[9],dc[12],dc[13]),(current,slope,-slope));
            instance.validate_advance_state().unwrap();
            instance.apply_validated_advance_state();
        }
    }
}
"#.replace("DEFAULT",default);
        run_generated_main(&name, &state, &stamp, &noise, &main)
            .unwrap_or_else(|report| panic!("{name}: {report}"));
    }

    // A non-finite input the model explicitly passes to ddt is still invalid.
    let (state, stamp, noise) = generated_parts(
        "module rate(p,n); inout p,n; electrical p,n; analog I(p,n)<+ddt(V(p,n)/1e-310); endmodule",
        "nonfinite charge",
    );
    run_generated_main(
        "nonfinite charge",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
runtime::set_dynamic_operators_enabled(false);
let ctx=runtime::GeneratedEvalContext {voltages:&[0.5,0.0],temperature:300.15};
instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
assert!(ctx.evaluation_failed());
"#,
    )
    .unwrap_or_else(|report| panic!("nonfinite charge: {report}"));
}

#[test]
fn generated_dynamic_coefficients_apply_multiplicity_before_range_conversion() {
    let (state, stamp, noise) = generated_parts(
        "module scaled_dynamic(p,n); inout p,n; electrical p,n; parameter real gain=1.0; analog I(p,n)<+gain*sin(ddt(V(p,n))); endmodule",
        "scaled dynamic coefficient",
    );
    run_generated_main("scaled dynamic coefficient", &state, &stamp, &noise, r#"
runtime::set_dynamic_operators_enabled(false);
for (gain, scale, w) in [(1e200_f64, 1e-200, 1e200_f64), (1e-200, 1e200, 1e-200)] {
    let mut instance = device::state::Instance::new(&[0,1]);
    instance.set_parameter("gain", gain).unwrap();
    instance.set_multiplicity(scale).unwrap();
    instance.finalize_parameters().unwrap();
    let ctx = runtime::GeneratedEvalContext { voltages: &[0.5,0.0], temperature: 300.15 };
    instance.stamp(&ctx, &mut runtime::GeneratedStamper::default());
    runtime::FREQUENCY_OMEGA.store(w.to_bits(), std::sync::atomic::Ordering::SeqCst);
    let mut response = [0.0;6];
    instance.stamp_reactive(&ctx, &mut runtime::GeneratedReactiveStamper { sink: Some(&mut response) });
    assert!((response[0]/w - 1.0).abs() <= 8.0*f64::EPSILON, "{gain}, {scale}, {w}: {response:?}");
    assert_eq!(response[3], 0.0);
    assert!(!ctx.evaluation_failed());
}
"#).unwrap_or_else(|report| panic!("scaled dynamic coefficient: {report}"));
}

#[test]
fn generated_dynamic_coefficients_follow_loop_and_branch_merges() {
    for (index, (body, expected)) in [
        ("real x,y; integer k; analog begin x=ddt(V(p,n)); y=0; for(k=0;k<3;k=k+1) y=y+(k+1)*sin(x); I(p,n)<+y; end", "6.0*w"),
        ("real x,y; analog begin x=idt(V(p,n),0.0); if(V(p,n)>0) y=sin(x); else y=2*sin(x); I(p,n)<+y; end", "if v>0.0 { -1.0/w } else { -2.0/w }"),
    ].into_iter().enumerate() {
        let source = format!("module dynamic_merges(p,n); inout p,n; electrical p,n; {body} endmodule");
        let name = format!("dynamic merge {index}");
        let (state, stamp, noise) = generated_parts(&source, &name);
        run_generated_main(&name, &state, &stamp, &noise, &format!(r#"
let mut instance = device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
runtime::set_dynamic_operators_enabled(false);
for v in [0.5_f64, -0.75, 1.25] {{
let bias = [v,0.0];
let ctx = runtime::GeneratedEvalContext {{ voltages: &bias, temperature: 123.0 }};
instance.stamp(&ctx, &mut runtime::GeneratedStamper::default());
for w in [0.25_f64, 2.0] {{
runtime::FREQUENCY_OMEGA.store(w.to_bits(), std::sync::atomic::Ordering::SeqCst);
let mut response = [0.0;6];
instance.stamp_reactive(&ctx, &mut runtime::GeneratedReactiveStamper {{ sink: Some(&mut response) }});
let expected: f64 = {expected};
assert!((response[0]-expected).abs()<1e-12, "{{v}}, {{w}}: {{response:?}}");
assert_eq!(response[3], 0.0);
assert!(!ctx.evaluation_failed());
}}
}}
"#)).unwrap_or_else(|report| panic!("{body}: {report}"));
    }
}

#[test]
fn generated_dynamic_potential_rows_preserve_branch_orientation_and_flow_axes() {
    let (state, stamp, noise) = generated_parts(
        "module dynamic_branch(p,n); inout p,n; electrical p,n; analog begin V(p,n)<+0; V(n,p)<+sin(ddt(I(p,n)))+ddt(ddt(V(p,n))); end endmodule",
        "dynamic potential orientation",
    );
    run_generated_main("dynamic potential orientation", &state, &stamp, &noise, r#"
let mut instance = device::state::Instance::new(&[0,1]);
assert_eq!(device::state::Instance::BRANCH_COUNT,1);
instance.set_branch_indices(&[2]);
instance.finalize_parameters().unwrap();
runtime::set_dynamic_operators_enabled(false);
let ctx = runtime::GeneratedEvalContext { voltages: &[0.5,0.0,0.25,100.0], temperature: 123.0 };
instance.stamp(&ctx, &mut runtime::GeneratedStamper::default());
for w in [0.25_f64, 2.0] {
    runtime::FREQUENCY_OMEGA.store(w.to_bits(), std::sync::atomic::Ordering::SeqCst);
    let mut response = [0.0;6];
    instance.stamp_reactive(&ctx, &mut runtime::GeneratedReactiveStamper { sink: Some(&mut response) });
    assert_eq!(response[0], 0.0);
    assert_eq!(response[1], -w, "reversed source flow derivative: {response:?}");
    assert_eq!(response[3], w*w, "reversed source voltage derivative: {response:?}");
    assert!(!ctx.evaluation_failed());
}
"#).unwrap_or_else(|report| panic!("dynamic potential orientation: {report}"));
}

#[test]
fn generated_reactive_stamping_holds_external_derivative_coefficients_at_the_bias_point() {
    for (index, expression, capacitances, split_safe) in [
        (0, "V(p,n)*ddt(V(p,n))", [3.0_f64, -2.0], false),
        (1, "V(c,n)*ddt(V(p,n))", [2.0, -4.0], false),
        (2, "ddt(V(p,n))/V(c,n)", [0.5, -0.25], false),
        (3, "(2.0+V(c,n))*ddt(V(p,n)*V(p,n))", [24.0, 8.0], false),
        (4, "2.0*ddt(V(p,n))", [2.0, 2.0], true),
        (5, "gain*ddt(V(p,n))", [2.0, 2.0], true),
        (6, "$temperature*ddt(V(p,n))", [300.15, 300.15], true),
        (7, "$abstime*ddt(V(p,n))", [0.0, 0.0], false),
        (8, "((V(c,n)>0)?2.0:4.0)*ddt(V(p,n))", [2.0, 4.0], false),
    ] {
        let source = format!(
            "module weighted_derivative(p,n,c); inout p,n,c; electrical p,n,c; parameter real gain=2.0; analog I(p,n)<+{expression}; endmodule"
        );
        let name = format!("weighted derivative {index}");
        let (state, stamp, noise) = generated_parts(&source, &name);
        let body = format!(
            r#"
let mut instance = device::state::Instance::new(&[0, 1, 2]);
instance.finalize_parameters().unwrap();
assert_eq!(device::state::Instance::ONE_STEP_DAE_SPLIT_SAFE, {split_safe});
for (bias, capacitance) in [[3.0, 0.0, 2.0], [-2.0, 0.0, -4.0]].into_iter().zip({capacitances:?}) {{
let ctx = runtime::GeneratedEvalContext {{ voltages: &bias, temperature: 300.15 }};
instance.stamp(&ctx, &mut runtime::GeneratedStamper::default());
let mut reactive = [0.0; 3];
instance.stamp_reactive(&ctx, &mut runtime::GeneratedReactiveStamper {{ sink: Some(&mut reactive) }});
assert_eq!(reactive[0], capacitance, "driven-port capacitance");
assert_eq!(reactive[2], 2.0 * capacitance.abs(), "only the driven terminal pair has a reactive derivative");
}}
"#,
        );
        run_generated_main(&name, &state, &stamp, &noise, &body)
            .unwrap_or_else(|report| panic!("{expression}: {report}"));
    }
}

#[test]
fn generated_operator_chains_preserve_association_and_function_effects() {
    let chain = " + 1.0e16 + 1.0 - 1.0e16".repeat(16);
    let source = format!(
        "module operator_effects(p,n);\n\
         inout p,n; electrical p,n; integer count;\n\
         analog function integer bump;\n\
         inout counter; integer counter;\n\
         begin counter=counter+1; bump=counter; end\n\
         endfunction\n\
         analog begin count=0; I(p,n)<+(V(p,n){chain})+bump(count)-bump(count); end\n\
         endmodule\n"
    );
    let (state, stamp, noise) = generated_parts(&source, "operator traversal");
    run_generated_main(
        "operator traversal",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance = device::state::Instance::new(&[0,1]);
let ctx = runtime::GeneratedEvalContext { voltages: &[0.0,0.0], temperature: 300.0 };
for _ in 0..2 {
    let mut sink = [0.0];
    instance.stamp(&ctx, &mut runtime::GeneratedStamper { sink: Some(&mut sink) });
    assert_eq!(sink[0],-1.0);
    assert!(!ctx.evaluation_failed());
}
"#,
    )
    .expect("generated operators preserve association and left-to-right effects");
}

#[test]
fn nodeset_capability_tracks_simulation_code_across_runtime_and_generated_models() {
    for (body, expected) in [
        ("analog I(p,n)<+V(p,n);", false),
        (
            "analog initial state=analysis(\"nodeset\"); analog I(p,n)<+state*V(p,n);",
            false,
        ),
        (
            "analog begin state=analysis(\"NODESET\"); I(p,n)<+state*V(p,n); end",
            true,
        ),
        (
            "analog begin if (analysis(\"nodeset\")) V(p,n)<+1; else I(p,n)<+V(p,n); end",
            true,
        ),
        (
            "analog begin while (analysis(\"nodeset\") && state<1) state=state+1; I(p,n)<+state*V(p,n); end",
            true,
        ),
        (
            "analog begin $finish(analysis(\"nodeset\")); I(p,n)<+V(p,n); end",
            true,
        ),
        (
            "analog initial state=analysis(\"nodeset\"); analog I(p,n)<+V(p,n)+analysis(\"nodeset\");",
            true,
        ),
    ] {
        let source = format!(
            "module nodeset_capability(p,n); inout p,n; electrical p,n; real state; {body} endmodule"
        );
        let compiled = VerilogACompiler::default().compile(&source).unwrap();
        assert_eq!(compiled.requires_nodeset_phase, expected, "{body}");
        let (state, stamp, noise) = generated_parts(&source, "nodeset capability");
        run_generated_main(
            "nodeset capability",
            &state,
            &stamp,
            &noise,
            &format!("assert_eq!(device::state::Instance::REQUIRES_NODESET_PHASE, {expected});"),
        )
        .expect("generated nodeset capability compiles and executes");
    }
}

#[test]
fn generated_branch_copies_share_bounded_lines_and_keep_their_order() {
    let (state, stamp, noise) = generated_parts(
        r#"module branch_outputs(p,n);
inout p,n; electrical p,n; real a,b,c,d,e,f,g,h,i,j;
analog begin
    if (V(p,n)>0) begin
        a=1;b=2;c=3;d=4;e=5;f=6;g=7;h=8;i=9;j=10;
    end else begin
        a=10;b=9;c=8;d=7;e=6;f=5;g=4;h=3;i=2;j=1;
    end
    I(p,n)<+a+2*b+3*c+4*d+5*e+6*f+7*g+8*h+9*i+10*j;
end
endmodule"#,
        "branch copies",
    );
    let mut grouped = false;
    for line in stamp.lines().map(str::trim) {
        if line
            .split_once('=')
            .is_some_and(|(key, _)| !key.is_empty() && key.bytes().all(|b| b.is_ascii_uppercase()))
            && line.matches(';').count() > 1
        {
            assert!(line.matches(';').count() <= 8 && line.len() <= 96, "{line}");
            grouped = true;
        }
    }
    assert!(grouped, "{stamp}");
    run_generated_main(
        "branch copies",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance = device::state::Instance::new(&[0,1]);
for (voltage, expected) in [(1.0,385.0),(-1.0,220.0)] {
    let ctx = runtime::GeneratedEvalContext { voltages: &[voltage,0.0], temperature: 300.0 };
    let mut sink = [0.0];
    instance.stamp(&ctx, &mut runtime::GeneratedStamper { sink: Some(&mut sink) });
    assert_eq!(sink[0],expected);
    assert!(!ctx.evaluation_failed());
}
"#,
    )
    .expect("all successor copies compile and execute");
}

#[test]
fn generated_loop_tests_recompute_guarded_operands_and_ternaries() {
    let (state, stamp, noise) = generated_parts(
        r#"module conditional_loop(p,n);
inout p,n; electrical p,n; integer i,j;
analog begin
    i=0; j=0;
    while (V(p,n)>0 ? i<2 : i<1) i=i+1;
    while (j<2 && (2/(2-j))>0) j=j+1;
    I(p,n)<+10*i+j;
end
endmodule"#,
        "conditional loop tests",
    );
    run_generated_main(
        "conditional loop tests",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance = device::state::Instance::new(&[0,1]);
for (voltage, expected) in [(1.0,22.0),(-1.0,12.0)] {
    let ctx = runtime::GeneratedEvalContext { voltages: &[voltage,0.0], temperature: 300.0 };
    let mut sink = [0.0];
    instance.stamp(&ctx, &mut runtime::GeneratedStamper { sink: Some(&mut sink) });
    assert_eq!(sink[0],expected);
    assert!(!ctx.evaluation_failed());
}
"#,
    )
    .expect("guarded loop headers compile and execute");
}

#[test]
fn generated_boolean_initializers_and_uninitialized_loop_locals_are_numeric() {
    let (state, stamp, noise) = generated_parts(
        r#"module initial_loop(p,n);
inout p,n; electrical p,n; real enabled, count;
analog initial enabled=($temperature>0);
analog begin
    while (V(p,n)>0 && count<1) count=count+1;
    I(p,n)<+enabled*count*V(p,n);
end
endmodule"#,
        "numeric initialization and loop entry",
    );
    run_generated_main(
        "numeric initialization and loop entry",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance = device::state::Instance::new(&[0,1]);
for (voltage, expected) in [(1.0,1.0),(-1.0,0.0)] {
    let ctx = runtime::GeneratedEvalContext { voltages: &[voltage,0.0], temperature: 300.0 };
    let mut sink = [0.0];
    instance.stamp(&ctx, &mut runtime::GeneratedStamper { sink: Some(&mut sink) });
    assert_eq!(sink[0],expected);
    assert!(!ctx.evaluation_failed());
    assert_eq!(&*instance.event_state_accepted, &[1.0,0.0]);
}
"#,
    )
    .expect("initialization and loop entry preserve numeric values");
}

#[test]
fn generated_analysis_restart_is_atomic_and_clears_operator_history() {
    let (state, stamp, noise) = generated_parts(
        r#"module restart(p,n);
inout p,n; electrical p,n;
parameter real gain=2;
integer starts; real scale;
analog initial begin starts=starts+1; scale=gain*$temperature; $finish(0); end
analog I(p,n)<+scale*V(p,n)+ddt(V(p,n))+idt(V(p,n),0.0);
endmodule"#,
        "analysis restart",
    );
    run_generated_main("analysis restart", &state, &stamp, &noise, r#"
let ctx = runtime::GeneratedEvalContext { voltages: &[1.0,0.0], temperature: 300.0 };
let invalid = runtime::GeneratedEvalContext { voltages: &[1.0,0.0], temperature: f64::NAN };
let mut instance = device::state::Instance::new(&[0,1]);
assert!(!instance.has_point_analog_tasks(), "initialization tasks do not serialize frequency sweeps");
instance.set_parameter("gain", 4.0).unwrap();
instance.set_multiplicity(3.0).unwrap();
instance.begin_analysis(&ctx);
assert_eq!(&*instance.event_state_accepted, &[1.0,1200.0]);
assert_eq!(instance.drain_analog_tasks().count(), 1);
instance.stamp_state.ddt_previous.fill(7.0);
assert!(!instance.stamp_state.idt_previous.is_empty());
instance.stamp_state.idt_previous.fill(8.0);
instance.stamp_state.ddt_initialized.fill(true);
instance.stamp_state.idt_initialized.fill(true);
instance.time = 2.0;
instance.timestep = 0.25;
instance.analog_effects.as_mut().unwrap().record_finish(0,2.0,1.0).unwrap();
let before = instance.capture_rollback_state();
instance.begin_analysis(&invalid);
assert!(invalid.evaluation_failed());
assert_eq!(instance.capture_rollback_state(), before);
assert_eq!((instance.time,instance.timestep), (2.0,0.25));
runtime::clear_evaluation_error();
instance.begin_analysis(&ctx);
assert_eq!(&*instance.event_state_accepted, &[1.0,1200.0]);
assert_eq!(instance.multiplicity, 3.0);
assert_eq!((instance.time,instance.timestep), (0.0,0.0));
assert!(instance.stamp_state.ddt_previous.iter().chain(&instance.stamp_state.idt_previous).all(|value| *value == 0.0));
assert!(instance.stamp_state.ddt_initialized.iter().chain(&instance.stamp_state.idt_initialized).all(|value| !value));
let calls = instance.drain_analog_tasks().collect::<Vec<_>>();
assert_eq!(calls.len(),1);
assert_eq!(&*calls[0].arguments, &[runtime::AnalogTaskArgument::Integer(0)]);
assert_eq!(calls[0].time,0.0);
let accepted = instance.capture_persistent_state();
let mut uninitialized = device::state::Instance::new(&[0,1]);
let uninitialized_state = uninitialized.capture_rollback_state();
assert!(uninitialized.restore_analysis_continuation_state(&accepted, &invalid).is_err());
assert_eq!(uninitialized.capture_rollback_state(),uninitialized_state);
let hot = runtime::GeneratedEvalContext { voltages: &[1.0,0.0], temperature: 320.0 };
let mut rebuilt = device::state::Instance::new(&[0,1]);
rebuilt.set_parameter("gain",4.0).unwrap();
rebuilt.restore_analysis_continuation_state(&accepted, &hot).unwrap();
rebuilt.stamp(&hot, &mut runtime::GeneratedStamper::default());
assert_eq!(&*rebuilt.event_state_accepted, &[1.0,1200.0]);
assert_eq!(rebuilt.drain_analog_tasks().count(),0,"rebuilding must not replay the initializer when temperature changes");
"#).unwrap();
}

#[test]
fn generated_phase_changes_preserve_initialization_and_refresh_analysis_queries() {
    let (state, stamp, noise) = generated_parts(
        r#"module initialized_phase(p,n);
inout p,n; electrical p,n; real saved;
analog initial saved=analysis("static") ? 100 : 200;
analog I(p,n)<+saved+analysis("static");
endmodule"#,
        "analysis phase lifetime",
    );
    run_generated_main(
        "analysis phase lifetime",
        &state,
        &stamp,
        &noise,
        r#"
let ctx = runtime::GeneratedEvalContext { voltages: &[0.0,0.0], temperature: 123.0 };
let mut instance = device::state::Instance::new(&[0,1]);
runtime::set_event_analysis(false, true);
instance.begin_analysis(&ctx);
let mut sink = [0.0];
instance.stamp(&ctx, &mut runtime::GeneratedStamper { sink: Some(&mut sink) });
assert_eq!(sink[0], 101.0);
runtime::set_event_analysis(false, false);
sink[0] = 0.0;
instance.stamp(&ctx, &mut runtime::GeneratedStamper { sink: Some(&mut sink) });
assert_eq!(sink[0], 100.0, "frequency transition replayed analog initial or cached the phase");
instance.begin_analysis(&ctx);
sink[0] = 0.0;
instance.stamp(&ctx, &mut runtime::GeneratedStamper { sink: Some(&mut sink) });
assert_eq!(sink[0], 200.0, "fresh analysis did not initialize");
"#,
    )
    .expect("generated phase contract executes");
}

#[test]
fn generated_continuation_does_not_execute_a_now_invalid_initializer() {
    let (state, stamp, noise) = generated_parts(
        r#"module continued_initial(p,n);
inout p,n; electrical p,n;
real scale;
analog initial scale=sqrt(301.0-$temperature);
analog I(p,n)<+scale*V(p,n);
endmodule"#,
        "continuation initializer",
    );
    run_generated_main(
        "continuation initializer",
        &state,
        &stamp,
        &noise,
        r#"
let cold = runtime::GeneratedEvalContext { voltages: &[1.0,0.0], temperature: 300.0 };
let hot = runtime::GeneratedEvalContext { voltages: &[1.0,0.0], temperature: 302.0 };
let mut initial = device::state::Instance::new(&[0,1]);
initial.begin_analysis(&cold);
assert!(!cold.evaluation_failed());
let accepted = initial.capture_persistent_state();
let mut rebuilt = device::state::Instance::new(&[0,1]);
rebuilt.restore_analysis_continuation_state(&accepted, &hot).unwrap();
let mut values = [0.0; 10];
rebuilt.stamp(&hot, &mut runtime::GeneratedStamper { sink: Some(&mut values) });
assert!(!hot.evaluation_failed(), "the initializer must not run again at the new temperature");
assert_eq!(values[9], 1.0);
assert_eq!(&*rebuilt.event_state_accepted, &[1.0]);
"#,
    )
    .unwrap();
}

#[test]
fn generated_initialization_tracks_analysis_and_simparam_presence() {
    let (state, stamp, noise) = generated_parts(
        r#"module initialized_context(p,n);
inout p,n; electrical p,n;
integer starts; real scale;
analog initial begin starts=starts+1; scale=analysis("tran") ? $simparam("pnjmaxi",4) : 2; end
analog I(p,n)<+scale*V(p,n)+white_noise(scale,"context");
endmodule"#,
        "initialization context",
    );
    run_generated_main(
        "initialization context",
        &state,
        &stamp,
        &noise,
        r#"
struct Noise;
impl runtime::GeneratedNoiseVisitor for Noise {
    fn visit(&mut self, _: usize, _: runtime::GeneratedNoiseEvaluationRef<'_>) -> bool { true }
}
let ctx = runtime::GeneratedEvalContext { voltages: &[1.0,0.0], temperature: 300.15 };
let mut instance = device::state::Instance::new(&[0,1]);
instance.initialize_analysis(&ctx);
assert_eq!(&*instance.event_state_accepted, &[1.0,2.0]);
runtime::set_event_analysis(true, false);
assert!(instance.evaluate_noise_sources(&ctx, &mut Noise).is_err());
instance.initialize_analysis(&ctx);
assert_eq!(&*instance.event_state_accepted, &[2.0,4.0]);
let checkpoint = instance.capture_persistent_state();
assert_eq!(checkpoint.event_variables.len(), 5);
assert_eq!(checkpoint.event_variables[2], 2.0, "physical transient analysis key");
for (slot, value) in [(2, 5.0), (2, -1.0), (2, 0.5), (2, f64::NAN), (3, -1.0), (4, f64::NAN)] {
    let mut invalid = checkpoint.clone();
    invalid.event_variables[slot] = value;
    let before = instance.capture_rollback_state();
    assert!(instance.restore_persistent_state(&invalid).is_err());
    assert_eq!(instance.capture_rollback_state(), before);
}
runtime::set_simparam_override(Some(0.0));
assert!(instance.evaluate_noise_sources(&ctx, &mut Noise).is_err());
instance.initialize_analysis(&ctx);
assert_eq!(&*instance.event_state_accepted, &[3.0,0.0]);
runtime::set_simparam_override(None);
instance.initialize_analysis(&ctx);
assert_eq!(&*instance.event_state_accepted, &[4.0,4.0]);
instance.restore_persistent_state(&checkpoint).unwrap();
instance.initialize_analysis(&ctx);
assert_eq!(&*instance.event_state_accepted, &[2.0,4.0]);
instance.begin_analysis(&ctx);
assert_eq!(&*instance.event_state_accepted, &[1.0,4.0]);
"#,
    )
    .unwrap();
}

#[test]
fn generated_simparam_names_preserve_string_escaping() {
    let (state, stamp, noise) = generated_parts(
        r#"module escaped_context(p,n);
inout p,n; electrical p,n;
real scale;
analog initial scale=$simparam("key\"quoted",3);
analog I(p,n)<+scale*V(p,n)+$simparam("key\\slash",4);
endmodule"#,
        "escaped context names",
    );
    run_generated_main(
        "escaped context names",
        &state,
        &stamp,
        &noise,
        r#"
let ctx = runtime::GeneratedEvalContext { voltages: &[1.0,0.0], temperature: 300.15 };
let mut instance = device::state::Instance::new(&[0,1]);
let mut values = [0.0; 10];
instance.stamp(&ctx, &mut runtime::GeneratedStamper { sink: Some(&mut values) });
assert!(!ctx.evaluation_failed());
assert_eq!(values[9], 7.0);
"#,
    )
    .unwrap();
}

#[test]
fn generated_localparams_reach_residual_derivatives_and_noise() {
    let (state, stamp, noise) = generated_parts(
        r#"module localparam_device(p,n);
inout p,n; electrical p,n; parameter real gain=2;
localparam real scale=gain+1;
analog V(p,n)<+scale*V(p,n)+white_noise(scale,"localparam");
endmodule"#,
        "localparam values",
    );
    run_generated_main("localparam values", &state, &stamp, &noise, r#"
#[derive(Default)]
struct Noise(f64);
impl runtime::GeneratedNoiseVisitor for Noise {
    fn visit(&mut self, _: usize, value: runtime::GeneratedNoiseEvaluationRef<'_>) -> bool { self.0 += value.psd; true }
}
let ctx = runtime::GeneratedEvalContext { voltages: &[2.0, 0.0], temperature: 300.15 };
let mut instance = device::state::Instance::new(&[0,1]);
for (gain, scale) in [(2.0, 3.0), (4.0, 5.0)] {
    instance.set_parameter("gain", gain).unwrap();
    let mut values = [0.0; 5];
    instance.stamp(&ctx, &mut runtime::GeneratedStamper { sink: Some(&mut values) });
    assert_eq!(values[2], 2.0 * scale);
    assert_eq!(values[3], scale);
    let mut noise = Noise::default();
    instance.evaluate_noise_sources(&ctx, &mut noise).unwrap();
    assert_eq!(noise.0, scale);
}
"#).unwrap();
}

#[test]
fn generated_initialization_tracks_temperature_and_rejects_stale_noise_state() {
    let (state, stamp, noise) = generated_parts(
        r#"module initialized_temperature(p,n);
inout p,n; electrical p,n;
integer starts;
real scale;
analog initial begin starts=starts+1; scale=$temperature; end
analog I(p,n)<+scale*V(p,n)+white_noise(scale,"thermal");
endmodule"#,
        "initialization temperature",
    );
    run_generated_main(
        "initialization temperature",
        &state,
        &stamp,
        &noise,
        r#"
struct Noise;
impl runtime::GeneratedNoiseVisitor for Noise {
    fn visit(&mut self, _: usize, _: runtime::GeneratedNoiseEvaluationRef<'_>) -> bool { true }
}
let cold = runtime::GeneratedEvalContext { voltages: &[1.0, 0.0], temperature: 300.0 };
let hot = runtime::GeneratedEvalContext { voltages: &[1.0, 0.0], temperature: 320.0 };
let mut instance = device::state::Instance::new(&[0,1]);
assert!(instance.validate_checkpoint_ready().is_err());
assert!(instance.evaluate_noise_sources(&cold, &mut Noise).is_err());
instance.initialize_analysis(&cold);
instance.validate_checkpoint_ready().unwrap();
assert_eq!(&*instance.event_state_accepted, &[1.0, 300.0]);
instance.evaluate_noise_sources(&cold, &mut Noise).unwrap();
let checkpoint = instance.capture_persistent_state();
assert!(instance.evaluate_noise_sources(&hot, &mut Noise).is_err());
instance.stamp(&hot, &mut runtime::GeneratedStamper::default());
assert_eq!(&*instance.event_state_accepted, &[2.0, 320.0]);
instance.restore_persistent_state(&checkpoint).unwrap();
instance.stamp(&cold, &mut runtime::GeneratedStamper::default());
assert_eq!(&*instance.event_state_accepted, &[1.0, 300.0]);
let invalid = runtime::GeneratedEvalContext { voltages: &[1.0, 0.0], temperature: f64::NAN };
let mut values = [0.0];
instance.stamp(&invalid, &mut runtime::GeneratedStamper { sink: Some(&mut values) });
assert!(invalid.evaluation_failed());
assert_eq!(values, [0.0]);
assert!(instance.validate_advance_state().is_err());
runtime::clear_evaluation_error();
instance.initialize_analysis(&cold);
assert!(!cold.evaluation_failed());
"#,
    )
    .unwrap();
}

#[test]
fn generated_initialization_is_persistent_and_precedes_the_numerical_body() {
    let (state, stamp, noise) = generated_parts(
        r#"
module initialized(p,n);
inout p,n; electrical p,n;
parameter real gain=2;
localparam real offset=gain+1;
integer count=5;
real scale;
analog initial begin count=count+1; scale=offset; end
analog begin count=count+1; I(p,n)<+count+scale*V(p,n); end
endmodule
"#,
        "generated initialization",
    );
    run_generated_main(
        "generated initialization",
        &state,
        &stamp,
        &noise,
        r#"
let ctx = runtime::GeneratedEvalContext { voltages: &[2.0, 0.0], temperature: 300.15 };
let mut instance = device::state::Instance::new(&[0,1]);
instance.initialize_analysis(&ctx);
assert!(!ctx.evaluation_failed());
assert_eq!(&*instance.event_state_accepted, &[6.0, 3.0]);
for _ in 0..2 {
    instance.stamp(&ctx, &mut runtime::GeneratedStamper::default());
    assert_eq!(&*instance.event_state_candidate, &[7.0, 3.0]);
}
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
let checkpoint = instance.capture_persistent_state();
let rollback = instance.capture_rollback_state();
instance.stamp(&ctx, &mut runtime::GeneratedStamper::default());
assert_eq!(&*instance.event_state_candidate, &[8.0, 3.0]);
instance.restore_rollback_state(&rollback);
instance.stamp(&ctx, &mut runtime::GeneratedStamper::default());
assert_eq!(&*instance.event_state_candidate, &[8.0, 3.0]);
instance.set_parameter("gain", 4.0).unwrap();
instance.stamp(&ctx, &mut runtime::GeneratedStamper::default());
assert_eq!(&*instance.event_state_candidate, &[7.0, 5.0]);
instance.restore_persistent_state(&checkpoint).unwrap();
instance.stamp(&ctx, &mut runtime::GeneratedStamper::default());
assert_eq!(&*instance.event_state_candidate, &[8.0, 3.0]);
"#,
    )
    .unwrap();
}

#[test]
fn generated_task_argument_functions_keep_authored_names_and_call_order() {
    let (state, stamp, noise) = generated_parts(
        include_str!("fixtures/task_argument_functions.va"),
        "task argument functions",
    );
    run_generated_main("task argument functions", &state, &stamp, &noise, r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let accepted=instance.capture_rollback_state();
for voltage in [1.0,0.5] {
    instance.restore_rollback_state(&accepted);
    instance.begin_stateful_evaluation();
    let voltages=[voltage,0.0];
    let ctx=runtime::GeneratedEvalContext {voltages:&voltages,temperature:300.15};
    let mut sink=[0.0;12];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
    assert_eq!(sink[9],voltage+0.25);
    assert_eq!(sink[10],1.0);
    assert_eq!(sink[11],-1.0);
    assert!(!ctx.evaluation_failed());
}
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
let levels:Vec<_>=instance.drain_analog_tasks().map(|call| {
    let [runtime::AnalogTaskArgument::Integer(level)]=&*call.arguments else {panic!("integer argument")};
    *level
}).collect();
assert_eq!(levels,vec![0,1,2]);
"#).unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_higher_order_task_arguments_preserve_order_and_rollback() {
    let (state, stamp, noise) = generated_parts(
        include_str!("fixtures/canonical_task_arguments.va"),
        "higher-order task arguments",
    );
    run_generated_main(
        "higher-order task arguments", &state, &stamp, &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for initial in [true,false] {
    runtime::set_analysis_steps(initial,false);
    let accepted=instance.capture_rollback_state();
    for voltage in [-0.5_f64,0.75] {
        instance.restore_rollback_state(&accepted);
        instance.begin_stateful_evaluation();
        let voltages=[voltage,0.0];
        let ctx=runtime::GeneratedEvalContext {voltages:&voltages,temperature:300.15};
        let mut sink=[0.0;12];
        instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
        let gain=if initial {1.0} else {2.0};
        assert_eq!(sink[9],gain*voltage);
        assert_eq!(sink[10],gain);
        assert_eq!(sink[11],-gain);
        assert!(!ctx.evaluation_failed());
    }
    instance.validate_advance_state().unwrap();
    instance.apply_validated_advance_state();
    let levels:Vec<_>=instance.drain_analog_tasks().map(|call| {
        let [runtime::AnalogTaskArgument::Integer(level)]=&*call.arguments else {panic!("integer argument")};
        *level
    }).collect();
    assert_eq!(levels,if initial {vec![2,0,1,2]} else {vec![]});
}
"#,
    ).unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_system_tasks_follow_acceptance_rollback_and_observation_boundaries() {
    let (state, stamp, noise) = generated_parts(
        r#"
module generated_tasks(p, n);
    inout p, n;
    electrical p, n;
    parameter real gain = 2.0;
    integer i;
    analog begin
        if (V(p, n) > 0.0) begin
            i = 0;
            while (i < 3) begin
                $finish(i);
                i = i + 1;
            end
        end
        if (V(p, n) < 0.0) $finish(99);
        I(p, n) <+ gain * V(p, n);
    end
endmodule
"#,
        "generated system tasks",
    );
    run_generated_main(
        "generated system tasks",
        &state,
        &stamp,
        &noise,
        r#"
fn stamp(instance: &mut device::state::Instance, voltage: f64) {
    let voltages = [voltage, 0.0];
    let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature: 300.15 };
    instance.stamp(&ctx, &mut runtime::GeneratedStamper::default());
}
fn accept(instance: &mut device::state::Instance) -> Vec<runtime::AnalogTaskInvocation> {
    instance.validate_advance_state().unwrap();
    instance.apply_validated_advance_state();
    instance.drain_analog_tasks().collect()
}
let mut instance = device::state::Instance::new(&[0, 1]);
assert!(instance.capture_rollback_state().analog_effects.is_none());
assert!(instance.has_point_analog_tasks(), "tasks nested inside loops require ordered point publication");
instance.set_timepoint(1.0, 0.0, runtime::GeneratedDdtCoefficients::inactive());
stamp(&mut instance, 1.0);
assert_eq!(instance.drain_analog_tasks().count(), 0);
assert_eq!(instance.candidate_analog_tasks().unwrap().len(), 3);
assert!(instance.validate_checkpoint_ready().is_err());
let candidate = instance.capture_rollback_state();
runtime::set_tasks_enabled(false);
stamp(&mut instance, -1.0);
assert_eq!(candidate, instance.capture_rollback_state());
runtime::set_tasks_enabled(true);
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
assert!(instance.validate_checkpoint_ready().is_err());
assert!(instance.candidate_analog_tasks().unwrap().is_empty());
let calls = instance.drain_analog_tasks().collect::<Vec<_>>();
assert_eq!(calls.len(), 3);
for (level, call) in calls.iter().enumerate() {
    assert_eq!(call.kind, runtime::AnalogTaskKind::Finish);
    assert_eq!(call.site, calls[0].site);
    assert_eq!(call.time, 1.0);
    assert_eq!(&*call.arguments, &[runtime::AnalogTaskArgument::Integer(level as i64)]);
}
instance.validate_checkpoint_ready().unwrap();
assert_eq!(instance.drain_analog_tasks().count(), 0);
stamp(&mut instance, 1.0);
stamp(&mut instance, 0.0);
assert!(accept(&mut instance).is_empty());
stamp(&mut instance, 1.0);
let candidate = instance.capture_rollback_state();
stamp(&mut instance, -1.0);
assert!(instance.validate_advance_state().is_err());
assert!(instance.candidate_analog_tasks().is_err());
assert!(instance.drain_analog_tasks().next().is_none());
instance.restore_rollback_state(&candidate);
runtime::clear_evaluation_error();
assert_eq!(accept(&mut instance).len(), 3);
stamp(&mut instance, 1.0);
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
stamp(&mut instance, 1.0);
instance.reset_analog_tasks();
instance.validate_checkpoint_ready().unwrap();
assert_eq!(instance.drain_analog_tasks().count(), 0);
let checkpoint = instance.capture_persistent_state();
stamp(&mut instance, 1.0);
instance.restore_persistent_state(&checkpoint).unwrap();
instance.validate_checkpoint_ready().unwrap();
"#,
    )
    .unwrap_or_else(|error| panic!("generated task lifecycle: {error}"));
}

#[test]
fn a_generated_device_compiles_against_the_runtime_contract() {
    for (name, source) in fixtures() {
        let artifact = VerilogACompiler::default()
            .compile_canonical_ir(source)
            .unwrap_or_else(|error| panic!("{name}: front end: {error}"));
        let device = canonical::generate_device(&artifact, &options())
            .unwrap_or_else(|error| panic!("{name}: generation: {error}"));

        let files: Vec<(&str, &str)> = device
            .files
            .iter()
            .map(|file| (file.relative_path.as_str(), file.contents.as_str()))
            .collect();
        let state = find(&files, "state.rs", name);
        let stamp = find(&files, "stamp.rs", name);
        let noise = find(&files, "noise.rs", name);

        if let Err(report) = compile(name, state, stamp, noise) {
            panic!("{name}: the generated device does not compile:\n{report}");
        }
    }
}

#[test]
fn generated_terminal_metadata_preserves_source_order_spelling_and_current_names() {
    let (state, _, _) = generated_parts(
        r#"
module terminal_metadata(d, FG, s, Tnode);
    input d;
    output FG;
    inout s, Tnode;
    electrical d, FG, s, Tnode;
    analog I(d, s) <+ V(d, s);
endmodule
"#,
        "terminal metadata",
    );

    assert!(state.contains(
        "GeneratedVerilogATerminalDescriptor { name: \"d\", direction: GeneratedVerilogATerminalDirection::Input, discipline: \"electrical\", current_parameter: \"id\" }"
    ));
    assert!(state.contains(
        "GeneratedVerilogATerminalDescriptor { name: \"FG\", direction: GeneratedVerilogATerminalDirection::Output, discipline: \"electrical\", current_parameter: \"ifg\" }"
    ));
    assert!(state.contains(
        "GeneratedVerilogATerminalDescriptor { name: \"Tnode\", direction: GeneratedVerilogATerminalDirection::InOut, discipline: \"electrical\", current_parameter: \"itnode\" }"
    ));
    assert!(!state.contains("TERMINAL_NAMES"));
}

#[test]
fn generated_parameter_descriptors_are_the_public_scope_authority() {
    let (state, _, _) = generated_parts(
        r#"
module parameter_metadata(p, n);
    inout p, n;
    electrical p, n;
    (* units = "V", desc = "Largest \"safe\" voltage" *) parameter real limit = 10.0;
    (* type = "instance", xyceAlsoModel = "yes" *)
        parameter integer gain = 2 from [0.0:limit];
    aliasparam GAIN_ALIAS = gain;
    analog I(p, n) <+ gain * V(p, n);
endmodule
"#,
        "parameter descriptor metadata",
    );

    assert!(state.contains(
        "P::dual(\"gain\", Some(2.0)).integer().aliases(&[\"GAIN_ALIAS\"]).minimum(B::inclusive(0.0)).dynamic_constraints()"
    ));
    // The source's units and description, escaped as the Rust literal they
    // are emitted as.
    assert!(
        state.contains(".described(\"V\", \"Largest \\\"safe\\\" voltage\")"),
        "{state}"
    );
    assert!(!state.contains("GeneratedVerilogAParameterDescriptor {"));
    assert!(!state.contains("pub fn parameter_scope"));
}

/// The zeros are the point, so they are checked separately from compiling.
///
/// A two-terminal resistor reaches two unknowns and no more. The tier this
/// replaces writes `multiplicity * 0.0` for the rest of the row; here the
/// entries do not exist, so the literal never appears.
#[test]
fn a_stamp_writes_no_literal_zero_entries() {
    let source = r#"
module divider(p, n);
    inout p, n;
    electrical p, n;
    electrical mid;
    parameter real r1 = 100.0;
    parameter real r2 = 220.0;
    analog begin
        I(p, mid) <+ V(p, mid) / r1;
        I(mid, n) <+ V(mid, n) / r2;
    end
endmodule
"#;
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(source)
        .expect("front end");
    let device = canonical::generate_device(&artifact, &options()).expect("generation");
    let files: Vec<(&str, &str)> = device
        .files
        .iter()
        .map(|file| (file.relative_path.as_str(), file.contents.as_str()))
        .collect();
    let stamp = find(&files, "stamp.rs", "divider");

    for (index, line) in stamp.lines().enumerate() {
        assert!(
            !line.contains("multiplicity * 0.0"),
            "divider: stamp.rs line {} writes a literal zero: {line}",
            index + 1
        );
    }
    assert!(
        stamp.contains("stamp_current_sparse_local::<2, 0>"),
        "each branch of the divider reaches exactly two nodes; stamp.rs was:\n{stamp}"
    );
}

#[test]
fn generated_integer_constant_comparisons_preserve_exact_defaults() {
    let (state, stamp, noise) = generated_parts(
        r#"
module exact_defaults(p, n);
    inout p, n;
    electrical p, n;
    parameter integer eq = (9007199254740992 + 1) == 9007199254740992;
    parameter integer ne = (9007199254740992 + 1) != 9007199254740992;
    parameter integer lt = -(9007199254740992 + 1) < -9007199254740992;
    parameter integer le = (9007199254740992 + 1) <= 9007199254740992;
    parameter integer gt = (9007199254740992 + 1) > 9007199254740992;
    parameter integer ge = -(9007199254740992 + 1) >= -9007199254740992;
    parameter integer mixed = (9007199254740992 + 1) == 9007199254740992.0;
    analog I(p, n) <+ (eq + ne + lt + le + gt + ge + mixed) * V(p, n);
endmodule
"#,
        "exact integer defaults",
    );
    let body = r#"
let instance = device::state::Instance::new(&[0, 1]);
assert_eq!(instance.params.values, [0.0, 1.0, 1.0, 0.0, 1.0, 0.0, 1.0]);
"#;
    run_generated_main("exact integer defaults", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("generated integer defaults failed:\n{report}"));
}

#[test]
fn generated_integer_parameters_round_defaults_and_atomic_overrides() {
    let (state, stamp, noise) = generated_parts(
        "module rounded_parameters(p,n); inout p,n; electrical p,n; parameter real input_value=1.5; parameter integer fixed=-1.5, derived=input_value; analog I(p,n)<+(fixed+derived)*V(p,n); endmodule",
        "rounded parameters",
    );
    let body = r#"
use runtime::GeneratedParameterAssignment as Assignment;
let mut instance = device::state::Instance::new(&[0, 1]);
assert_eq!(instance.params.values, [1.5, -2.0, 2.0]);
assert_eq!(device::state::Parameters::default().values, instance.params.values);
for value in [-2.5_f64, -0.5, 0.49, 0.5, 1.5, 2.5] {
    instance.apply_parameters(&[
        Assignment::for_declared_scope("fixed", value),
        Assignment::for_declared_scope("input_value", value),
    ]).unwrap();
    assert_eq!(instance.params.values, [value, value.round(), value.round()]);
    let bias = [3.0, 0.0];
    let ctx = runtime::GeneratedEvalContext { voltages: &bias, temperature: 300.0 };
    let mut sink = [0.0; 12];
    instance.stamp(&ctx, &mut runtime::GeneratedStamper { sink: Some(&mut sink) });
    assert_eq!(sink[9], 6.0 * value.round());
    assert_eq!(sink[10], 2.0 * value.round());
}
let valid = instance.params.values;
for invalid in [f64::NAN, f64::INFINITY, 2147483647.5, -2147483648.5] {
    assert!(instance.apply_parameters(&[
        Assignment::for_declared_scope("input_value", 10.0),
        Assignment::for_declared_scope("fixed", invalid),
    ]).is_err());
    assert_eq!(instance.params.values, valid);
}
"#;
    run_generated_main("rounded parameters", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("generated parameter conversion failed:\n{report}"));
}

#[test]
fn generated_parameter_construction_validates_the_final_instance() {
    let (state, stamp, noise) = generated_parts(
        "module required_parameters(p,n); inout p,n; electrical p,n; parameter real width=0 from (0:inf); parameter integer sections=1.5; parameter integer derived=sections/width; parameter real alias=width; (* type = \"instance\", xyceAlsoModel = \"yes\" *) parameter real dual=width-2 from (0:inf); analog I(p,n)<+derived*alias*V(p,n); endmodule",
        "required parameters",
    );
    let body = r#"
use runtime::GeneratedParameterAssignment as Assignment;
assert!(device::state::Instance::try_new_with_parameters(&[0, 1], &[]).is_err());
let mut instance = device::state::Instance::try_new_with_parameters(&[0, 1], &[
    Assignment::for_declared_scope("width", 2.0),
    Assignment::for_declared_scope("sections", 4.5),
    Assignment::new("dual", 3.0, runtime::GeneratedParameterOrigin::Instance),
]).unwrap();
assert_eq!(instance.params.values, [2.0, 5.0, 3.0, 2.0, 3.0]);
let valid = instance.params.values;
assert!(instance.set_parameter("width", 0.0).is_err());
assert_eq!(instance.params.values, valid);
let bias = [3.0, 0.0];
let ctx = runtime::GeneratedEvalContext { voltages: &bias, temperature: 300.0 };
let mut sink = [0.0; 12];
instance.stamp(&ctx, &mut runtime::GeneratedStamper { sink: Some(&mut sink) });
assert_eq!(sink[9], 18.0);
assert_eq!(sink[10], 6.0);
"#;
    run_generated_main("required parameters", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("generated parameter construction failed:\n{report}"));
}

#[test]
fn generated_dependent_parameter_defaults_finalize_after_all_overrides() {
    let source = r#"
module dependent_defaults(p, n);
    inout p, n;
    electrical p, n;
    parameter real base = 2.0;
    parameter real alias = base;
    parameter real chain = alias * 3.0;
    parameter real mode = 0.0;
    parameter real choice = mode > 0.5 ? chain + 1.0 : chain - 1.0;
    parameter real given_sensitive = $param_given(base) ? choice + 100.0 : choice;
    parameter real bounded_source = 1.0;
    parameter real bounded_dependent = bounded_source * 2.0 from [0.0:10.0];
    analog I(p, n) <+ given_sensitive * V(p, n);
endmodule
"#;
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(source)
        .expect("front end");
    let device = canonical::generate_device(&artifact, &options()).expect("generation");
    let files = device
        .files
        .iter()
        .map(|file| (file.relative_path.as_str(), file.contents.as_str()))
        .collect::<Vec<_>>();
    let state = find(&files, "state.rs", "dependent defaults");
    let stamp = find(&files, "stamp.rs", "dependent defaults");
    let noise = find(&files, "noise.rs", "dependent defaults");

    assert!(state.contains("pub fn finalize_parameters(&mut self)"));
    if let Err(report) =
        run_dependent_parameter_defaults("dependent parameter defaults", state, stamp, noise)
    {
        panic!("generated dependent parameter defaults failed:\n{report}");
    }
}

#[test]
fn generated_dependent_parameter_defaults_use_bounded_ordered_helpers() {
    let mut parameters = String::from("    parameter real p0 = 1.0;\n");
    for index in 1..=17 {
        parameters.push_str(&format!(
            "    parameter real p{index} = p{} + 1.0;\n",
            index - 1
        ));
    }
    let source = format!(
        "module bounded_defaults(p, n);\n    inout p, n;\n    electrical p, n;\n{parameters}    analog I(p, n) <+ p17 * V(p, n);\nendmodule\n"
    );
    let (state, stamp, noise) = generated_parts(&source, "bounded dependent defaults");

    assert!(state.contains("fn finalize_parameter_vector_chunk_0"));
    assert!(state.contains("fn finalize_parameter_vector_chunk_1"));
    assert!(state.contains("fn finalize_parameter_vector_chunk_2"));
    assert!(!state.contains("fn finalize_parameter_vector_chunk_3"));
    assert_eq!(state.matches("#[inline(never)]").count(), 3);

    let body = r#"
let instance = device::state::Instance::new(&[0, 1]);
assert_eq!(instance.params.values[17], 18.0, "dependent defaults must finalize in source order across helper boundaries");
"#;
    run_generated_main("bounded dependent defaults", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("generated bounded dependent defaults failed:\n{report}"));
}

#[test]
fn generated_parameter_assignment_scope_and_dual_fallback_are_preserved() {
    let (state, stamp, noise) = generated_parts(
        r#"
module scoped_parameters(p, n);
    inout p, n;
    electrical p, n;
    parameter real model_only = 2.0;
    (* type = "instance" *) parameter real instance_only = 3.0;
    (* type = "instance", xyceAlsoModel = "yes" *) parameter real dual = 4.0;
    parameter real model_from_dual = dual * 2.0;
    (* type = "instance" *) parameter real dual_seen_given = $param_given(dual) ? 1.0 : 0.0;
    aliasparam m_alt = model_only;
    aliasparam d_alt = dual;
    aliasparam d_other = dual;
    real shape;
    analog begin
        shape = model_only * model_only + instance_only * dual + model_from_dual;
        shape = shape * shape + dual_seen_given;
        I(p, n) <+ shape * V(p, n);
    end
endmodule
"#,
        "scoped parameter assignments",
    );
    let body = r#"
use runtime::{GeneratedParameterAssignment as Assignment, GeneratedParameterOrigin as Origin, GeneratedVerilogAParameterScope as Scope};
let mut instance = device::state::Instance::new(&[0, 1]);
let defaults = instance.params.values;

let scope = |name: &str| device::state::Instance::PARAMETER_DESCRIPTORS
    .iter()
    .find(|parameter| parameter.name.eq_ignore_ascii_case(name))
    .map(|parameter| parameter.scope);
assert_eq!(scope("MODEL_ONLY"), Some(Scope::Model));
assert_eq!(scope("instance_only"), Some(Scope::Instance));
assert_eq!(scope("dual"), Some(Scope::Dual));
assert_eq!(scope("missing"), None);

for (declared, first, second) in [
    ("model_only", Assignment::for_declared_scope("model_only", 7.0), Assignment::new("m_alt", 7.0, Origin::ModelCard)),
    ("dual", Assignment::new("d_alt", 1.0, Origin::ModelCard), Assignment::new("dual", 5.0, Origin::ModelCard)),
    ("dual", Assignment::new("D_ALT", 1.0, Origin::Instance), Assignment::for_declared_scope("d_other", 1.0)),
] {
    for assignments in [[first, second], [second, first]] {
        let expected = format!("parameter '{declared}' is set twice, as '{}' and as '{}'", assignments[0].name, assignments[1].name);
        let error = device::state::Instance::try_new_with_parameters(&[0, 1], &assignments).err().unwrap();
        assert!(error.contains(&expected), "{error}");
        let error = instance.apply_parameters(&assignments).unwrap_err();
        assert!(error.contains(&expected), "{error}");
        assert_eq!(instance.params.values, defaults);
        assert_eq!(instance.parameter_state(declared).unwrap().1, false);
    }
}
let model = Assignment::new("d_alt", 11.0, Origin::ModelCard);
let local = Assignment::for_declared_scope("dual", 9.0);
for assignments in [[model, local], [local, model]] {
    let device = device::state::Instance::try_new_with_parameters(&[0, 1], &assignments).unwrap();
    assert_eq!(device.parameter_state("dual"), Some((9.0, true)));
    assert_eq!(device.parameter_state("model_from_dual"), Some((22.0, false)));
    assert_eq!(device.parameter_state("dual_seen_given"), Some((1.0, false)));
}

let error = instance.apply_parameters(&[
    Assignment::new("model_only", 7.0, Origin::Instance),
]).unwrap_err();
assert!(error.contains("model-card"), "{error}");
assert_eq!(instance.params.values, defaults);

let error = instance.apply_parameters(&[
    Assignment::new("instance_only", 7.0, Origin::ModelCard),
]).unwrap_err();
assert!(error.contains("instance"), "{error}");
assert_eq!(instance.params.values, defaults);

instance.apply_parameters(&[
    Assignment::new("MODEL_ONLY", 5.0, Origin::ModelCard),
    Assignment::new("dual", 8.0, Origin::ModelCard),
]).unwrap();
assert_eq!(instance.params.values[0], 5.0);
assert_eq!(instance.params.values[2], 8.0);
assert_eq!(instance.params.values[3], 16.0);
assert_eq!(instance.params.values[4], 0.0, "model fallback must not set the instance given bit");

instance.apply_parameters(&[
    Assignment::new("d_other", 8.0, Origin::Instance),
    Assignment::new("D_OTHER", 9.0, Origin::Instance),
]).unwrap();
assert_eq!(instance.params.values[2], 9.0);
assert_eq!(instance.params.values[3], 16.0, "model default must keep using dual-scope model storage");
assert_eq!(instance.params.values[4], 1.0, "instance override must set the instance given bit");

instance.apply_parameters(&[
    Assignment::new("dual", 11.0, Origin::ModelCard),
]).unwrap();
assert_eq!(instance.params.values[2], 9.0, "instance override must outrank the model fallback");
assert_eq!(instance.params.values[3], 22.0, "model default must follow the changed model fallback");
assert_eq!(instance.params.values[4], 1.0);
"#;
    run_generated_main("scoped parameter assignments", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("generated parameter scope probe failed:\n{report}"));
}

#[test]
fn generated_dual_scope_dependent_defaults_follow_xyce_instance_finalization() {
    let (state, stamp, noise) = generated_parts(
        r#"
module dual_dependent_defaults(p, n);
    inout p, n;
    electrical p, n;
    (* type = "instance", xyceAlsoModel = "yes" *) parameter real base = 2.0;
    (* type = "instance", xyceAlsoModel = "yes" *) parameter real dependent = base * 3.0;
    (* type = "instance" *) parameter real dependent_seen_given = $param_given(dependent) ? 1.0 : 0.0;
    (* type = "instance", xyceAlsoModel = "yes" *) parameter real bounded = base * 2.0 from [0.0:10.0];
    analog I(p, n) <+ (dependent + dependent_seen_given + bounded) * V(p, n);
endmodule
"#,
        "dual-scope dependent defaults",
    );
    let body = r#"
use runtime::{GeneratedParameterAssignment as Assignment, GeneratedParameterOrigin as Origin};
let mut instance = device::state::Instance::new(&[0, 1]);

instance.apply_parameters(&[
    Assignment::new("base", 4.0, Origin::ModelCard),
    Assignment::new("dependent", 99.0, Origin::ModelCard),
]).unwrap();
assert_eq!(instance.params.values[0], 4.0);
assert_eq!(instance.params.values[1], 12.0, "an unset dual instance parameter must recompute its dependent default after model fallback");
assert_eq!(instance.params.values[2], 0.0, "model fallback must not set the instance given bit");
assert_eq!(instance.params.values[3], 8.0);

instance.apply_parameters(&[
    Assignment::new("base", 5.0, Origin::Instance),
]).unwrap();
assert_eq!(instance.params.values[0], 5.0);
assert_eq!(instance.params.values[1], 15.0, "a dependent dual default must use the effective instance value");
assert_eq!(instance.params.values[2], 0.0);
assert_eq!(instance.params.values[3], 10.0);

let before_values = instance.params.values;
let before_given = instance.param_given.clone();
let error = instance.apply_parameters(&[
    Assignment::new("base", 6.0, Origin::Instance),
]).unwrap_err();
assert!(error.contains("bounded"), "{error}");
assert_eq!(instance.params.values, before_values, "failed dependent-default validation must roll back every effective value");
assert_eq!(instance.param_given, before_given, "failed dependent-default validation must roll back every instance given bit");

instance.apply_parameters(&[
    Assignment::new("dependent", 21.0, Origin::Instance),
]).unwrap();
assert_eq!(instance.params.values[1], 21.0, "an explicit instance assignment must outrank the dependent default");
assert_eq!(instance.params.values[2], 1.0, "an explicit instance assignment must set the instance given bit");

instance.apply_parameters(&[
    Assignment::new("dependent", 30.0, Origin::ModelCard),
]).unwrap();
assert_eq!(instance.params.values[1], 21.0, "a later model-card assignment must not replace an explicit instance assignment");
assert_eq!(instance.params.values[2], 1.0);
"#;
    run_generated_main(
        "dual-scope dependent defaults",
        &state,
        &stamp,
        &noise,
        body,
    )
    .unwrap_or_else(|report| panic!("generated dual-scope dependent defaults failed:\n{report}"));
}

/// BSIM-CMG's `LSP = 0.2 * (L + XL)`: model storage cannot see instance
/// geometry, so each instance whose card leaves `lsp` unset recomputes it (and
/// the model default reading it) from its own `l`, and the once-per-card stage
/// keys on the values each instance ends with.
#[test]
fn generated_model_defaults_that_read_instance_geometry_resolve_per_instance() {
    let (state, stamp, noise) = generated_parts(
        r#"
module spacer(p, n);
    inout p, n;
    electrical p, n;
    (* type = "instance" *) parameter real l = 1.0;
    parameter real xl = 0.0;
    parameter real lsp = 0.2 * (l + xl);
    parameter real twice = 2.0 * lsp;
    analog I(p, n) <+ (lsp + twice) * V(p, n);
endmodule
"#,
        "per-instance model defaults",
    );
    let body = r#"
use runtime::{GeneratedParameterAssignment as Assignment, GeneratedParameterOrigin as Origin};
let bias = [0.0, 1.0];
let ctx = runtime::GeneratedEvalContext { voltages: &bias, temperature: 300.15 };
let mut normalized: Vec<[f64; 32]> = Vec::new();
for (assignments, lsp) in [
    (vec![Assignment::new("l", 1.0, Origin::Instance)], 0.2 * (1.0 + 0.0)),
    (vec![Assignment::new("l", 3.0, Origin::Instance)], 0.2 * (3.0 + 0.0)),
    (vec![Assignment::new("xl", 1.0, Origin::ModelCard), Assignment::new("l", 3.0, Origin::Instance)], 0.2 * (3.0 + 1.0)),
    (vec![Assignment::new("lsp", 0.05, Origin::ModelCard), Assignment::new("l", 3.0, Origin::Instance)], 0.05),
] {
    let mut instance = device::state::Instance::new(&[1, 0]);
    instance.apply_parameters(&assignments).unwrap();
    assert_eq!(instance.params.values[2], lsp, "lsp");
    assert_eq!(instance.params.values[3], 2.0 * lsp, "twice");
    let mut sink = [0.0; 32];
    instance.stamp(&ctx, &mut runtime::GeneratedStamper { sink: Some(&mut sink) });
    assert!(!ctx.evaluation_failed());
    normalized.push(sink.map(|entry| entry / (lsp + 2.0 * lsp)));
}
assert!(normalized[0].iter().any(|entry| *entry != 0.0));
for (index, stamp) in normalized.iter().enumerate() {
    for (entry, first) in stamp.iter().zip(&normalized[0]) {
        assert!((entry - first).abs() <= 1e-12 * first.abs(), "instance {index}: {stamp:?} vs {:?}", normalized[0]);
    }
}
"#;
    run_generated_main("per-instance model defaults", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("generated per-instance model defaults failed:\n{report}"));
}

#[test]
fn generated_model_ranges_validate_against_completed_instance_geometry() {
    let (state, stamp, noise) = generated_parts(
        r#"
module cross_scope_range(p, n);
    inout p, n;
    electrical p, n;
    parameter real overlap = 1.0 from [0.0:length];
    parameter real scale = 1.0;
    (* type = "instance" *) parameter real length = 1.0;
    (* type = "instance" *) parameter real derived = scale * 2.0 from [0.0:3.0];
    analog I(p, n) <+ overlap * length * derived * V(p, n);
endmodule
"#,
        "cross scope parameter range",
    );
    let body = r#"
use runtime::{GeneratedParameterAssignment as Assignment, GeneratedParameterOrigin as Origin};
let mut instance = device::state::Instance::new(&[0, 1]);
instance.apply_parameters(&[
    Assignment::new("overlap", 2.0, Origin::ModelCard),
    Assignment::new("scale", 2.0, Origin::ModelCard),
    Assignment::new("length", 3.0, Origin::Instance),
    Assignment::new("derived", 1.0, Origin::Instance),
]).unwrap();
assert_eq!(instance.params.values, [2.0, 2.0, 3.0, 1.0]);

let before = instance.params.values;
let error = instance.apply_parameters(&[
    Assignment::new("overlap", 4.0, Origin::ModelCard),
    Assignment::new("length", 3.0, Origin::Instance),
]).unwrap_err();
assert!(error.contains("overlap"), "{error}");
assert_eq!(instance.params.values, before, "failed cross-scope validation must roll back atomically");
let error = instance.set_parameter("overlap", -1.0).unwrap_err();
assert!(error.contains("overlap"), "{error}");
assert_eq!(instance.params.values, before);
instance.set_parameter("overlap", 3.0).unwrap();
assert_eq!(instance.params.values, [3.0, 2.0, 3.0, 1.0]);
"#;
    run_generated_main("cross scope parameter range", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("cross-scope range probe failed:\n{report}"));
}

#[test]
fn generated_instance_query_requires_a_name_and_binds_it_once() {
    let (state, stamp, noise) = generated_parts(
        r#"
module named_device(p,n);
    inout p,n; electrical p,n;
    analog begin
        $display("%s %d", $simparam$str("instance"), $simparam$str("instance") == "X1");
        I(p,n) <+ ($simparam$str("instance") == "X1" ? 2.0 : 1.0)*V(p,n);
    end
endmodule"#,
        "instance string",
    );
    assert!(stamp.contains("use crate::runtime as rspice_veriloga_runtime;"));
    let body = r#"
let error = device::state::Instance::try_new_with_parameters(&[0,1], &[]).err().unwrap();
assert!(error.contains("try_new_named"), "{error}");
for (name, matches) in [("X1", 1), ("Xother", 0)] {
    let mut instance = device::state::Instance::try_new_named_with_simulation_parameters(
        name, &[0,1], &[], &runtime::GeneratedSimulationParameters::default()
    ).unwrap().clone();
    let ctx = runtime::GeneratedEvalContext { voltages: &[1.,0.], temperature: 300. };
    instance.stamp(&ctx, &mut runtime::GeneratedStamper::default());
    let calls = instance.candidate_analog_tasks().unwrap();
    assert_eq!(calls.len(),1);
    assert_eq!(calls[0].arguments[1], runtime::AnalogTaskArgument::String(name.into()));
    assert_eq!(calls[0].arguments[2], runtime::AnalogTaskArgument::Integer(matches));
}
"#;
    run_generated_main("instance string", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("instance probe failed:\n{report}"));
}

#[test]
fn generated_interval_sets_validate_completed_instance_and_roll_back() {
    let (state, stamp, noise) = generated_parts(
        r#"
module interval_set(p, n);
    inout p, n;
    electrical p, n;
    parameter real scale=1 from [0:1] from [3:top+1] exclude (3.25:4] exclude 0.5;
    (* type = "instance" *) parameter real top=4;
    analog I(p,n) <+ scale*V(p,n);
endmodule
"#,
        "interval set",
    );
    assert!(state.contains(".intervals(\"from [0:1] from [3:top+1] exclude (3.25:4]\")"));
    let body = r#"
use runtime::{GeneratedParameterAssignment as Assignment, GeneratedParameterOrigin as Origin};
let mut instance = device::state::Instance::new(&[0, 1]);
for scale in [0., 1., 3., 3.25, 6.] {
    instance.apply_parameters(&[
        Assignment::new("scale", scale, Origin::ModelCard),
        Assignment::new("top", 5., Origin::Instance),
    ]).unwrap();
    assert_eq!(instance.params.values, [scale,5.]);
}
for (scale, top) in [(0.5, 5.), (2., 5.), (4., 5.), (6., 4.), (1., 1.)] {
    let before = instance.params.values;
    let error = instance.apply_parameters(&[
        Assignment::new("scale", scale, Origin::ModelCard),
        Assignment::new("top", top, Origin::Instance),
    ]).unwrap_err();
    assert!(error.contains("scale"), "{error}");
    assert_eq!(instance.params.values, before);
}
"#;
    run_generated_main("interval set", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("interval probe failed:\n{report}"));
}

#[test]
fn generated_exclude_without_from_refuses_the_excluded_value() {
    let (state, stamp, noise) = generated_parts(
        r#"
module exclude_only(p, n);
    inout p, n;
    electrical p, n;
    parameter real lp = 1.0e-8 exclude 0.0;
    analog I(p, n) <+ lp * V(p, n);
endmodule
"#,
        "exclude only parameter range",
    );
    assert!(
        state.contains(".excluded_values(&[0.0])"),
        "the descriptor must publish the exclusion"
    );
    let body = r#"
use runtime::{GeneratedParameterAssignment as Assignment, GeneratedParameterOrigin as Origin};
let mut instance = device::state::Instance::new(&[0, 1]);
let before = instance.params.values;
let error = instance.apply_parameters(&[Assignment::new("lp", 0.0, Origin::ModelCard)]).unwrap_err();
assert!(error.contains("'lp' must not equal 0.0"), "{error}");
assert_eq!(instance.params.values, before, "a refused exclusion must roll back atomically");
for value in [-1.0e-300, 1.0e-300, -5.0, 1.0e6] {
    instance.apply_parameters(&[Assignment::new("lp", value, Origin::ModelCard)]).unwrap();
    assert_eq!(instance.params.values, [value]);
}
"#;
    run_generated_main("exclude only parameter range", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("exclude-only range probe failed:\n{report}"));
}

#[test]
fn repeated_parameter_metadata_keeps_exceptions_and_compiles() {
    let (state, stamp, noise) = generated_parts(
        "module metadata(p,n); inout p,n; electrical p,n;
         parameter real a=1,b=2,c=3; parameter integer d=4;
         analog I(p,n)<+(V(p,n)< -1 ? a : b+c+d); endmodule",
        "uniform metadata",
    );
    let compact: String = state.split_whitespace().collect();
    assert!(compact.contains("PARAMETER_ARRAY_FLAGS:[bool;4]=[false;4]"));
    assert!(compact.contains("PARAMETER_INTEGER_FLAGS:[bool;4]=[false,false,false,true,]"));
    compile("uniform metadata", &state, &stamp, &noise)
        .unwrap_or_else(|report| panic!("uniform metadata failed:\n{report}"));
}

#[test]
fn zero_parameter_generated_state_defines_empty_scope_metadata() {
    let (state, stamp, noise) = generated_parts(
        r#"
module parameterless(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ 2.0 * V(p, n);
endmodule
"#,
        "parameterless state",
    );
    assert!(state.contains("PARAMETER_MODEL_FLAGS: [bool; 0] = []"));
    assert!(state.contains("PARAMETER_DUAL_SCOPE_FLAGS: [bool; 0] = []"));
    compile("parameterless state", &state, &stamp, &noise)
        .unwrap_or_else(|report| panic!("zero-parameter generated state failed:\n{report}"));
}

#[test]
fn generated_static_potential_guard_opens_and_closes_one_branch() {
    let (state, stamp, noise) = generated_parts(
        r#"
module guarded_short(p, n);
    inout p, n;
    electrical p, n;
    parameter integer enabled = 0;
    real guard;
    analog begin
        guard = enabled;
        if (guard > 0)
            V(p, n) <+ 0.0;
    end
endmodule
"#,
        "guarded short",
    );
    assert!(stamp.contains("stamp_inactive_potential_branch_local"));
    let body = r#"
fn sample(enabled: f64) -> [f64; 9] {
    let mut instance = device::state::Instance::new(&[0, 1]);
    instance.set_branch_indices(&[2]);
    instance.set_parameter("enabled", enabled).unwrap();
    instance.finalize_parameters().unwrap();
    let voltages = [0.75, 0.0, 0.0];
    let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature: 300.15 };
    let mut sink = [0.0; 9];
    let mut stamper = runtime::GeneratedStamper { sink: Some(&mut sink) };
    instance.stamp(&ctx, &mut stamper);
    sink
}
let open = sample(0.0);
assert_eq!(open[0], 0.0, "open structural coupling: {open:?}");
assert_eq!(open[1], 1.0, "open branch identity: {open:?}");
assert_eq!(open[8], 1.0, "leader ordinal must be pinned: {open:?}");
let closed = sample(1.0);
assert_eq!(closed[0], 1.0, "closed structural coupling: {closed:?}");
assert_eq!(closed[1], 0.0, "closed branch must not be pinned: {closed:?}");
assert_eq!(closed[7], 1.0, "leader ordinal must carry topology: {closed:?}");
"#;
    run_generated_main("guarded short activation", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("generated guarded short failed:\n{report}"));
}

#[test]
fn generated_static_guard_uses_the_reaching_definition() {
    let (state, stamp, noise) = generated_parts(
        r#"
module captured_mode(p, n, sense);
    inout p, n, sense;
    electrical p, n, sense;
    parameter integer selector = 0;
    real scratch, mode;
    analog begin
        scratch = selector;
        mode = scratch;
        scratch = V(sense);
        if (mode == 2)
            V(p, n) <+ 0.0;
    end
endmodule
"#,
        "reaching-definition static guard",
    );
    let body = r#"
fn sample(selector: f64, sense: f64) -> [f64; 9] {
    let mut instance = device::state::Instance::new(&[0, 1, 2]);
    instance.set_branch_indices(&[3]);
    instance.set_parameter("selector", selector).unwrap();
    instance.finalize_parameters().unwrap();
    let voltages = [0.0, 0.0, sense, 0.0];
    let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature: 300.15 };
    let mut sink = [0.0; 9];
    let mut stamper = runtime::GeneratedStamper { sink: Some(&mut sink) };
    instance.stamp(&ctx, &mut stamper);
    sink
}
let open = sample(0.0, 2.0);
assert_eq!(open[0], 0.0, "later dynamic scratch reuse must not close topology: {open:?}");
assert_eq!(open[1], 1.0, "inactive branch must be pinned: {open:?}");
let closed = sample(2.0, -3.0);
assert_eq!(closed[0], 1.0, "captured static mode must close topology: {closed:?}");
assert_eq!(closed[1], 0.0, "active branch must not be pinned: {closed:?}");
"#;
    run_generated_main(
        "reaching-definition static guard",
        &state,
        &stamp,
        &noise,
        body,
    )
    .unwrap_or_else(|report| panic!("reaching-definition guard probe failed:\n{report}"));
}

#[test]
fn generated_newton_value_uses_parameter_before_shadowing_block_local() {
    let (state, stamp, noise) = generated_parts(
        r#"
module parameter_shadow(p, n);
    inout p, n;
    electrical p, n;
    parameter real scale = 0.5;
    real captured;
    analog begin
        captured = scale;
        begin : load
            real scale;
            scale = 0.25;
            I(p, n) <+ (captured + 10.0 * scale) * V(p, n);
        end
    end
endmodule
"#,
        "parameter shadowing block local",
    );
    let body = r#"
let mut instance = device::state::Instance::new(&[0, 1]);
instance.finalize_parameters().unwrap();
let voltages = [2.0, 0.0];
let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature: 300.15 };
let mut sink = [0.0; 10];
let mut stamper = runtime::GeneratedStamper { sink: Some(&mut sink) };
instance.stamp(&ctx, &mut stamper);
assert_eq!(sink[0], 6.0, "the parameter and shadowing local must remain distinct: {sink:?}");
"#;
    run_generated_main(
        "parameter shadowing block local",
        &state,
        &stamp,
        &noise,
        body,
    )
    .unwrap_or_else(|report| panic!("parameter-shadowing probe failed:\n{report}"));
}

/// The switch has a private current oriented from n to p (canonical node
/// order). Use a nonzero trial current to check the residual as well as the
/// Jacobian. In the open state the only equation is I = 0. In the driven
/// state the terminals carry opposite currents and V(p,n) = 2.
fn check_generated_switch(source: &str, name: &str, body: &str) {
    let (state, stamp, noise) = generated_parts(source, name);
    let check = r#"
assert_eq!(device::state::Instance::INTERNAL_STATE_NODES, &[0]);
assert_eq!(device::state::Instance::BRANCH_COUNT, 0);
fn check(instance: &mut device::state::Instance, voltages: &[f64], driven: bool) {
    let private = voltages.len() - 1;
    let current = voltages[private];
    let ctx = runtime::GeneratedEvalContext { voltages, temperature: 300.15 };
    let mut sink = [0.0; 32];
    instance.stamp(&ctx, &mut runtime::GeneratedStamper { sink: Some(&mut sink) });
    assert!(!ctx.evaluation_failed());
    let mut expected = [0.0; 20];
    if driven {
        expected[private] = -1.0;
        expected[4 + private] = 1.0;
        expected[4 * private] = -1.0;
        expected[4 * private + 1] = 1.0;
        expected[16] = -current;
        expected[17] = current;
        expected[16 + private] = voltages[1] - voltages[0] + 2.0;
    } else {
        expected[4 * private + private] = 1.0;
        expected[16 + private] = current;
    }
    assert_eq!(&sink[12..], &expected, "voltages={voltages:?}, driven={driven}");
}
"#;
    run_generated_main(name, &state, &stamp, &noise, &format!("{check}\n{body}"))
        .unwrap_or_else(|report| panic!("{name} failed:\n{report}"));
}

#[test]
fn generated_guard_uses_a_later_dynamic_redefinition() {
    check_generated_switch(
        r#"
module redefined_mode(p, n, sense);
    inout p, n, sense;
    electrical p, n, sense;
    parameter integer selector = 0;
    real mode;
    analog begin
        mode = selector;
        mode = V(sense);
        if (mode > 0.0)
            V(p, n) <+ 2.0;
    end
endmodule
"#,
        "dynamic redefinition guard",
        r#"
let mut instance = device::state::Instance::new(&[0, 1, 2, 3]);
for selector in [0.0, 2.0] {
    instance.set_parameter("selector", selector).unwrap();
    instance.finalize_parameters().unwrap();
    for sense in [-1.0, 1.0, -1.0] {
        check(&mut instance, &[0.75, 0.25, sense, 0.5], sense > 0.0);
    }
}
"#,
    );
}

#[test]
fn generated_temperature_and_analysis_guards_are_topology_static() {
    let (state, stamp, noise) = generated_parts(
        r#"
module environment_guards(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        if ($temperature > 350.0)
            V(p, n) <+ 1.0;
        if (analysis("ac"))
            V(p, n) <+ 2.0;
    end
endmodule
"#,
        "environment topology guards",
    );
    let body = r#"
fn sample(temperature: f64) -> [f64; 9] {
    let mut instance = device::state::Instance::new(&[0, 1]);
    assert_eq!(device::state::Instance::BRANCH_COUNT, 1);
instance.set_branch_indices(&[2]);
    instance.finalize_parameters().unwrap();
    let voltages = [0.0, 0.0, 0.0, 0.0];
    let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature };
    let mut sink = [0.0; 9];
    let mut stamper = runtime::GeneratedStamper { sink: Some(&mut sink) };
    instance.stamp(&ctx, &mut stamper);
    sink
}
let open = sample(300.15);
assert_eq!(open[0], 0.0, "both environment guards false open: {open:?}");
assert_eq!(open[1], 1.0, "the inactive physical current is pinned: {open:?}");
let hot = sample(400.0);
assert_eq!(hot[0], 1.0, "temperature guard closes topology: {hot:?}");
assert_eq!(hot[1], 0.0, "active branch has no unused rows: {hot:?}");
assert_eq!(hot[2], 1.0, "temperature contribution: {hot:?}");
let ac = sample(123.0);
assert_eq!(ac[0], 1.0, "analysis guard closes topology: {ac:?}");
assert_eq!(ac[2], 2.0, "analysis contribution: {ac:?}");
"#;
    run_generated_main("environment topology guards", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("environment guard probe failed:\n{report}"));
}

#[test]
fn generated_unguarded_and_guarded_potentials_sum_on_one_branch() {
    let (state, stamp, noise) = generated_parts(
        r#"
module mixed_sources(p, n);
    inout p, n;
    electrical p, n;
    parameter integer enabled = 0;
    analog begin
        V(p, n) <+ 1.0;
        if (enabled > 0)
            V(p, n) <+ 2.0;
    end
endmodule
"#,
        "unguarded and guarded potentials",
    );
    let body = r#"
fn sample(enabled: f64) -> [f64; 9] {
    let mut instance = device::state::Instance::new(&[0, 1]);
    assert_eq!(device::state::Instance::BRANCH_COUNT, 1);
instance.set_branch_indices(&[2]);
    instance.set_parameter("enabled", enabled).unwrap();
    instance.finalize_parameters().unwrap();
    let voltages = [0.0; 4];
    let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature: 300.15 };
    let mut sink = [0.0; 9];
    let mut stamper = runtime::GeneratedStamper { sink: Some(&mut sink) };
    instance.stamp(&ctx, &mut stamper);
    sink
}
let base = sample(0.0);
assert_eq!(base[0], 1.0, "unguarded source owns topology: {base:?}");
assert_eq!(base[1], 0.0, "active branch has no unused rows: {base:?}");
assert_eq!(base[2], 1.0, "unguarded residual: {base:?}");
let summed = sample(1.0);
assert_eq!(summed[0], 1.0, "physical branch still couples once: {summed:?}");
assert_eq!(summed[2], 3.0, "contributions sum: {summed:?}");
"#;
    run_generated_main(
        "unguarded and guarded potentials",
        &state,
        &stamp,
        &noise,
        body,
    )
    .unwrap_or_else(|report| panic!("mixed potential probe failed:\n{report}"));
}

#[test]
fn generated_one_terminal_port_flow_reads_leader_once() {
    let (state, stamp, noise) = generated_parts(
        r#"
module port_flow(p, n, out);
    inout p, n, out;
    electrical p, n, out;
    parameter integer mode = 0;
    analog begin
        if (mode == 1)
            V(p, n) <+ 0.0;
        if (mode == 2)
            V(p, n) <+ 0.0;
        I(out, n) <+ I(<p>);
    end
endmodule
"#,
        "one-terminal physical port flow",
    );
    let body = r#"
let mut instance = device::state::Instance::new(&[0, 1, 2]);
assert_eq!(device::state::Instance::BRANCH_COUNT, 1);
instance.set_branch_indices(&[3]);
instance.set_parameter("mode", 2.0).unwrap();
instance.finalize_parameters().unwrap();
// The first contribution is inactive but its branch is the physical leader.
// A later active duplicate must not redirect or double-count I(<p>).
let voltages = [0.0, 0.0, 0.0, 0.5, 40.0];
let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature: 300.15 };
let mut sink = [0.0; 10];
let mut stamper = runtime::GeneratedStamper { sink: Some(&mut sink) };
instance.stamp(&ctx, &mut stamper);
assert_eq!(sink[0], 1.5, "one topology call plus 0.5 A current: {sink:?}");
assert_eq!(sink[9], 0.5, "I(<p>) reads the physical leader exactly once: {sink:?}");
assert_eq!(sink[1], 0.0, "active branch has no unused rows: {sink:?}");
"#;
    run_generated_main(
        "one terminal physical port flow",
        &state,
        &stamp,
        &noise,
        body,
    )
    .unwrap_or_else(|report| panic!("one-terminal port-flow probe failed:\n{report}"));
}

#[test]
fn generated_potential_contributions_share_one_physical_branch() {
    let (state, stamp, noise) = generated_parts(
        r#"
module grouped_sources(p, n);
    inout p, n;
    electrical p, n;
    parameter integer mode = 0;
    analog begin
        if (mode == 1)
            V(p, n) <+ 1.0;
        if (mode == 2)
            V(n, p) <+ 2.0;
        if (mode == 3) begin
            V(p, n) <+ 4.0;
            V(n, p) <+ 1.5;
        end
        if (mode == 4)
            V(p, n) <+ 3.0 * I(p, n);
    end
endmodule
"#,
        "grouped potential sources",
    );
    let body = r#"
fn sample(mode: f64) -> [f64; 9] {
    let mut instance = device::state::Instance::new(&[0, 1]);
    assert_eq!(device::state::Instance::BRANCH_COUNT, 1);
instance.set_branch_indices(&[2]);
    instance.set_parameter("mode", mode).unwrap();
    instance.finalize_parameters().unwrap();
    // The shared physical current (solver index 2) is 0.5 A. Unrelated
    // solver values are large so a wrong I(p,n) mapping is obvious.
    let voltages = [0.25, 0.0, 0.5, 10.0, 20.0, 30.0, 40.0];
    let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature: 300.15 };
    let mut sink = [0.0; 9];
    let mut stamper = runtime::GeneratedStamper { sink: Some(&mut sink) };
    instance.stamp(&ctx, &mut stamper);
    sink
}
let open = sample(0.0);
assert_eq!(open[0], 0.0, "all inactive must stay open: {open:?}");
assert_eq!(open[1], 1.0, "the inactive physical current is pinned: {open:?}");
assert_eq!(open[8], 1.0, "physical current is pinned exactly once: {open:?}");

let forward = sample(1.0);
assert_eq!(forward[0], 1.0, "one physical coupling: {forward:?}");
assert_eq!(forward[1], 0.0, "active branch has no unused rows: {forward:?}");
assert_eq!(forward[2], 1.0, "forward residual: {forward:?}");
assert_eq!(forward[5], 1.0, "residual targets leader branch: {forward:?}");

let reversed = sample(2.0);
assert_eq!(reversed[0], 1.0, "one reversed physical coupling: {reversed:?}");
assert_eq!(reversed[2], -2.0, "reversed residual must be negated: {reversed:?}");
assert_eq!(reversed[5], 1.0, "reversed residual targets leader: {reversed:?}");

let summed = sample(3.0);
assert_eq!(summed[0], 1.0, "simultaneous contributions still couple once: {summed:?}");
assert_eq!(summed[1], 0.0, "active branch has no unused rows: {summed:?}");
assert_eq!(summed[2], 2.5, "4.0 + reversed 1.5 must sum: {summed:?}");
assert_eq!(summed[5], 2.0, "both residuals target leader ordinal zero: {summed:?}");

let flow = sample(4.0);
assert_eq!(flow[2], 1.5, "I(p,n) must read leader flow 0.5 A: {flow:?}");
assert_eq!(flow[4], 3.0, "flow derivative: {flow:?}");
assert_eq!(flow[6], 1.0, "flow derivative must name leader ordinal zero: {flow:?}");
"#;
    run_generated_main("grouped potential sources", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("generated grouped sources failed:\n{report}"));
}

#[test]
fn generated_potential_noise_uses_the_physical_branch_leader() {
    let (state, stamp, noise) = generated_parts(
        r#"
module grouped_potential_noise(p, n);
    inout p, n;
    electrical p, n;
    parameter integer reverse_enabled = 1;
    analog begin
        V(p, n) <+ white_noise(abs(I(p, n)) + 1.0, "forward");
        if (reverse_enabled > 0)
            V(n, p) <+ white_noise(abs(I(n, p)) + 2.0, "reverse");
    end
endmodule
"#,
        "grouped potential noise",
    );
    let body = r#"
#[derive(Default)]
struct Capture(Vec<(bool, f64)>);
impl runtime::GeneratedNoiseVisitor for Capture {
    fn visit(&mut self, _index: usize, value: runtime::GeneratedNoiseEvaluationRef<'_>) -> bool {
        self.0.push((value.active, value.psd));
        true
    }
}

assert_eq!(device::noise::NOISE_SOURCES.len(), 2);
assert_eq!(device::noise::NOISE_SOURCES[0].branch_ordinal, Some(0));
assert_eq!(device::noise::NOISE_SOURCES[1].branch_ordinal, Some(0),
    "reversed duplicate descriptor must name the physical leader");

let mut instance = device::state::Instance::new(&[0, 1]);
assert_eq!(device::state::Instance::BRANCH_COUNT, 1);
instance.set_branch_indices(&[2]);
instance.finalize_parameters().unwrap();
// The physical current is 0.5 A; an unrelated solver value is 40 A.
// Both I(p,n) and reversed I(n,p) must read ordinal zero exactly once.
let voltages = [0.0, 0.0, 0.5, 40.0];
let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature: 300.15 };
let mut capture = Capture::default();
instance.evaluate_noise_sources(&ctx, &mut capture).unwrap();
assert_eq!(capture.0, vec![(true, 1.5), (true, 2.5)]);

instance.set_parameter("reverse_enabled", 0.0).unwrap();
instance.finalize_parameters().unwrap();
let mut disabled = Capture::default();
instance.evaluate_noise_sources(&ctx, &mut disabled).unwrap();
assert_eq!(disabled.0, vec![(true, 1.5), (false, 0.0)]);
"#;
    run_generated_main("grouped potential noise", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("grouped potential-noise probe failed:\n{report}"));
}

#[test]
fn generated_noise_powers_freeze_dynamic_values_without_touching_history() {
    for (index, (dynamic, dc_value)) in [
        ("ddt(V(p,n))", 0.0),
        ("idt(V(p,n),3.0)", 3.0),
        ("ddt(idt(V(p,n),3.0))", 0.0),
        ("idt(ddt(V(p,n)),3.0)", 3.0),
        ("last_crossing(V(p,n),1)", -1.0),
    ]
    .into_iter()
    .enumerate()
    {
        let source = format!(
            "module dynamic_noise_power(p,n); inout p,n; electrical p,n; real d; analog begin d={dynamic}; I(p,n)<+V(p,n)+d+white_noise(limexp(V(p,n)+d),\"input\"); end endmodule"
        );
        let name = format!("dynamic noise power {index}");
        let (state, stamp, noise) = generated_parts(&source, &name);
        run_generated_main(&name, &state, &stamp, &noise, &format!(r#"
#[derive(Default)]
struct Capture(Vec<f64>);
impl runtime::GeneratedNoiseVisitor for Capture {{
    fn visit(&mut self, _: usize, source: runtime::GeneratedNoiseEvaluationRef<'_>) -> bool {{
        assert!(source.active);
        self.0.push(source.psd);
        true
    }}
}}
impl runtime::GeneratedNoiseProcessVisitor for Capture {{
    fn visit_process(&mut self, _: usize, process: runtime::GeneratedNoiseProcessEvaluationRef<'_>) -> bool {{
        assert!(process.active);
        self.0.push(process.psd);
        true
    }}
}}
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let ctx=runtime::GeneratedEvalContext {{ voltages:&[2.0,0.0], temperature:300.15 }};
let history=instance.capture_rollback_state();
for frequency in [0.0,1.0,1e6] {{
    let mut sources=Capture::default();
    instance.evaluate_noise_sources(&ctx,&mut sources).unwrap();
    let mut processes=Capture::default();
    instance.evaluate_noise_processes_at_frequency(&ctx,frequency,&mut processes).unwrap();
    assert_eq!(sources.0.len(),1);
    assert_eq!(processes.0.len(),1);
    let expected=(2.0_f64+{dc_value:e}).exp();
    for psd in sources.0.into_iter().chain(processes.0) {{
        assert!((psd/expected-1.0).abs()<=8.0*f64::EPSILON);
    }}
    assert!(!ctx.evaluation_failed());
    assert_eq!(instance.capture_rollback_state(),history);
}}
"#)).unwrap_or_else(|report| panic!("{name}: {report}"));
    }
}

#[test]
fn generated_unused_noise_processes_import_and_evaluate_math_helpers() {
    for (index, (power, expected)) in [
        ("limexp(V(p,n))", "2.0_f64.exp()"),
        ("limexp(-V(p,n))", "(-2.0_f64).exp()"),
        ("limexp(45.0*V(p,n))", "80.0_f64.exp()*11.0"),
        ("limexp(last_crossing(V(p,n),1))", "(-1.0_f64).exp()"),
    ]
    .into_iter()
    .enumerate()
    {
        // An unused process has no source-wise injection plan. Its grouped
        // evaluator still computes the power, including any runtime helpers.
        let source = format!(
            "module unused_noise(p,n); inout p,n; electrical p,n; real d; analog begin d=white_noise({power},\"input\"); I(p,n)<+V(p,n); end endmodule"
        );
        let name = format!("unused noise math {index}");
        let (state, stamp, noise) = generated_parts(&source, &name);
        run_generated_main(&name, &state, &stamp, &noise, &format!(r#"
#[derive(Default)]
struct Capture(Vec<f64>);
impl runtime::GeneratedNoiseProcessVisitor for Capture {{
    fn visit_process(&mut self, _: usize, process: runtime::GeneratedNoiseProcessEvaluationRef<'_>) -> bool {{
        assert!(process.active);
        assert!(process.injections.is_empty());
        self.0.push(process.psd);
        true
    }}
}}
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let ctx=runtime::GeneratedEvalContext {{ voltages:&[2.0,0.0], temperature:300.15 }};
let mut capture=Capture::default();
instance.evaluate_noise_processes_at_frequency(&ctx,1.0,&mut capture).unwrap();
assert_eq!(capture.0.len(),1);
assert!((capture.0[0]/({expected})-1.0).abs() <= 8.0*f64::EPSILON);
assert!(!ctx.evaluation_failed());
"#)).unwrap_or_else(|report| panic!("{name}: {report}"));
    }
}

#[test]
fn generated_grouped_noise_preserves_frequency_and_multiplicity_range() {
    for (kind, current) in [("I", true), ("V", false)] {
        let source = format!(
            "module ranged_noise(p,n); inout p,n; electrical p,n; parameter real gain=1.0; real source; analog begin source=white_noise(1.0,\"n\"); {kind}(p,n)<+0.25*source+gain*ddt(source); end endmodule"
        );
        let name = format!("ranged {kind} noise");
        let (state, stamp, noise) = generated_parts(&source, &name);
        run_generated_main(&name, &state, &stamp, &noise, &format!(r#"
struct Capture(runtime::GeneratedNoiseComplex);
impl runtime::GeneratedNoiseProcessVisitor for Capture {{
    fn visit_process(&mut self, _: usize, process: runtime::GeneratedNoiseProcessEvaluationRef<'_>) -> bool {{
        assert!(process.active);
        assert_eq!(process.psd, 1.0);
        assert_eq!(process.injections.len(), 1);
        self.0=process.injections[0].gain;
        true
    }}
}}
for (gain, scale, frequency) in [
    (1e200_f64,1e-100_f64,1e200_f64),
    (1e-200,1e100,1e-200),
    (0.1,1.0,1e308),
    (1e308,1.0,f64::from_bits(1)),
    (0.0,1.0,1e308),
] {{
    let mut instance=device::state::Instance::new(&[0,1]);
    if !{current} {{ instance.set_branch_indices(&[2]); }}
    instance.set_parameter("gain",gain).unwrap();
    let multiplicity=if {current} {{ scale*scale }} else {{ scale.recip()*scale.recip() }};
    instance.set_multiplicity(multiplicity).unwrap();
    instance.finalize_parameters().unwrap();
    let ctx=runtime::GeneratedEvalContext {{ voltages:&[0.0;3], temperature:300.15 }};
    let mut capture=Capture(runtime::GeneratedNoiseComplex::default());
    instance.evaluate_noise_processes_at_frequency(&ctx,frequency,&mut capture).unwrap();
    let sign=if {current} {{ -1.0 }} else {{ 1.0 }};
    let expected=((gain*scale)*frequency)*core::f64::consts::TAU*sign;
    assert!((capture.0.re/(0.25*scale*sign)-1.0).abs()<=8.0*f64::EPSILON);
    if expected==0.0 {{ assert_eq!(capture.0.im,0.0); }}
    else {{ assert!((capture.0.im/expected-1.0).abs()<=8.0*f64::EPSILON,"{{gain}}, {{scale}}, {{frequency}}: {{:?}}, expected {{expected}}",capture.0); }}
    assert!(!ctx.evaluation_failed());
}}
"#)).unwrap_or_else(|report| panic!("{name}: {report}"));
    }
}

#[test]
fn generated_noise_skips_inactive_integrator_frequency_terms() {
    for (index, route) in conditional_integrator_routes().into_iter().enumerate() {
        let source = format!(
            "module conditional_integrator_noise(p,n); inout p,n; electrical p,n; parameter integer enabled=0; parameter real gain=1; real source,routed; integer k; analog begin source=white_noise(1.0,\"n\"); {route} end endmodule"
        );
        let name = format!("conditional integrator noise {index}");
        let (state, stamp, noise) = generated_parts(&source, &name);
        run_generated_main(&name, &state, &stamp, &noise, r#"
#[derive(Default)]
struct Capture(Vec<runtime::GeneratedNoiseComplex>);
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self, _: usize, process: runtime::GeneratedNoiseProcessEvaluationRef<'_>) -> bool {
        assert!(process.active, "the process is outside the routing condition");
        let mut gain=runtime::GeneratedNoiseComplex::default();
        for injection in process.injections { gain.re+=injection.gain.re; gain.im+=injection.gain.im; }
        self.0.push(gain);
        true
    }
}
let mut instance=device::state::Instance::new(&[0,1]);
for enabled in [0.0,1.0,0.0] {
    instance.set_parameter("enabled",enabled).unwrap();
    for gain in [1.0,0.0] {
        instance.set_parameter("gain",gain).unwrap();
        instance.finalize_parameters().unwrap();
        for frequency in [0.0,1.0] {
            runtime::clear_evaluation_error();
            let ctx=runtime::GeneratedEvalContext {voltages:&[1.0,0.0],temperature:300.15};
            let mut capture=Capture::default();
            let result=instance.evaluate_noise_processes_at_frequency(&ctx,frequency,&mut capture);
            if enabled>0.0 && frequency==0.0 {
                assert!(result.is_err(), "an executed integral remains singular even with a zero coefficient");
            } else {
                result.unwrap();
                assert_eq!(capture.0.len(),1);
                let expected=if enabled>0.0 {(0.0,gain/std::f64::consts::TAU)} else {(-1.0,0.0)};
                assert_eq!((capture.0[0].re,capture.0[0].im),expected);
                assert!(!ctx.evaluation_failed());
            }
        }
    }
}
"#).unwrap_or_else(|report| panic!("{report}"));
    }
}

fn conditional_integrator_routes() -> [&'static str; 5] {
    [
        "if(enabled>0) I(p,n)<+gain*idt(source,0.0); else I(p,n)<+source;",
        "if(enabled>0) routed=gain*idt(source,0.0); else routed=source; I(p,n)<+routed;",
        "routed=enabled>0 ? gain*idt(source,0.0) : source; I(p,n)<+routed;",
        // The integral runs even when the inner branch discards its result.
        "if(enabled>0) begin routed=idt(source,0.0); I(p,n)<+(gain>0?routed:0); end else I(p,n)<+source;",
        "if(enabled>0) routed=gain*idt(source,0.0); else routed=source; for(k=0;k<enabled;k=k+1) source=routed; I(p,n)<+source;",
    ]
}

#[test]
fn generated_ac_skips_inactive_integrator_frequency_terms() {
    for (index, route) in conditional_integrator_routes().into_iter().enumerate() {
        let source = format!(
            "module conditional_integrator_ac(p,n); inout p,n; electrical p,n; parameter integer enabled=0; parameter real gain=1; real source,routed; integer k; analog begin source=V(p,n); {route} end endmodule"
        );
        let name = format!("conditional integrator ac {index}");
        let (state, stamp, noise) = generated_parts(&source, &name);
        run_generated_main(&name, &state, &stamp, &noise, r#"
let mut instance=device::state::Instance::new(&[0,1]);
runtime::set_dynamic_operators_enabled(false);
for enabled in [0.0,1.0,0.0] {
    instance.set_parameter("enabled",enabled).unwrap();
    for gain in [1.0,0.0] {
        instance.set_parameter("gain",gain).unwrap();
        instance.finalize_parameters().unwrap();
        for omega in [0.0_f64,1.0] {
            runtime::clear_evaluation_error();
            let ctx=runtime::GeneratedEvalContext {voltages:&[1.0,0.0],temperature:300.15};
            let mut real=[0.0;12];
            instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut real)});
            let history=instance.capture_rollback_state();
            runtime::FREQUENCY_OMEGA.store(omega.to_bits(),std::sync::atomic::Ordering::SeqCst);
            let mut reactive=[0.0;6];
            instance.stamp_reactive(&ctx,&mut runtime::GeneratedReactiveStamper {sink:Some(&mut reactive)});
            assert_eq!(ctx.evaluation_failed(), enabled>0.0 && omega==0.0);
            if omega>0.0 { assert_eq!(reactive[0], if enabled>0.0 {-gain} else {0.0}); }
            assert_eq!(instance.capture_rollback_state(),history);
        }
    }
}
"#).unwrap_or_else(|report| panic!("{report}"));
    }
}

#[test]
fn generated_implicit_integrator_stamps_preserve_guards_and_noise() {
    for (index, route) in [
        "if(enabled) y=idt(e); else y=0.25;",
        "y=enabled ? idt(e) : 0.25;",
        "case(enabled) 0:y=0.25; default:y=idt(e); endcase",
        "y=enabled ? laplace_nd(e,'{1},'{0,1}) : 0.25;",
    ]
    .into_iter()
    .enumerate()
    {
        let source = format!(
            "module implicit_integrator_generated(p,n); inout p,n; electrical p,n; parameter integer enabled=1; real e,y; analog begin e=1000*(V(p)-V(n))+white_noise(1,\"input\"); {route} e=17; V(n)<+y; end endmodule"
        );
        let name = format!("implicit integrator generated {index}");
        let (state, stamp, noise) = generated_parts(&source, &name);
        run_generated_main(&name,&state,&stamp,&noise,r#"
struct Capture(Vec<(f64,f64)>);
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self, _:usize, process:runtime::GeneratedNoiseProcessEvaluationRef<'_>)->bool {
        assert_eq!(process.psd,1.0);
        self.0.extend(process.injections.iter().map(|injection| (injection.gain.re,injection.gain.im)));
        true
    }
}
assert_eq!(device::state::Instance::INTERNAL_STATE_NODES, &[0]);
let mut instance=device::state::Instance::new(&[0,1,2]);
instance.set_branch_indices(&[3]);
runtime::set_dynamic_operators_enabled(false);
for enabled in [1.0,0.0,1.0] {
    instance.set_parameter("enabled",enabled).unwrap();
    instance.finalize_parameters().unwrap();
    let ctx=runtime::GeneratedEvalContext {voltages:&[2.0,1.5,9.0,0.0],temperature:300.15};
    let mut real=[0.0;12];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut real)});
    assert_eq!(real[2],if enabled>0.0 {9.0} else {0.25});
    assert_eq!(real[9],if enabled>0.0 {-500.0} else {9.0});
    assert_eq!(real[10],if enabled>0.0 {-1000.0} else {0.0});
    assert_eq!(real[11],if enabled>0.0 {1000.0} else {0.0});
    let history=instance.capture_rollback_state();
    for frequency in [0.0,1.0,1e6] {
        let mut capture=Capture(Vec::new());
        instance.evaluate_noise_processes_at_frequency(&ctx,frequency,&mut capture).unwrap();
        assert_eq!(capture.0.iter().map(|gain|gain.0).sum::<f64>(),enabled);
        assert!(capture.0.iter().all(|gain|gain.1==0.0));
        assert!(!ctx.evaluation_failed());
        assert_eq!(instance.capture_rollback_state(),history);
    }
}
"#).unwrap_or_else(|report|panic!("{name}: {report}"));
    }
}

#[test]
fn generated_inline_noise_preserves_separate_signed_gains() {
    let (state, stamp, noise) = generated_parts(
        r#"module nonlinear(p,n); inout p,n; electrical p,n;
           analog I(p,n)<+(1+white_noise(1,"$rspice$ac_stim$re$0"))*(1+white_noise(1,"$rspice$ac_stim$re$0"))
                         +2/(1+white_noise(1,"denominator"));
           endmodule"#,
        "inline nonlinear noise",
    );
    run_generated_main("inline nonlinear noise", &state, &stamp, &noise, r#"
struct Capture(Vec<f64>);
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self, _:usize, process:runtime::GeneratedNoiseProcessEvaluationRef<'_>)->bool {
        assert!(process.active);
        assert_eq!(process.psd,1.0);
        assert_eq!(process.injections.len(),1);
        assert_eq!(process.injections[0].gain.im,0.0);
        self.0.push(process.injections[0].gain.re);
        true
    }
}
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let ctx=runtime::GeneratedEvalContext {voltages:&[2.0,0.0],temperature:300.15};
for frequency in [1.0,10.0] {
    let mut capture=Capture(Vec::new());
    instance.evaluate_noise_processes_at_frequency(&ctx,frequency,&mut capture).unwrap();
    assert_eq!(capture.0,[-1.0,-1.0,2.0]);
    assert!(!ctx.evaluation_failed());
}
"#).unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_inline_noise_reports_the_offline_table_limit() {
    // Runtime table gains are exercised numerically by noise_spectra.
    let source = r#"module tab(p); inout p; electrical p;
        analog I(p)<+$table_model(1+white_noise(1,"table"),"0 0;2 8"); endmodule"#;
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(source)
        .unwrap();
    let error = RustTranspiler::default().transpile(&artifact).unwrap_err();
    assert_eq!(error.kind, RustBackendErrorKind::Unsupported);
    assert!(error.message.contains("$table_model"), "{error}");
}

#[test]
fn generated_noise_integrator_activity_is_specific_to_each_packed_lane() {
    let source = r#"module lane_integrator_noise(p,n);
        inout p,n; electrical p,n; real a,b,filtered;
        parameter integer route=1;
        analog begin
            a=white_noise(1.0,"a"); b=white_noise(1.0,"b");
            filtered=idt(b,0.0);
            I(p,n)<+a+(route ? filtered : b);
        end endmodule"#;
    let (state, stamp, noise) = generated_parts(source, "lane integrator noise");
    run_generated_main("lane integrator noise", &state, &stamp, &noise, r#"
struct Capture { first_only:bool, gains:Vec<runtime::GeneratedNoiseComplex> }
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self, _: usize, process: runtime::GeneratedNoiseProcessEvaluationRef<'_>) -> bool {
        assert!(process.active);
        assert_eq!(process.injections.len(),1);
        self.gains.push(process.injections[0].gain);
        !self.first_only
    }
}

let mut instance=device::state::Instance::new(&[0,1]);
for route in [1.0,0.0] {
    instance.set_parameter("route",route).unwrap();
    instance.finalize_parameters().unwrap();
    for (frequency,first_only) in [(0.0,true),(0.0,false),(1.0,false),(0.0,true)] {
        runtime::clear_evaluation_error();
        let ctx=runtime::GeneratedEvalContext {voltages:&[1.0,0.0],temperature:300.15};
        let mut capture=Capture {first_only,gains:Vec::new()};
        let result=instance.evaluate_noise_processes_at_frequency(&ctx,frequency,&mut capture);
        assert_eq!(result.is_err(),frequency==0.0 && !first_only);
        assert_eq!((capture.gains[0].re,capture.gains[0].im),(-1.0,0.0));
        if frequency>0.0 {
            assert_eq!(capture.gains.len(),2);
            let expected=if route>0.0 {(0.0,1.0/std::f64::consts::TAU)} else {(-1.0,0.0)};
            assert_eq!((capture.gains[1].re,capture.gains[1].im),expected);
        }
    }
}
"#).unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_noise_integrator_activity_survives_frequency_products() {
    let source = "module product_integrator_noise(p,n); inout p,n; electrical p,n; parameter integer enabled=0; parameter real gain=1; real a,b,routed; analog begin a=white_noise(1.0,\"a\"); b=white_noise(1.0,\"b\"); if(enabled>0) routed=gain*idt(a,0.0); else routed=a; I(p,n)<+V(p,n)*(routed+ddt(routed)+2*b+2*ddt(b))/(1+V(p,n)); end endmodule";
    let (state, stamp, noise) = generated_parts(source, "product integrator noise");
    run_generated_main("product integrator noise", &state, &stamp, &noise, r#"
#[derive(Default)]
struct Capture(Vec<runtime::GeneratedNoiseComplex>);
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self, _: usize, process: runtime::GeneratedNoiseProcessEvaluationRef<'_>) -> bool {
        assert!(process.active);
        assert_eq!(process.injections.len(),1);
        self.0.push(process.injections[0].gain);
        true
    }
}
let mut instance=device::state::Instance::new(&[0,1]);
for enabled in [0.0,1.0,0.0] {
    instance.set_parameter("enabled",enabled).unwrap();
    for gain in [1.0,0.0] {
        instance.set_parameter("gain",gain).unwrap();
        instance.finalize_parameters().unwrap();
        for frequency in [0.0,0.25,2.0] {
            runtime::clear_evaluation_error();
            let ctx=runtime::GeneratedEvalContext {voltages:&[1.0,0.0],temperature:300.15};
            let mut capture=Capture::default();
            let result=instance.evaluate_noise_processes_at_frequency(&ctx,frequency,&mut capture);
            if enabled>0.0 && frequency==0.0 { assert!(result.is_err()); continue; }
            result.unwrap();
            assert_eq!(capture.0.len(),2);
            let omega=std::f64::consts::TAU*frequency;
            let expected=if enabled>0.0 {[-gain/2.0,gain/(2.0*omega)]} else {[-0.5,-0.5*omega]};
            for (actual,expected) in [(capture.0[0].re,expected[0]),(capture.0[0].im,expected[1]),(capture.0[1].re,-1.0),(capture.0[1].im,-omega)] {
                assert!((actual-expected).abs()<=1e-12,"{actual} != {expected}");
            }
        }
    }
}
"#).unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_grouped_noise_propagates_cancellation() {
    #[derive(Default)]
    struct CancelDuringNoise {
        state_emitted: AtomicBool,
        polls: AtomicUsize,
    }
    impl PipelineControl for CancelDuringNoise {
        fn is_cancelled(&self) -> bool {
            self.state_emitted.load(Ordering::Relaxed)
                && self.polls.fetch_add(1, Ordering::Relaxed) > 0
        }
        fn phase_completed(
            &self,
            timing: rspice_veriloga::PhaseTiming,
            _: &rspice_veriloga::PipelineMetrics,
        ) {
            if timing.phase == PipelinePhase::StateEmission {
                self.state_emitted.store(true, Ordering::Relaxed);
            }
        }
    }
    let source = "module cancel_noise(p,n); inout p,n; electrical p,n; analog I(p,n)<+sin(V(p,n)+ddt(white_noise(1.0,\"n\"))); endmodule";
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(source)
        .unwrap();
    let control = CancelDuringNoise::default();
    let error = RustTranspiler::new(options())
        .transpile_measured_with_control(&artifact, &control)
        .expect_err("cancellation inside grouped noise must propagate");
    assert_eq!(error.kind, RustBackendErrorKind::Cancelled);
    assert!(control.polls.load(Ordering::Relaxed) >= 2);
}

#[test]
fn generated_nonlinear_noise_preserves_primal_domain_errors() {
    for (index, (expression, invalid_at_zero)) in [
        ("sqrt(V(p,n)+source)", true),
        ("ln(V(p,n)+source)", true),
        ("ddt(sqrt(V(p,n))+source)", false),
        ("ddt(sqrt(V(p,n))+sin(source))", false),
        ("idt(ln(V(p,n))+source,0.25)", true),
    ]
    .into_iter()
    .enumerate()
    {
        let source = format!(
            "module noise_domain(p,n); inout p,n; electrical p,n; parameter integer enabled=1; real source; analog if(enabled>0) begin source=white_noise(1.0,\"n\"); I(p,n)<+{expression}; end endmodule"
        );
        let name = format!("noise domain {index}");
        let (state, stamp, noise) = generated_parts(&source, &name);
        run_generated_main(&name, &state, &stamp, &noise, &format!(r#"
struct Capture;
impl runtime::GeneratedNoiseProcessVisitor for Capture {{
    fn visit_process(&mut self, _: usize, _: runtime::GeneratedNoiseProcessEvaluationRef<'_>) -> bool {{ true }}
}}
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for (bias, invalid) in [(-1.0,true),(1.0,false),(0.0,{invalid_at_zero}),(2.0,false)] {{
    runtime::clear_evaluation_error();
    let ctx=runtime::GeneratedEvalContext {{voltages:&[bias,0.0],temperature:300.15}};
    let result=instance.evaluate_noise_processes_at_frequency(&ctx,1.0,&mut Capture);
    assert_eq!(result.is_err(),invalid,"bias={{bias}}: {{result:?}}");
}}
instance.set_parameter("enabled",0.0).unwrap();
instance.finalize_parameters().unwrap();
runtime::clear_evaluation_error();
let ctx=runtime::GeneratedEvalContext {{voltages:&[-1.0,0.0],temperature:300.15}};
instance.evaluate_noise_processes_at_frequency(&ctx,0.0,&mut Capture).unwrap();
assert!(!ctx.evaluation_failed());
"#)).unwrap_or_else(|report| panic!("{name}: {report}"));
    }
}

#[test]
fn generated_nonlinear_noise_uses_complex_frequency_coefficients() {
    // Each expression contains one syntactic source. Reusing an assigned
    // realization and spelling the primitive directly must linearize alike.
    for (case, (expression, expected, integral)) in [
        ("sin(V(p,n)+N)", "(bias.cos(),0.0)", false),
        ("cos(V(p,n)+N)", "(-bias.sin(),0.0)", false),
        ("exp(V(p,n)+N)", "(bias.exp(),0.0)", false),
        ("ln(V(p,n)+N)", "(bias.recip(),0.0)", false),
        ("sqrt(V(p,n)+N)", "(0.5/bias.sqrt(),0.0)", false),
        ("tanh(V(p,n)+N)", "(1.0/bias.cosh().powi(2),0.0)", false),
        ("abs(V(p,n)+N)", "(1.0,0.0)", false),
        ("pow(V(p,n)+N,2.0)", "(2.0*bias,0.0)", false),
        ("hypot(V(p,n)+N,2.0)", "(bias/bias.hypot(2.0),0.0)", false),
        ("atan2(V(p,n)+N,2.0)", "(2.0/(bias*bias+4.0),0.0)", false),
        ("max(V(p,n)+N,0.0)", "(1.0,0.0)", false),
        ("sin(V(p,n)+ddt(N))", "(0.0,omega*bias.cos())", false),
        ("ddt(sin(V(p,n)+N))", "(0.0,omega*bias.cos())", false),
        ("ddt(ddt(N))", "(-omega*omega,0.0)", false),
        ("idt(N,0.25)", "(0.0,-1.0/omega)", true),
        (
            "sin(V(p,n)+idt(N,0.25))",
            "(0.0,-(bias+0.25).cos()/omega)",
            true,
        ),
        ("ddt(idt(N,0.25))", "(1.0,0.0)", true),
    ]
    .into_iter()
    .enumerate()
    {
        for contribution in ["I", "V"] {
            for assigned in [false, true] {
                let primitive = "white_noise(2.0/V(p,n),\"n\")";
                let assignment = if assigned {
                    format!("source={primitive};")
                } else {
                    String::new()
                };
                let expression =
                    expression.replace('N', if assigned { "source" } else { primitive });
                let source = format!(
                    "module general_noise(p,n); inout p,n; electrical p,n; parameter integer enabled=1; real source; analog if(enabled>0) begin {assignment} {contribution}(p,n)<+{expression}; end endmodule"
                );
                let name = format!("general noise {case} {contribution} {assigned}");
                let (state, stamp, noise) = generated_parts(&source, &name);
                let scale = if contribution == "I" { -2.0 } else { 0.5 };
                run_generated_main(&name, &state, &stamp, &noise, &format!(r#"
#[derive(Default)]
struct Capture(Vec<runtime::GeneratedNoiseComplex>);
impl runtime::GeneratedNoiseProcessVisitor for Capture {{
    fn visit_process(&mut self, _: usize, process: runtime::GeneratedNoiseProcessEvaluationRef<'_>) -> bool {{
        if process.active {{
            assert_eq!(process.injections.len(),1);
            self.0.push(process.injections[0].gain);
        }}
        true
    }}
}}
let mut instance=device::state::Instance::new(&[0,1]);
instance.set_multiplicity(4.0).unwrap();
instance.finalize_parameters().unwrap();
for bias in [0.25_f64,0.75,2.0] {{
    for frequency in [0.0,0.1,1.0,1000.0] {{
        runtime::clear_evaluation_error();
        let ctx=runtime::GeneratedEvalContext {{voltages:&[bias,0.0],temperature:300.15}};
        let mut capture=Capture::default();
        let result=instance.evaluate_noise_processes_at_frequency(&ctx,frequency,&mut capture);
        if {integral} && frequency==0.0 {{
            assert!(result.is_err(),"integrator must remain singular even when D and I cancel");
            continue;
        }}
        result.unwrap();
        assert_eq!(capture.0.len(),1);
        let omega=std::f64::consts::TAU*frequency;
        let (re,im)={expected};
        for (actual,expected) in [(capture.0[0].re,re*{scale:?}),(capture.0[0].im,im*{scale:?})] {{
            assert!((actual-expected).abs()<=expected.abs()*2e-13+1e-14,"bias={{bias}} f={{frequency}} actual={{actual}} expected={{expected}}");
        }}
    }}
}}
instance.set_parameter("enabled",0.0).unwrap();
instance.finalize_parameters().unwrap();
let ctx=runtime::GeneratedEvalContext {{voltages:&[0.0,0.0],temperature:300.15}};
let mut capture=Capture::default();
instance.evaluate_noise_processes_at_frequency(&ctx,0.0,&mut capture).unwrap();
assert!(capture.0.is_empty());
assert!(!ctx.evaluation_failed());
"#)).unwrap_or_else(|report| panic!("{name}: {report}"));
            }
        }
    }
}

#[test]
fn generated_direct_noise_routing_matches_assigned_processes() {
    for operator in ["ddt", "slew"] {
        for contribution in ["I", "V"] {
            for assigned in [false, true] {
                let body = if assigned {
                    format!(
                        "source=white_noise(2.0/V(p,n),\"same\"); {contribution}(p,n)<+{operator}(3.0*source)+white_noise(5.0,\"same\");"
                    )
                } else {
                    format!(
                        "{contribution}(p,n)<+{operator}(3.0*white_noise(2.0/V(p,n),\"same\"))+white_noise(5.0,\"same\");"
                    )
                };
                let source = format!(
                    "module direct_dynamic_noise(p,n); inout p,n; electrical p,n; parameter real enabled=1; real source; analog if(enabled>0) begin {body} end endmodule"
                );
                let name = format!("direct {operator} noise {contribution} assigned={assigned}");
                let (state, stamp, noise) = generated_parts(&source, &name);
                let sign = if contribution == "I" { -1.0 } else { 1.0 };
                let derivative = operator == "ddt";
                let static_powers = if assigned || derivative {
                    vec![5.0]
                } else {
                    vec![9.0, 5.0]
                };
                run_generated_main(&name, &state, &stamp, &noise, &format!(r#"
#[derive(Default)]
struct Capture(Vec<(usize, f64, f64, f64)>);
impl runtime::GeneratedNoiseProcessVisitor for Capture {{
    fn visit_process(&mut self, index: usize, process: runtime::GeneratedNoiseProcessEvaluationRef<'_>) -> bool {{
        if process.active {{
            assert_eq!(process.injections.len(), 1);
            let gain=process.injections[0].gain;
            self.0.push((index,process.psd,gain.re,gain.im));
        }}
        true
    }}
}}
#[derive(Default)]
struct StaticCapture(Vec<f64>);
impl runtime::GeneratedNoiseVisitor for StaticCapture {{
    fn visit(&mut self, _: usize, value: runtime::GeneratedNoiseEvaluationRef<'_>) -> bool {{
        if value.active {{ self.0.push(value.psd); }}
        true
    }}
}}
assert_eq!(device::noise::GROUPED_NOISE_PROCESSES.len(), 2, "equal labels must not merge distinct calls");
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let ctx=runtime::GeneratedEvalContext {{voltages:&[2.0,0.0],temperature:300.15}};
let mut static_capture=StaticCapture::default();
instance.evaluate_noise_sources(&ctx,&mut static_capture).unwrap();
assert_eq!(static_capture.0.as_slice(), &{static_powers:?});
for frequency in [0.0,1.0,17.0] {{
    let mut capture=Capture::default();
    instance.evaluate_noise_processes_at_frequency(&ctx,frequency,&mut capture).unwrap();
    assert_eq!(capture.0.len(),2);
    for (index,psd,re,im) in capture.0 {{
        let (expected_psd,expected_re,expected_im)=if index==0 {{
            if {derivative} {{ (1.0,0.0,{sign:?}*3.0*std::f64::consts::TAU*frequency) }}
            else {{ (1.0,{sign:?}*3.0,0.0) }}
        }} else {{ (5.0,{sign:?},0.0) }};
        assert_eq!(psd,expected_psd);
        assert_eq!(re,expected_re);
        assert!((im-expected_im).abs() <= expected_im.abs()*1e-14);
    }}
}}
instance.set_parameter("enabled",0.0).unwrap();
instance.finalize_parameters().unwrap();
let disabled=runtime::GeneratedEvalContext {{voltages:&[0.0,0.0],temperature:300.15}};
let mut capture=Capture::default();
instance.evaluate_noise_processes_at_frequency(&disabled,1.0,&mut capture).unwrap();
assert!(capture.0.is_empty(), "disabled sources must not evaluate their singular PSD");
let mut static_capture=StaticCapture::default();
instance.evaluate_noise_sources(&disabled,&mut static_capture).unwrap();
assert!(static_capture.0.is_empty());
assert!(!disabled.evaluation_failed());
"#)).unwrap_or_else(|report| panic!("{name}: {report}"));
            }
        }
    }
}

#[test]
fn generated_grouped_noise_retains_static_and_reactive_paths_in_one_contribution() {
    let (state, stamp, noise) = generated_parts(
        r#"
module mixed_noise(p, n);
    inout p, n; electrical p, n;
    real source;
    analog begin
        source = white_noise(4.0, "mixed");
        I(p, n) <+ 2.0 * source + ddt(3.0 * source);
        I(p, n) <+ source + ddt(V(p, n));
        I(p, n) <+ ddt(5.0 * source);
    end
endmodule
"#,
        "mixed static reactive noise",
    );
    run_generated_main(
        "mixed static reactive noise",
        &state,
        &stamp,
        &noise,
        r#"
#[derive(Default)]
struct Capture(Vec<(usize, f64, f64)>);
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self, _: usize, process: runtime::GeneratedNoiseProcessEvaluationRef<'_>) -> bool {
        assert!(process.active);
        assert_eq!(process.psd, 4.0);
        self.0.extend(process.injections.iter().map(|injection| {
            (device::noise::GROUPED_NOISE_INJECTIONS[injection.descriptor].equation,
             injection.gain.re, injection.gain.im)
        }));
        true
    }
}
let mut instance = device::state::Instance::new(&[0, 1]);
instance.finalize_parameters().unwrap();
let ctx = runtime::GeneratedEvalContext { voltages: &[2.0, 0.0], temperature: 300.15 };
for frequency in [0.0, 1.0, 17.0] {
    let mut capture = Capture::default();
    instance.evaluate_noise_processes_at_frequency(&ctx, frequency, &mut capture).unwrap();
    assert_eq!(capture.0.len(), 3, "every coherent path must survive: {:?}", capture.0);
    for (equation, re, im) in capture.0 {
        let (static_gain, reactive_gain) = [(-2.0, -3.0), (-1.0, 0.0), (0.0, -5.0)][equation];
        assert_eq!(re, static_gain, "equation {equation}");
        assert_eq!(im, 2.0 * std::f64::consts::PI * frequency * reactive_gain, "equation {equation}");
    }
}
"#,
    )
    .unwrap_or_else(|report| panic!("mixed noise probe failed:\n{report}"));
}

#[test]
fn generated_one_step_split_does_not_hide_unsupported_dynamic_subexpressions() {
    for (index, expression) in [
        "ddt(V(p,n)) + sin(ddt(V(p,n)))",
        "sin(ddt(V(p,n))) + ddt(V(p,n))",
        "ddt(V(p,n)) * sin(ddt(V(p,n)))",
        "ddt(V(p,n)) / (1.0 + sin(ddt(V(p,n))))",
        "ddt(ddt(V(p,n)))",
    ]
    .iter()
    .enumerate()
    {
        let source = format!(
            "module nonlinear_dynamic(p,n); inout p,n; electrical p,n; analog I(p,n)<+{expression}; endmodule"
        );
        let name = format!("unsupported dynamic split {index}");
        let (state, stamp, noise) = generated_parts(&source, &name);
        run_generated_main(
            &name,
            &state,
            &stamp,
            &noise,
            "assert!(!device::state::Instance::ONE_STEP_DAE_SPLIT_SAFE);",
        )
        .unwrap_or_else(|report| panic!("{expression}: {report}"));
    }
}

#[test]
fn generated_split_validation_preserves_existing_reactive_linearization() {
    let (state, stamp, noise) = generated_parts(
        "module reactive_cosine(p,n); inout p,n; electrical p,n; analog I(p,n)<+ddt(V(p,n))+cos(ddt(V(p,n))); endmodule",
        "reactive split validation",
    );
    run_generated_main(
        "reactive split validation",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance = device::state::Instance::new(&[0, 1]);
instance.finalize_parameters().unwrap();
let ctx = runtime::GeneratedEvalContext { voltages: &[2.0, 0.0], temperature: 300.15 };
instance.stamp(&ctx, &mut runtime::GeneratedStamper::default());
let mut reactive = [0.0];
instance.stamp_reactive(&ctx, &mut runtime::GeneratedReactiveStamper { sink: Some(&mut reactive) });
assert_eq!(reactive[0], 1.0, "cos(ddt(V)) has zero first variation at DC");
assert!(!device::state::Instance::ONE_STEP_DAE_SPLIT_SAFE);
"#,
    )
    .unwrap_or_else(|report| panic!("reactive split validation: {report}"));
}

#[test]
fn generated_nested_history_operators_compile_and_evaluate_in_source_order() {
    for (index, expression, expected) in [
        (0, "ddt(ddt(V(p,n)))", 12.0),
        (1, "idt(idt(V(p,n),0.0),0.0)", 0.75),
        (2, "ddt(idt(V(p,n),0.0))", 3.0),
        (3, "idt(ddt(V(p,n)),0.0)", 3.0),
    ] {
        let source = format!(
            "module nested_history(p,n); inout p,n; electrical p,n; analog I(p,n)<+{expression}; endmodule"
        );
        let name = format!("nested history operator {index}");
        let (state, stamp, noise) = generated_parts(&source, &name);
        let body = format!(
            r#"
let mut instance = device::state::Instance::new(&[0, 1]);
instance.finalize_parameters().unwrap();
instance.set_timepoint(1.0, 0.5, runtime::GeneratedDdtCoefficients {{
    active: true, derivative_scale: 2.0, previous_value_scale: 0.0,
    older_value_scale: 0.0, previous_derivative_scale: 0.0,
}});
let ctx = runtime::GeneratedEvalContext {{ voltages: &[3.0, 0.0], temperature: 300.15 }};
for _ in 0..2 {{
    // p's KCL residual: a row-integrated charge stamps p and n apart.
    let mut sink = [0.0; 32];
    instance.stamp(&ctx, &mut runtime::GeneratedStamper {{ sink: Some(&mut sink) }});
    assert_eq!(sink[28], {expected:?});
    assert!(!ctx.evaluation_failed());
}}
"#
        );
        run_generated_main(&name, &state, &stamp, &noise, &body)
            .unwrap_or_else(|report| panic!("{expression}: {report}"));
    }
}

#[test]
fn generated_grouped_noise_preserves_process_identity_coherence_and_rhs_orientation() {
    let (state, stamp, noise) = generated_parts(
        r#"
module grouped_processes(p, n, q);
    inout p, n, q;
    electrical p, n, q;
    real reused, first, second, cancelled;
    analog begin
        reused = white_noise(1.0, "reused");
        first = white_noise(1.0, "same");
        second = white_noise(1.0, "same");
        cancelled = white_noise(1.0, "cancelled");
        I(p, n) <+ reused + reused + first + second + cancelled - cancelled;
        V(q, n) <+ reused;
    end
endmodule
"#,
        "grouped process identity",
    );
    let body = r#"
#[derive(Default)]
struct Capture(Vec<(bool, f64, Vec<(usize, f64, f64)>)>);
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(
        &mut self,
        _index: usize,
        value: runtime::GeneratedNoiseProcessEvaluationRef<'_>,
    ) -> bool {
        self.0.push((
            value.active,
            value.psd,
            value.injections
                .iter()
                .map(|injection| (injection.descriptor, injection.gain.re, injection.gain.im))
                .collect(),
        ));
        true
    }
}

assert_eq!(device::noise::GROUPED_NOISE_PROCESSES.len(), 4);
assert_eq!(device::noise::GROUPED_NOISE_PROCESSES[1].label, Some("same"));
assert_eq!(device::noise::GROUPED_NOISE_PROCESSES[2].label, Some("same"));
assert_eq!(device::noise::GROUPED_NOISE_PROCESSES[1].process_id, 1);
assert_eq!(device::noise::GROUPED_NOISE_PROCESSES[2].process_id, 2);

let mut instance = device::state::Instance::new(&[0, 1, 2]);
instance.set_branch_indices(&[3]);
instance.finalize_parameters().unwrap();
let voltages = [0.0, 0.0, 0.0, 0.0];
let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature: 300.15 };
let mut capture = Capture::default();
instance.evaluate_noise_processes_at_frequency(&ctx, 1.0, &mut capture).unwrap();

assert_eq!(capture.0.len(), 4);
assert_eq!(capture.0[0].0, true);
assert_eq!(capture.0[0].1, 1.0);
assert_eq!(capture.0[0].2.len(), 2);
let mut reused_gains = capture.0[0].2.iter().map(|entry| entry.1).collect::<Vec<_>>();
reused_gains.sort_by(f64::total_cmp);
assert_eq!(reused_gains, vec![-2.0, 1.0],
    "current residual uses -RHS orientation while potential uses +RHS");
assert_eq!(capture.0[1].2.len(), 1);
assert_eq!(capture.0[1].2[0].1, -1.0);
assert_eq!(capture.0[2].2.len(), 1);
assert_eq!(capture.0[2].2[0].1, -1.0);
assert!(capture.0[3].2.iter().all(|entry| entry.1 == 0.0 && entry.2 == 0.0),
    "a fully cancelled process may retain a zero lane but must inject no amplitude");
assert!(capture.0.iter().all(|process| process.2.iter().all(|entry| entry.2 == 0.0)));
"#;
    run_generated_main("grouped process identity", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("grouped process identity probe failed:\n{report}"));
}

#[test]
fn generated_dynamic_potential_guards_open_when_either_condition_fails() {
    let mixed = r#"
let mut instance = device::state::Instance::new(&[0, 1, 2]);
for enabled in [0.0, 1.0, 0.0] {
    instance.set_parameter("enabled", enabled).unwrap();
    instance.finalize_parameters().unwrap();
    for voltage in [-1.0, 1.0, -1.0] {
        check(&mut instance, &[voltage, 0.0, 0.5], enabled > 0.0 && voltage > 0.0);
    }
}
"#;
    check_generated_switch(
        r#"
module static_then_dynamic(p, n);
    inout p, n;
    electrical p, n;
    parameter integer enabled = 0;
    analog begin
        if (enabled > 0) begin
            if (V(p, n) > 0.0)
                V(p, n) <+ 2.0;
        end
    end
endmodule
"#,
        "static then dynamic guard",
        mixed,
    );

    check_generated_switch(
        r#"
module dynamic_then_static(p, n);
    inout p, n;
    electrical p, n;
    parameter integer enabled = 0;
    analog begin
        if (V(p, n) > 0.0) begin
            if (enabled > 0)
                V(p, n) <+ 2.0;
        end
    end
endmodule
"#,
        "dynamic then static guard",
        mixed,
    );

    check_generated_switch(
        r#"
module time_guard(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        if ($abstime > 1.0)
            V(p, n) <+ 2.0;
    end
endmodule
"#,
        "time-dependent potential guard",
        r#"
let mut instance = device::state::Instance::new(&[0, 1, 2]);
instance.finalize_parameters().unwrap();
for time in [0.0, 1.0, 2.0] {
    instance.set_timepoint(time, 0.1, runtime::GeneratedDdtCoefficients::inactive());
    check(&mut instance, &[0.75, 0.25, 0.5], time > 1.0);
}
"#,
    );

    check_generated_switch(
        r#"
module stateful_call_guard(p, n);
    inout p, n;
    electrical p, n;
    parameter real selector = 1.0;
    analog begin
        if (ddt(selector) > 0.0)
            V(p, n) <+ 2.0;
    end
endmodule
"#,
        "stateful-call potential guard",
        r#"
let mut instance = device::state::Instance::new(&[0, 1, 2]);
instance.finalize_parameters().unwrap();
// A constant operand does not make ddt instance-static. Its initial
// derivative vanishes, so the switch must start open.
check(&mut instance, &[0.75, 0.25, 0.5], false);
"#,
    );
}

#[test]
fn generated_case_distinct_dynamic_guard_follows_the_variable() {
    check_generated_switch(
        r#"
module case_distinct_guard(p, n);
    inout p, n;
    electrical p, n;
    parameter integer Enabled = 0;
    real enabled;
    analog begin
        enabled = V(p, n);
        if (enabled > 0.0)
            V(p, n) <+ 2.0;
    end
endmodule
"#,
        "case-distinct dynamic guard",
        r#"
let mut instance = device::state::Instance::new(&[0, 1, 2]);
instance.finalize_parameters().unwrap();
for voltage in [-1.0, 1.0, -1.0] {
    check(&mut instance, &[voltage, 0.0, 0.5], voltage > 0.0);
}
"#,
    );
}

#[test]
fn generated_guarded_reactive_potential_uses_group_orientation_and_clears_cache() {
    let (state, stamp, noise) = generated_parts(
        r#"
module guarded_flux(p, n);
    inout p, n;
    electrical p, n;
    parameter integer dc_enabled = 0;
    parameter integer reactive_enabled = 0;
    parameter real c = 3.0;
    analog begin
        if (dc_enabled > 0)
            V(p, n) <+ 0.0;
        if (reactive_enabled > 0)
            V(n, p) <+ ddt(c * V(p, n));
    end
endmodule
"#,
        "guarded reactive potential",
    );
    let body = r#"
fn evaluate(instance: &mut device::state::Instance, enabled: f64) -> ([f64; 9], [f64; 3]) {
    instance.set_parameter("dc_enabled", 0.0).unwrap();
    instance.set_parameter("reactive_enabled", enabled).unwrap();
    instance.finalize_parameters().unwrap();
    instance.set_timepoint(1.0, 0.5, runtime::GeneratedDdtCoefficients {
        active: true,
        derivative_scale: 2.0,
        previous_value_scale: 0.0,
        older_value_scale: 0.0,
        previous_derivative_scale: 0.0,
    });
    let voltages = [1.0, 0.0, 0.0, 99.0];
    let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature: 300.15 };
    let mut real = [0.0; 9];
    let mut stamper = runtime::GeneratedStamper { sink: Some(&mut real) };
    instance.stamp(&ctx, &mut stamper);
    let mut reactive = [0.0; 3];
    let mut reactive_stamper = runtime::GeneratedReactiveStamper { sink: Some(&mut reactive) };
    instance.stamp_reactive(&ctx, &mut reactive_stamper);
    (real, reactive)
}
let mut instance = device::state::Instance::new(&[0, 1]);
assert_eq!(device::state::Instance::BRANCH_COUNT, 1);
instance.set_branch_indices(&[2]);
let (active_real, active_reactive) = evaluate(&mut instance, 1.0);
assert_eq!(active_real[0], 1.0, "group couples once: {active_real:?}");
assert_eq!(active_real[1], 0.0, "active branch has no unused rows: {active_real:?}");
assert_eq!(active_real[3], -6.0, "reversed ddt derivative includes scale and sign: {active_real:?}");
assert_eq!(active_reactive[0], 1.0, "reactive row targets leader ordinal: {active_reactive:?}");
assert_eq!(active_reactive[1], -3.0, "reversed charge derivative sign: {active_reactive:?}");

let (inactive_real, inactive_reactive) = evaluate(&mut instance, 0.0);
assert_eq!(inactive_real[0], 0.0, "all static guards false open group: {inactive_real:?}");
assert_eq!(inactive_real[1], 1.0, "the inactive physical current is pinned: {inactive_real:?}");
assert_eq!(inactive_reactive[1], 0.0, "inactive evaluation clears cached derivative: {inactive_reactive:?}");

let (_, active_again) = evaluate(&mut instance, 1.0);
assert_eq!(active_again[1], -3.0, "reactive cache restores after re-enable: {active_again:?}");
"#;
    run_generated_main("guarded reactive potential", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("guarded reactive probe failed:\n{report}"));
}

#[test]
fn generated_bounded_ddx_preserves_parameter_overrides() {
    let (state, stamp, noise) = generated_parts(
        include_str!("fixtures/bounded_derivative_loop.va"),
        "bounded derivative loop",
    );
    run_generated_main(
        "bounded derivative loop",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for order in [0_i32,1,4,6,2,-2] {
    instance.set_parameter("order",f64::from(order)).unwrap();
    for slot in [0,1] {
        instance.set_parameter("slot",f64::from(slot)).unwrap();
        for voltage in [-0.4_f64,0.0,0.3] {
            let voltages=[voltage,0.0];
            let ctx=runtime::GeneratedEvalContext {voltages:&voltages,temperature:300.15};
            let mut sink=[0.0;12];
            instance.begin_stateful_evaluation();
            instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
            let expected=2.0_f64.powi(order.max(0))*(2.0*voltage).exp();
            assert!((sink[9]-expected).abs()<1e-10*expected,"current: order={order} {sink:?}");
            assert!((sink[10]-2.0*expected).abs()<1e-10*expected,"Jacobian: {sink:?}");
            assert!((sink[11]+2.0*expected).abs()<1e-10*expected,"opposite terminal: {sink:?}");
            assert!(!ctx.evaluation_failed());
        }
    }
    assert!(instance.set_parameter("order",7.0).is_err());
}
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_event_derivatives_preserve_source_order_and_rollback() {
    let (state, stamp, noise) = generated_parts(
        include_str!("fixtures/event_derivative_readback.va"),
        "event derivative readback",
    );
    run_generated_main(
        "event derivative readback",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for initial in [true,false] {
    runtime::set_analysis_steps(initial,false);
    let accepted=instance.capture_rollback_state();
    for voltage in [-0.5_f64,0.0,0.75] {
        instance.restore_rollback_state(&accepted);
        instance.begin_stateful_evaluation();
        let voltages=[voltage,0.0];
        let ctx=runtime::GeneratedEvalContext {voltages:&voltages,temperature:300.15};
        let mut sink=[0.0;12];
        instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
        let gain=if initial {5.0} else {6.0};
        let held=if initial {voltage.exp()} else {0.75_f64.exp()};
        let expected_jacobian=gain+if initial {voltage.exp()} else {0.0};
        assert!((sink[9]-gain*voltage-held).abs()<1e-12,"current: {sink:?}");
        assert!((sink[10]-expected_jacobian).abs()<1e-12,"Jacobian: {sink:?}");
        assert!((sink[11]+expected_jacobian).abs()<1e-12,"opposite terminal: {sink:?}");
        assert!(!ctx.evaluation_failed());
    }
    instance.validate_advance_state().unwrap();
    instance.apply_validated_advance_state();
}
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_static_dae_event_bodies_retain_the_settled_candidate() {
    // The step events of `fixtures/static_dae_events.va`; its `timer`,
    // `cross` and `above` are refused on this route.
    let (state, stamp, noise) = generated_parts(
        r#"
module static_dae_events(p, n, c);
    inout p, n, c;
    electrical p, n, c;
    real starts = 0.0, ends = 0.0;
    analog begin
        @(initial_step("tran")) starts = starts + 1.0;
        @(final_step("tran")) ends = ends + 1.0;
        I(p,n) <+ 2.0*V(p,n) + starts + 10.0*ends + ddt(3.0*V(p,n));
    end
endmodule
"#,
        "static DAE event observation",
    );
    let body = r#"
let mut instance = device::state::Instance::new(&[0, 1, 2]);
instance.finalize_parameters().unwrap();
runtime::set_event_analysis(true, false);
for (time, voltage, initial, final_step, expected) in [
    (0.0, -1.0, true, false, -1.0),
    (0.5, 1.0, false, true, 13.0),
] {
    runtime::set_analysis_steps(initial, final_step);
    let voltages = [voltage, 0.0, 0.0];
    let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature: 300.15 };
    instance.set_timepoint(time, 0.5, runtime::GeneratedDdtCoefficients {
        active: true, derivative_scale: 2.0, previous_value_scale: 2.0,
        older_value_scale: 0.0, previous_derivative_scale: 0.0,
    });
    instance.begin_stateful_evaluation();
    let mut sink = [0.0; 10];
    instance.stamp(&ctx, &mut runtime::GeneratedStamper { sink: Some(&mut sink) });
    let before = instance.capture_rollback_state();
    runtime::set_dynamic_operators_enabled(false);
    for _ in 0..2 {
        let mut sink = [0.0; 10];
        instance.stamp(&ctx, &mut runtime::GeneratedStamper { sink: Some(&mut sink) });
        assert_eq!(sink[9], expected, "event static current: {sink:?}");
        assert_eq!(instance.capture_rollback_state(), before);
    }
    runtime::set_dynamic_operators_enabled(true);
    instance.validate_advance_state().unwrap();
    instance.apply_validated_advance_state();
}
"#;
    run_generated_main("static DAE event observation", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("static DAE event observation failed:\n{report}"));
}

#[test]
fn generated_static_dae_probe_excludes_dynamic_current_without_mutating_state() {
    let (state, stamp, noise) = generated_parts(
        r#"
module static_dae_current(p, n);
    inout p, n;
    electrical p, n;
    parameter real g = 2.0;
    parameter real c = 3.0;
    analog begin
        I(p, n) <+ g * V(p, n) + ddt(c * V(p, n));
    end
endmodule
"#,
        "static DAE current probe",
    );
    let body = r#"
fn instance() -> device::state::Instance {
    let mut instance = device::state::Instance::new(&[0, 1]);
    instance.finalize_parameters().unwrap();
    instance.set_timepoint(1.0, 0.5, runtime::GeneratedDdtCoefficients {
        active: true,
        derivative_scale: 2.0,
        previous_value_scale: 0.0,
        older_value_scale: 0.0,
        previous_derivative_scale: 0.0,
    });
    instance
}

let voltages = [1.0, 0.0];
let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature: 300.15 };
assert!(device::state::Instance::ONE_STEP_DAE_SPLIT_SAFE);

let mut dynamic_instance = instance();
// p's KCL residual: the row-integrated charge stamps p and n apart.
let mut dynamic_sink = [0.0; 32];
let mut dynamic_stamper = runtime::GeneratedStamper { sink: Some(&mut dynamic_sink) };
dynamic_instance.stamp(&ctx, &mut dynamic_stamper);
assert_eq!(dynamic_sink[28], 8.0, "static plus ddt residual: {dynamic_sink:?}");

let mut static_instance = instance();
let mut physical_sink = [0.0; 10];
let mut physical_stamper = runtime::GeneratedStamper { sink: Some(&mut physical_sink) };
static_instance.begin_stateful_evaluation();
static_instance.stamp(&ctx, &mut physical_stamper);
let rollback_before = static_instance.capture_rollback_state();
runtime::set_dynamic_operators_enabled(false);
let mut static_sink = [0.0; 32];
let mut static_stamper = runtime::GeneratedStamper { sink: Some(&mut static_sink) };
static_instance.stamp(&ctx, &mut static_stamper);
runtime::set_dynamic_operators_enabled(true);
let rollback_after = static_instance.capture_rollback_state();
assert_eq!(static_sink[28], 2.0, "static probe must retain only F: {static_sink:?}");
assert_eq!(rollback_after, rollback_before, "static DAE probe mutated trial history");
"#;
    run_generated_main("static DAE current probe", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("static DAE current probe failed:\n{report}"));
}

#[test]
fn generated_frozen_integrators_reject_invalid_inputs_without_mutating_history() {
    for operator in [
        "ddt(1.0/divisor)",
        "idt(1.0/divisor,2.0)",
        "idt(1.0,1.0/divisor)",
    ] {
        let label = format!("frozen integrator validation {operator}");
        let (state, stamp, noise) = generated_parts(
            &format!(
                "module frozen_integrator(p,n); inout p,n; electrical p,n;
             parameter real divisor=1.0; analog I(p,n)<+{operator}; endmodule"
            ),
            &label,
        );
        run_generated_main(
            &label,
            &state,
            &stamp,
            &noise,
            r#"
for initialized in [false,true] {
for (temperature,static_probe) in [(123.0,false),(124.0,false),(300.15,true)] {
    runtime::clear_evaluation_error();
    runtime::set_dynamic_operators_enabled(true);
    let mut instance=device::state::Instance::new(&[0,1]);
    instance.finalize_parameters().unwrap();
    if initialized {
        let seed=runtime::GeneratedEvalContext {voltages:&[1.0,0.0],temperature:300.15};
        instance.stamp(&seed,&mut runtime::GeneratedStamper::default());
        instance.validate_advance_state().unwrap();
        instance.apply_validated_advance_state();
    }
    runtime::set_dynamic_operators_enabled(!static_probe);
    instance.set_parameter("divisor",0.0).unwrap();
    let before=instance.capture_rollback_state();
    let ctx=runtime::GeneratedEvalContext {voltages:&[1.0,0.0],temperature};
    instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
    assert!(ctx.evaluation_failed(),"a frozen integrator silently discarded its infinite input");
    assert_eq!(instance.capture_rollback_state(),before);
    runtime::clear_evaluation_error();
    instance.set_parameter("divisor",1.0).unwrap();
    instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
    assert!(!ctx.evaluation_failed());
    assert_eq!(instance.capture_rollback_state(),before);
}
}
"#,
        )
        .unwrap_or_else(|report| panic!("{report}"));
    }
}

#[test]
fn generated_small_signal_integrators_preserve_candidates_and_freeze_ic_tangents() {
    let (state, stamp, noise) = generated_parts(
        "module frozen_integrators(p,n); inout p,n; electrical p,n;
         analog I(p,n)<+idt(V(p),V(n)*V(n))+ddt(V(p)*V(p)); endmodule",
        "small-signal integral state",
    );
    run_generated_main("small-signal integral state", &state, &stamp, &noise, r#"
let inactive=runtime::GeneratedDdtCoefficients::inactive();
let active=runtime::GeneratedDdtCoefficients {
    active:true, derivative_scale:4.0, previous_value_scale:4.0,
    older_value_scale:0.0, previous_derivative_scale:0.0,
};
for initialized in [false,true] {
for coefficients in [inactive,active] {
    let mut instance=device::state::Instance::new(&[0,1]);
    instance.finalize_parameters().unwrap();
    if initialized {
        let ctx=runtime::GeneratedEvalContext {voltages:&[1.5,5.0],temperature:300.15};
        instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
        instance.validate_advance_state().unwrap();
        instance.apply_validated_advance_state();
    }
    instance.set_timepoint(0.25,0.25,coefficients);
    instance.begin_stateful_evaluation();
    let trial=runtime::GeneratedEvalContext {voltages:&[2.0,6.0],temperature:300.15};
    instance.stamp(&trial,&mut runtime::GeneratedStamper::default());
    let history=instance.capture_rollback_state();
    let accepted=instance.capture_persistent_state();
    for temperature in [123.0,124.0] {
    let ctx=runtime::GeneratedEvalContext {voltages:&[3.0,7.0],temperature};
    assert!(ctx.analysis_smallsig());
    assert!(ctx.dynamic_operators_enabled(),"small-signal event evaluation remains enabled");
    let mut sink=[0.0;32];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
    assert_eq!((sink[12],sink[13]),(0.0,0.0),"AC conductance: {sink:?}");
    assert_eq!(sink[9],49.0,"AC primal uses the current operating-point initial condition");
    assert_eq!(instance.capture_rollback_state(),history,"AC changed trial integration history");
    assert_eq!(instance.capture_persistent_state(),accepted);
    for w in [0.5_f64,2.0] {
        runtime::FREQUENCY_OMEGA.store(w.to_bits(),std::sync::atomic::Ordering::SeqCst);
        let mut reactive=[0.0;6];
        instance.stamp_reactive(&ctx,&mut runtime::GeneratedReactiveStamper {sink:Some(&mut reactive)});
        assert_eq!(reactive[0],6.0*w-1.0/w,"AC integrand and derivative transfer");
        assert_eq!(reactive[3],0.0);
        assert_eq!(instance.capture_rollback_state(),history);
        assert!(!ctx.evaluation_failed());
    }
    }
}
}
runtime::set_event_analysis(false,true);
for temperature in [123.0,124.0] {
for coefficients in [inactive,runtime::GeneratedDdtCoefficients {active:false,..active}] {
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
instance.set_timepoint(0.0,0.0,coefficients);
let ctx=runtime::GeneratedEvalContext {voltages:&[3.0,7.0],temperature};
let mut sink=[0.0;32];
instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
assert_eq!((sink[12],sink[13]),(0.0,14.0),"AC equilibrium must retain the DC initial-condition tangent");
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
assert_eq!(instance.capture_persistent_state().idt_previous,vec![49.0]);
}
}
"#).unwrap_or_else(|report|panic!("{report}"));
}

#[test]
fn generated_integral_derivatives_follow_each_sites_initialization() {
    let (state, stamp, noise) = generated_parts(
        "module initialized_integral(p,n); inout p,n; electrical p,n;
         analog I(p,n)<+idt(V(p),V(n)*V(n)); endmodule",
        "initialized integral derivatives",
    );
    run_generated_main("initialized integral derivatives", &state, &stamp, &noise, r#"
let active = runtime::GeneratedDdtCoefficients {
    active:true, derivative_scale:8.0, previous_value_scale:8.0,
    older_value_scale:0.0, previous_derivative_scale:1.0,
};
for (coefficients, input_gain) in [(runtime::GeneratedDdtCoefficients::inactive(),0.0), (active,0.25)] {
    let mut instance=device::state::Instance::new(&[0,1]);
    instance.finalize_parameters().unwrap();
    instance.set_timepoint(0.25,0.25,coefficients);
    instance.begin_stateful_evaluation();
    let ctx=runtime::GeneratedEvalContext {voltages:&[1.5,5.0],temperature:300.15};
    let mut sink=[0.0;32];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
    assert_eq!((sink[12],sink[13]),(input_gain,10.0),"first candidate {sink:?}");
    instance.validate_advance_state().unwrap();
    instance.apply_validated_advance_state();
    instance.set_timepoint(0.5,0.25,active);
    instance.begin_stateful_evaluation();
    let mut sink=[0.0;32];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
    assert_eq!((sink[12],sink[13]),(0.125,0.0),"accepted history {sink:?}");
}
"#).unwrap_or_else(|report|panic!("{report}"));
}

#[test]
fn generated_ddt_tangent_matches_uninitialized_transient_value() {
    for (expression, value, slopes) in [
        ("ddt(V(p)*V(p)+V(n)*V(n))", 0.0, [3.0, 1.0]),
        ("ddx(ddt(V(p)*V(p)*V(p)),V(p))", 6.75, [9.0, 0.0]),
    ] {
        let (state, stamp, noise) = generated_parts(
            &format!(
                "module first_derivative(p,n); inout p,n; electrical p,n;
         analog I(p,n)<+{expression}; endmodule"
            ),
            "first derivative Jacobian",
        );
        let main = r#"
for (scale, previous, older, derivative) in [
    (4.0,4.0,0.0,0.0),(8.0,8.0,0.0,1.0),(6.0,8.0,-2.0,0.0),
] {
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let coefficients=runtime::GeneratedDdtCoefficients {
    active:true, derivative_scale:scale, previous_value_scale:previous,
    older_value_scale:older, previous_derivative_scale:derivative,
};
instance.set_timepoint(0.25,0.25,coefficients);
for initialized in [false,true] {
    let ctx=runtime::GeneratedEvalContext {voltages:&[1.5,0.5],temperature:300.15};
    instance.begin_stateful_evaluation();
    let mut sink=[0.0;32];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
    assert_eq!(sink[9],if initialized {EXPECTED_VALUE*scale} else {0.0});
    assert_eq!(sink[12],if initialized {EXPECTED_P*scale} else {0.0});
    assert_eq!(sink[13],if initialized {EXPECTED_N*scale} else {0.0});
    assert!(!ctx.evaluation_failed());
    instance.validate_advance_state().unwrap();
    instance.apply_validated_advance_state();
}
}
"#
        .replace("EXPECTED_VALUE", &format!("{value:?}"))
        .replace("EXPECTED_P", &format!("{:?}", slopes[0]))
        .replace("EXPECTED_N", &format!("{:?}", slopes[1]));
        run_generated_main("first derivative Jacobian", &state, &stamp, &noise, &main)
            .unwrap_or_else(|report| panic!("{report}"));
    }
}

#[test]
fn generated_idtmod_preserves_common_branch_history_and_transactions() {
    let (state, stamp, noise) = generated_parts(
        "module circular_integral(p,n); inout p,n; electrical p,n;
         analog I(p,n)<+idtmod(V(p),0.5,V(n),0); endmodule",
        "circular integral transactions",
    );
    run_generated_main(
        "circular integral transactions",
        &state,
        &stamp,
        &noise,
        r#"
let be=runtime::GeneratedDdtCoefficients {
    active:true, derivative_scale:2.0, previous_value_scale:2.0,
    older_value_scale:0.0, previous_derivative_scale:0.0,
};
let trap=runtime::GeneratedDdtCoefficients {
    derivative_scale:4.0, previous_value_scale:4.0,
    previous_derivative_scale:1.0, ..be
};
let gear=runtime::GeneratedDdtCoefficients {
    derivative_scale:3.0, previous_value_scale:4.0,
    older_value_scale:-1.0, ..be
};
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for (step,(coefficients,modulus,expected,older,gain,period_gain)) in [
    (be,1.0,0.0,-0.5,0.5,-1.0),
    (trap,1.0,0.5,0.0,0.25,-1.0),
    (gear,1.0,0.0,-0.5,1.0/3.0,-2.0),
    (be,3.0,2.5,2.0,0.5,0.0),
    (be,3.0,0.0,-0.5,0.5,-1.0),
].into_iter().enumerate() {
    instance.set_timepoint((step+1) as f64*0.5,0.5,coefficients);
    instance.begin_stateful_evaluation();
    let before=instance.capture_persistent_state();
    let ctx=runtime::GeneratedEvalContext {voltages:&[1.0,modulus],temperature:300.15};
    let mut sink=[0.0;32];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
    assert!(!ctx.evaluation_failed());
    assert_eq!(sink[9],expected,"step {step}: {sink:?}");
    assert!((sink[12]-gain).abs()<1e-14,"input tangent at {step}: {sink:?}");
    assert_eq!(sink[13],period_gain,"period tangent at {step}: {sink:?}");
    assert_eq!(instance.capture_persistent_state(),before);
    let candidate=instance.capture_rollback_state();
    instance.begin_stateful_evaluation();
    instance.restore_rollback_state(&candidate);
    instance.validate_advance_state().unwrap();
    instance.apply_validated_advance_state();
    let accepted=instance.capture_persistent_state();
    assert!(accepted.idt_previous.is_empty(),"circular history must use independent slots");
    assert_eq!(accepted.idtmod.len(),1);
    assert_eq!(accepted.idtmod[0].previous,expected);
    assert_eq!(accepted.idtmod[0].older,older);
    let mut restored=device::state::Instance::new(&[0,1]);
    restored.finalize_parameters().unwrap();
    restored.restore_persistent_state(&accepted).unwrap();
    assert_eq!(restored.capture_persistent_state(),accepted);
    instance=restored;
}
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_idtmod_small_signal_and_noise_freeze_transient_state() {
    let (state, stamp, noise) = generated_parts(
        "module circular_frequency(p,n); inout p,n; electrical p,n; real a;
         analog begin a=white_noise(1,\"a\");
         I(p,n)<+idtmod(V(p)+a,2.5,V(n)+a,0); end endmodule",
        "circular integral frequency",
    );
    run_generated_main("circular integral frequency", &state, &stamp, &noise, r#"
struct Capture(Vec<runtime::GeneratedNoiseComplex>);
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self, _:usize, process:runtime::GeneratedNoiseProcessEvaluationRef<'_>)->bool {
        assert_eq!(process.psd,1.0);
        self.0.extend(process.injections.iter().map(|injection| injection.gain));
        true
    }
}
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let coefficients=runtime::GeneratedDdtCoefficients {
    active:true, derivative_scale:2.0, previous_value_scale:2.0,
    older_value_scale:0.0, previous_derivative_scale:0.0,
};
instance.set_timepoint(0.5,0.5,coefficients);
instance.begin_stateful_evaluation();
instance.stamp(&runtime::GeneratedEvalContext {voltages:&[1.0,1.0],temperature:300.15},
    &mut runtime::GeneratedStamper::default());
let trial=instance.capture_rollback_state();
let accepted=instance.capture_persistent_state();
for temperature in [123.0,124.0] {
    let ctx=runtime::GeneratedEvalContext {voltages:&[1.0,1.0],temperature};
    let mut sink=[0.0;32];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
    assert_eq!(sink[9],0.5);
    assert_eq!((sink[12],sink[13]),(0.0,-2.0),"AC real tangent: {sink:?}");
    for omega in [0.5_f64,2.0] {
        runtime::FREQUENCY_OMEGA.store(omega.to_bits(),std::sync::atomic::Ordering::SeqCst);
        let mut reactive=[0.0;6];
        instance.stamp_reactive(&ctx,&mut runtime::GeneratedReactiveStamper {sink:Some(&mut reactive)});
        assert_eq!((reactive[0],reactive[3]),(-1.0/omega,0.0),"AC reactive tangent: {reactive:?}");
        let mut capture=Capture(Vec::new());
        instance.evaluate_noise_processes_at_frequency(&ctx,omega/std::f64::consts::TAU,&mut capture).unwrap();
        assert_eq!(capture.0.len(),1);
        assert_eq!((capture.0[0].re,capture.0[0].im),(2.0,1.0/omega));
        assert!(!ctx.evaluation_failed());
        assert_eq!(instance.capture_rollback_state(),trial);
        assert_eq!(instance.capture_persistent_state(),accepted);
    }
}
"#).unwrap_or_else(|report|panic!("{report}"));
}

#[test]
fn generated_idtmod_modulus_only_noise_does_not_include_initial_condition_tangents() {
    let (state, stamp, noise) = generated_parts(
        "module circular_period_noise(p,n); inout p,n; electrical p,n; real a;
         analog begin a=white_noise(1,\"a\");
         I(p,n)<+idtmod(0,2.5+a,V(n)+a,0); end endmodule",
        "circular period noise",
    );
    run_generated_main("circular period noise", &state, &stamp, &noise, r#"
struct Capture(Vec<runtime::GeneratedNoiseComplex>);
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self, _:usize, process:runtime::GeneratedNoiseProcessEvaluationRef<'_>)->bool {
        self.0.extend(process.injections.iter().map(|injection| injection.gain));
        true
    }
}
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let ctx=runtime::GeneratedEvalContext {voltages:&[0.0,1.0],temperature:124.0};
for frequency in [0.0,1.0,1.0e100] {
    let mut capture=Capture(Vec::new());
    instance.evaluate_noise_processes_at_frequency(&ctx,frequency,&mut capture).unwrap();
    assert_eq!(capture.0.len(),1);
    assert_eq!((capture.0[0].re,capture.0[0].im),(2.0,0.0));
    assert!(!ctx.evaluation_failed());
}
"#).unwrap_or_else(|report|panic!("{report}"));
}

#[test]
fn generated_idtmod_derivatives_match_finite_differences_before_and_after_acceptance() {
    for (name, expression) in [
        (
            "circular derivatives",
            "idtmod(V(p)*V(p),V(n)*V(n),3+V(p)*V(p),V(n)/10)",
        ),
        (
            "circular higher derivatives",
            "ddx(idtmod(V(p)*V(p),V(n)*V(n),3+V(p)*V(p),V(n)/10),V(p))",
        ),
    ] {
        let (state, stamp, noise) = generated_parts(
            &format!(
                "module circular_derivatives(p,n); inout p,n; electrical p,n; analog I(p,n)<+{expression}; endmodule"
            ),
            name,
        );
        run_generated_main(name, &state, &stamp, &noise, r#"
fn evaluate(instance:&mut device::state::Instance, p:f64, n:f64)->[f64;3] {
    instance.begin_stateful_evaluation();
    let ctx=runtime::GeneratedEvalContext {voltages:&[p,n],temperature:300.15};
    let mut sink=[0.0;32];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
    assert!(!ctx.evaluation_failed());
    [sink[9],sink[12],sink[13]]
}
let active=runtime::GeneratedDdtCoefficients {
    active:true, derivative_scale:8.0, previous_value_scale:8.0,
    older_value_scale:0.0, previous_derivative_scale:1.0,
};
for initial in [runtime::GeneratedDdtCoefficients::inactive(),active] {
    let mut instance=device::state::Instance::new(&[0,1]);
    instance.finalize_parameters().unwrap();
    instance.set_timepoint(0.25,0.25,initial);
    for initialized in [false,true] {
        let before=instance.capture_persistent_state();
        let value=evaluate(&mut instance,1.0,5.0);
        for (lane,(p,n)) in [(1,(1.0,5.0)),(2,(1.0,5.0))] {
            let h=1e-5;
            let plus=evaluate(&mut instance,if lane==1 {p+h} else {p},if lane==2 {n+h} else {n})[0];
            let minus=evaluate(&mut instance,if lane==1 {p-h} else {p},if lane==2 {n-h} else {n})[0];
            let numerical=(plus-minus)/(2.0*h);
            assert!((value[lane]-numerical).abs()<1e-7,"initialized={initialized}, lane={lane}: {value:?} numerical={numerical}");
            assert_eq!(instance.capture_persistent_state(),before);
        }
        evaluate(&mut instance,1.0,5.0);
        instance.validate_advance_state().unwrap();
        instance.apply_validated_advance_state();
        instance.set_timepoint(0.5,0.25,active);
    }
}
"#).unwrap_or_else(|report|panic!("{name}: {report}"));
    }
}

#[test]
fn generated_idtmod_resumes_wide_origins_and_rejects_checkpoints_atomically() {
    let (state, stamp, noise) = generated_parts(
        "module circular_checkpoint(p,n); inout p,n; electrical p,n;
         parameter real ic=0; analog I(p,n)<+idtmod(V(p),ic,3,0); endmodule",
        "circular wide checkpoint",
    );
    run_generated_main(
        "circular wide checkpoint",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.set_parameter("ic",2.0_f64.powi(900)).unwrap();
instance.finalize_parameters().unwrap();
let coefficients=runtime::GeneratedDdtCoefficients {
    active:true, derivative_scale:16.0, previous_value_scale:16.0,
    older_value_scale:0.0, previous_derivative_scale:0.0,
};
let ctx=runtime::GeneratedEvalContext {voltages:&[1.0,0.0],temperature:300.15};
for step in 1..=48 {
    instance.set_timepoint(step as f64/16.0,1.0/16.0,coefficients);
    instance.begin_stateful_evaluation();
    let mut sink=[0.0;32];
    instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
    assert_eq!(sink[9],((16+step)%48) as f64/16.0);
    assert_eq!(sink[12],1.0/16.0);
    instance.validate_advance_state().unwrap();
    instance.apply_validated_advance_state();
    let accepted=instance.capture_persistent_state();
    let mut restored=instance.clone();
    restored.restore_persistent_state(&accepted).unwrap();
    assert_eq!(restored.capture_persistent_state(),accepted);
    instance=restored;
}
let accepted=instance.capture_persistent_state();
assert!(accepted.idtmod[0].origin.words.len()>1);
for mutation in 0..4 {
    let mut malformed=accepted.clone();
    match mutation {
        0=>malformed.idtmod.clear(),
        1=>malformed.idtmod[0].previous=f64::INFINITY,
        2=>malformed.idtmod[0].origin.words[0]=0,
        _=>malformed.idtmod[0].initialized=false,
    }
    assert!(instance.restore_persistent_state(&malformed).is_err());
    assert_eq!(instance.capture_persistent_state(),accepted);
}
instance.begin_analysis(&ctx);
assert!(!instance.capture_persistent_state().idtmod[0].initialized);
assert!(instance.capture_persistent_state().idtmod[0].origin.words.is_empty());
assert!(!ctx.evaluation_failed());
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_integral_recovers_intermediate_overflow() {
    let (state, stamp, noise) = generated_parts(
        r#"
module large_integral(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ idt(V(p, n), 1.0e308);
endmodule
"#,
        "finite large generated integral",
    );
    let body = r#"
let mut instance = device::state::Instance::new(&[0, 1]);
instance.finalize_parameters().unwrap();
let coefficients = runtime::GeneratedDdtCoefficients {
    active: true,
    derivative_scale: 4.0,
    previous_value_scale: 4.0,
    older_value_scale: 0.0,
    previous_derivative_scale: 0.0,
};
let voltages = [0.0, 0.0];
let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature: 300.15 };
for time in [0.25, 0.5] {
    instance.set_timepoint(time, 0.25, coefficients);
    instance.begin_stateful_evaluation();
    let mut sink = [0.0; 10];
    let mut stamper = runtime::GeneratedStamper { sink: Some(&mut sink) };
    instance.stamp(&ctx, &mut stamper);
    instance.validate_advance_state().unwrap();
    instance.apply_validated_advance_state();
    let accepted = instance.capture_persistent_state();
    assert_eq!(accepted.idt_previous, vec![1.0e308]);
    assert_eq!(accepted.idt_older, vec![1.0e308]);
    assert_eq!(accepted.idt_input_previous, vec![0.0]);
}
"#;
    run_generated_main(
        "finite large generated integral",
        &state,
        &stamp,
        &noise,
        body,
    )
    .unwrap_or_else(|report| panic!("large integral probe failed:\n{report}"));
}

#[test]
fn generated_ddt_idt_candidates_are_transactional_and_skipped_retry_is_canonical() {
    let (state, stamp, noise) = generated_parts(
        r#"
module integrated_dynamic_current(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        I(p, n) <+ ddt(V(p, n));
        I(p, n) <+ idt(V(p, n), 1.0);
    end
endmodule
"#,
        "transactional ddt and idt",
    );
    let body = r#"
fn stamp(instance: &mut device::state::Instance, voltage: f64) {
    let voltages = [voltage, 0.0];
    let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature: 300.15 };
    let mut sink = [0.0; 10];
    let mut stamper = runtime::GeneratedStamper { sink: Some(&mut sink) };
    instance.stamp(&ctx, &mut stamper);
}

let mut instance = device::state::Instance::new(&[0, 1]);
instance.finalize_parameters().unwrap();
instance.set_timepoint(0.0, 0.0, runtime::GeneratedDdtCoefficients::inactive());
instance.begin_stateful_evaluation();
stamp(&mut instance, 2.0);
let before_promotion = instance.capture_persistent_state();
assert!(!before_promotion.ddt_initialized[0]);
assert!(!before_promotion.idt_initialized[0]);

let backward_euler = runtime::GeneratedDdtCoefficients {
    active: true,
    derivative_scale: 2.0,
    previous_value_scale: 2.0,
    older_value_scale: 0.0,
    previous_derivative_scale: 0.0,
};
instance.set_timepoint(0.5, 0.5, backward_euler);
let promoted = instance.capture_persistent_state();
// One history per KCL row: p integrates V(p, n), n its negative.
assert_eq!(promoted.ddt_previous, vec![2.0, -2.0]);
assert_eq!(promoted.ddt_older, vec![2.0, -2.0]);
assert_eq!(promoted.idt_previous, vec![1.0]);
assert_eq!(promoted.idt_older, vec![1.0]);
assert_eq!(promoted.idt_input_previous, vec![2.0]);

instance.begin_stateful_evaluation();
stamp(&mut instance, 4.0);
assert_eq!(instance.capture_persistent_state(), promoted, "candidate escaped before acceptance");
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
let accepted = instance.capture_persistent_state();
assert_eq!(accepted.ddt_previous, vec![4.0, -4.0]);
assert_eq!(accepted.ddt_older, vec![2.0, -2.0]);
assert_eq!(accepted.ddt_derivative_previous, vec![4.0, -4.0]);
assert_eq!(accepted.idt_previous, vec![3.0]);
assert_eq!(accepted.idt_older, vec![1.0]);
assert_eq!(accepted.idt_input_previous, vec![4.0]);

instance.begin_stateful_evaluation();
stamp(&mut instance, f64::NAN);
instance.begin_stateful_evaluation();
runtime::set_dynamic_operators_enabled(false);
stamp(&mut instance, 9.0);
runtime::set_dynamic_operators_enabled(true);
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
assert_eq!(instance.capture_persistent_state(), accepted, "failed candidate or skipped retry leaked into accepted state");
let canonical = instance.capture_rollback_state();
assert!(canonical.values.iter().all(|value| value.is_finite()));
assert_eq!(canonical.flags, vec![true, true, true, false, false, false]);

let mut malformed_op = device::state::Instance::new(&[0, 1]);
malformed_op.finalize_parameters().unwrap();
malformed_op.set_timepoint(0.0, 0.0, runtime::GeneratedDdtCoefficients::inactive());
malformed_op.begin_stateful_evaluation();
stamp(&mut malformed_op, f64::NAN);
malformed_op.set_timepoint(0.5, 0.5, backward_euler);
let malformed_promoted = malformed_op.capture_persistent_state();
assert!(!malformed_promoted.ddt_initialized[0]);
assert!(!malformed_promoted.idt_initialized[0]);
assert!(malformed_promoted.ddt_previous.iter().all(|value| value.is_finite()));
assert!(malformed_promoted.idt_previous.iter().all(|value| value.is_finite()));
"#;
    run_generated_main("transactional ddt and idt", &state, &stamp, &noise, body)
        .unwrap_or_else(|report| panic!("transactional ddt/idt probe failed:\n{report}"));
}

#[test]
fn generated_uic_initial_step_tran_commits_once_after_origin() {
    let (state, stamp, noise) = generated_parts(
        r#"
module uic_initial_step_state(p, n);
    inout p, n;
    electrical p, n;
    real count;
    analog begin
        @(initial_step("tran")) count = count + 1.0;
        I(p, n) <+ count * V(p, n);
    end
endmodule
"#,
        "generated UIC initial-step lifecycle",
    );
    let body = r#"
fn stamp(instance: &mut device::state::Instance, ctx: &runtime::GeneratedEvalContext<'_>) {
    let mut sink = [0.0; 10];
    let mut stamper = runtime::GeneratedStamper { sink: Some(&mut sink) };
    instance.stamp(ctx, &mut stamper);
}

let voltages = [0.5, 0.0];
let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature: 300.15 };
let mut instance = device::state::Instance::new(&[0, 1]);
instance.finalize_parameters().unwrap();
assert_eq!(device::state::Instance::EVENT_STATE_COUNT, 1);
runtime::set_event_analysis(true, false);

// UIC skips the operating-point initial flag. Its explicit t=0 evaluation
// accepts the ordinary event-variable baseline before integration begins.
runtime::set_analysis_steps(false, false);
instance.set_timepoint(0.0, 0.0, runtime::GeneratedDdtCoefficients::inactive());
instance.begin_stateful_evaluation();
stamp(&mut instance, &ctx);
assert_eq!(instance.capture_persistent_state().event_variables, vec![0.0]);
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
assert_eq!(instance.capture_persistent_state().event_variables, vec![0.0]);

// Every Newton retry of the first positive point starts from that accepted
// baseline, so the initial-step increment is speculative and idempotent.
let backward_euler = runtime::GeneratedDdtCoefficients {
    active: true,
    derivative_scale: 2.0,
    previous_value_scale: 2.0,
    older_value_scale: 0.0,
    previous_derivative_scale: 0.0,
};
instance.set_timepoint(0.5, 0.5, backward_euler);
runtime::set_analysis_steps(true, false);
instance.begin_stateful_evaluation();
stamp(&mut instance, &ctx);
let first_positive_trial = instance.capture_rollback_state();
assert_eq!(instance.capture_persistent_state().event_variables, vec![0.0]);
instance.begin_stateful_evaluation();
stamp(&mut instance, &ctx);
assert_eq!(
    instance.capture_rollback_state(),
    first_positive_trial,
    "a repeated first-positive trial accumulated initial_step(\"tran\")"
);
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
assert_eq!(instance.capture_persistent_state().event_variables, vec![1.0]);

// The following accepted point no longer carries the analysis initial flag.
instance.set_timepoint(1.0, 0.5, backward_euler);
runtime::set_analysis_steps(false, false);
instance.begin_stateful_evaluation();
stamp(&mut instance, &ctx);
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
assert_eq!(instance.capture_persistent_state().event_variables, vec![1.0]);
"#;
    run_generated_main(
        "generated UIC initial-step lifecycle",
        &state,
        &stamp,
        &noise,
        body,
    )
    .unwrap_or_else(|report| panic!("generated UIC initial-step lifecycle failed:\n{report}"));
}

#[test]
fn generated_retained_inputs_preserve_values_jacobians_and_rollback() {
    let (state, stamp, noise) = generated_parts(
        "module retained(p,n); inout p,n; electrical p,n; real held,seen;
         analog begin seen=held; held=2*V(p,n); I(p,n)<+(held+seen+0.001)*V(p,n); end endmodule",
        "retained procedural inputs",
    );
    run_generated_main(
        "retained procedural inputs",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
assert_eq!(device::state::Instance::EVENT_STATE_COUNT,1);
let mut accepted=0.0;
for voltage in [0.5_f64,-0.25,0.75] {
    let checkpoint=instance.capture_rollback_state();
    for (trial,restore) in [(1.25_f64,false),(voltage,false),(voltage,true)] {
        if restore { instance.restore_rollback_state(&checkpoint); }
        for _ in 0..2 {
            instance.begin_stateful_evaluation();
            let bias=[trial,0.0];
            let ctx=runtime::GeneratedEvalContext {voltages:&bias,temperature:300.15};
            let mut sink=[0.0;32];
            instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
            assert!(!ctx.evaluation_failed());
            let current=(accepted+2.0*trial+0.001)*trial;
            let slope=accepted+4.0*trial+0.001;
            assert!((sink[28]-current).abs()<1e-12,"{:?}",sink);
            assert!((sink[12]-slope).abs()<1e-12,"{:?}",sink);
            assert!((sink[13]+slope).abs()<1e-12,"{:?}",sink);
            assert_eq!(instance.capture_persistent_state().event_variables,vec![accepted]);
        }
    }
    instance.validate_advance_state().unwrap();
    instance.apply_validated_advance_state();
    accepted=2.0*voltage;
    assert_eq!(instance.capture_persistent_state().event_variables,vec![accepted]);
}
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

/// The generated route runs the counter and sample-and-hold of the route
/// parity row `retained_counter_and_hold_agree_across_lowerings_and_rejected_trials`
/// through the same accepted points and rejected trials. Every evaluation must
/// start from the last accepted values, so each acceptance commits exactly
/// what the accepted inputs alone produce, and a rejected trial that crossed
/// the threshold leaves no trace.
#[test]
fn generated_retained_counter_and_hold_commit_only_accepted_points() {
    let (state, stamp, noise) = generated_parts(
        "module retained_counter(sense,out); inout sense,out; electrical sense,out;
         real points,changes,was_above,above,held;
         analog begin points=points+1; above=V(sense)>0.5;
         if (above!=was_above) changes=changes+1; was_above=above;
         if (above) held=V(sense);
         I(out)<+points+10.0*changes+100.0*held+1.0e-3*V(out); end endmodule",
        "retained counter and hold",
    );
    run_generated_main(
        "retained counter and hold",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
assert_eq!(device::state::Instance::EVENT_STATE_COUNT,4);
let evaluate=|[points,changes,was_above,held]:[f64;4],sense:f64| {
    let above=if sense>0.5 {1.0} else {0.0};
    [points+1.0,changes+if above!=was_above {1.0} else {0.0},above,if above!=0.0 {sense} else {held}]
};
let mut accepted=[0.0;4];
for (sense,accept) in [(0.0,true),(0.8,false),(0.3,true),(0.9,true),(0.2,false),(0.7,true),(0.1,true),(0.95,false),(0.05,true)] {
    for _ in 0..2 {
        instance.begin_stateful_evaluation();
        let bias=[sense,0.0];
        let ctx=runtime::GeneratedEvalContext {voltages:&bias,temperature:300.15};
        let mut sink=[0.0;32];
        instance.stamp(&ctx,&mut runtime::GeneratedStamper {sink:Some(&mut sink)});
        assert!(!ctx.evaluation_failed());
        assert_eq!(instance.capture_persistent_state().event_variables,accepted.to_vec());
    }
    if accept {
        instance.validate_advance_state().unwrap();
        instance.apply_validated_advance_state();
        accepted=evaluate(accepted,sense);
        assert_eq!(instance.capture_persistent_state().event_variables,accepted.to_vec(),"sense={sense}");
    }
}
assert_eq!(accepted,[6.0,2.0,0.0,0.7]);
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_event_variables_are_transactional_across_real_reactive_and_noise_evaluations() {
    let (state, stamp, noise) = generated_parts(
        r#"
module transactional_event_state(p, n);
    inout p, n;
    electrical p, n;
    real count;
    analog begin
        @(initial_step("ac", "noise")) count = count + 1.0;
        @(final_step("ac", "noise")) count = count + 1.0;
        I(p, n) <+ count * V(p, n);
        I(p, n) <+ ddt(count * V(p, n));
        I(p, n) <+ white_noise(count, "event_count");
    end
endmodule
"#,
        "transactional generated event state",
    );
    let body = r#"
#[derive(Default)]
struct Capture(Vec<(bool, f64)>);
impl runtime::GeneratedNoiseVisitor for Capture {
    fn visit(&mut self, _index: usize, value: runtime::GeneratedNoiseEvaluationRef<'_>) -> bool {
        self.0.push((value.active, value.psd));
        true
    }
}

fn stamp(instance: &mut device::state::Instance, ctx: &runtime::GeneratedEvalContext<'_>) {
    let mut sink = [0.0; 12];
    let mut stamper = runtime::GeneratedStamper { sink: Some(&mut sink) };
    instance.stamp(ctx, &mut stamper);
}

fn noise(instance: &device::state::Instance, ctx: &runtime::GeneratedEvalContext<'_>) -> Vec<(bool, f64)> {
    let mut capture = Capture::default();
    instance.evaluate_noise_sources(ctx, &mut capture).unwrap();
    capture.0
}

let voltages = [0.5, 0.0];
let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature: 123.0 };
let mut instance = device::state::Instance::new(&[0, 1]);
instance.finalize_parameters().unwrap();
assert_eq!(device::state::Instance::EVENT_STATE_COUNT, 1);

runtime::set_analysis_steps(true, false);
instance.begin_stateful_evaluation();
stamp(&mut instance, &ctx);
let first_initial_trial = instance.capture_rollback_state();
assert_eq!(instance.capture_persistent_state().event_variables, vec![0.0]);
instance.begin_stateful_evaluation();
stamp(&mut instance, &ctx);
assert_eq!(instance.capture_rollback_state(), first_initial_trial,
    "a repeated OP trial accumulated its initial-step assignment");
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
let accepted_initial = instance.capture_persistent_state();
assert_eq!(accepted_initial.event_variables, vec![1.0]);
let accepted_rollback = instance.capture_rollback_state();

let mut infinite_state = accepted_initial.clone();
infinite_state.event_variables[0] = f64::INFINITY;
let mut infinite_instance = device::state::Instance::new(&[0, 1]);
infinite_instance.restore_persistent_state(&infinite_state).unwrap();
infinite_instance.validate_advance_state().unwrap();
let mut nan_state = accepted_initial.clone();
nan_state.event_variables[0] = f64::NAN;
assert!(device::state::Instance::new(&[0, 1]).restore_persistent_state(&nan_state).is_err());

runtime::set_analysis_steps(false, true);
instance.begin_event_state_evaluation();
stamp(&mut instance, &ctx);
let first_final_trial = instance.capture_rollback_state();
let mut reactive = [0.0; 4];
let mut reactive_stamper = runtime::GeneratedReactiveStamper { sink: Some(&mut reactive) };
instance.stamp_reactive(&ctx, &mut reactive_stamper);
assert_eq!(reactive[0], 2.0,
    "reactive cache was not derived from the same accepted-state final-step trial");
assert_eq!(noise(&instance, &ctx), vec![(true, 2.0)]);
assert_eq!(instance.capture_persistent_state(), accepted_initial,
    "speculative real/reactive/noise evaluation changed accepted event state");

instance.restore_rollback_state(&accepted_rollback);
instance.begin_event_state_evaluation();
stamp(&mut instance, &ctx);
assert_eq!(instance.capture_rollback_state(), first_final_trial,
    "rollback did not restore the exact accepted/candidate event state");
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
assert_eq!(instance.capture_persistent_state().event_variables, vec![2.0]);

let mut restored = device::state::Instance::new(&[0, 1]);
restored.restore_persistent_state(&accepted_initial).unwrap();
assert_eq!(restored.capture_rollback_state(), accepted_rollback,
    "persistent restore did not seed both accepted and candidate state");
restored.begin_event_state_evaluation();
stamp(&mut restored, &ctx);
assert_eq!(noise(&restored, &ctx), vec![(true, 2.0)]);
restored.validate_advance_state().unwrap();
restored.apply_validated_advance_state();
assert_eq!(restored.capture_persistent_state().event_variables, vec![2.0]);
"#;
    run_generated_main(
        "transactional generated event state",
        &state,
        &stamp,
        &noise,
        body,
    )
    .unwrap_or_else(|report| panic!("transactional generated event-state probe failed:\n{report}"));
}

#[test]
fn generated_last_crossing_interpolates_without_refinement_and_restores_history() {
    for (expression, rising, falling) in [
        ("last_crossing(V(p,n))", 0.5, 2.75),
        ("last_crossing(V(p,n), 1)", 0.5, 0.5),
        ("last_crossing(V(p,n), -1)", -1.0, 2.75),
    ] {
        let source = format!(
            "module last_time(p,n); inout p,n; electrical p,n; analog I(p,n) <+ {expression}; endmodule"
        );
        let (state, stamp, noise) = generated_parts(&source, expression);
        run_generated_main(
            expression,
            &state,
            &stamp,
            &noise,
            &format!(
                r#"
fn stamp(instance: &mut device::state::Instance, voltage: f64) -> f64 {{
    let voltages = [voltage,0.0];
    let ctx = runtime::GeneratedEvalContext {{ voltages: &voltages, temperature: 300.15 }};
    let mut sink = [0.0;12];
    instance.begin_stateful_evaluation();
    instance.stamp(&ctx, &mut runtime::GeneratedStamper {{ sink: Some(&mut sink) }});
    assert!(!ctx.evaluation_failed());
    sink[0]
}}
let mut instance = device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
let coefficients = runtime::GeneratedDdtCoefficients::inactive();
runtime::set_event_analysis(false, true);
instance.set_timepoint(0.0,0.0,coefficients);
assert_eq!(stamp(&mut instance,-1.0), -1.0);
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
let initial = instance.capture_persistent_state();
runtime::set_event_analysis(true, false);
instance.set_timepoint(2.0,2.0,coefficients);
let rollback = instance.capture_rollback_state();
assert_eq!(stamp(&mut instance,3.0), {rising:?});
let candidate = instance.capture_rollback_state();
assert_eq!(stamp(&mut instance,3.0), {rising:?});
assert_eq!(instance.capture_rollback_state(), candidate);
assert_eq!(instance.capture_persistent_state(), initial);
instance.restore_rollback_state(&rollback);
assert_eq!(stamp(&mut instance,-0.25), -1.0);
instance.restore_rollback_state(&rollback);
assert_eq!(stamp(&mut instance,3.0), {rising:?});
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
let accepted = instance.capture_persistent_state();
let mut restored = device::state::Instance::new(&[0,1]);
restored.finalize_parameters().unwrap();
restored.restore_persistent_state(&accepted).unwrap();
for target in [&mut instance, &mut restored] {{
    target.set_timepoint(3.0,1.0,coefficients);
    assert_eq!(stamp(target,-1.0), {falling:?});
    target.validate_advance_state().unwrap();
    target.apply_validated_advance_state();
}}
assert_eq!(instance.capture_persistent_state(), restored.capture_persistent_state());
// An AC/static probe must keep the transient crossing time out of its value.
runtime::set_event_analysis(false, true);
assert_eq!(stamp(&mut instance,-1.0), -1.0);
"#
            ),
        )
        .unwrap_or_else(|report| panic!("{expression}: {report}"));
    }
}

#[test]
fn generated_last_crossing_preserves_real_arithmetic_and_procedural_directions() {
    let (state, stamp, noise) = generated_parts(
        "module crossing(p,n); inout p,n; electrical p,n; parameter integer dir=1; integer choice; real first; analog begin choice=dir; first=last_crossing(V(p,n),choice); choice=-dir; I(p,n) <+ first+10*last_crossing(V(p,n),choice); end endmodule",
        "typed generated last crossing",
    );
    run_generated_main(
        "typed generated last crossing",
        &state,
        &stamp,
        &noise,
        r#"
runtime::set_event_analysis(true, false);
for (direction, rising, falling) in [(1.0,-9.5,28.0),(-1.0,4.0,7.75)] {
    let mut instance = device::state::Instance::new(&[0,1]);
    instance.set_parameter("dir",direction).unwrap();
    instance.finalize_parameters().unwrap();
    for (time, voltage, expected) in [(0.0,-1.0,-11.0),(2.0,3.0,rising),(3.0,-1.0,falling)] {
        instance.set_timepoint(time,1.0,runtime::GeneratedDdtCoefficients::inactive());
        instance.begin_stateful_evaluation();
        let voltages = [voltage,0.0];
        let ctx = runtime::GeneratedEvalContext { voltages: &voltages, temperature:300.15 };
        let mut sink = [0.0;12];
        instance.stamp(&ctx,&mut runtime::GeneratedStamper { sink:Some(&mut sink) });
        assert!(!ctx.evaluation_failed());
        assert_eq!(sink[0], expected);
        instance.validate_advance_state().unwrap();
        instance.apply_validated_advance_state();
    }
}
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_last_crossing_reports_invalid_direction_without_committing_history() {
    let (state, stamp, noise) = generated_parts(
        "module last_time(p,n); inout p,n; electrical p,n; parameter real dir=1; real t; analog begin t=last_crossing(V(p,n),dir); I(p,n) <+ t+white_noise(t<0 ? 1.0 : 2.0,\"input\"); end endmodule",
        "invalid last crossing direction",
    );
    run_generated_main(
        "invalid last crossing direction",
        &state,
        &stamp,
        &noise,
        r#"
struct Capture;
impl runtime::GeneratedNoiseVisitor for Capture {
    fn visit(&mut self, _: usize, _: runtime::GeneratedNoiseEvaluationRef<'_>) -> bool {
        panic!("invalid direction reached the noise visitor")
    }
}
impl runtime::GeneratedNoiseProcessVisitor for Capture {
    fn visit_process(&mut self, _: usize, _: runtime::GeneratedNoiseProcessEvaluationRef<'_>) -> bool {
        panic!("invalid direction reached the grouped noise visitor")
    }
}
runtime::set_event_analysis(true, false);
for direction in [-2.0, 2.0, 0.5] {
    runtime::clear_evaluation_error();
    let mut instance = device::state::Instance::new(&[0,1]);
    instance.set_parameter("dir",direction).unwrap();
    instance.finalize_parameters().unwrap();
    let accepted = instance.capture_persistent_state();
    let ctx = runtime::GeneratedEvalContext { voltages: &[-1.0,0.0], temperature:300.15 };
    instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
    assert!(ctx.evaluation_failed(), "invalid direction was silently accepted: {direction}");
    assert_eq!(instance.capture_persistent_state(), accepted);
    let history = instance.capture_rollback_state();
    runtime::clear_evaluation_error();
    assert!(instance.evaluate_noise_sources(&ctx, &mut Capture).is_err());
    assert!(ctx.evaluation_failed());
    runtime::clear_evaluation_error();
    assert!(instance.evaluate_noise_processes_at_frequency(&ctx, 1.0, &mut Capture).is_err());
    assert!(ctx.evaluation_failed());
    assert_eq!(instance.capture_rollback_state(), history);
}
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_one_step_split_capability_rejects_dynamic_control_and_idt() {
    let (state, stamp, noise) = generated_parts(
        r#"
module ddt_control(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        if (ddt(V(p, n)) > 0.0)
            I(p, n) <+ 1.0;
    end
endmodule
"#,
        "ddt control-flow capability",
    );
    run_generated_main(
        "ddt control-flow capability",
        &state,
        &stamp,
        &noise,
        "assert!(!device::state::Instance::ONE_STEP_DAE_SPLIT_SAFE);",
    )
    .unwrap_or_else(|report| panic!("ddt control capability probe failed:\n{report}"));

    let (state, stamp, noise) = generated_parts(
        r#"
module integrated_current(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ idt(V(p, n), 0.0);
endmodule
"#,
        "idt capability",
    );
    run_generated_main(
        "idt capability",
        &state,
        &stamp,
        &noise,
        "assert!(!device::state::Instance::ONE_STEP_DAE_SPLIT_SAFE);",
    )
    .unwrap_or_else(|report| panic!("idt capability probe failed:\n{report}"));
}

#[test]
fn generated_stages_follow_model_and_instance_parameter_scope() {
    let source = r#"
module scoped_stage(p, n);
    inout p, n;
    electrical p, n;
    parameter real model_gain = 2.0;
    (* type = "instance" *) parameter real width = 1.0e-6;
    (* type = "instance" *) parameter real area = width * width from [0.0:1.0e-6];
    real model_shape, geometry;
    analog begin
        model_shape = model_gain * model_gain;
        model_shape = model_shape * model_shape + 3.0 * model_gain;
        geometry = area;
        geometry = geometry * geometry * model_shape;
        I(p, n) <+ geometry * V(p, n);
    end
endmodule
"#;
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(source)
        .expect("front end");
    let device = canonical::generate_device(&artifact, &options()).expect("generation");
    let files: Vec<(&str, &str)> = device
        .files
        .iter()
        .map(|file| (file.relative_path.as_str(), file.contents.as_str()))
        .collect();
    let state = find(&files, "state.rs", "scoped stage");
    let stamp = find(&files, "stamp.rs", "scoped stage");
    let noise = find(&files, "noise.rs", "scoped stage");

    assert!(stamp.contains("fn canonical_model_stage"));
    assert!(stamp.contains("fn canonical_instance_stage"));
    assert!(stamp.contains("self.canonical_model_stage(ctx);"));
    assert!(stamp.contains("self.canonical_instance_stage(ctx);"));
    assert!(stamp.contains("static CANONICAL_MODEL_CACHE"));
    assert!(stamp.contains("canonical_model_cache_lookup"));
    assert!(stamp.contains("canonical_model_cache_intern"));
    assert!(state.contains("pub(crate) type CanonicalModelValues"));
    assert!(state.contains("Option<std::sync::Arc<CanonicalModelValues>>"));
    assert!(state.contains("pub(crate) const PARAMETER_MODEL_FLAGS: [bool; 3]"));
    assert!(state.contains("true, false, false"));
    assert!(state.contains("if PARAMETER_MODEL_FLAGS[index]"));
    assert!(state.contains("self.canonical_model_values = None;"));
    assert!(state.contains("let changed = self.multiplicity.to_bits()"));
    assert!(state.contains("self.canonical_instance_valid = false;"));

    if let Err(report) = compile("scoped stage", state, stamp, noise) {
        panic!("scoped stage: generated device does not compile:\n{report}");
    }
    if let Err(report) = run_shared_model_cache("scoped stage cache", state, stamp, noise) {
        panic!("scoped stage: shared model cache failed:\n{report}");
    }
}

#[test]
fn shared_noise_preprocessing_is_fresh_and_call_order_independent() {
    let source = fixtures()
        .into_iter()
        .find_map(|(name, source)| (name == "shared noise preprocessing").then_some(source))
        .expect("shared-noise fixture");
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(source)
        .expect("front end");
    let device = canonical::generate_device(&artifact, &options()).expect("generation");
    let files = device
        .files
        .iter()
        .map(|file| (file.relative_path.as_str(), file.contents.as_str()))
        .collect::<Vec<_>>();
    let state = find(&files, "state.rs", "shared noise preprocessing");
    let stamp = find(&files, "stamp.rs", "shared noise preprocessing");
    let noise = find(&files, "noise.rs", "shared noise preprocessing");

    assert!(stamp.contains("pub(super) fn canonical_model_preprocess"));
    assert!(noise.contains("let mut prepared = [0.0;"));
    assert!(noise.contains("canonical_model_preprocess("));
    assert!(!noise.contains("vec![0.0;"));
    if let Err(report) = run_noise_call_order("shared noise call order", state, stamp, noise) {
        panic!("shared preprocessing changed independent noise evaluation:\n{report}");
    }
}

#[test]
fn generated_outputs_are_recorded_by_the_load_and_computed_on_request() {
    let (state, stamp, noise) = generated_parts(
        r#"
module outputs(a, c);
    inout a, c;
    electrical a, c;
    parameter real is = 1e-14;
    (* desc = "diode current", units = "A" *) real id;
    (* desc = "small-signal conductance", units = "S" *) real gd;
    (* desc = "a value only the report reads", units = "V" *) real vlog;
    analog begin
        id = is * (exp(V(a, c) / 0.025) - 1.0);
        gd = ddx(id, V(a));
        vlog = ln(1.0 + V(a, c) * V(a, c));
        I(a, c) <+ id;
    end
endmodule
"#,
        "output tail",
    );
    let (load, tail) = stamp
        .split_once("#[cold]\n    #[inline(never)]\n    pub fn operating_point_outputs(")
        .unwrap_or_else(|| panic!("the outputs are a function out of the load's line:\n{stamp}"));
    assert!(
        load.contains("let record = &mut *self.canonical_output_record;")
            && !load.contains("operating_point_outputs"),
        "the load records what it computed and calls nothing:\n{stamp}"
    );
    assert!(
        !load.contains(".va_ln()") && tail.contains(".va_ln()"),
        "only a request computes what only the report reads:\n{stamp}"
    );
    assert!(
        load.contains(".va_exp()") && !tail.contains(".va_exp()"),
        "the request reads what the load computed instead of deriving it again:\n{stamp}"
    );
    run_generated_main(
        "output tail",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance = device::state::Instance::new(&[0, 1]);
instance.finalize_parameters().unwrap();
let bias = [0.6, 0.0];
let ctx = runtime::GeneratedEvalContext { voltages: &bias, temperature: 300.15 };
instance.stamp(&ctx, &mut runtime::GeneratedStamper { sink: None });
let mut outputs = [0.0; 3];
instance.operating_point_outputs(&ctx, &mut outputs);
let expected = [
    1e-14 * ((0.6f64 / 0.025).exp() - 1.0),
    1e-14 * (0.6f64 / 0.025).exp() / 0.025,
    (1.0f64 + 0.36).ln(),
];
for (name, (got, want)) in ["id", "gd", "vlog"].iter().zip(outputs.iter().zip(expected)) {
    assert!((got - want).abs() <= 1e-12 * want.abs(), "{name}: {got} against {want}");
}
// A trial the solver throws away goes back to the load it followed.
let accepted = instance.capture_rollback_state();
let trial = [0.7, 0.0];
let trial_ctx = runtime::GeneratedEvalContext { voltages: &trial, temperature: 300.15 };
instance.stamp(&trial_ctx, &mut runtime::GeneratedStamper { sink: None });
let mut moved = [0.0; 3];
instance.operating_point_outputs(&trial_ctx, &mut moved);
assert!(moved[0] > 10.0 * outputs[0], "the trial's load recorded its own bias: {moved:?}");
instance.restore_rollback_state(&accepted);
let mut restored = [0.0; 3];
instance.operating_point_outputs(&ctx, &mut restored);
assert_eq!(restored, outputs);
assert!(!ctx.evaluation_failed());
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn a_switch_arm_the_parameters_fix_is_published_for_the_host_to_drop() {
    let (state, stamp, noise) = generated_parts(
        r#"
module shorts(a, c);
    inout a, c;
    electrical a, c, ai, ci, cj;
    parameter real ra = 0.0;
    parameter real rc = 0.0;
    parameter real k1 = 1.1, k2 = 0.7, k3 = 2.3;
    real g;
    analog begin
        // Enough setup-only work for the body to split into stages, as every
        // model that carries resistances does.
        g = exp(k1) * ln(k2 + k3) + sqrt(k1 * k2 + k3) * pow(k3, k1)
            + atan(k1 / k3) + tanh(k2) * cosh(k3) + sinh(k1) / (1.0 + k2 * k2)
            + exp(k2 / k3) * ln(1.0 + k1 * k3) + sqrt(1.0 + k3 * k3) / pow(k1, k2);
        if (ra > 0.0) I(a, ai) <+ V(a, ai) / ra; else V(a, ai) <+ 0.0;
        if (V(ai, ci) > 1.0) I(ai, ci) <+ V(ai, ci); else V(ai, ci) <+ 0.0;
        if (rc > 0.0) I(ci, cj) <+ V(ci, cj) / rc; else V(ci, cj) <+ 0.1;
        I(cj, c) <+ 1e-3 * g * V(cj, c);
    end
endmodule
"#,
        "switch shorts",
    );
    run_generated_main(
        "switch shorts",
        &state,
        &stamp,
        &noise,
        r#"
use device::state::Instance;
// The parameters fix the arms of `ra`'s switch, which shorts its nodes, and
// of `rc`'s, which holds them 0.1 V apart. The bias picks the other's arm.
let switches = Instance::PRIVATE_SWITCHES;
assert_eq!(switches.len(), 2, "{switches:?}");
let local = |name: &str| 2 + Instance::INTERNAL_NODE_NAMES.iter().position(|n| *n == name).unwrap();
let at = |pos, neg| switches.iter().position(|s| (s.pos, s.neg) == (pos, neg)).unwrap();
let (a, c) = (at(Some(0), Some(local("ai"))), at(Some(local("ci")), Some(local("cj"))));
assert!(switches[a].shorts && !switches[c].shorts, "{switches:?}");
for switch in switches {
    assert!(Instance::INTERNAL_STATE_NODES.contains(&(switch.state - 2)));
}
let nodes = (0..Instance::NODE_COUNT).collect::<Vec<_>>();
let bias = vec![0.0; Instance::NODE_COUNT + Instance::BRANCH_COUNT];
let ctx = runtime::GeneratedEvalContext { voltages: &bias, temperature: 300.15 };
let mut potential = Instance::new(&nodes);
potential.finalize_parameters().unwrap();
assert_eq!(potential.private_switch_kinds(&ctx), (1 << a) | (1 << c));
let mut flow = Instance::new(&nodes);
flow.set_parameter("ra", 10.0).unwrap();
flow.finalize_parameters().unwrap();
assert_eq!(flow.private_switch_kinds(&ctx), 1 << c);
let mut both = Instance::new(&nodes);
both.set_parameter("ra", 10.0).unwrap();
both.set_parameter("rc", 5.0).unwrap();
both.finalize_parameters().unwrap();
assert_eq!(both.private_switch_kinds(&ctx), 0);
assert!(!ctx.evaluation_failed());
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_outputs_read_what_a_loop_ended_with() {
    let (state, stamp, noise) = generated_parts(
        r#"
module stepped(a, c);
    inout a, c;
    electrical a, c;
    real x, s;
    (* desc = "stepped current", units = "A" *) real ix;
    (* desc = "a value only the report reads", units = "A" *) real isq;
    (* desc = "a sum only the report reads", units = "V2" *) real ssum;
    analog begin
        x = 0.0;
        s = 0.0;
        while (x < V(a, c)) begin
            s = s + x * x;
            x = x + 0.125;
        end
        ix = x * 1e-3;
        isq = ix * ix + x;
        ssum = s;
        I(a, c) <+ ix;
    end
endmodule
"#,
        "loop output tail",
    );
    let (load, tail) = stamp
        .split_once("fn operating_point_outputs(")
        .unwrap_or_else(|| panic!("the outputs are a function of their own:\n{stamp}"));
    assert!(
        load.contains("loop{") && !tail.contains("loop{"),
        "the request reads the loop's last iteration instead of running it again, \
         even for what only the report reads:\n{stamp}"
    );
    run_generated_main(
        "loop output tail",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance = device::state::Instance::new(&[0, 1]);
instance.finalize_parameters().unwrap();
let bias = [0.6, 0.0];
let ctx = runtime::GeneratedEvalContext { voltages: &bias, temperature: 300.15 };
instance.stamp(&ctx, &mut runtime::GeneratedStamper { sink: None });
let mut outputs = [0.0; 3];
instance.operating_point_outputs(&ctx, &mut outputs);
let expected = [0.625e-3, 0.625e-3 * 0.625e-3 + 0.625, 0.46875];
for (name, (got, want)) in ["ix", "isq", "ssum"].iter().zip(outputs.iter().zip(expected)) {
    assert!((got - want).abs() <= 1e-12 * want.abs(), "{name}: {got} against {want}");
}
assert!(!ctx.evaluation_failed());
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn repeated_static_hot_guards_are_specialized_with_a_source_size_cap() {
    let source = repeated_structure_source();
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(&source)
        .expect("front end");
    let device = canonical::generate_device(&artifact, &options()).expect("generation");
    let files: Vec<(&str, &str)> = device
        .files
        .iter()
        .map(|file| (file.relative_path.as_str(), file.contents.as_str()))
        .collect();
    let state = find(&files, "state.rs", "repeated structure");
    let stamp = find(&files, "stamp.rs", "repeated structure");
    let noise = find(&files, "noise.rs", "repeated structure");

    assert!(
        stamp.contains("Bounded structural specialization: one dispatch replaces 3"),
        "three uses of one cached model condition should become one bounded dispatch; \
         stamp bytes={}, relevant lines:\n{}",
        stamp.len(),
        stamp
            .lines()
            .filter(|line| line.contains("if ") || line.contains("staged["))
            .take(40)
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert!(
        stamp.contains("if staged[") && stamp.contains("canonical_structural_output_0"),
        "the specialized variants must rejoin through explicit scalar outputs"
    );
    if let Err(report) = compile("repeated structure", state, stamp, noise) {
        panic!("repeated structure: generated specialization does not compile:\n{report}");
    }
    if let Err(report) = run_structural_variants("repeated structure runtime", state, stamp, noise)
    {
        panic!("repeated structure: generated specialization changed behavior:\n{report}");
    }
}

fn repeated_structure_source() -> String {
    let mut coefficient_work = String::new();
    for index in 0..80 {
        coefficient_work.push_str(&format!(
            "        coefficient = coefficient * 1.0000001 + {}.0e-12;\n",
            index + 1
        ));
    }
    let mut guarded_work = String::new();
    for branch in 0..3 {
        guarded_work.push_str("        if (mode > 0.0) begin\n");
        for index in 0..64 {
            // Distinct nonlinear work gives specialization a realistic source
            // budget; unavailable simulator queries fold to their fallbacks.
            let factor = branch * 64 + index + 1;
            guarded_work.push_str(&format!(
                "            current = current + limexp(V(p, n) * {factor}.0e-3) * 1.0e-9 * coefficient * V(p, n);\n"
            ));
        }
        guarded_work.push_str("        end\n");
    }
    format!(
        "module repeated_structure(p, n);\n\
         \x20   inout p, n;\n\
         \x20   electrical p, n;\n\
         \x20   parameter real mode = 1.0;\n\
         \x20   real coefficient, current;\n\
         \x20   analog begin\n\
         \x20       coefficient = mode + 1.0;\n\
         {coefficient_work}\
         \x20       current = 0.0;\n\
         {guarded_work}\
         \x20       I(p, n) <+ current;\n\
         \x20   end\n\
         endmodule\n"
    )
}

#[test]
fn structural_specialization_rejects_source_growth_over_two_percent() {
    let mut coefficient_work = String::new();
    for index in 0..80 {
        coefficient_work.push_str(&format!(
            "        coefficient = coefficient * 1.0000001 + {}.0e-12;\n",
            index + 1
        ));
    }
    let mut common_work = String::new();
    for index in 0..240 {
        common_work.push_str(&format!(
            "        current = current + coefficient * V(p, n) * {}.0e-9;\n",
            index + 1
        ));
    }
    let source = format!(
        "module rejected_structure(p, n);\n\
         \x20   inout p, n;\n\
         \x20   electrical p, n;\n\
         \x20   parameter real mode = 1.0;\n\
         \x20   real coefficient, current;\n\
         \x20   analog begin\n\
         \x20       coefficient = mode + 1.0;\n\
         {coefficient_work}\
         \x20       current = 0.0;\n\
         {common_work}\
         \x20       if (mode > 0.0) current = current + V(p, n) * 1.0e-12;\n\
         \x20       if (mode > 0.0) current = current + V(p, n) * 2.0e-12;\n\
         \x20       if (mode > 0.0) current = current + V(p, n) * 3.0e-12;\n\
         \x20       I(p, n) <+ current;\n\
         \x20   end\n\
         endmodule\n"
    );

    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(&source)
        .expect("front end");
    let stamp = canonical::generate_device(&artifact, &options())
        .expect("generation")
        .files
        .into_iter()
        .find(|file| file.relative_path == "stamp.rs")
        .expect("stamp.rs")
        .contents;

    assert!(
        stamp.contains("fn canonical_model_stage"),
        "the parameter prologue must be split so its repeated condition is cacheable"
    );
    assert!(
        !stamp.contains("Bounded structural specialization"),
        "duplicating the large common Newton path would violate the 2% source-size cap"
    );
    assert!(
        stamp
            .lines()
            .filter(|line| {
                let line = line.trim_start();
                line.starts_with("if ") && line.ends_with(" {") && !line.contains("staged[")
            })
            .count()
            >= 3,
        "the rejected candidate must retain its three ordinary branches"
    );
}

/// A model whose residual is a `ddt` gets a reactive stamp, and one without
/// gets an empty one rather than the conduction Jacobian by mistake.
#[test]
fn charge_storage_reaches_the_reactive_matrix_and_conduction_does_not() {
    let capacitor = r#"
module cap(p, n);
    inout p, n;
    electrical p, n;
    parameter real c = 1.0e-12;
    analog I(p, n) <+ ddt(c * V(p, n));
endmodule
"#;
    let resistor = r#"
module res(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 250.0;
    analog I(p, n) <+ V(p, n) / r;
endmodule
"#;

    let stamp = stamp_of(capacitor, "cap");
    assert!(
        stamp.contains("stamp_current_reactive_indexed_dense_local"),
        "a capacitor stores charge and must write the reactive matrix:\n{stamp}"
    );

    let stamp = stamp_of(resistor, "res");
    assert!(
        !stamp.contains("stamp_current_reactive_indexed_dense_local"),
        "a resistor stores no charge, so its reactive stamp writes nothing:\n{stamp}"
    );
    assert!(
        stamp.contains("pub fn stamp_reactive"),
        "the reactive entry point exists whether or not it has work:\n{stamp}"
    );
}

/// A charge stored under a guard still reaches the reactive matrix.
///
/// `EPFL_HEMT_10a` writes `if (rth != 0) Pwr(t) <+ ddt(cth * Temp(t))`, and the
/// golden replay caught the whole capacitance entry going missing. A guarded
/// contribution arrives at its equation as a *merge* — the `ddt` from the arm
/// that ran, zero from the arm that did not — so a rule that matches the
/// residual against `Ddt` finds nothing and drops the charge silently. It is
/// silent in DC too: only AC and transient ever read the reactive matrix, which
/// is why a whole corpus of DC-shaped fixtures never noticed. Self-heating
/// blocks are guarded as a matter of course, so this is the common shape.
#[test]
fn a_guarded_charge_still_reaches_the_reactive_matrix() {
    let guarded = r#"
module guarded_cap(p, n);
    inout p, n;
    electrical p, n;
    parameter real c = 1.0e-12;
    parameter real enable = 1.0;
    analog begin
        if (enable != 0.0) begin
            I(p, n) <+ ddt(c * V(p, n));
        end
        I(p, n) <+ V(p, n) * 1.0e-6;
    end
endmodule
"#;
    let stamp = stamp_of(guarded, "guarded_cap");
    assert!(
        stamp.contains("stamp_current_reactive_indexed_dense_local"),
        "a guarded capacitor still stores charge on the path that runs:\n{stamp}"
    );
}

/// Linear arithmetic around a `ddt` is pushed inside it.
///
/// `EKV` writes `I(db) <+ TYPE * ddt_QD` and `I(d,b) <+ ddt(qjd)*TYPE*M`;
/// scaling a charge by a polarity or a multiplicity is idiomatic, and a rule
/// that matched only a bare `ddt` dropped every one of them. `k * ddt(q)`
/// stores `k * q` and `ddt(q1) + ddt(q2)` stores `q1 + q2`, so the operations
/// that commute with `d/dt` are followed into the charge and the product exists
/// nowhere until it is built.
#[test]
fn linear_arithmetic_around_a_ddt_still_stores_charge() {
    let scaled = r#"
module scaled_cap(p, n);
    inout p, n;
    electrical p, n;
    parameter real c = 1.0e-12;
    parameter real polarity = 1.0;
    analog I(p, n) <+ polarity * ddt(c * V(p, n));
endmodule
"#;
    let summed = r#"
module summed_cap(p, n);
    inout p, n;
    electrical p, n;
    parameter real c1 = 1.0e-12;
    parameter real c2 = 3.0e-12;
    analog I(p, n) <+ ddt(c1 * V(p, n)) + ddt(c2 * V(p, n));
endmodule
"#;
    for (source, module, capacitance) in
        [(scaled, "scaled_cap", 1e-12), (summed, "summed_cap", 4e-12)]
    {
        let (state, stamp, noise) = generated_parts(source, module);
        // A scaled gain can use the extended-range frequency path. Check
        // the resulting terminal pair independently of the emitted helper.
        let body = format!(
            r#"
let mut instance = device::state::Instance::new(&[0, 1]);
instance.finalize_parameters().unwrap();
runtime::set_dynamic_operators_enabled(false);
let ctx = runtime::GeneratedEvalContext {{ voltages: &[0.25, 0.], temperature: 300.15 }};
instance.stamp(&ctx, &mut runtime::GeneratedStamper::default());
for omega in [1_f64, 2.5e9] {{
    runtime::FREQUENCY_OMEGA.store(omega.to_bits(), std::sync::atomic::Ordering::SeqCst);
    let mut response = [0.; 6];
    instance.stamp_reactive(&ctx, &mut runtime::GeneratedReactiveStamper {{ sink: Some(&mut response) }});
    assert!(!ctx.evaluation_failed());
    let susceptance = omega * {capacitance:?};
    assert!((response[0] - susceptance).abs() < 1e-14 * susceptance, "{{response:?}}");
    assert!((response[2] - 2. * susceptance).abs() < 1e-14 * susceptance, "{{response:?}}");
    assert_eq!(&response[3..], &[0.; 3]);
}}
"#
        );
        run_generated_main(module, &state, &stamp, &noise, &body)
            .unwrap_or_else(|report| panic!("{module}: {report}"));
    }
}

/// How far the canonical backend gets across the shipped models, and why it
/// stops where it does.
///
/// Numbers and reasons, not assertions. What it answers is the only question
/// that decides when this backend takes over from the tiers: which models it
/// carries end to end, and what each of the rest is waiting on.
#[test]
#[ignore = "generates every shipped model through the canonical backend; run with --ignored"]
fn the_whole_corpus_reports_what_the_canonical_backend_carries() {
    let root = model_root();
    let candidates =
        rspice_veriloga::rust_backend::discover_veriloga_sources(&root).expect("model tree");
    let mut carried = 0usize;
    let mut refused = 0usize;
    let mut bytes = 0usize;
    let mut stamp_bytes = 0usize;
    let mut noise_bytes = 0usize;
    let mut noise_fallbacks = 0usize;

    for candidate in &candidates {
        for module in &candidate.modules {
            let mut options = rspice_veriloga::CompilerOptions::default();
            options.include_paths.push(root.clone());
            options.defines = candidate.compile_profile.defines.clone();
            options.undefines = candidate.compile_profile.undefines.clone();
            let compiled = match VerilogACompiler::new(options)
                .compile_file_canonical_ir_with_metadata(&candidate.path, Some(module))
            {
                Ok(compiled) => compiled,
                Err(error) => {
                    refused += 1;
                    eprintln!("{module:>24}  front end: {error}");
                    continue;
                }
            };
            match std::panic::catch_unwind(|| {
                canonical::generate_device(&compiled.artifact, &RustTranspileOptions::default())
            }) {
                Ok(Ok(device)) => {
                    carried += 1;
                    let total: usize = device
                        .files
                        .iter()
                        .map(|file| file.contents.len())
                        .sum::<usize>();
                    let sized = |name: &str| {
                        device
                            .files
                            .iter()
                            .find(|file| file.relative_path == name)
                            .map_or(0, |file| file.contents.len())
                    };
                    let (stamp, noise) = (sized("stamp.rs"), sized("noise.rs"));
                    // The replaced generator replays statements through a
                    // workspace array; the canonical one emits a body. Which
                    // wrote this file is the difference between a model whose
                    // noise the CFG carries and one that fell back to keep its
                    // device, and a byte count alone does not say which.
                    let fell_back = device
                        .files
                        .iter()
                        .find(|file| file.relative_path == "noise.rs")
                        .is_some_and(|file| file.contents.contains("let mut w = [0.0;"));
                    if fell_back {
                        noise_fallbacks += 1;
                    }
                    bytes += total;
                    stamp_bytes += stamp;
                    noise_bytes += noise;
                    eprintln!(
                        "{module:>24}  {total:>10} bytes  ({stamp} stamp, {noise} noise{})",
                        if fell_back { ", fell back" } else { "" }
                    );
                }
                Ok(Err(error)) => {
                    refused += 1;
                    eprintln!("{module:>24}  refused: {error}");
                }
                Err(payload) => {
                    refused += 1;
                    eprintln!("{module:>24}  panicked: {}", panic_reason(&payload));
                }
            }
        }
    }
    eprintln!(
        "\n{carried} carried in {bytes} bytes, {refused} not \
         ({stamp_bytes} stamp, {noise_bytes} noise, \
         {noise_fallbacks} of them from the replaced generator)"
    );
}

fn panic_reason(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<String>() {
        return message.clone();
    }
    payload.downcast_ref::<&str>().map_or_else(
        || "no known payload".to_string(),
        |message| (*message).to_string(),
    )
}

fn stamp_of(source: &str, name: &str) -> String {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(source)
        .unwrap_or_else(|error| panic!("{name}: front end: {error}"));
    let device = canonical::generate_device(&artifact, &options())
        .unwrap_or_else(|error| panic!("{name}: generation: {error}"));
    device
        .files
        .iter()
        .find(|file| file.relative_path == "stamp.rs")
        .map(|file| file.contents.clone())
        .unwrap_or_else(|| panic!("{name}: no stamp.rs"))
}

fn options() -> RustTranspileOptions {
    RustTranspileOptions {
        runtime_path: "crate::runtime".to_string(),
    }
}

#[test]
fn transpiler_reports_hot_phases_and_exact_output_size() {
    let (name, source) = fixtures()[0];
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(source)
        .unwrap_or_else(|error| panic!("{name}: front end: {error}"));
    let generated = RustTranspiler::new(options())
        .transpile_measured(&artifact)
        .unwrap_or_else(|error| panic!("{name}: measured generation: {error}"));

    for phase in [
        PipelinePhase::CfgLowering,
        PipelinePhase::DerivativePreparation,
        PipelinePhase::Differentiation,
        PipelinePhase::DerivativeExtraction,
        PipelinePhase::NoisePlanning,
        PipelinePhase::StampPlanning,
        PipelinePhase::CfgOptimization,
        PipelinePhase::Scheduling,
        PipelinePhase::StampEmission,
        PipelinePhase::StateEmission,
        PipelinePhase::NoiseEmission,
        PipelinePhase::CheckpointFinalization,
    ] {
        assert!(
            generated.metrics.has_phase(phase),
            "missing structured metric for {phase}"
        );
    }
    let bytes = generated
        .output
        .files
        .iter()
        .map(|file| file.contents.len() as u64)
        .sum::<u64>();
    let lines = generated
        .output
        .files
        .iter()
        .map(|file| file.contents.lines().count() as u64)
        .sum::<u64>();
    assert_eq!(generated.metrics.generated_rust_bytes, bytes);
    assert_eq!(generated.metrics.generated_rust_lines, lines);
    assert!(generated.metrics.derivative_seed_count > 0);
    let derivative_values = generated
        .metrics
        .scalar_derivative_value_count
        .saturating_add(generated.metrics.packed_derivative_value_count);
    assert!(derivative_values > 0);
    assert!(generated.metrics.derivative_lane_entry_count >= derivative_values);
    assert!(generated.metrics.max_derivative_width > 0);
    assert!(generated.metrics.primal_cfg.value_count > 0);
    assert!(
        generated.metrics.differentiated_cfg.value_count
            >= generated.metrics.primal_cfg.value_count
    );
    assert!(
        generated.metrics.optimized_cfg.value_count
            <= generated.metrics.differentiated_cfg.value_count
    );
}

#[test]
fn generated_discontinuity_preserves_degrees_and_transactional_state() {
    let source = r#"
module controlled(p,n);
 inout p,n; electrical p,n;
 parameter real degree=0.0;
 parameter integer passes=1;
 integer i;
 real ticks;
 analog begin
  for(i=0;i<passes;i=i+1) begin
   $bound_step(1e-9);
   if(V(p,n)>0.0) $discontinuity(degree);
  end
  if(V(p,n)>1.0) $discontinuity(-1);
  @(initial_step) ticks=ticks+1;
  I(p,n)<+V(p,n)*1e-3;
 end
endmodule
"#;
    let (state, stamp, noise) = generated_parts(source, "discontinuity state");
    run_generated_main(
        "discontinuity state",
        &state,
        &stamp,
        &noise,
        r#"
fn stamp(instance: &mut device::state::Instance, voltage:f64) -> bool {
 runtime::clear_evaluation_error();
 let voltages=[voltage,0.0];
 let ctx=runtime::GeneratedEvalContext { voltages:&voltages, temperature:300.0 };
 instance.begin_stateful_evaluation();
 instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
 !ctx.evaluation_failed()
}
runtime::set_event_analysis(true,false);
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
instance.set_timepoint(0.0,0.0,runtime::GeneratedDdtCoefficients::inactive());
assert!(stamp(&mut instance,0.0));
assert!(!instance.discontinuity_rising());
assert!(instance.limiter_converged());
assert!(stamp(&mut instance,1.0));
assert!(instance.discontinuity_rising());
assert!(instance.limiter_converged());
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
let accepted=instance.capture_persistent_state();
let rollback=instance.capture_rollback_state();
assert!(stamp(&mut instance,2.0));
assert!(!instance.discontinuity_rising());
assert!(!instance.limiter_converged());
assert_eq!(instance.capture_persistent_state(),accepted);
assert!(!instance.clone().limiter_converged());
instance.restore_rollback_state(&rollback);
assert!(instance.limiter_converged());
assert!(!instance.discontinuity_rising());
instance.set_parameter("degree",-1.0).unwrap();
assert!(stamp(&mut instance,1.0));
assert!(!instance.discontinuity_rising());
assert!(!instance.limiter_converged());
instance.set_parameter("passes",0.0).unwrap();
assert!(stamp(&mut instance,1.0));
assert!(!instance.discontinuity_rising());
assert!(instance.limiter_converged());
assert_eq!(instance.transient_step_bound().unwrap(),None);
instance.validate_advance_state().unwrap();
instance.apply_validated_advance_state();
instance.restore_persistent_state(&accepted).unwrap();
assert!(instance.limiter_converged());
assert!(!instance.discontinuity_rising());
assert_eq!(instance.transient_step_bound().unwrap(),Some(1e-9));
let mut invalid=accepted.clone();
invalid.event_variables[2]=2.0;
assert!(instance.restore_persistent_state(&invalid).unwrap_err().contains("discontinuity"));
assert_eq!(instance.capture_persistent_state(),accepted);
instance.set_parameter("passes",1.0).unwrap();
instance.set_parameter("degree",0.5).unwrap();
assert!(!stamp(&mut instance,1.0));
assert!(instance.validate_advance_state().unwrap_err().contains("$discontinuity"));
assert!(!instance.limiter_converged());
assert_eq!(instance.capture_persistent_state(),accepted);
runtime::clear_evaluation_error();
let ctx=runtime::GeneratedEvalContext { voltages:&[0.0,0.0],temperature:300.0 };
instance.begin_analysis(&ctx);
assert!(!instance.discontinuity_rising());
assert!(instance.limiter_converged());
"#,
    )
    .unwrap_or_else(|error| panic!("{error}"));
}

#[test]
fn generated_bound_step_preserves_loop_minimum_and_transactional_state() {
    let source = r#"
module controlled(p,n);
 inout p,n; electrical p,n;
 parameter integer passes=3;
 integer i;
 real ticks;
 analog begin
  for(i=1;i<=passes;i=i+1) $bound_step(i*1e-9);
  if(V(p,n)>0.0) $bound_step(ddx(V(p,n)*V(p,n),V(p,n))*1e-10);
  @(initial_step) ticks=ticks+1;
  I(p,n)<+V(p,n)*1e-3;
 end
endmodule
"#;
    let (state, stamp, noise) = generated_parts(source, "bound step");
    run_generated_main(
        "bound step",
        &state,
        &stamp,
        &noise,
        r#"
fn stamp(instance: &mut device::state::Instance, voltage:f64) {
 let voltages=[voltage,0.0];
 let ctx=runtime::GeneratedEvalContext { voltages:&voltages, temperature:300.0 };
 instance.begin_stateful_evaluation();
 instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
 assert!(!ctx.evaluation_failed());
 instance.validate_advance_state().unwrap();
}
runtime::set_event_analysis(true,false);
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
instance.set_timepoint(0.0,0.0,runtime::GeneratedDdtCoefficients::inactive());
stamp(&mut instance,-1.0);
assert_eq!(instance.transient_step_bound().unwrap(),Some(1e-9));
instance.apply_validated_advance_state();
let accepted=instance.capture_persistent_state();
let rollback=instance.capture_rollback_state();
stamp(&mut instance,2.0);
assert_eq!(instance.transient_step_bound().unwrap(),Some(4e-10));
assert_eq!(instance.capture_persistent_state(),accepted);
assert_eq!(instance.clone().transient_step_bound().unwrap(),Some(4e-10));
instance.restore_rollback_state(&rollback);
assert_eq!(instance.transient_step_bound().unwrap(),Some(1e-9));
instance.set_parameter("passes",0.0).unwrap();
stamp(&mut instance,-1.0);
assert_eq!(instance.transient_step_bound().unwrap(),None);
instance.restore_persistent_state(&accepted).unwrap();
assert_eq!(instance.transient_step_bound().unwrap(),Some(1e-9));
let mut invalid=accepted.clone();
invalid.event_variables[1]=-1.0;
assert!(instance.restore_persistent_state(&invalid).is_err());
"#,
    )
    .unwrap_or_else(|error| panic!("{error}"));
}

#[test]
fn generated_bound_step_preserves_zero_and_rejects_invalid_trials() {
    let (state, stamp, noise) = generated_parts(
        "module bounded(p,n); inout p,n; electrical p,n; analog begin $bound_step(V(p,n)); I(p,n)<+V(p,n); end endmodule",
        "bound validation",
    );
    run_generated_main(
        "bound validation",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for voltage in [0.0, 1e-30, -1.0] {
 let voltages=[voltage,0.0];
 let ctx=runtime::GeneratedEvalContext { voltages:&voltages,temperature:300.0 };
 instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
 assert!(!ctx.evaluation_failed());
 if voltage>=0.0 {
  assert_eq!(instance.transient_step_bound().unwrap(),Some(voltage));
  instance.validate_advance_state().unwrap();
  instance.apply_validated_advance_state();
 } else {
  assert!(instance.transient_step_bound().unwrap_err().contains("$bound_step"));
  assert!(instance.validate_advance_state().is_err());
 }
}
assert_eq!(instance.capture_persistent_state().event_variables,[1e-30]);
"#,
    )
    .unwrap_or_else(|error| panic!("{error}"));
}

#[test]
fn generated_bound_step_in_child_modules_reaches_the_parent() {
    let source = r#"
module leaf(p,n);
 inout p,n; electrical p,n;
 parameter real cap=2e-9;
 analog begin
  if(V(p,n)>0.0) $bound_step(cap);
  I(p,n)<+V(p,n)*1e-3;
 end
endmodule
module nested(p,n);
 inout p,n; electrical p,n;
 leaf inner(p,n);
endmodule
module top(p,n);
 inout p,n; electrical p,n;
 nested a(p,n);
 leaf #(.cap(1e-9)) b(p,n);
endmodule
"#;
    let (state, stamp, noise) = generated_parts_selected(source, "hierarchical bound", Some("top"));
    run_generated_main(
        "hierarchical bound",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for voltage in [1.0,-1.0,1.0] {
 let voltages=[voltage,0.0];
 let ctx=runtime::GeneratedEvalContext { voltages:&voltages,temperature:300.0 };
 instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
 assert!(!ctx.evaluation_failed());
 assert_eq!(instance.transient_step_bound().unwrap(),(voltage>0.0).then_some(1e-9));
 instance.validate_advance_state().unwrap();
 instance.apply_validated_advance_state();
}
"#,
    )
    .unwrap_or_else(|error| panic!("{error}"));
}

struct ImmediatePipelineCancellation;

impl PipelineControl for ImmediatePipelineCancellation {
    fn is_cancelled(&self) -> bool {
        true
    }
}

#[test]
fn transpiler_honors_cancellation_before_cfg_lowering() {
    let (name, source) = fixtures()[0];
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(source)
        .unwrap_or_else(|error| panic!("{name}: front end: {error}"));
    let error = RustTranspiler::new(options())
        .transpile_measured_with_control(&artifact, &ImmediatePipelineCancellation)
        .expect_err("immediate cancellation must prevent CFG lowering");

    assert_eq!(error.kind, RustBackendErrorKind::Cancelled);
    assert!(error.message.contains("cfg_lowering"), "{error}");
}

struct CancelInsideDifferentiation {
    preparation_complete: AtomicBool,
    polls_after_preparation: AtomicUsize,
}

impl PipelineControl for CancelInsideDifferentiation {
    fn is_cancelled(&self) -> bool {
        if !self.preparation_complete.load(Ordering::Relaxed) {
            return false;
        }
        // The first poll is the Differentiation phase boundary. Let the pass
        // enter, then cancel at its first internal cooperative checkpoint.
        self.polls_after_preparation.fetch_add(1, Ordering::Relaxed) >= 1
    }

    fn phase_completed(
        &self,
        timing: rspice_veriloga::PhaseTiming,
        _metrics: &rspice_veriloga::PipelineMetrics,
    ) {
        if timing.phase == PipelinePhase::DerivativePreparation {
            self.preparation_complete.store(true, Ordering::Relaxed);
        }
    }
}

#[test]
fn transpiler_polls_for_cancellation_inside_differentiation() {
    let (name, source) = fixtures()[0];
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(source)
        .unwrap_or_else(|error| panic!("{name}: front end: {error}"));
    let control = CancelInsideDifferentiation {
        preparation_complete: AtomicBool::new(false),
        polls_after_preparation: AtomicUsize::new(0),
    };
    let error = RustTranspiler::new(options())
        .transpile_measured_with_control(&artifact, &control)
        .expect_err("cancellation poll inside differentiation must stop lowering");

    assert_eq!(error.kind, RustBackendErrorKind::Cancelled);
    assert!(error.message.contains("differentiation"), "{error}");
}

struct CancelInsideStructuralSpecialization {
    scheduling_complete: AtomicBool,
    polls_after_scheduling: AtomicUsize,
}

impl PipelineControl for CancelInsideStructuralSpecialization {
    fn is_cancelled(&self) -> bool {
        if !self.scheduling_complete.load(Ordering::Relaxed) {
            return false;
        }
        // The first poll is the StampEmission boundary. Let it enter, then
        // cancel at the first poll in the variant's CFG optimization.
        self.polls_after_scheduling.fetch_add(1, Ordering::Relaxed) >= 1
    }

    fn phase_completed(
        &self,
        timing: rspice_veriloga::PhaseTiming,
        _metrics: &rspice_veriloga::PipelineMetrics,
    ) {
        if timing.phase == PipelinePhase::Scheduling {
            self.scheduling_complete.store(true, Ordering::Relaxed);
        }
    }
}

#[test]
fn structural_specialization_propagates_cancellation() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(&repeated_structure_source())
        .expect("front end");
    let control = CancelInsideStructuralSpecialization {
        scheduling_complete: AtomicBool::new(false),
        polls_after_scheduling: AtomicUsize::new(0),
    };
    let error = RustTranspiler::new(options())
        .transpile_measured_with_control(&artifact, &control)
        .expect_err("the variant optimizer must honor cancellation");

    assert_eq!(error.kind, RustBackendErrorKind::Cancelled);
    assert!(error.message.contains("cfg_optimization"), "{error}");
    assert!(
        control.polls_after_scheduling.load(Ordering::Relaxed) >= 2,
        "the cancellation must occur after stamp emission began"
    );
}

fn find<'a>(files: &[(&'a str, &'a str)], name: &str, model: &str) -> &'a str {
    files
        .iter()
        .find(|(path, _)| *path == name)
        .map(|(_, contents)| *contents)
        .unwrap_or_else(|| panic!("{model}: no {name} was generated"))
}

fn generated_parts(source: &str, model: &str) -> (String, String, String) {
    generated_parts_selected(source, model, None)
}

fn generated_parts_selected(
    source: &str,
    model: &str,
    selected: Option<&str>,
) -> (String, String, String) {
    generated_parts_with_limexp(source, model, selected, Default::default())
}

fn generated_parts_with_limexp(
    source: &str,
    model: &str,
    selected: Option<&str>,
    limexp: rspice_veriloga::LimexpMode,
) -> (String, String, String) {
    // As the built-in generator compiles: one equation per contribution
    // statement.
    let artifact = VerilogACompiler::new(rspice_veriloga::CompilerOptions {
        equation_per_statement: true,
        limexp,
        ..Default::default()
    })
    .compile_canonical_ir_module(source, selected)
    .unwrap_or_else(|error| panic!("{model}: front end failed: {error:?}"));
    let device = canonical::generate_device(&artifact, &options())
        .unwrap_or_else(|error| panic!("{model}: generation failed: {error}"));
    let file = |name: &str| {
        device
            .files
            .iter()
            .find(|file| file.relative_path == name)
            .map(|file| file.contents.clone())
            .unwrap_or_else(|| panic!("{model}: no {name} was generated"))
    };
    (file("state.rs"), file("stamp.rs"), file("noise.rs"))
}

fn run_generated_main(
    name: &str,
    state: &str,
    stamp: &str,
    noise: &str,
    main_body: &str,
) -> Result<(), String> {
    let root = scratch().join(name.replace(' ', "_"));
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    let main = root.join("main.rs");
    std::fs::write(
        &main,
        format!(
            "{RUNTIME_STUB}\npub mod device {{\n\
             pub mod state {{\n{}\n}}\n\
             pub mod stamp {{\n{}\n}}\n\
             pub mod noise {{\n{}\n}}\n}}\n\
             fn main() {{\n{}\n}}\n",
            indent(state),
            indent(stamp),
            indent(noise),
            indent(main_body),
        ),
    )
    .map_err(|error| error.to_string())?;
    let binary = root.join(format!("probe{}", std::env::consts::EXE_SUFFIX));
    let output = portable_math::rustc()
        .arg("--edition=2024")
        .arg("-A")
        .arg("warnings")
        .arg("-o")
        .arg(&binary)
        .arg(&main)
        .output()
        .map_err(|error| format!("could not run rustc: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "rustc exited with {}:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let output = Command::new(&binary)
        .output()
        .map_err(|error| format!("could not run generated probe: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "generated probe exited with {}:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

fn compile(name: &str, state: &str, stamp: &str, noise: &str) -> Result<(), String> {
    let root = scratch().join(name.replace(' ', "_"));
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    let lib = root.join("lib.rs");
    std::fs::write(
        &lib,
        format!(
            "{RUNTIME_STUB}\npub mod device {{\n\
             pub mod state {{\n{}\n}}\n\
             pub mod stamp {{\n{}\n}}\n\
             pub mod noise {{\n{}\n}}\n}}\n",
            indent(state),
            indent(stamp),
            indent(noise)
        ),
    )
    .map_err(|error| error.to_string())?;

    let output = portable_math::rustc()
        .arg("--edition=2024")
        .arg("--crate-type=lib")
        .arg("-A")
        .arg("warnings")
        .arg("--out-dir")
        .arg(&root)
        .arg(&lib)
        .output()
        .map_err(|error| format!("could not run rustc: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "rustc exited with {} for {}:
stdout:
{}
stderr:
{}",
        output.status,
        lib.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
}

fn run_shared_model_cache(name: &str, state: &str, stamp: &str, noise: &str) -> Result<(), String> {
    let root = scratch().join(name.replace(' ', "_"));
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    let main = root.join("main.rs");
    std::fs::write(
        &main,
        format!(
            "{RUNTIME_STUB}\npub mod device {{\n\
             pub mod state {{\n{}\n\
             pub fn parameter(instance: &Instance, name: &str) -> f64 {{\n\
             \x20   let index = parameter_index_for_name(name).unwrap();\n\
             \x20   instance.params.values[index]\n\
             }}\n\
             pub fn instance_cache_valid(instance: &Instance) -> bool {{ instance.canonical_instance_valid }}\n\
}}\n\
             pub mod stamp {{\n{}\n}}\n\
             pub mod noise {{\n{}\n}}\n}}\n\
             fn main() {{\n\
             \x20   let mut first = device::state::Instance::new(&[0, 1]);\n\
             \x20   let mut second = device::state::Instance::new(&[0, 1]);\n\
             \x20   first.set_parameter(\"width\", 1.0e-6).unwrap();\n\
             \x20   second.set_parameter(\"width\", 2.0e-6).unwrap();\n\
             \x20   let voltages = [0.25, 0.0];\n\
             \x20   let ctx = runtime::GeneratedEvalContext {{ voltages: &voltages, temperature: 300.15 }};\n\
             \x20   let mut stamper = runtime::GeneratedStamper::default();\n\
             \x20   first.stamp(&ctx, &mut stamper);\n\
             \x20   second.stamp(&ctx, &mut stamper);\n\
             \x20   assert!(device::state::instance_cache_valid(&first));\n\
             \x20   let first_card = first.canonical_model_values.as_ref().unwrap();\n\
             \x20   let second_card = second.canonical_model_values.as_ref().unwrap();\n\
             \x20   assert!(std::sync::Arc::ptr_eq(first_card, second_card));\n\
             \x20   let before_values = first.params.values;\n\
             \x20   let before_given = first.param_given.clone();\n\
             \x20   assert!(first.set_parameter(\"width\", 2.0).is_err());\n\
             \x20   assert_eq!(first.params.values, before_values);\n\
             \x20   assert_eq!(first.param_given, before_given);\n\
             \x20   assert!(device::state::instance_cache_valid(&first));\n\
             \x20   first.set_parameter(\"width\", 3.0e-6).unwrap();\n\
             \x20   assert!((device::state::parameter(&first, \"area\") - 9.0e-12).abs() < 1.0e-24);\n\
             \x20   assert!(!device::state::instance_cache_valid(&first));\n\
             \x20   first.finalize_parameters().unwrap();\n\
             \x20   first.finalize_parameters().unwrap();\n\
             \x20   assert!((device::state::parameter(&first, \"area\") - 9.0e-12).abs() < 1.0e-24);\n\
             \x20   assert!(!device::state::instance_cache_valid(&first));\n\
             \x20   first.stamp(&ctx, &mut stamper);\n\
             \x20   assert!(device::state::instance_cache_valid(&first));\n\
             \x20   first.set_parameter(\"model_gain\", 4.0).unwrap();\n\
             \x20   first.stamp(&ctx, &mut stamper);\n\
             \x20   let changed_card = first.canonical_model_values.as_ref().unwrap();\n\
             \x20   assert!(!std::sync::Arc::ptr_eq(changed_card, second_card));\n\
             }}\n",
            indent(state),
            indent(stamp),
            indent(noise)
        ),
    )
    .map_err(|error| error.to_string())?;

    let binary = root.join(format!(
        "shared_model_cache{}",
        std::env::consts::EXE_SUFFIX
    ));
    let output = portable_math::rustc()
        .arg("--edition=2024")
        .arg("-A")
        .arg("warnings")
        .arg("-o")
        .arg(&binary)
        .arg(&main)
        .output()
        .map_err(|error| format!("could not run rustc: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    let output = Command::new(&binary)
        .output()
        .map_err(|error| format!("could not run generated cache probe: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    }
}

fn run_dependent_parameter_defaults(
    name: &str,
    state: &str,
    stamp: &str,
    noise: &str,
) -> Result<(), String> {
    let root = scratch().join(name.replace(' ', "_"));
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    let main = root.join("main.rs");
    std::fs::write(
        &main,
        format!(
            "{RUNTIME_STUB}\npub mod device {{\n\
             pub mod state {{\n{}\n\
             pub fn parameter(instance: &Instance, name: &str) -> f64 {{\n\
             \x20   let index = parameter_index_for_name(name).unwrap();\n\
             \x20   read_parameter_slot(instance.params.as_ref(), index)\n\
             }}\n\
             pub fn parameter_given(instance: &Instance, name: &str) -> bool {{\n\
             \x20   let index = parameter_index_for_name(name).unwrap();\n\
             \x20   instance.param_given[index]\n\
             }}\n}}\n\
             pub mod stamp {{\n{}\n}}\n\
             pub mod noise {{\n{}\n}}\n}}\n\
             fn value(instance: &device::state::Instance, name: &str) -> f64 {{\n\
             \x20   device::state::parameter(instance, name)\n\
             }}\n\
             fn main() {{\n\
             \x20   let mut defaults = device::state::Instance::new(&[0, 1]);\n\
             \x20   defaults.finalize_parameters().unwrap();\n\
             \x20   defaults.validate_parameters().unwrap();\n\
             \x20   assert_eq!(value(&defaults, \"alias\"), 2.0);\n\
             \x20   assert_eq!(value(&defaults, \"chain\"), 6.0);\n\
             \x20   assert_eq!(value(&defaults, \"choice\"), 5.0);\n\
             \x20   assert_eq!(value(&defaults, \"given_sensitive\"), 5.0);\n\
             \x20   assert!(!device::state::parameter_given(&defaults, \"alias\"));\n\
             \x20   let mut overridden_base = device::state::Instance::new(&[0, 1]);\n\
             \x20   overridden_base.set_parameter(\"mode\", 1.0).unwrap();\n\
             \x20   overridden_base.set_parameter(\"base\", 4.0).unwrap();\n\
             \x20   overridden_base.finalize_parameters().unwrap();\n\
             \x20   overridden_base.validate_parameters().unwrap();\n\
             \x20   assert_eq!(value(&overridden_base, \"alias\"), 4.0);\n\
             \x20   assert_eq!(value(&overridden_base, \"chain\"), 12.0);\n\
             \x20   assert_eq!(value(&overridden_base, \"choice\"), 13.0);\n\
             \x20   assert_eq!(value(&overridden_base, \"given_sensitive\"), 113.0);\n\
             \x20   assert!(!device::state::parameter_given(&overridden_base, \"choice\"));\n\
             \x20   let mut explicit_dependent = device::state::Instance::new(&[0, 1]);\n\
             \x20   explicit_dependent.set_parameter(\"choice\", 7.0).unwrap();\n\
             \x20   explicit_dependent.set_parameter(\"base\", 4.0).unwrap();\n\
             \x20   explicit_dependent.set_parameter(\"mode\", 1.0).unwrap();\n\
             \x20   explicit_dependent.finalize_parameters().unwrap();\n\
             \x20   explicit_dependent.validate_parameters().unwrap();\n\
             \x20   assert_eq!(value(&explicit_dependent, \"chain\"), 12.0);\n\
             \x20   assert_eq!(value(&explicit_dependent, \"choice\"), 7.0);\n\
             \x20   assert_eq!(value(&explicit_dependent, \"given_sensitive\"), 107.0);\n\
             \x20   assert!(device::state::parameter_given(&explicit_dependent, \"choice\"));\n\
             \x20   let mut same_value_given = device::state::Instance::new(&[0, 1]);\n\
             \x20   same_value_given.set_parameter(\"base\", 2.0).unwrap();\n\
             \x20   same_value_given.finalize_parameters().unwrap();\n\
             \x20   same_value_given.validate_parameters().unwrap();\n\
             \x20   assert_eq!(value(&same_value_given, \"given_sensitive\"), 105.0);\n\
             \x20   let mut post_construction = device::state::Instance::new(&[0, 1]);\n\
             \x20   post_construction.set_parameter(\"base\", 3.0).unwrap();\n\
             \x20   assert_eq!(value(&post_construction, \"chain\"), 9.0);\n\
             \x20   post_construction.set_parameter(\"base\", 5.0).unwrap();\n\
             \x20   assert_eq!(value(&post_construction, \"chain\"), 15.0);\n\
             \x20   post_construction.finalize_parameters().unwrap();\n\
             \x20   post_construction.finalize_parameters().unwrap();\n\
             \x20   assert_eq!(value(&post_construction, \"chain\"), 15.0);\n\
             \x20   let before_values = post_construction.params.values;\n\
             \x20   let before_given = post_construction.param_given.clone();\n\
             \x20   let error = post_construction.set_parameter(\"bounded_source\", 6.0).unwrap_err();\n\
             \x20   assert!(error.contains(\"bounded_dependent\"), \"{{error}}\");\n\
             \x20   assert_eq!(post_construction.params.values, before_values);\n\
             \x20   assert_eq!(post_construction.param_given, before_given);\n\
             }}\n",
            indent(state),
            indent(stamp),
            indent(noise)
        ),
    )
    .map_err(|error| error.to_string())?;

    let binary = root.join(format!(
        "dependent_parameter_defaults{}",
        std::env::consts::EXE_SUFFIX
    ));
    let output = portable_math::rustc()
        .arg("--edition=2024")
        .arg("-A")
        .arg("warnings")
        .arg("-o")
        .arg(&binary)
        .arg(&main)
        .output()
        .map_err(|error| format!("could not run rustc: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    let output = Command::new(&binary)
        .output()
        .map_err(|error| format!("could not run generated parameter probe: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    }
}

fn run_noise_call_order(name: &str, state: &str, stamp: &str, noise: &str) -> Result<(), String> {
    let root = scratch().join(name.replace(' ', "_"));
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    let main = root.join("main.rs");
    std::fs::write(
        &main,
        format!(
            "{RUNTIME_STUB}\npub mod device {{\n\
             pub mod state {{\n{}\n}}\n\
             pub mod stamp {{\n{}\n}}\n\
             pub mod noise {{\n{}\n}}\n}}\n\
             #[derive(Default)]\n\
             struct Capture(Vec<(usize, bool, u64, Option<u64>, Vec<u64>)>);\n\
             impl runtime::GeneratedNoiseVisitor for Capture {{\n\
             \x20   fn visit(&mut self, index: usize, value: runtime::GeneratedNoiseEvaluationRef<'_>) -> bool {{\n\
             \x20       self.0.push((index, value.active, value.psd.to_bits(), value.exponent.map(f64::to_bits), value.table_operands.iter().map(|value| value.to_bits()).collect()));\n\
             \x20       true\n\
             \x20   }}\n\
             }}\n\
             fn noise(instance: &device::state::Instance, ctx: &runtime::GeneratedEvalContext<'_>) -> Vec<(usize, bool, u64, Option<u64>, Vec<u64>)> {{\n\
             \x20   let mut capture = Capture::default();\n\
             \x20   instance.evaluate_noise_sources(ctx, &mut capture).unwrap();\n\
             \x20   capture.0\n\
             }}\n\
             fn stamp(instance: &mut device::state::Instance, ctx: &runtime::GeneratedEvalContext<'_>) {{\n\
             \x20   let mut stamper = runtime::GeneratedStamper::default();\n\
             \x20   instance.stamp(ctx, &mut stamper);\n\
             }}\n\
             fn main() {{\n\
             \x20   let bias_a = [0.25, 0.0];\n\
             \x20   let bias_b = [-0.4, 0.1];\n\
             \x20   let ctx_a = runtime::GeneratedEvalContext {{ voltages: &bias_a, temperature: 300.15 }};\n\
             \x20   let ctx_b = runtime::GeneratedEvalContext {{ voltages: &bias_b, temperature: 340.0 }};\n\
             \x20   let mut instance = device::state::Instance::new(&[0, 1]);\n\
             \x20   let fresh = noise(&instance, &ctx_a);\n\
             \x20   assert_eq!(noise(&instance, &ctx_a), fresh);\n\
             \x20   stamp(&mut instance, &ctx_a);\n\
             \x20   assert_eq!(noise(&instance, &ctx_a), fresh);\n\
             \x20   stamp(&mut instance, &ctx_b);\n\
             \x20   assert_eq!(noise(&instance, &ctx_a), fresh);\n\
             \x20   let saved = instance.capture_persistent_state();\n\
             \x20   let mut restored = device::state::Instance::new(&[0, 1]);\n\
             \x20   restored.restore_persistent_state(&saved).unwrap();\n\
             \x20   assert_eq!(noise(&restored, &ctx_a), fresh);\n\
             \x20   instance.set_parameter(\"width\", 2.0e-6).unwrap();\n\
             \x20   let changed = noise(&instance, &ctx_a);\n\
             \x20   let mut changed_fresh = device::state::Instance::new(&[0, 1]);\n\
             \x20   changed_fresh.set_parameter(\"width\", 2.0e-6).unwrap();\n\
             \x20   assert_eq!(changed, noise(&changed_fresh, &ctx_a));\n\
             \x20   assert_eq!(noise(&instance, &ctx_b), noise(&changed_fresh, &ctx_b));\n\
             }}\n",
            indent(state),
            indent(stamp),
            indent(noise)
        ),
    )
    .map_err(|error| error.to_string())?;

    let binary = root.join(format!("noise_call_order{}", std::env::consts::EXE_SUFFIX));
    let output = portable_math::rustc()
        .arg("--edition=2024")
        .arg("-O")
        .arg("-A")
        .arg("warnings")
        .arg("-o")
        .arg(&binary)
        .arg(&main)
        .output()
        .map_err(|error| format!("could not run rustc: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    let output = Command::new(&binary)
        .output()
        .map_err(|error| format!("could not run generated noise probe: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    }
}

fn run_structural_variants(
    name: &str,
    state: &str,
    stamp: &str,
    noise: &str,
) -> Result<(), String> {
    let root = scratch().join(name.replace(' ', "_"));
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    let main = root.join("main.rs");
    std::fs::write(
        &main,
        format!(
            "{RUNTIME_STUB}\npub mod device {{\n\
             pub mod state {{\n{}\n}}\n\
             pub mod stamp {{\n{}\n}}\n\
             pub mod noise {{\n{}\n}}\n}}\n\
             fn evaluate(instance: &mut device::state::Instance, mode: f64) -> f64 {{\n\
             \x20   instance.set_parameter(\"mode\", mode).unwrap();\n\
             \x20   let voltages = [0.25, 0.0];\n\
             \x20   let ctx = runtime::GeneratedEvalContext {{ voltages: &voltages, temperature: 300.15 }};\n\
             \x20   let mut sink = [0.0];\n\
             \x20   let mut stamper = runtime::GeneratedStamper {{ sink: Some(&mut sink) }};\n\
             \x20   instance.stamp(&ctx, &mut stamper);\n\
             \x20   sink[0]\n\
             }}\n\
             fn main() {{\n\
             \x20   let mut instance = device::state::Instance::new(&[0, 1]);\n\
             \x20   let enabled = evaluate(&mut instance, 1.0);\n\
             \x20   let disabled = evaluate(&mut instance, -1.0);\n\
             \x20   let enabled_again = evaluate(&mut instance, 1.0);\n\
             \x20   assert!(enabled.is_finite() && enabled > 0.0, \"{{enabled}}\");\n\
             \x20   assert_eq!(disabled.to_bits(), 0.0f64.to_bits());\n\
             \x20   assert_eq!(enabled_again.to_bits(), enabled.to_bits());\n\
             }}\n",
            indent(state),
            indent(stamp),
            indent(noise)
        ),
    )
    .map_err(|error| error.to_string())?;

    let binary = root.join(format!(
        "structural_variants{}",
        std::env::consts::EXE_SUFFIX
    ));
    let output = portable_math::rustc()
        .arg("--edition=2024")
        .arg("-O")
        .arg("-A")
        .arg("warnings")
        .arg("-o")
        .arg(&binary)
        .arg(&main)
        .output()
        .map_err(|error| format!("could not run rustc: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    let output = Command::new(&binary)
        .output()
        .map_err(|error| format!("could not run generated specialization probe: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    }
}

/// One generated file, as a module beside its siblings.
///
/// The three become sibling modules of one crate rather than one flat module,
/// which is the shape the real tree has: `stamp.rs` and `noise.rs` both reach
/// `Instance` through `super::state`, and both import from the runtime under
/// their own names. Flattening them makes those imports collide over nothing.
///
/// Only the inner attributes come out, because a `#![..]` is legal at the top of
/// a module but not after the module's first item, and the generated file writes
/// one that the surrounding stub already covers.
fn indent(source: &str) -> String {
    source
        .lines()
        .filter(|line| !line.starts_with("#!["))
        .collect::<Vec<_>>()
        .join("\n")
}

fn scratch() -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("canonical-device");
    std::fs::create_dir_all(&root).expect("scratch directory");
    root
}

fn fixtures() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "resistor",
            r#"
module resistor(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 250.0;
    analog I(p, n) <+ V(p, n) / r;
endmodule
"#,
        ),
        (
            "capacitor",
            r#"
module cap(p, n);
    inout p, n;
    electrical p, n;
    parameter real c = 1.0e-12;
    analog I(p, n) <+ ddt(c * V(p, n));
endmodule
"#,
        ),
        (
            "diode",
            r#"
module diode(a, c);
    inout a, c;
    electrical a, c;
    parameter real is = 1.0e-14;
    parameter real n = 1.0;
    analog begin
        I(a, c) <+ is * (exp(V(a, c) / (n * $vt)) - 1.0);
    end
endmodule
"#,
        ),
        // A guard, a temperature fold and a parameter prologue: the shape that
        // makes the invalidation split worth taking, so this exercises the
        // staged slots as well as the body.
        (
            "staged transistor",
            r#"
module staged(g, d, s);
    inout g, d, s;
    electrical g, d, s;
    parameter real width = 1.0e-6;
    parameter real vth0 = 0.4;
    parameter real tnom = 300.15;
    real geometry, vth, vov, ids;
    analog begin
        geometry = width * width * 1.0e12;
        if (geometry > 1.0e-3) begin
            geometry = geometry * 2.0;
        end
        vth = vth0 - 1.0e-3 * ($temperature - tnom);
        vov = V(g, s) - vth;
        if (vov > 0.0) begin
            ids = geometry * vov * vov;
        end else begin
            ids = 0.0;
        end
        I(d, s) <+ 1.0e-6 * ids;
    end
endmodule
"#,
        ),
        // The same prologue, plus a contribution that reads no unknown at all.
        // Its residual is instance-class, so the stamp reads it from a slot —
        // and the Newton body has no staged operand of its own, which is what
        // makes the slot array's binding independent of what the body reads.
        (
            "staged transistor with a leakage floor",
            r#"
module floored(g, d, s);
    inout g, d, s;
    electrical g, d, s;
    parameter real width = 1.0e-6;
    parameter real vth0 = 0.4;
    parameter real tnom = 300.15;
    parameter real ileak = 1.0e-12;
    real geometry, vth, vov, ids;
    analog begin
        geometry = width * width * 1.0e12;
        if (geometry > 1.0e-3) begin
            geometry = geometry * 2.0;
        end
        vth = vth0 - 1.0e-3 * ($temperature - tnom);
        vov = V(g, s) - vth;
        if (vov > 0.0) begin
            ids = geometry * vov * vov;
        end else begin
            ids = 0.0;
        end
        I(d, s) <+ 1.0e-6 * ids;
        I(d, s) <+ ileak * ileak;
    end
endmodule
"#,
        ),
        // A potential contribution, which stamps through a branch unknown
        // rather than a node pair.
        (
            "voltage source",
            r#"
module vsrc(p, n);
    inout p, n;
    electrical p, n;
    parameter real dc = 1.0;
    parameter real rs = 1.0e-3;
    analog V(p, n) <+ dc + rs * I(p, n);
endmodule
"#,
        ),
        // `idt`, which needs a history slot of its own and an initial condition
        // that is returned rather than integrated when there is no step.
        (
            "integrator",
            r#"
module integrator(p, n);
    inout p, n;
    electrical p, n;
    parameter real gain = 1.0e-6;
    parameter real start = 0.25;
    analog begin
        I(p, n) <+ gain * idt(V(p, n), start);
    end
endmodule
"#,
        ),
        // Noise, in the three shapes the descriptors distinguish. The table one
        // is here because its operands are the only magnitudes that reach the
        // visitor as a slice, and the guarded flicker because an inactive source
        // still has to be visited with the index its descriptor sits at.
        (
            "noisy resistor",
            r#"
module noisy_resistor(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 1000.0;
    analog begin
        I(p, n) <+ V(p, n) / r;
        I(p, n) <+ white_noise(4.0 * 1.380649e-23 * $temperature / r, "thermal");
    end
endmodule
"#,
        ),
        (
            "shared noise preprocessing",
            r#"
module shared_noise_preprocessing(p, n);
    inout p, n;
    electrical p, n;
    parameter real model_gain = 2.0;
    (* type = "instance" *) parameter real width = 1.0e-6;
    real a, b, c, d, e, geometry, thermal, current;
    analog begin
        a = model_gain * model_gain + 1.0;
        b = a * a + model_gain;
        c = sqrt(b + a);
        d = ln(c + b);
        e = exp(d * 0.01) + c;
        geometry = width * width * e;
        thermal = geometry * ($temperature + 273.15);
        current = thermal * V(p, n);
        I(p, n) <+ current;
        I(p, n) <+ white_noise(abs(thermal) * (1.0 + abs(V(p, n))), "shared");
    end
endmodule
"#,
        ),
        // A coherent noise injection that reads `ddx` is emitted by the
        // grouped-process extension, independently of the source-wise noise
        // slice. The recognized bounded-exponential idiom then leaves its
        // derivative helper only in that extension, where the enclosing
        // `noise.rs` still needs to import it.
        (
            "limited exponential derivative in noise",
            r#"
module limited_exp_derivative_noise(p, n);
    inout p, n;
    electrical p, n;
    real slope, process;
    analog function real bounded_exp;
        input x;
        begin
            if (x > 80.0) begin
                bounded_exp = 5.540622384e34 * (1.0 + x - 80.0);
            end else if (x < -80.0) begin
                bounded_exp = 1.804851387e-35;
            end else begin
                bounded_exp = exp(x);
            end
        end
    endfunction
    analog begin
        slope = ddx(bounded_exp(V(p, n)), V(p, n));
        process = white_noise(1.0, "bounded-exp-slope");
        I(p, n) <+ bounded_exp(V(p, n));
        I(p, n) <+ slope * process;
    end
endmodule
"#,
        ),
        (
            "guarded flicker and table noise",
            r#"
module noisy_transistor(d, g, s);
    inout d, g, s;
    electrical d, g, s;
    parameter real kf = 1.0e-25;
    parameter real af = 1.2;
    parameter real beta = 1.0e-3;
    parameter real vth = 0.4;
    real ids;
    analog begin
        ids = 0.0;
        if (V(g, s) > vth) begin
            ids = beta * (V(g, s) - vth) * (V(g, s) - vth);
            I(d, s) <+ flicker_noise(kf * ids, af, "flicker");
        end
        I(d, s) <+ ids;
        I(d, s) <+ white_noise(2.0 * 1.602176634e-19 * ids, "shot");
        I(g, s) <+ noise_table({1.0, 1.0e-20, 1.0e6, 1.0e-22}, "gate");
    end
endmodule
"#,
        ),
        // Parameter arithmetic *inside* a guard, read by a bias-dependent
        // expression inside the same guard. That makes the split's export a
        // value defined in an `if` arm, which has no name after it in Rust —
        // and the export list is emitted at the end of the stage.
        //
        // Every fixture above is one function deep, so none of them reaches
        // this and the corpus shipped source that would not compile. The
        // arithmetic is deliberately several operations long: `worth_splitting`
        // only slices when a stage removes enough work, and a two-line
        // instance section would decline and prove nothing.
        (
            "a guarded stage export",
            r#"
module guarded_stage_export(p, n);
    inout p, n;
    electrical p, n;
    parameter real sel = 1.0;
    parameter real a = 2.0;
    parameter real b = 3.0;
    real t1, t2, t3, t4, t5, t6;
    analog begin
        if (sel > 0.5) begin
            t1 = a * b;
            t2 = sqrt(t1 + a);
            t3 = ln(t2 + b);
            t4 = exp(t3 * 0.1);
            t5 = t4 * t3 + t2;
            t6 = t5 / (t1 + 1.0);
            I(p, n) <+ t6 * V(p, n);
        end else begin
            I(p, n) <+ a * V(p, n);
        end
    end
endmodule
"#,
        ),
    ]
}

/// Only what the emitted code calls, with the signatures it calls them by.
const RUNTIME_STUB: &str = concat!(
    r#"
#![allow(dead_code, non_snake_case, unused_parens, unused_variables, unused_mut, unused_imports)]
mod math {
"#,
    include_str!("../../rspice-veriloga-runtime/src/math.rs"),
    r#"
}
pub use math::PortableMath;
fn checked_discrete_value(validity:f64, value:f64) -> Result<f64, &'static str> {
    if validity == 0.0 {
        Err("analog read of discrete input has an X, Z, or non-finite value")
    } else if validity != 1.0 || !value.is_finite() {
        Err("analog discrete input has an invalid value/validity encoding")
    } else {
        Ok(value)
    }
}

pub type Value = f64;
pub const DEFAULT_GMIN: f64 = 1e-12;
pub const THERMAL_VOLTAGE_PER_K: f64 = 1_380_649.0 / 16_021_766_340.0;
mod simparam {
"#,
    include_str!("../../rspice-veriloga-runtime/src/simparam.rs"),
    r#"
}
mod analog_files {
"#,
    include_str!("../../rspice-veriloga-runtime/src/analog_files.rs"),
    r#"
}
pub use analog_files::{AnalogFileOpen, AnalogFileTable};
// Resolve both module trees from the real runtime. ScaledValue uses
// spice_expr's first-NaN rule, and its derivatives use ScaledValue.
#[path = r""#,
    env!("CARGO_MANIFEST_DIR"),
    r#"/../rspice-veriloga-runtime/src"]
mod runtime_sources {
    pub mod analog_effects;
    pub mod spice_expr;
}
use runtime_sources::{analog_effects, spice_expr};
pub use analog_effects::AnalogTaskKind;
use runtime::arithmetic;
pub mod runtime {
    pub use crate::PortableMath;
    pub mod arithmetic {
        mod scalar {
"#,
    include_str!("../../rspice-veriloga-runtime/src/arithmetic/scalar.rs"),
    r#"
        }
        pub use scalar::*;
        mod circular {
"#,
    include_str!("../../rspice-veriloga-runtime/src/arithmetic/circular.rs"),
    r#"
        }
        pub use circular::{IdtModOrigin, IdtModOriginCheckpoint};
        mod scaled {
"#,
    include_str!("../../rspice-veriloga-runtime/src/arithmetic/scaled.rs"),
    r#"
        }
        pub use scaled::ScaledValue;
    }
    mod noise_frequency {
"#,
    include_str!("../../rspice-veriloga-runtime/src/noise_frequency.rs"),
    r#"
    }
    pub mod integer {
"#,
    include_str!("../../rspice-veriloga-runtime/src/integer.rs"),
    r#"
    }
    pub mod array_index {
"#,
    include_str!("../../rspice-veriloga-runtime/src/array_index.rs"),
    r#"
    }
    pub mod ground_reference {
"#,
    include_str!("../../rspice-veriloga-runtime/src/ground_reference.rs"),
    r#"
    }
    pub use ground_reference::{GroundGuardOp, GroundJoin, GroundReference, GroundReferenceGraph, GroundReferenceInputs};
    pub type Value = f64;
    pub use crate::simparam::{GeneratedInstanceEnvironment,GeneratedSimulationParameters,SimulationParameter};
    pub use crate::analog_effects::*;

    mod descriptor {
"#,
    include_str!("../../rspice-veriloga-runtime/src/descriptor.rs"),
    r#"
    }
    pub use descriptor::*;

    mod lanes {
"#,
    include_str!("../../rspice-veriloga-runtime/src/lanes.rs"),
    r#"
    }
    pub use lanes::*;

    mod limexp {
"#,
    include_str!("../../rspice-veriloga-runtime/src/limexp.rs"),
    r#"
    }
    pub use limexp::*;

    mod integration {
"#,
    include_str!("../../rspice-veriloga-runtime/src/integration.rs"),
    r#"
    }
    pub use integration::*;

    mod integration_state {
"#,
    include_str!("../../rspice-veriloga-runtime/src/integration_state.rs"),
    r#"
    }
    pub use integration_state::*;

    mod charge_balance {
"#,
    include_str!("../../rspice-veriloga-runtime/src/charge_balance.rs"),
    r#"
    }
    pub use charge_balance::ChargeBalance;


    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct GeneratedDdtCoefficients {
        pub active: bool,
        pub derivative_scale: Value,
        pub previous_value_scale: Value,
        pub older_value_scale: Value,
        pub previous_derivative_scale: Value,
    }

    impl GeneratedDdtCoefficients {
        pub const fn inactive() -> Self {
            Self {
                active: false,
                derivative_scale: 0.0,
                previous_value_scale: 0.0,
                older_value_scale: 0.0,
                previous_derivative_scale: 0.0,
            }
        }
    }

    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct GeneratedVerilogAPersistentState {
        pub ddt_previous: Vec<Value>,
        pub ddt_older: Vec<Value>,
        pub ddt_derivative_previous: Vec<Value>,
        pub ddt_initialized: Vec<bool>,
        pub idt_previous: Vec<Value>,
        pub idt_older: Vec<Value>,
        pub idt_input_previous: Vec<Value>,
        pub idt_initialized: Vec<bool>,
        pub idtmod: Vec<GeneratedIdtModPersistentState>,
        pub event_variables: Vec<Value>,
        pub limiter_anchor: Vec<Value>,
        pub limiter_initialized: Vec<bool>,
    }

    mod event_control {
"#,
    include_str!("../../rspice-veriloga-runtime/src/event_control.rs"),
    r#"
    }
    pub use event_control::*;
    mod periodic {
"#,
    include_str!("../../rspice-veriloga-runtime/src/periodic.rs"),
    r#"
    }
    pub use periodic::{GeneratedPeriodicFrame, GeneratedPeriodicKind};

    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct GeneratedVerilogARollbackState {
        pub values: Vec<Value>,
        pub flags: Vec<bool>,
        pub idtmod: Vec<GeneratedIdtModState>,
        pub analog_effects: Option<Box<AnalogEffectJournal>>,
    }

    static TASKS_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    static SIMPARAM_OVERRIDE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(f64::NAN.to_bits());
    pub fn set_simparam_override(value: Option<f64>) { SIMPARAM_OVERRIDE.store(value.unwrap_or(f64::NAN).to_bits(), std::sync::atomic::Ordering::SeqCst); }
    static EVALUATION_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    thread_local! {
        static PERIODIC_FRAME: std::cell::Cell<Option<&'static GeneratedPeriodicFrame>> = const { std::cell::Cell::new(None) };
    }
    pub fn install_periodic_frame(frame: Option<&'static GeneratedPeriodicFrame>) { PERIODIC_FRAME.with(|slot| slot.set(frame)); }
    pub fn set_tasks_enabled(enabled: bool) { TASKS_ENABLED.store(enabled, std::sync::atomic::Ordering::SeqCst); }
    pub fn clear_evaluation_error() { EVALUATION_FAILED.store(false, std::sync::atomic::Ordering::SeqCst); }

    static DYNAMIC_OPERATORS_ENABLED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(true);
    static ANALYSIS_INITIAL_STEP: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    static ANALYSIS_FINAL_STEP: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    static ANALYSIS_TRAN: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    static ANALYSIS_STATIC: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    pub fn set_dynamic_operators_enabled(enabled: bool) {
        DYNAMIC_OPERATORS_ENABLED.store(enabled, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn set_analysis_steps(initial_step: bool, final_step: bool) {
        ANALYSIS_INITIAL_STEP.store(initial_step, std::sync::atomic::Ordering::SeqCst);
        ANALYSIS_FINAL_STEP.store(final_step, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn set_event_analysis(transient: bool, static_analysis: bool) {
        ANALYSIS_TRAN.store(transient, std::sync::atomic::Ordering::SeqCst);
        ANALYSIS_STATIC.store(static_analysis, std::sync::atomic::Ordering::SeqCst);
    }

    pub struct GeneratedEvalContext<'a> {
        pub voltages: &'a [Value],
        pub temperature: Value,
    }

    impl GeneratedEvalContext<'_> {
        pub fn analog_loop_aborted(&self, _phase: &'static str, _iterations: usize) -> bool {
            false
        }
        pub fn limiting_enabled(&self) -> bool { true }
        // A probe stands in for a periodic analysis by installing a frame.
        pub fn periodic_frame(&self) -> Option<&GeneratedPeriodicFrame> {
            PERIODIC_FRAME.with(std::cell::Cell::get)
        }
        pub fn node_voltage(&self, node: usize) -> Value {
            self.voltages.get(node).copied().unwrap_or(0.0)
        }
        pub fn branch_current(&self, branch: usize) -> Value {
            self.voltages.get(branch).copied().unwrap_or(0.0)
        }
        pub fn temperature(&self) -> Value {
            self.temperature
        }
        pub fn thermal_voltage(&self) -> Value {
            self.temperature * self.thermal_voltage_per_kelvin()
        }
        pub fn thermal_voltage_per_kelvin(&self) -> Value {
            8.617_333_262e-5
        }
        pub fn analysis(&self, query: &str) -> bool {
            ((query.eq_ignore_ascii_case("ac") || query == "__rspice_scope_ac") && self.temperature == 123.0)
                || ((query.eq_ignore_ascii_case("noise") || query == "__rspice_scope_noise") && self.temperature == 124.0)
                || ((query.eq_ignore_ascii_case("tran") || query == "__rspice_scope_tran")
                    && ANALYSIS_TRAN.load(std::sync::atomic::Ordering::SeqCst))
                || (query.eq_ignore_ascii_case("static") && self.analysis_static())
        }
        pub fn analysis_code(&self) -> u8 {
            if self.analysis("ac") { 1 } else if self.analysis("noise") { 3 } else if self.analysis("tran") { 2 } else { 0 }
        }
        pub fn analysis_initial_step(&self) -> bool {
            self.dynamic_operators_enabled() && ANALYSIS_INITIAL_STEP.load(std::sync::atomic::Ordering::SeqCst)
        }
        pub fn analysis_final_step(&self) -> bool {
            self.dynamic_operators_enabled() && ANALYSIS_FINAL_STEP.load(std::sync::atomic::Ordering::SeqCst)
        }
        pub fn analysis_tran(&self) -> bool {
            ANALYSIS_TRAN.load(std::sync::atomic::Ordering::SeqCst)
        }
        pub fn analysis_static(&self) -> bool {
            ANALYSIS_STATIC.load(std::sync::atomic::Ordering::SeqCst)
        }
        pub fn analysis_smallsig(&self) -> bool {
            self.analysis("ac") || self.analysis("noise")
        }
        pub fn simparam_or(&self, name: &str, fallback: Value) -> Value {
            let value = f64::from_bits(SIMPARAM_OVERRIDE.load(std::sync::atomic::Ordering::SeqCst));
            match name {
                "gmin" => 1e-12, "tnom" => 27.0, "simulatorVersion" => 1.0, "simulatorSubversion" => 0.0,
                "pnjmaxi" if !value.is_nan() => value,
                _ => fallback,
            }
        }
        pub fn has_simparam(&self, name: &str) -> bool {
            !self.simparam_or(name,f64::NAN).is_nan()
        }
        pub fn simparam_required(&self, name: &str) -> Value {
            let value=self.simparam_or(name,f64::NAN);
            if value.is_nan() { EVALUATION_FAILED.store(true,std::sync::atomic::Ordering::SeqCst); }
            value
        }
        pub fn dynamic_operators_enabled(&self) -> bool {
            DYNAMIC_OPERATORS_ENABLED.load(std::sync::atomic::Ordering::SeqCst)
        }
        pub fn integration_operators_enabled(&self) -> bool {
            self.dynamic_operators_enabled() && (!self.analysis_smallsig() || self.analysis_static())
        }
        pub fn report_ddt_candidate_error(&self, _slot: usize, _source: GeneratedDdtCandidateError) { EVALUATION_FAILED.store(true, std::sync::atomic::Ordering::SeqCst); }
        pub fn report_idt_candidate_error(&self, _slot: usize, _source: GeneratedIdtCandidateError) { EVALUATION_FAILED.store(true, std::sync::atomic::Ordering::SeqCst); }
        pub fn report_idtmod_candidate_error(&self, _slot: Option<usize>, _source: GeneratedIdtModCandidateError) { EVALUATION_FAILED.store(true, std::sync::atomic::Ordering::SeqCst); }
        pub fn report_event_control_error(&self, _operator: &'static str, _slot: usize, _source: GeneratedEventControlError) { EVALUATION_FAILED.store(true, std::sync::atomic::Ordering::SeqCst); }
        pub fn analog_tasks_enabled(&self) -> bool { TASKS_ENABLED.load(std::sync::atomic::Ordering::SeqCst) }
        pub fn evaluation_failed(&self) -> bool { EVALUATION_FAILED.load(std::sync::atomic::Ordering::SeqCst) }
        pub fn checked_array_index(&self, raw: f64, len: usize, lower: i64) -> f64 {
            array_index::checked_array_slot(raw,0,len,lower).map(|offset|offset as f64)
                .unwrap_or_else(|_|{EVALUATION_FAILED.store(true,std::sync::atomic::Ordering::SeqCst);f64::NAN})
        }
        pub fn integer_result(&self, result: Result<f64, integer::IntegerRuntimeError>) -> f64 {
            result.unwrap_or_else(|_| { EVALUATION_FAILED.store(true, std::sync::atomic::Ordering::SeqCst); f64::NAN })
        }
        pub fn checked_derivative_value(&self, primal: f64, derivative: f64) -> f64 {
            if primal.is_finite() && derivative.is_finite() { derivative }
            else { EVALUATION_FAILED.store(true, std::sync::atomic::Ordering::SeqCst); f64::NAN }
        }
        pub fn report_small_signal_error(&self, _: &'static str) { EVALUATION_FAILED.store(true,std::sync::atomic::Ordering::SeqCst); }
        pub fn check_noise_evaluation(&self) -> Result<(), GeneratedNoiseEvaluationError> {
            if self.evaluation_failed() { Err(GeneratedNoiseEvaluationError::NonFinite { index:0,quantity:"evaluation",value:f64::NAN }) } else { Ok(()) }
        }
        pub fn report_discontinuity_degree_error(&self) { EVALUATION_FAILED.store(true, std::sync::atomic::Ordering::SeqCst); }
        pub fn report_initialization_error(&self, _slot: usize) { EVALUATION_FAILED.store(true, std::sync::atomic::Ordering::SeqCst); }
        pub fn report_analog_task_error(&self, _site: u32, _source: AnalogEffectError) { EVALUATION_FAILED.store(true, std::sync::atomic::Ordering::SeqCst); }
    }

    #[derive(Default)]
    pub struct GeneratedStamper<'a> {
        pub sink: Option<&'a mut [Value]>,
    }

    impl GeneratedStamper<'_> {
        pub fn non_finite_contribution(&self) -> Option<&'static str> { None }
        pub fn stamp_current_sparse_local<const NODE_COUNT: usize, const BRANCH_COUNT: usize>(
            &mut self,
            _pos: Option<usize>,
            _neg: Option<usize>,
            _value: Value,
            _node_indices: [usize; NODE_COUNT],
            _node_derivatives: [Value; NODE_COUNT],
            _branch_indices: [usize; BRANCH_COUNT],
            _branch_derivatives: [Value; BRANCH_COUNT],
            _scale: Value,
        ) {
            // Extended captures retain a small complete matrix and residual
            // for tests that eliminate private solver unknowns.
            if let Some(sink) = self.sink.as_deref_mut().filter(|sink| sink.len() >= 32) {
                for (row, sign) in [(_pos, 1.0), (_neg, -1.0)] {
                    if let Some(row) = row.filter(|row| *row < 4) {
                        sink[28 + row] += sign * _value * _scale;
                        for (col, derivative) in _node_indices.iter().zip(_node_derivatives) {
                            if *col < 4 { sink[12 + 4 * row + *col] += sign * derivative * _scale; }
                        }
                    }
                }
            }
            if let Some(sink) = self.sink.as_deref_mut()
                && let Some(first) = sink.first_mut()
            {
                *first += _value;
            }
            if let Some(sink) = self.sink.as_deref_mut()
                && let Some(value) = sink.get_mut(9)
            {
                *value += _value;
            }
            if let Some(sink) = self.sink.as_deref_mut() {
                if let Some(value) = sink.get_mut(10) {
                    *value += _node_indices.iter().zip(_node_derivatives).filter(|(node, _)| **node == 0).map(|(_, value)| value).sum::<f64>() * _scale;
                }
                if let Some(value) = sink.get_mut(11) {
                    *value += _node_indices.iter().zip(_node_derivatives).filter(|(node, _)| **node == 1).map(|(_, value)| value).sum::<f64>() * _scale;
                }
            }
        }

        pub fn stamp_branch_current_local(
            &mut self,
            _pos: Option<usize>,
            _neg: Option<usize>,
            _branch: usize,
            _multiplicity: Value,
        ) {
            if let Some(sink) = self.sink.as_deref_mut() {
                if let Some(value) = sink.get_mut(0) { *value -= _multiplicity; }
            }
        }

        pub fn stamp_potential_branch_local(
            &mut self,
            _pos: Option<usize>,
            _neg: Option<usize>,
            _branch: usize,
            _multiplicity: Value,
        ) {
            if let Some(sink) = self.sink.as_deref_mut() {
                if let Some(value) = sink.get_mut(0) { *value += 1.0; }
                if let Some(value) = sink.get_mut(7) { *value += _branch as f64 + 1.0; }
            }
        }

        pub fn stamp_inactive_potential_branch_local(&mut self, _branch: usize) {
            if let Some(sink) = self.sink.as_deref_mut() {
                if let Some(value) = sink.get_mut(1) { *value += 1.0; }
                if let Some(value) = sink.get_mut(8) { *value += _branch as f64 + 1.0; }
            }
        }

        pub fn stamp_potential_sparse_local<const NODE_COUNT: usize, const BRANCH_COUNT: usize>(
            &mut self,
            _branch: usize,
            _value: Value,
            _node_indices: [usize; NODE_COUNT],
            _node_derivatives: [Value; NODE_COUNT],
            _branch_indices: [usize; BRANCH_COUNT],
            _branch_derivatives: [Value; BRANCH_COUNT],
        ) {
            if let Some(sink) = self.sink.as_deref_mut() {
                if let Some(value) = sink.get_mut(2) { *value += _value; }
                if let Some(value) = sink.get_mut(3) {
                    *value += _node_derivatives.first().copied().unwrap_or(0.0);
                }
                if let Some(value) = sink.get_mut(4) {
                    *value += _branch_derivatives.iter().sum::<f64>();
                }
                if let Some(value) = sink.get_mut(5) { *value += _branch as f64 + 1.0; }
                if let Some(value) = sink.get_mut(6) {
                    *value += _branch_indices.iter().map(|index| *index as f64 + 1.0).sum::<f64>();
                }
                if let Some(value) = sink.get_mut(9) {
                    *value += _branch_indices.iter().zip(_branch_derivatives).map(|(index, derivative)| (*index as f64 + 1.0) * derivative).sum::<f64>();
                }
            }
        }
    }

    pub static FREQUENCY_OMEGA: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1.0_f64.to_bits());

    pub struct GeneratedDerivative { node: Option<usize>, value: Value }
    impl GeneratedDerivative {
        pub fn node(node: usize, value: Value) -> Self { Self { node: Some(node), value } }
        pub fn branch(_branch: usize, value: Value) -> Self { Self { node: None, value } }
    }

    #[derive(Default)]
    pub struct GeneratedReactiveStamper<'a> {
        pub sink: Option<&'a mut [Value]>,
    }

    impl GeneratedReactiveStamper<'_> {
        pub fn scaled_frequency_coefficient(&self, ctx: &GeneratedEvalContext<'_>, coefficient: impl Into<arithmetic::ScaledValue>, scale: Value, ddt: u32, idt: u32) -> Option<Value> {
            let omega = f64::from_bits(FREQUENCY_OMEGA.load(std::sync::atomic::Ordering::SeqCst));
            if !omega.is_finite() || omega < 0.0 || (omega == 0.0 && idt > 0) {
                ctx.report_initialization_error(0);
                return None;
            }
            let power = ddt as i32 - idt as i32;
            let factor = arithmetic::ScaledValue::new(omega).powu(power.unsigned_abs());
            let coefficient = coefficient.into();
            let value = if power < 0 { coefficient.divide(factor) } else { coefficient.multiply(factor) }.multiply_binary64(scale);
            Some(if power.rem_euclid(4) >= 2 { -value } else { value })
        }

        pub fn stamp_current_frequency_local<const REAL: bool>(&mut self, _pos: Option<usize>, _neg: Option<usize>, derivative: GeneratedDerivative) {
            let offset = if REAL { 3 } else { 0 };
            if let Some(sink) = self.sink.as_deref_mut() {
                if derivative.node == Some(0) {
                    if let Some(value) = sink.get_mut(offset) { *value += derivative.value; }
                } else if derivative.node.is_none() {
                    if let Some(value) = sink.get_mut(offset + 1) { *value += derivative.value; }
                }
                if derivative.node.is_some() {
                    if let Some(value) = sink.get_mut(offset + 2) { *value += derivative.value.abs(); }
                }
            }
        }

        pub fn stamp_potential_frequency_local<const REAL: bool>(&mut self, _branch: usize, derivative: GeneratedDerivative) {
            self.stamp_current_frequency_local::<REAL>(None, None, derivative);
        }

        pub fn stamp_current_reactive_indexed_dense_local(
            &mut self,
            _pos: Option<usize>,
            _neg: Option<usize>,
            _nodes: &[usize],
            _node_derivatives: &[Value],
            _branches: &[usize],
            _branch_derivatives: &[Value],
            _scale: Value,
        ) {
            // The production dense stamper converts capacitance to susceptance.
            let _scale = _scale * f64::from_bits(FREQUENCY_OMEGA.load(std::sync::atomic::Ordering::SeqCst));
            if let Some(sink) = self.sink.as_deref_mut() {
                if let Some(value) = sink.get_mut(0) {
                    *value += _node_derivatives.first().copied().unwrap_or(0.0) * _scale;
                }
                if let Some(value) = sink.get_mut(1) {
                    *value += _branch_derivatives.iter().sum::<f64>() * _scale;
                }
                if let Some(value) = sink.get_mut(2) {
                    *value += _node_derivatives.iter().map(|entry| entry.abs()).sum::<f64>() * _scale;
                }
            }
        }

        pub fn stamp_potential_reactive_indexed_dense_local(
            &mut self,
            _branch: usize,
            _nodes: &[usize],
            _node_derivatives: &[Value],
            _branches: &[usize],
            _branch_derivatives: &[Value],
        ) {
            if let Some(sink) = self.sink.as_deref_mut() {
                if let Some(value) = sink.get_mut(0) { *value += _branch as f64 + 1.0; }
                if let Some(value) = sink.get_mut(1) {
                    *value += _node_derivatives.first().copied().unwrap_or(0.0);
                }
                if let Some(value) = sink.get_mut(2) {
                    *value += _branch_derivatives.iter().sum::<f64>();
                }
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum GeneratedNoiseKind {
        White,
        Flicker,
        Table,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct GeneratedNoiseEndpoint {
        pub local_node: Option<usize>,
        pub name: &'static str,
        pub is_internal: bool,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct GeneratedNoiseDescriptor {
        pub mechanism: &'static str,
        pub label: Option<&'static str>,
        pub kind: GeneratedNoiseKind,
        pub equation: usize,
        pub is_current: bool,
        pub branch_ordinal: Option<usize>,
        pub pos: GeneratedNoiseEndpoint,
        pub neg: GeneratedNoiseEndpoint,
        pub table_len: usize,
        pub table_log_interp: bool,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct GeneratedNoiseProcessDescriptor {
        pub process_id: usize,
        pub mechanism: &'static str,
        pub label: Option<&'static str>,
        pub kind: GeneratedNoiseKind,
        pub table_len: usize,
        pub table_log_interp: bool,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct GeneratedNoiseInjectionDescriptor {
        pub process_id: usize,
        pub equation: usize,
        pub is_current: bool,
        pub branch_ordinal: Option<usize>,
        pub pos: GeneratedNoiseEndpoint,
        pub neg: GeneratedNoiseEndpoint,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Default)]
    pub struct GeneratedNoiseComplex { pub re: Value, pub im: Value }
    impl GeneratedNoiseComplex {
        pub fn scaled_transfer(real: Value, reactive: Value, frequency_hz: Value, scale: Value) -> Self {
            let omega=core::f64::consts::TAU*frequency_hz;
            let ordinary=(omega*reactive)*scale;
            let im=if omega.is_normal() && ordinary.is_normal() { ordinary }
                else { ((reactive*scale)*frequency_hz)*core::f64::consts::TAU };
            Self { re: real*scale, im }
        }
        pub fn is_finite(self) -> bool { self.re.is_finite() && self.im.is_finite() }
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct GeneratedNoiseInjectionEvaluation {
        pub descriptor: usize,
        pub gain: GeneratedNoiseComplex,
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct GeneratedNoiseProcessEvaluationRef<'a> {
        pub active: bool,
        pub psd: Value,
        pub exponent: Option<Value>,
        pub table_operands: &'a [Value],
        pub injections: &'a [GeneratedNoiseInjectionEvaluation],
    }

    pub trait GeneratedNoiseProcessVisitor {
        fn visit_process(&mut self, index: usize, evaluation: GeneratedNoiseProcessEvaluationRef<'_>) -> bool;
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct GeneratedNoiseEvaluation {
        pub active: bool,
        pub psd: Value,
        pub exponent: Option<Value>,
        pub table_operands: Vec<Value>,
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct GeneratedNoiseEvaluationRef<'a> {
        pub active: bool,
        pub psd: Value,
        pub exponent: Option<Value>,
        pub table_operands: &'a [Value],
    }

    pub trait GeneratedNoiseVisitor {
        fn visit(&mut self, index: usize, evaluation: GeneratedNoiseEvaluationRef<'_>) -> bool;
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum GeneratedNoiseEvaluationError {
        UninitializedAnalogState,
        SourceIndexOutOfRange { index: usize, count: usize },
        NonFinite { index: usize, quantity: &'static str, value: Value },
        NegativePower { index: usize, value: Value },
        InvalidMultiplicity { value: Value },
        InvalidFrequency { value: Value },
        NonFiniteGain { process: usize, injection: usize, re: Value, im: Value },
    }
}
"#
);

#[test]
fn generated_discontinuity_in_children_preserves_both_hints() {
    let source = r#"
module leaf(p,n);
 inout p,n; electrical p,n;
 parameter real degree=0;
 analog begin
  if(V(p,n)>0.0) $discontinuity(degree);
  I(p,n)<+V(p,n)*1e-3;
 end
endmodule
module top(p,n);
 inout p,n; electrical p,n;
 leaf #(.degree(1)) transient_hint(p,n);
 leaf #(.degree(-1)) newton_hint(p,n);
endmodule
"#;
    let (state, stamp, noise) =
        generated_parts_selected(source, "hierarchical discontinuity", Some("top"));
    run_generated_main(
        "hierarchical discontinuity",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0,1]);
instance.finalize_parameters().unwrap();
for voltage in [1.0,-1.0,1.0] {
 let voltages=[voltage,0.0];
 let ctx=runtime::GeneratedEvalContext { voltages:&voltages,temperature:300.0 };
 instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
 assert!(!ctx.evaluation_failed());
 assert_eq!(instance.discontinuity_rising(),voltage>0.0);
 assert_eq!(instance.limiter_converged(),voltage<0.0);
 instance.validate_advance_state().unwrap();
 instance.apply_validated_advance_state();
}
"#,
    )
    .unwrap_or_else(|error| panic!("{error}"));
}

#[test]
fn generated_indirect_tolerances_follow_parameter_updates_and_activation() {
    let (state, stamp, noise) = generated_parts(
        "module tolerance(p); inout p; electrical p;
        parameter real tolerance=2e-9; parameter integer enabled=1;
        analog if(enabled) V(p): ddt(V(p),tolerance*2)==I(p); endmodule",
        "indirect tolerances",
    );
    run_generated_main(
        "indirect tolerances",
        &state,
        &stamp,
        &noise,
        r#"
let mut instance=device::state::Instance::new(&[0]);
instance.set_branch_indices(&[1]);
let ctx=runtime::GeneratedEvalContext {voltages:&[0.0,0.0],temperature:300.15};
for (value,enabled,expected) in [(3e-9,1.0,6e-9),(8e-9,0.0,1e-12),(0.0,1.0,0.0)] {
    instance.set_parameter("tolerance",value).unwrap();
    instance.set_parameter("enabled",enabled).unwrap();
    instance.stamp(&ctx,&mut runtime::GeneratedStamper::default());
    let mut values=Vec::new();
    instance.visit_equation_abstols(7, 1e-12, |row,tol|values.push((row,tol)));
    assert_eq!(values,[(8,expected)],"branch ordinal 1 follows seven solver nodes");
    assert!(!ctx.evaluation_failed());
}
assert!(instance.set_parameter("tolerance",-1.0).unwrap_err().contains("absolute tolerance"));
instance.visit_equation_abstols(7, 1e-12, |_,tol|assert_eq!(tol,0.0));
assert!(instance.set_parameter("tolerance",f64::MAX).is_err());
instance.set_parameter("tolerance",1e-9).unwrap();
instance.visit_equation_abstols(7, 1e-12, |_,tol|assert_eq!(tol,2e-9));
"#,
    )
    .unwrap_or_else(|report| panic!("{report}"));
}

#[test]
fn generated_constant_given_guards_assignments_transactionally() {
    let compiler = VerilogACompiler::default();
    let original = compiler
        .compile_runtime(
            r#"
module constant_given(p);
 inout p; electrical p;
 parameter real INPUT=5.0;
 aliasparam USER=INPUT;
 parameter [7:0] CODE=$param_given(USER)?9:3;
 parameter real LEVEL=CODE+0.0;
 analog I(p)<+LEVEL;
endmodule
"#,
            None,
        )
        .unwrap();
    for supplied in [false, true] {
        let report = if supplied {
            compiler
                .specialize_mixed_runtime_typed(
                    &original.canonical_ir,
                    &[("USER", rspice_veriloga::ScalarParameterValue::Real(5.0))],
                    &rspice_veriloga::NoPipelineControl,
                )
                .unwrap()
        } else {
            original.clone()
        };
        let generated = canonical::generate_device(&report.canonical_ir, &options()).unwrap();
        let file = |name| {
            generated
                .files
                .iter()
                .find(|file| file.relative_path == name)
                .unwrap()
                .contents
                .as_str()
        };
        let body = format!(
            r#"
let mut instance=device::state::Instance::new(&[0]);
instance.finalize_parameters().unwrap();
instance.validate_parameters().unwrap();
assert_eq!(instance.param_given[0],{supplied});
assert_eq!(instance.params.values[1],{level}.0);
let before=instance.params.clone();
let given=instance.param_given.clone();
let changed=instance.set_parameter("USER",5.0);
if {supplied} {{
    changed.unwrap();
    instance.set_parameter("INPUT",8.0).unwrap();
    instance.finalize_parameters().unwrap();
    assert_eq!(instance.params.values[1],9.0);
}} else {{
    assert!(changed.unwrap_err().contains("specialize the source"));
    assert_eq!(instance.params.values,before.values);
    assert_eq!(instance.param_given,given);
}}
"#,
            level = if supplied { 9 } else { 3 }
        );
        run_generated_main(
            &format!("constant given {supplied}"),
            file("state.rs"),
            file("stamp.rs"),
            file("noise.rs"),
            &body,
        )
        .unwrap();
    }
}

#[test]
fn generated_array_shape_guards_preserve_valid_numeric_assignments() {
    let compiler = VerilogACompiler::default();
    let original = compiler
        .compile_runtime(
            r#"
module array_leaf(p);
 inout p; electrical p;
 parameter integer N=2;
 real cells[0:N-1];
 analog begin cells[N-1]=N; I(p)<+cells[N-1]; end
endmodule
module shaped(p);
 inout p; electrical p;
 parameter integer N=2;
 aliasparam SIZE=N;
 array_leaf #(.N(N)) child(p);
endmodule
"#,
            Some("shaped"),
        )
        .unwrap();
    for n in [2, 5] {
        let report = if n == 2 {
            original.clone()
        } else {
            compiler
                .specialize_mixed_runtime_typed(
                    &original.canonical_ir,
                    &[("SIZE", rspice_veriloga::ScalarParameterValue::Integer(n))],
                    &rspice_veriloga::NoPipelineControl,
                )
                .unwrap()
        };
        let generated = canonical::generate_device(&report.canonical_ir, &options()).unwrap();
        let file = |name| {
            generated
                .files
                .iter()
                .find(|file| file.relative_path == name)
                .unwrap()
                .contents
                .as_str()
        };
        let body = format!(
            r#"
let mut instance=device::state::Instance::new(&[0]);
instance.finalize_parameters().unwrap();
instance.set_parameter("SIZE",{n}.0).unwrap();
let before=instance.params.clone();
let given=instance.param_given.clone();
let error=instance.set_parameter("SIZE",99.0).unwrap_err();
assert!(error.contains("specialize the source"));
assert_eq!(instance.params.values,before.values);
assert_eq!(instance.param_given,given);
instance.validate_parameters().unwrap();
"#
        );
        run_generated_main(
            &format!("array shape guard {n}"),
            file("state.rs"),
            file("stamp.rs"),
            file("noise.rs"),
            &body,
        )
        .unwrap();
    }
}

/// The generator decides once per model whether harmonic balance can sample
/// its residual, and states the reason when it cannot: an operator with state
/// in time, `$abstime`, or a variable the next evaluation reads back after
/// the body assigned it. A variable an event body writes but the body
/// recomputes before every read is not history, nor is one only the initial
/// step sets from parameters, which harmonic balance evaluates once, nor one
/// assigned under every test that guards its reads: a parameter test however
/// many merges decide it, or a bias test one evaluation repeats on the same
/// values in a body without loops. A `ddt` that is not the
/// derivative of a contributed charge, and every `idt`, is a site harmonic
/// balance carries as an unknown of its own, listed in site order; one only a
/// bias-dependent branch reads is still evaluated on every sample.
#[test]
fn generated_models_state_whether_harmonic_balance_can_sample_them() {
    for (index, declarations, body, expected, sites) in [
        (0, "", "I(p,n) <+ V(p,n)/1k + ddt(1p*V(p,n));", None, ""),
        (
            1,
            "real g;",
            "@(initial_step) g = 1.0; g = 2.0e-3; I(p,n) <+ g*V(p,n);",
            None,
            "",
        ),
        (
            2,
            "real x;",
            "I(p,n) <+ x*V(p,n); x = V(p,n);",
            Some(
                "`x` is read before it is assigned on a path its parameters do not rule out, so \
                 it keeps its value from the last accepted time point, which no \
                 harmonic-balance spectrum carries",
            ),
            "",
        ),
        (
            3,
            "real g;",
            "@(initial_step) g = 1.0e-3; I(p,n) <+ g*V(p,n);",
            None,
            "",
        ),
        (
            4,
            "",
            "I(p,n) <+ idtmod(V(p,n), 0.0, 1.0);",
            Some(
                "it uses `idtmod`, whose integral wraps at its modulus, which is state outside \
                 the waveform's spectrum",
            ),
            "",
        ),
        (5, "", "I(p,n) <+ idt(V(p,n), 0.0);", None, "Integral"),
        (
            6,
            "",
            "I(p,n) <+ V(p,n) + 1.0e-3*last_crossing(V(p,n), 1);",
            Some(
                "it uses `last_crossing`, which schedules events in time that a harmonic-balance \
                 spectrum does not carry; transient analysis runs it",
            ),
            "",
        ),
        (
            8,
            "",
            "I(p,n) <+ V(p,n)*$abstime;",
            Some("it reads `$abstime`"),
            "",
        ),
        (9, "", "I(p,n) <+ V(p,n)*ddt(V(p,n));", None, "Derivative"),
        (
            10,
            "",
            "if (ddt(V(p,n)) > 0) I(p,n) <+ V(p,n); else I(p,n) <+ 2.0*V(p,n);",
            None,
            "Derivative",
        ),
        (
            11,
            "",
            "I(p,n) <+ V(p,n)*ddt(V(p,n)) + idt(V(p,n), 0.0);",
            None,
            "Derivative, Integral",
        ),
        (
            12,
            "real d;",
            "d = V(p,n)*ddt(V(p,n)); if (V(p,n) > 0) I(p,n) <+ d;",
            None,
            "Derivative",
        ),
        // Assigned under one parameter test and read under a narrower one,
        // through ten clips of the parameter, each a merge of the one before.
        (
            13,
            "parameter real a = 2; real a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, m;",
            "a1 = a; if (a1 < 0) a1 = 0; \
             a2 = a1; if (a2 < 0) a2 = 0; a3 = a2; if (a3 < 0) a3 = 0; \
             a4 = a3; if (a4 < 0) a4 = 0; a5 = a4; if (a5 < 0) a5 = 0; \
             a6 = a5; if (a6 < 0) a6 = 0; a7 = a6; if (a7 < 0) a7 = 0; \
             a8 = a7; if (a8 < 0) a8 = 0; a9 = a8; if (a9 < 0) a9 = 0; \
             a10 = a9; if (a10 < 0) a10 = 0; \
             if (a10 > 0) m = exp(V(p,n)); \
             if (a10 > 1) I(p,n) <+ 1e-3*m; else I(p,n) <+ V(p,n);",
            None,
            "",
        ),
        // Assigned and read under one bias test of the same values (BSIM-CMG
        // 107's `T3`): one evaluation takes both branches alike.
        (
            14,
            "real t;",
            "if (V(p,n) > 0.1) t = V(p,n)*V(p,n); \
             if (V(p,n) > 0.1) I(p,n) <+ t; else I(p,n) <+ V(p,n);",
            None,
            "",
        ),
        // The same test of a different value decides nothing about the first.
        (
            15,
            "real t, x;",
            "x = V(p,n); if (x > 0.1) t = x*x; x = V(p,n) - 0.2; \
             if (x > 0.1) I(p,n) <+ t; else I(p,n) <+ V(p,n);",
            Some("`t` is read before it is assigned on a path its parameters do not rule out"),
            "",
        ),
        // A body with a loop computes a value more than once an evaluation,
        // so no two of its tests are taken alike.
        (
            16,
            "parameter integer count = 2; integer i; real s, t;",
            "s = 0.0; for (i = 0; i < count; i = i + 1) s = s + V(p,n); \
             if (V(p,n) > 0.1) t = V(p,n)*V(p,n); \
             if (V(p,n) > 0.1) I(p,n) <+ t + 1e-3*s; else I(p,n) <+ V(p,n);",
            Some("`t` is read before it is assigned on a path its parameters do not rule out"),
            "",
        ),
        // Short-circuit lowering joins numeric constants and predicates.
        // A loop elsewhere in a model must not hide the parameter choice
        // that enables the common setup for three junction components.
        (
            17,
            "parameter real a=2,b=3,c=4; parameter integer niter=2; integer j; real x,s;",
            "s=0; for (j=0; j<niter; j=j+1) s=s+V(p,n); I(p,n)<+s; \
             if (!(a==0.0 && b==0.0 && c==0.0)) x=V(p,n); \
             if (a!=0.0) I(p,n)<+x; if (b!=0.0) I(p,n)<+x; if (c!=0.0) I(p,n)<+x; \
             x=V(p,n)*V(p,n); I(p,n)<+x;",
            None,
            "",
        ),
        // The first comparison reads x when the parameter disables this
        // branch. Then neither the clip nor any other assignment can run.
        (
            18,
            "parameter integer mode=1; parameter real v=1; real x;",
            "if (mode!=0) x=v; if (x<0.2 && mode!=0) x=0.2; \
             if (x>1.2 && mode!=0) x=1.2; if (mode!=0) I(p,n)<+x;",
            None,
            "",
        ),
        // Reversing the parameter test allows the clip to update a kept
        // value with the signal, even while the setup is disabled.
        (
            19,
            "parameter integer mode=1; real x;",
            "if (mode!=0) x=1; if (x<0.2 && mode==0) x=V(p,n); I(p,n)<+x;",
            Some("`x` is read before it is assigned on a path its parameters do not rule out"),
            "",
        ),
        // Setting the last operand alone must also enable the assignment.
        (
            20,
            "parameter integer a=0,b=0,c=1; real x;",
            "if (a!=0 || b!=0 || c!=0) x=V(p,n); if (c!=0) I(p,n)<+x; x=-V(p,n); I(p,n)<+x;",
            None,
            "",
        ),
        (
            21,
            "parameter integer a=0,b=0; real x;",
            "if (a!=0 && (b!=0 || V(p,n)>0)) x=V(p,n); if (a!=0) I(p,n)<+x;",
            Some("`x` is read before it is assigned on a path its parameters do not rule out"),
            "",
        ),
    ] {
        let source = format!(
            "module hb_admission(p,n); inout p,n; electrical p,n; {declarations} analog begin \
             {body} end endmodule"
        );
        let name = format!("harmonic-balance admission {index}");
        let (state, _, _) = generated_parts(&source, &name);
        let refusal = state
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("pub const HB_REFUSAL: Option<&'static str> = ")
            })
            .unwrap_or_else(|| panic!("{name}: no HB_REFUSAL was generated"));
        let admissible = state
            .lines()
            .find_map(|line| line.trim().strip_prefix("pub const HB_ADMISSIBLE: bool = "))
            .unwrap_or_else(|| panic!("{name}: no HB_ADMISSIBLE was generated"));
        let carried = state
            .lines()
            .find_map(|line| line.trim().strip_prefix("pub const HB_PERIODIC_SITES: "))
            .unwrap_or_else(|| panic!("{name}: no HB_PERIODIC_SITES was generated"));
        let carried: Vec<&str> = carried
            .split("GeneratedPeriodicKind::")
            .skip(1)
            .filter_map(|kind| kind.split(|c: char| !c.is_alphanumeric()).next())
            .collect();
        assert_eq!(carried.join(", "), sites, "{name}: {body}");
        match expected {
            None => {
                assert_eq!(refusal, "None;", "{name}: {body}");
                assert_eq!(admissible, "true;", "{name}: {body}");
            }
            Some(reason) => {
                assert!(
                    refusal.starts_with("Some(\"") && refusal.contains(reason),
                    "{name}: {body}: expected a refusal naming `{reason}`, got {refusal}"
                );
                assert_eq!(admissible, "false;", "{name}: {body}");
            }
        }
    }
}
