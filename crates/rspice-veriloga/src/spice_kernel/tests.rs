use super::*;

/// A kernel that calls `call` on parameters `0..arity` and writes output 0.
pub(crate) fn single_call_kernel(call: SpiceCall) -> Kernel {
    let mut builder = KernelBuilder::new();
    let operands = (0..call.arity())
        .map(|index| builder.input(Input::Parameter(index)))
        .collect::<Vec<_>>();
    let value = builder.call(call, &operands);
    builder.output(0, value);
    builder.finish().expect("build a one-call kernel")
}

#[test]
fn a_call_takes_only_the_operand_counts_its_function_does() {
    assert!(SpiceCall::new(SpiceFunction::Op(SpiceOp::Sin), 2).is_none());
    assert!(SpiceCall::new(SpiceFunction::Scaled(ScaledOp::Mul), 3).is_none());
    assert!(SpiceCall::new(SpiceFunction::Waveform(SpiceWaveform::Sin), 3).is_none());
    assert!(SpiceCall::new(SpiceFunction::Waveform(SpiceWaveform::Sin), 4).is_some());
    assert!(SpiceCall::new(SpiceFunction::Waveform(SpiceWaveform::Pulse), 9).is_none());
    assert!(SpiceCall::new(SpiceFunction::Waveform(SpiceWaveform::Pulse), 8).is_some());
}

#[test]
fn the_builder_builds_each_operation_once_and_drops_what_no_output_needs() {
    let mut builder = KernelBuilder::new();
    let x = builder.input(Input::Node(2));
    let y = builder.input(Input::Branch(0));
    assert_eq!(builder.input(Input::Node(2)), x);
    let sum = builder.add(x, y);
    assert_eq!(builder.add(x, y), sum);
    let unused = builder.multiply(x, y);
    let _ = builder.sqrt(unused);
    let sine = builder.call(SpiceCall::op(SpiceOp::Sin), &[sum]);
    builder.output(1, sine);
    let kernel = builder.finish().expect("build kernel");
    assert_eq!(kernel.node_count(), 3);
    assert_eq!(kernel.branch_count(), 1);
    assert_eq!(kernel.parameter_count(), 0);
    assert_eq!(kernel.variable_count(), 2);
    // Two loads, the sum, the sine and its store.
    assert_eq!(kernel.operation_count(), 5);
}

#[cfg(all(
    feature = "native",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod native {
    use super::*;
    use crate::jit::spice::differential::{calls, knot_tables, lookup_tables, operands};
    use rspice_veriloga_runtime::spice_expr::grid::same_bits;

    /// Run `kernels`'s kernel `index` with no node or branch values and no
    /// tables: its output 0, or why it has none.
    fn run_one(
        kernels: &NativeKernels,
        index: usize,
        parameters: &[f64],
        output: &mut [f64],
    ) -> Result<(), RunError> {
        kernels.run(
            index,
            Arrays {
                nodes: &[],
                branches: &[],
                parameters,
                variables: output,
                tables: Tables::default(),
            },
        )
    }

    #[test]
    fn every_spice_call_matches_its_definition_bit_for_bit_in_native_code() {
        let calls = calls();
        let kernels = calls
            .iter()
            .map(|&call| single_call_kernel(call))
            .collect::<Vec<_>>();
        let compiled =
            NativeKernels::compile(&kernels.iter().collect::<Vec<_>>()).expect("compile kernels");
        let (lookups, knots) = (lookup_tables(), knot_tables());
        let tables = Tables {
            lookups: &lookups,
            knots: &knots,
        };
        let mut checked = 0_usize;
        for (index, &call) in calls.iter().enumerate() {
            for operands in operands(call, index as u64 + 1) {
                let mut output = [f64::from_bits(0x7ff8_dead_beef_0000)];
                let compiled = compiled
                    .run(
                        index,
                        Arrays {
                            nodes: &[],
                            branches: &[],
                            parameters: &operands,
                            variables: &mut output,
                            tables,
                        },
                    )
                    .map(|()| output[0]);
                let expected = with_tables(tables, || evaluate(call, &operands));
                let same = match (compiled, expected) {
                    (Ok(compiled), Ok(expected)) => same_bits(compiled, expected),
                    (Err(RunError::Wide), Err(Wide)) => true,
                    _ => false,
                };
                assert!(
                    same,
                    "{call:?} at {operands:?}: compiled {compiled:?}, expected {expected:?}"
                );
                checked += 1;
            }
        }
        eprintln!("{} calls, {checked} operand tuples", calls.len());
    }

    #[test]
    fn a_wide_derivative_is_reported_once_and_cleared() {
        let kernel = single_call_kernel(SpiceCall::scaled(ScaledOp::Mul));
        let compiled = NativeKernels::compile(&[&kernel]).expect("compile kernel");
        let mut output = [0.0];
        assert_eq!(
            run_one(&compiled, 0, &[1.0e-200, 1.0e-200], &mut output),
            Err(RunError::Wide)
        );
        assert_eq!(run_one(&compiled, 0, &[2.0, 3.0], &mut output), Ok(()));
        assert_eq!(output[0], 6.0);
        assert_eq!(
            run_one(&compiled, 0, &[2.0], &mut output),
            Err(RunError::Short)
        );
    }

    #[test]
    fn a_kernel_reads_nodes_branches_and_parameters_and_writes_every_output() {
        let mut builder = KernelBuilder::new();
        let node = builder.input(Input::Node(1));
        let branch = builder.input(Input::Branch(0));
        let parameter = builder.input(Input::Parameter(0));
        let variable = builder.input(Input::Variable(4));
        let below = builder.compare(Comparison::Less, node, parameter);
        let sine = builder.call(SpiceCall::op(SpiceOp::Sin), &[branch]);
        let negative_zero = builder.constant(-0.0);
        let chosen = builder.select(below, sine, negative_zero);
        let difference = builder.subtract(node, branch);
        let magnitude = builder.abs(difference);
        let quotient = builder.divide(magnitude, parameter);
        let negated = builder.negate(quotient);
        let scaled = builder.multiply(variable, node);
        builder.output(0, node);
        builder.output(1, chosen);
        builder.output(2, negated);
        builder.output(3, scaled);
        let kernel = builder.finish().expect("build kernel");
        let compiled = NativeKernels::compile(&[&kernel]).expect("compile kernel");

        for (nodes, branches, parameters) in [
            ([0.0, -0.0], [0.25], [1.0]),
            ([0.0, 2.0], [0.25], [1.0]),
            ([0.0, f64::NAN], [-0.5], [3.0]),
        ] {
            let mut variables = [f64::NAN, f64::NAN, f64::NAN, f64::NAN, 1.5];
            compiled
                .run(
                    0,
                    Arrays {
                        nodes: &nodes,
                        branches: &branches,
                        parameters: &parameters,
                        variables: &mut variables,
                        tables: Tables::default(),
                    },
                )
                .expect("no wide derivative");
            let (node, branch, parameter) = (nodes[1], branches[0], parameters[0]);
            let expected = [
                node,
                if node < parameter { branch.sin() } else { -0.0 },
                -((node - branch).abs() / parameter),
                1.5 * node,
            ];
            let outputs = &variables[..4];
            for (output, expected) in outputs.iter().zip(expected) {
                assert!(
                    same_bits(*output, expected),
                    "{output:?} != {expected:?} at {nodes:?} {branches:?} {parameters:?}"
                );
            }
        }
    }
}
