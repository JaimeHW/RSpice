//! One canonical operator site owns one runtime state record.
//!
//! The bytecode generator allocated a scalar-state slot at every *emission* of
//! an integration operator, and it compiles one source operator more than once:
//! `I(p,n) <+ V(p,n)*ddt(V(p,n))` puts a `ddt` in the contribution's value
//! program and, by the product rule, a second one in its resistive derivative.
//! The compiler now rewrites those slots into the canonical per-site numbering
//! before either runtime sees the model.
//!
//! These tests run unchanged in both runtime configurations. Without
//! `feature = "native"` the device interprets the renumbered bytecode; with it,
//! the device is a JIT image compiled from the same model, and neither
//! constructs at all if the numbering is inconsistent. Both are asserted
//! against the *same* exact expectations — the un-renumbered twin's trajectory,
//! bit for bit — so a route that disagreed with the other would have to
//! disagree with its own twin first.

use std::sync::Arc;

use rspice_veriloga::canonical_ir::{
    CanonicalIrArtifact, CanonicalStateFamily, CanonicalStateLayout,
};
use rspice_veriloga::codegen::{AssignmentStep, BytecodeProgram, CompiledModel, Instruction};
use rspice_veriloga::device::VerilogADevice;
use rspice_veriloga::{CompilerOptions, PipelinePhase, VerilogACompiler};

/// A `ddt` the generator compiles twice: once in the contribution's value and
/// once in the derivative the product rule leaves it in.
const TWICE_EMITTED_DDT: &str = r#"
`include "disciplines.vams"
module renumbered_ddt(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ V(p, n) * ddt(V(p, n));
endmodule
"#;

/// Compile through the entry the engine's `.VERILOGA` cache reads, which is
/// where the renumbering attaches.
fn compile_runtime_pair(source: &str, stem: &str) -> (CompiledModel, CanonicalIrArtifact) {
    let directory = std::env::temp_dir().join(format!("rspice-state-renumbering-{stem}"));
    std::fs::create_dir_all(&directory).expect("scratch directory");
    let path = directory.join(format!("{stem}.va"));
    std::fs::write(&path, source).expect("write scratch source");
    let compiled = VerilogACompiler::new(CompilerOptions::default())
        .compile_file_runtime_with_metadata_and_control(
            &path,
            None,
            &rspice_veriloga::NoPipelineControl,
        )
        .expect("runtime compilation succeeds");
    let _ = std::fs::remove_file(&path);
    let phases: Vec<_> = compiled
        .metrics
        .phases
        .iter()
        .map(|timing| timing.phase)
        .collect();
    assert!(phases.ends_with(&[
        PipelinePhase::StateRenumbering,
        PipelinePhase::ObservedCfgLowering,
        PipelinePhase::RowChargePlanning,
        PipelinePhase::RowChargeIntegration,
        PipelinePhase::RuntimeModelFinalization,
    ]));
    assert_eq!(
        phases
            .iter()
            .filter(|phase| **phase == PipelinePhase::ObservedCfgLowering)
            .count(),
        1,
    );
    (compiled.model, compiled.canonical_ir)
}

/// Every integration-family slot the model addresses, in the order the walk
/// meets them.
///
/// Deliberately written against the public model rather than reusing the
/// compiler's own traversal: a test that asked the renumbering which slots
/// exist would agree with it by construction.
fn integration_slots(model: &CompiledModel) -> Vec<usize> {
    fn from_program(program: &BytecodeProgram, out: &mut Vec<usize>) {
        for instruction in &program.instructions {
            match instruction {
                Instruction::DdtState(slot)
                | Instruction::IdtState(slot)
                | Instruction::IdtModState(slot)
                | Instruction::LimitState(slot)
                | Instruction::NamedLimiterPrevious(slot)
                | Instruction::NamedLimiterStore(slot) => out.push(*slot),
                _ => {}
            }
        }
    }

    fn from_steps(steps: &[AssignmentStep], out: &mut Vec<usize>) {
        for step in steps {
            match step {
                AssignmentStep::Initialization { body, .. } => from_steps(body, out),
                AssignmentStep::Task(task) => {
                    for program in task.expressions() {
                        from_program(program, out);
                    }
                }
                AssignmentStep::Assign(assignment) => from_program(&assignment.program, out),
                AssignmentStep::AssignIndexed { index, value, .. } => {
                    from_program(value, out);
                    from_program(index, out);
                }
                AssignmentStep::Loop { condition, body } => {
                    from_program(condition, out);
                    from_steps(body, out);
                }
            }
        }
    }

    let mut slots = Vec::new();
    for parameter in &model.parameters {
        for program in parameter
            .default_program
            .iter()
            .chain(parameter.min_program.iter())
            .chain(parameter.max_program.iter())
            .chain(parameter.exclude_programs.iter())
        {
            from_program(program, &mut slots);
        }
    }
    from_steps(&model.assignment_steps, &mut slots);
    from_steps(&model.noise_assignment_steps, &mut slots);
    for stamp in &model.stamp_programs {
        from_program(&stamp.value_program, &mut slots);
        if let Some(condition) = &stamp.static_condition {
            from_program(condition, &mut slots);
        }
        for entry in stamp
            .jacobian_programs
            .iter()
            .chain(stamp.reactive_jacobians.iter())
        {
            from_program(&entry.program, &mut slots);
        }
    }
    for source in &model.noise_sources {
        from_program(&source.psd_program, &mut slots);
        if let Some(program) = &source.exponent_program {
            from_program(program, &mut slots);
        }
        for injection in &source.injections {
            from_program(&injection.gain_program, &mut slots);
        }
    }
    slots
}

fn distinct(slots: &[usize]) -> Vec<usize> {
    let mut unique = slots.to_vec();
    unique.sort_unstable();
    unique.dedup();
    unique
}

#[test]
fn unrolled_nested_filters_have_independent_histories() {
    use CanonicalStateFamily::*;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    for (family, call, count) in [
        (
            TransitionFilter,
            "transition(transition(V(p)+i,0,1),0,1)",
            6,
        ),
        (
            DelayBuffer,
            "absdelay(absdelay(V(p)+i,0.25,0.5),0.25,0.5)",
            6,
        ),
        (SlewFilter, "slew(slew(V(p)+i,1,-1),1,-1)", 6),
        (
            ZiFilter,
            "zi_nd(zi_nd(V(p)+i,'{1},'{1},1,0.1,0),'{1},'{1},1,0.1,0)",
            6,
        ),
        (
            LaplaceFilter,
            "laplace_nd(laplace_nd(V(p)+i,'{1},'{1,1}),'{1},'{1,1})",
            6,
        ),
        (
            TransitionFilter,
            "last_crossing(transition(V(p)+i,0,1),1)",
            3,
        ),
    ] {
        let source = format!(
            "module nested(p); inout p; electrical p; genvar i;
             analog for(i=0; i<3; i=i+1) I(p)<+{call}; endmodule"
        );
        let report = compiler
            .compile_runtime(&source, None)
            .unwrap_or_else(|e| panic!("{call}: {e}"));
        let sites = CanonicalStateLayout::from_hir(&report.canonical_ir.hir);
        assert_eq!(sites.family_len(family), count, "{call}");
    }
}

#[test]
fn unrolled_indexed_writes_keep_each_filter_history() {
    use CanonicalStateFamily::*;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    for (family, call) in [
        (TransitionFilter, "transition(V(p)+i,0,1)"),
        (DelayBuffer, "absdelay(V(p)+i,0.25,0.5)"),
        (SlewFilter, "slew(V(p)+i,1,-1)"),
        (ZiFilter, "zi_nd(V(p)+i,'{1},'{1},1,0.1,0)"),
        (LaplaceFilter, "laplace_nd(V(p)+i,'{1},'{1,1})"),
    ] {
        let source = format!(
            "module writes(p); inout p; electrical p; genvar i; real a[0:1];
             analog begin
               a[0]=0; a[1]=0;
               for(i=0;i<2;i=i+1) a[({call})>0.5]=i+1;
               I(p)<+a[0]+2*a[1];
             end endmodule"
        );
        let report = compiler
            .compile_runtime(&source, None)
            .unwrap_or_else(|e| panic!("{call}: {e}"));
        let sites = CanonicalStateLayout::from_hir(&report.canonical_ir.hir);
        assert_eq!(sites.family_len(family), 2, "{call}");
    }
}

#[test]
fn indexed_write_pairs_the_index_before_the_value_in_canonical_order() {
    let source = "module indexed(p); inout p; electrical p; real a[0:1];
        analog begin
          a[0]=0; a[1]=0;
          a[transition(V(p),0,1,1,0.125)>0.5]=transition(2*V(p),0,2,2,0.25);
          I(p)<+a[0]+2*a[1];
        end endmodule";
    let report = VerilogACompiler::new(CompilerOptions::default())
        .compile_runtime(source, None)
        .unwrap();
    assert_eq!(
        report.model.transition_tolerances,
        [Some(0.125), Some(0.25)]
    );
    let mut device = VerilogADevice::try_new_with_canonical_ir(
        "X",
        Arc::new(report.model),
        &report.canonical_ir,
        &[1],
    )
    .unwrap();
    assert_eq!(device.is_using_native(), cfg!(feature = "native"));
    device.set_analysis_type(2);
    // The index reaches the threshold at 1.5 s. Only the following
    // samples go to a[1] and acquire its factor of two.
    for (t, input, expected) in [
        (0., 0., 0.),
        (1., 1., 0.),
        (1.5, 1., 0.5),
        (2., 1., 2.),
        (3., 1., 4.),
    ] {
        device.set_time(t);
        device.update_voltages(&[input]);
        assert_eq!(device.try_evaluate().unwrap()[0], expected, "at {t}");
        device.try_advance_state().unwrap();
    }
}

#[test]
fn one_canonical_site_owns_one_integration_slot() {
    let (model, artifact) = compile_runtime_pair(TWICE_EMITTED_DDT, "one-site");
    let emitted = integration_slots(&model);
    let unique = distinct(&emitted);
    let sites =
        CanonicalStateLayout::from_hir(&artifact.hir).family_len(CanonicalStateFamily::Integration);

    assert_eq!(
        sites, 1,
        "the fixture is one `ddt` site; the canonical layout numbers {sites}"
    );
    assert!(
        emitted.len() > unique.len(),
        "the fixture must emit the same site more than once or it proves nothing: emitted \
         {emitted:?}"
    );
    assert_eq!(
        unique,
        vec![0],
        "every emission of the one `ddt` site must address slot 0; emitted {emitted:?}"
    );
}

/// The renumbering rewrites indices, not physics.
///
/// The same source compiled the two ways — through the runtime entry, which
/// renumbers, and through the bytecode-only entry, which does not — must
/// integrate the identical history. The comparison is on raw bits: an
/// integration that had picked up a different record would not be off by a
/// tolerance, it would be off by a whole step's worth of history.
#[test]
fn renumbering_leaves_the_integrated_history_unchanged() {
    let (renumbered, artifact) = compile_runtime_pair(TWICE_EMITTED_DDT, "history");
    let emitted = VerilogACompiler::new(CompilerOptions::default())
        .compile(TWICE_EMITTED_DDT)
        .expect("bytecode-only compilation succeeds");

    assert_eq!(
        integration_slots(&renumbered),
        integration_slots(&emitted),
        "primal and derivative references must share one slot before renumbering too"
    );

    let renumbered_trajectory = ramp(&renumbered, &artifact);
    let emitted_trajectory = ramp(&emitted, &artifact);

    assert_eq!(
        renumbered_trajectory
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>(),
        emitted_trajectory
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>(),
        "renumbered {renumbered_trajectory:?} vs emitted {emitted_trajectory:?}"
    );
    // The ramp is uniform, so `ddt(V)` is exactly `RAMP_VOLTS / TIMESTEP` at
    // every accepted step and the stamped current is exactly `V` times that.
    // Both are powers of two here, so the expectation is exact in binary
    // floating point and identical for every backend: this is the assertion
    // that makes the VM run and the JIT run of this file comparable to each
    // other rather than only to their own twins.
    let expected = (0..RAMP_STEPS)
        .map(|step| f64::from(step) * RAMP_VOLTS * (RAMP_VOLTS / TIMESTEP))
        .collect::<Vec<_>>();
    assert_eq!(
        renumbered_trajectory
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>(),
        expected
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>(),
        "trajectory {renumbered_trajectory:?} is not the exact ramp {expected:?}"
    );
}

const TIMESTEP: f64 = 0.5;
const RAMP_VOLTS: f64 = 1.0;
const RAMP_STEPS: u32 = 5;

/// Drive one device through a uniform voltage ramp, one accepted step per
/// point.
fn ramp(model: &CompiledModel, artifact: &CanonicalIrArtifact) -> Vec<f64> {
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("A1", Arc::new(model.clone()), artifact, &[1, 0])
            .expect("device constructs");
    device.set_analysis_type(2);
    device.set_timestep(TIMESTEP);

    let mut trajectory = Vec::new();
    for step in 0..RAMP_STEPS {
        device.set_time(f64::from(step) * TIMESTEP);
        device.update_voltages(&[f64::from(step) * RAMP_VOLTS]);
        let stamped = device.try_evaluate().expect("evaluation succeeds");
        trajectory.push(stamped[0]);
        device.advance_state();
    }
    trajectory
}
