#[cfg(any(
    feature = "veriloga-model-pspnqs104va",
    feature = "veriloga-model-l-utsoi-485e0ac9"
))]
use rspice_core::device::veriloga_builtins::GeneratedReactiveStamper;
#[cfg(feature = "veriloga-model-hicuml2va")]
use rspice_core::device::veriloga_builtins::builtins::hicuml2_v320__hicuml2va__25e676cf as hicuml2;
use rspice_core::device::veriloga_builtins::{
    GeneratedAnalysisKind, GeneratedEvalContext, GeneratedStamper, GeneratedStaticStampCache,
};
#[cfg(feature = "veriloga-builtins")]
use rspice_core::device::veriloga_builtins::{builtins, instantiate_builtin};
#[cfg(any(
    feature = "veriloga-model-pspnqs104va",
    feature = "veriloga-model-l-utsoi-485e0ac9"
))]
use rspice_core::solver::ComplexMatrix;
use rspice_core::solver::StaticMatrix;
#[cfg(feature = "veriloga-builtins")]
use rspice_core::{CircuitData, netlist::ParamContext};

#[cfg(feature = "veriloga-model-pspnqs104va")]
#[test]
fn generated_nqs_integrators_stamp_inverse_frequency_on_potential_rows() {
    use rspice_core::device::veriloga_builtins::builtins::psp104_nqs__pspnqs104va__1d25ee14::Instance;

    let nodes = (1..=Instance::NODE_COUNT).collect::<Vec<_>>();
    let branches = (1..=Instance::BRANCH_COUNT).collect::<Vec<_>>();
    let width = nodes.len() + branches.len();
    let entries = (0..width)
        .flat_map(|row| (0..width).map(move |column| (row, column, 0.0)))
        .collect::<Vec<_>>();
    let structure = StaticMatrix::from_triplets(width, width, &entries).unwrap();
    let mut cache = GeneratedStaticStampCache::default();
    cache.link(&structure, &nodes, &branches, nodes.len());
    let mut matrix = ComplexMatrix::from_real_structure(&structure);
    let mut voltages = vec![0.0; width];
    voltages[0] = 0.1;
    voltages[1] = 1.0;
    for (index, name) in Instance::INTERNAL_NODE_NAMES.iter().enumerate() {
        voltages[index + 4] = match *name {
            "gp" => 1.0,
            "di" => 0.1,
            name if name.starts_with("int") => 0.01,
            _ => 0.0,
        };
    }
    let ctx = GeneratedEvalContext::with_analysis(
        &voltages,
        300.15,
        nodes.len(),
        GeneratedAnalysisKind::Ac,
    );
    let mut instance = Instance::new(&nodes);
    instance.set_branch_indices(&branches);
    instance.set_parameter("swnqs", 1.0).unwrap();
    instance.finalize_parameters().unwrap();
    instance.stamp(
        &ctx,
        &mut GeneratedStamper::new_ac_real_with_static_cache(&mut matrix, &voltages, &cache),
    );
    assert!(
        !ctx.evaluation_failed(),
        "{:?}",
        ctx.take_evaluation_error()
    );
    let history = instance.capture_rollback_state();
    // Each collocation node has a resistor branch and an independent spline
    // voltage source. Merging their currents loses the resistor's loading.
    let real = matrix.to_dense_real();
    for name in [
        "int1", "int2", "int3", "int4", "int5", "int6", "int7", "int8", "int9",
    ] {
        let internal = Instance::INTERNAL_NODE_NAMES
            .iter()
            .position(|node| *node == name)
            .unwrap();
        let couplings = real[4 + internal][nodes.len()..]
            .iter()
            .filter(|value| value.abs() > 0.5)
            .count();
        assert_eq!(
            couplings, 2,
            "{name} must couple to separate RES and SPLINE currents"
        );
    }
    let mut samples = Vec::new();
    for omega in [1e6, 2e6] {
        matrix.clear_values();
        instance.stamp_reactive(
            &ctx,
            &mut GeneratedReactiveStamper::new_with_local_maps_and_static_cache(
                &mut matrix,
                &nodes,
                &branches,
                nodes.len(),
                omega,
                &cache,
            ),
        );
        assert!(
            !ctx.evaluation_failed(),
            "{:?}",
            ctx.take_evaluation_error()
        );
        samples.push(matrix.to_dense_imag());
        assert_eq!(instance.capture_rollback_state(), history);
    }
    // PSP's SPLINE potential equations contain idt(-Tnorm*fk, Qp_0).
    // Their Jacobians must scale as 1/omega. This block was entirely zero
    // when generated AC extracted only ddt charges.
    let mut nonzero = 0;
    for (first_row, second_row) in samples[0].iter().zip(&samples[1]).skip(nodes.len()) {
        for (&first, &second) in first_row.iter().zip(second_row) {
            let doubled = 2.0 * second;
            assert!(first.is_finite() && doubled.is_finite());
            assert!((first - doubled).abs() <= 1e-12 * first.abs());
            nonzero += usize::from(first != 0.0);
        }
    }
    assert!(
        nonzero > 0,
        "NQS integrator Jacobians must reach the AC matrix"
    );
}

#[cfg(feature = "veriloga-model-l-utsoi-485e0ac9")]
#[test]
fn generated_utsoi_nqs_capacitors_reference_global_ground() {
    use rspice_core::device::veriloga_builtins::builtins::l_utsoi_102_nqs__l_utsoi__485e0ac9::Instance;

    // The source declares `electrical gndnqs; ground gndnqs;`. Allocating it
    // as an internal node leaves the NQS network floating instead of grounded.
    assert!(!Instance::INTERNAL_NODE_NAMES.contains(&"gndnqs"));
    let nodes = (1..=Instance::NODE_COUNT).collect::<Vec<_>>();
    // Counted from one rather than written `1..=BRANCH_COUNT`: this module
    // declares no branch unknowns, and an inclusive range ending at zero is an
    // empty range spelled backwards.
    let branches = (1..).take(Instance::BRANCH_COUNT).collect::<Vec<_>>();
    let width = nodes.len() + branches.len();
    let entries = (0..width)
        .flat_map(|row| (0..width).map(move |column| (row, column, 0.0)))
        .collect::<Vec<_>>();
    let structure = StaticMatrix::from_triplets(width, width, &entries).unwrap();
    let mut cache = GeneratedStaticStampCache::default();
    cache.link(&structure, &nodes, &branches, nodes.len());
    let mut matrix = ComplexMatrix::from_real_structure(&structure);
    let mut voltages = vec![0.0; width];
    voltages[0] = 0.1;
    voltages[1] = 1.0;
    for (index, name) in Instance::INTERNAL_NODE_NAMES.iter().enumerate() {
        voltages[5 + index] = match *name {
            "gp" => 1.0,
            "di" => 0.1,
            _ => 0.0,
        };
    }
    let ctx = GeneratedEvalContext::with_analysis(
        &voltages,
        300.15,
        nodes.len(),
        GeneratedAnalysisKind::Ac,
    );
    let mut instance = Instance::new(&nodes);
    instance.set_branch_indices(&branches);
    instance.finalize_parameters().unwrap();
    instance.stamp(
        &ctx,
        &mut GeneratedStamper::new_ac_real_with_static_cache(&mut matrix, &voltages, &cache),
    );
    instance.stamp_reactive(
        &ctx,
        &mut GeneratedReactiveStamper::new_with_local_maps_and_static_cache(
            &mut matrix,
            &nodes,
            &branches,
            nodes.len(),
            1e6,
            &cache,
        ),
    );
    assert!(
        !ctx.evaluation_failed(),
        "{:?}",
        ctx.take_evaluation_error()
    );
    let reactive = matrix.to_dense_imag();
    for name in ["Gnqs", "Dnqs"] {
        let row = 5 + Instance::INTERNAL_NODE_NAMES
            .iter()
            .position(|node| *node == name)
            .unwrap();
        // Both state equations explicitly contribute ddt(1e-9*V(node,gndnqs)).
        assert!(
            (reactive[row][row] - 1e-3).abs() < 1e-12,
            "{name}: {:?}",
            reactive[row]
        );
    }
}

#[cfg(feature = "veriloga-model-angelov")]
#[test]
fn generated_angelov_series_resistance_keeps_its_physical_current_column() {
    use rspice_core::device::veriloga_builtins::builtins::angelov__angelov__98b92059::Instance;

    let nodes = (1..=Instance::NODE_COUNT).collect::<Vec<_>>();
    let branches = (1..=Instance::BRANCH_COUNT).collect::<Vec<_>>();
    let width = nodes.len() + branches.len();
    let entries = (0..width)
        .flat_map(|row| (0..width).map(move |column| (row, column, 0.0)))
        .collect::<Vec<_>>();
    let mut matrix = StaticMatrix::from_triplets(width, width, &entries).unwrap();
    let mut cache = GeneratedStaticStampCache::default();
    cache.link(&matrix, &nodes, &branches, nodes.len());
    let voltages = vec![0.0; width];
    let ctx = GeneratedEvalContext::new(&voltages, 300.15, nodes.len());
    let mut instance = Instance::new(&nodes);
    instance.set_branch_indices(&branches);
    instance.set_parameter("Rd2", 0.0).unwrap();
    instance.set_parameter("Tcrs", 0.0).unwrap();
    let local = |name| {
        3 + Instance::INTERNAL_NODE_NAMES
            .iter()
            .position(|node| *node == name)
            .unwrap()
    };
    let (si, sii) = (local("si"), local("sii"));
    for resistance in [0.05, 0.125] {
        instance.set_parameter("Rs", resistance).unwrap();
        instance.finalize_parameters().unwrap();
        matrix.clear_values();
        let mut rhs = vec![0.0; width];
        instance.stamp(
            &ctx,
            &mut GeneratedStamper::new_with_static_cache(&mut matrix, &mut rhs, &voltages, &cache),
        );
        assert!(
            !ctx.evaluation_failed(),
            "{:?}",
            ctx.take_evaluation_error()
        );
        let positions = matrix.stored_positions().collect::<Vec<_>>();
        let mut dense = vec![vec![0.0; width]; width];
        for ((row, column), &value) in positions.into_iter().zip(matrix.values_mut().iter()) {
            dense[row][column] = value;
        }
        let rows = (nodes.len()..width)
            .filter(|&row| dense[row][si].abs() == 1.0 && dense[row][sii] == -dense[row][si])
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 1, "Rs must own one physical branch row");
        let row = rows[0];
        // Several earlier V(g,gi) contributions must not shift the column
        // differentiating V(si,sii) = Rs * I(si,sii).
        assert!((dense[row][row].abs() - resistance).abs() < 1e-12);
        assert_eq!(dense[si][row].abs(), 1.0);
        assert_eq!(dense[sii][row], -dense[si][row]);
    }
}

#[cfg(feature = "veriloga-model-hicuml2va")]
fn stamp_hicuml2(instance: &mut hicuml2::Instance, temperature: f64) -> (Vec<u64>, Vec<u64>) {
    const NODE_COUNT: usize = hicuml2::Instance::NODE_COUNT;
    const BRANCH_COUNT: usize = hicuml2::Instance::BRANCH_COUNT;
    let axis_count = NODE_COUNT + BRANCH_COUNT;
    let triplets = (0..axis_count)
        .flat_map(|row| (0..axis_count).map(move |column| (row, column, 0.0)))
        .collect::<Vec<_>>();
    let mut matrix =
        StaticMatrix::from_triplets(axis_count, axis_count, &triplets).expect("dense test matrix");
    let mut rhs = vec![0.0; axis_count];
    let voltages = (0..axis_count)
        .map(|index| (index as f64 - 7.0) * 1.0e-3)
        .collect::<Vec<_>>();
    let nodes = (1..=NODE_COUNT).collect::<Vec<_>>();
    let branches = (1..=BRANCH_COUNT).collect::<Vec<_>>();
    let mut cache = GeneratedStaticStampCache::default();
    cache.link(&matrix, &nodes, &branches, NODE_COUNT);
    let context = GeneratedEvalContext::new(&voltages, temperature, NODE_COUNT);
    let mut stamper =
        GeneratedStamper::new_with_static_cache(&mut matrix, &mut rhs, &voltages, &cache);
    instance.stamp(&context, &mut stamper);

    (
        matrix
            .values_mut()
            .iter()
            .map(|value| value.to_bits())
            .collect(),
        rhs.iter().map(|value| value.to_bits()).collect(),
    )
}

#[cfg(feature = "veriloga-model-hicuml2va")]
fn new_hicuml2() -> hicuml2::Instance {
    let nodes = (1..=hicuml2::Instance::NODE_COUNT).collect::<Vec<_>>();
    let branches = (1..=hicuml2::Instance::BRANCH_COUNT).collect::<Vec<_>>();
    let mut instance = hicuml2::Instance::new(&nodes);
    instance.set_branch_indices(&branches);
    instance
}

#[cfg(feature = "veriloga-model-hicuml2va")]
#[test]
fn generated_structured_cache_preserves_temperature_and_parameter_semantics() {
    let mut warmed = new_hicuml2();
    let _ = stamp_hicuml2(&mut warmed, 300.15);
    let warmed_same_temperature = stamp_hicuml2(&mut warmed, 300.15);

    let mut cold = new_hicuml2();
    let cold_same_temperature = stamp_hicuml2(&mut cold, 300.15);
    assert_eq!(
        warmed_same_temperature, cold_same_temperature,
        "reusing structured static segments must preserve stamp results"
    );

    let warmed_new_temperature = stamp_hicuml2(&mut warmed, 350.15);
    let mut cold_new_temperature = new_hicuml2();
    assert_eq!(
        warmed_new_temperature,
        stamp_hicuml2(&mut cold_new_temperature, 350.15),
        "temperature-static segments must be invalidated when temperature changes"
    );

    let mut original = new_hicuml2();
    let _ = stamp_hicuml2(&mut original, 300.15);
    let mut changed = original.clone();
    changed
        .set_parameter("flcomp", 299.0)
        .expect("valid HICUM parameter override");

    let changed_stamp = stamp_hicuml2(&mut changed, 300.15);
    let mut cold_changed = new_hicuml2();
    cold_changed
        .set_parameter("flcomp", 299.0)
        .expect("valid HICUM parameter override");
    assert_eq!(
        changed_stamp,
        stamp_hicuml2(&mut cold_changed, 300.15),
        "parameter changes must invalidate instance- and temperature-static segments"
    );

    let original_stamp = stamp_hicuml2(&mut original, 300.15);
    let mut cold_original = new_hicuml2();
    assert_eq!(
        original_stamp,
        stamp_hicuml2(&mut cold_original, 300.15),
        "copy-on-write cache invalidation must not alter the cloned source instance"
    );
}

#[test]
fn generated_and_core_thermal_voltage_preserve_the_si_ratio_and_extreme_ranges() {
    // Independently rounded from the exact SI ratio 1380649 / 16021766340,
    // multiplied by each temperature's exact binary64 value.
    for (temperature, expected) in [
        (300.15, 0x3f9a_7c55_c976_86ec),
        (1e-310, 0x0000_0000_67f5_e2f6),
        (1e308, 0x7f09_21cb_7e69_c6d6),
        (-0.0, 0x8000_0000_0000_0000),
    ] {
        let context = GeneratedEvalContext::new(&[], temperature, 0);
        assert_eq!(context.thermal_voltage().to_bits(), expected);
        assert_eq!(
            rspice_core::constants::thermal_voltage(temperature).to_bits(),
            expected
        );
    }
    assert_eq!(
        rspice_core::constants::VT_REFERENCE,
        rspice_core::constants::thermal_voltage(rspice_core::constants::TEMP_REFERENCE)
    );
}

#[test]
fn generated_eval_context_reports_analysis_mode() {
    let voltages = [1.0, 0.5];
    let dc = GeneratedEvalContext::new(&voltages, 300.15, 2);
    assert_eq!(dc.node_voltage(0), 0.0);
    assert_eq!(dc.node_voltage(1), 1.0);
    assert_eq!(dc.node_voltage(2), 0.5);
    assert_eq!(dc.temperature(), 300.15);
    assert!(dc.analysis("dc"));
    assert!(dc.analysis("op"));
    assert!(dc.analysis("static"));
    assert!(!dc.analysis("ac"));
    assert!(!dc.analysis("smallsig"));

    let ac = GeneratedEvalContext::with_analysis(&voltages, 300.15, 2, GeneratedAnalysisKind::Ac);
    assert!(ac.analysis("ac"));
    assert!(ac.analysis("smallsig"));
    assert!(!ac.analysis("dc"));
    assert!(!ac.analysis("noise"));
}

#[test]
fn generated_static_stamp_cache_retains_only_existing_csc_slots() {
    let nodes = (1..=80).collect::<Vec<_>>();
    let branches: [usize; 0] = [];
    let matrix = StaticMatrix::from_triplets(80, 80, &[(0, 0, 0.0), (7, 19, 0.0), (79, 79, 0.0)])
        .expect("static matrix");
    let mut cache = GeneratedStaticStampCache::default();

    cache.link(&matrix, &nodes, &branches, 80);

    assert_eq!(cache.linked_slot_count(), 3);
}

#[test]
fn generated_cached_sparse_current_stamper_uses_static_axes() {
    let nodes = [1, 2, 3];
    let branches = [1];
    let voltages = [1.0, 2.0, 3.0, 4.0];
    let mut rhs = vec![0.0; 4];
    let mut matrix = StaticMatrix::from_triplets(
        4,
        4,
        &[
            (0, 0, 0.0),
            (0, 2, 0.0),
            (0, 3, 0.0),
            (1, 0, 0.0),
            (1, 2, 0.0),
            (1, 3, 0.0),
        ],
    )
    .expect("static matrix");
    let mut cache = GeneratedStaticStampCache::default();
    cache.link(&matrix, &nodes, &branches, 3);

    GeneratedStamper::new_with_static_cache(&mut matrix, &mut rhs, &voltages, &cache)
        .stamp_current_sparse_local::<2, 1>(
            Some(0),
            Some(1),
            5.0,
            [0, 2],
            [1.0, 3.0],
            [0],
            [4.0],
            2.0,
        );

    let row0_node0 = matrix.get_index(0, 0).expect("row0 node0").0;
    let row0_node2 = matrix.get_index(0, 2).expect("row0 node2").0;
    let row0_branch0 = matrix.get_index(0, 3).expect("row0 branch0").0;
    let row1_node0 = matrix.get_index(1, 0).expect("row1 node0").0;
    let row1_node2 = matrix.get_index(1, 2).expect("row1 node2").0;
    let row1_branch0 = matrix.get_index(1, 3).expect("row1 branch0").0;
    let values = matrix.values_mut();
    assert_eq!(values[row0_node0], 2.0);
    assert_eq!(values[row0_node2], 6.0);
    assert_eq!(values[row0_branch0], 8.0);
    assert_eq!(values[row1_node0], -2.0);
    assert_eq!(values[row1_node2], -6.0);
    assert_eq!(values[row1_branch0], -8.0);

    let equivalent = 5.0 - 2.0 * voltages[0] - 6.0 * voltages[2] - 8.0 * voltages[3];
    assert_eq!(rhs[0], -equivalent);
    assert_eq!(rhs[1], equivalent);
    assert_eq!(rhs[2], 0.0);
    assert_eq!(rhs[3], 0.0);
}

#[test]
fn generated_cached_sparse_potential_stamper_uses_static_axes() {
    let nodes = [1, 2];
    let branches = [1];
    let voltages = [1.0, 2.0, 3.0];
    let mut rhs = vec![0.0; 3];
    let mut matrix = StaticMatrix::from_triplets(3, 3, &[(2, 0, 0.0), (2, 1, 0.0), (2, 2, 0.0)])
        .expect("static matrix");
    let mut cache = GeneratedStaticStampCache::default();
    cache.link(&matrix, &nodes, &branches, 2);

    GeneratedStamper::new_with_static_cache(&mut matrix, &mut rhs, &voltages, &cache)
        .stamp_potential_sparse_local::<2, 1>(0, 7.0, [0, 1], [1.5, -0.25], [0], [2.0]);

    let n0 = matrix.get_index(2, 0).expect("n0 entry").0;
    let n1 = matrix.get_index(2, 1).expect("n1 entry").0;
    let b0 = matrix.get_index(2, 2).expect("b0 entry").0;
    let values = matrix.values_mut();
    assert_eq!(values[n0], -1.5);
    assert_eq!(values[n1], 0.25);
    assert_eq!(values[b0], -2.0);

    let equivalent = 7.0 - 1.5 * voltages[0] - (-0.25) * voltages[1] - 2.0 * voltages[2];
    assert_eq!(rhs[2], equivalent);
    assert_eq!(rhs[0], 0.0);
    assert_eq!(rhs[1], 0.0);
}

#[test]
fn generated_cached_potential_branch_stamper_uses_static_axes() {
    let nodes = [1, 2];
    let branches = [1];
    let voltages = [1.0, 2.0, 3.0];
    let mut rhs = vec![0.0; 3];
    let mut matrix =
        StaticMatrix::from_triplets(3, 3, &[(0, 2, 0.0), (1, 2, 0.0), (2, 0, 0.0), (2, 1, 0.0)])
            .expect("static matrix");
    let mut cache = GeneratedStaticStampCache::default();
    cache.link(&matrix, &nodes, &branches, 2);

    GeneratedStamper::new_with_static_cache(&mut matrix, &mut rhs, &voltages, &cache)
        .stamp_potential_branch_local(Some(0), Some(1), 0, 3.0);

    let p_branch = matrix.get_index(0, 2).expect("p branch entry").0;
    let n_branch = matrix.get_index(1, 2).expect("n branch entry").0;
    let branch_p = matrix.get_index(2, 0).expect("branch p entry").0;
    let branch_n = matrix.get_index(2, 1).expect("branch n entry").0;
    let values = matrix.values_mut();
    assert_eq!(values[p_branch], 3.0);
    assert_eq!(values[n_branch], -3.0);
    assert_eq!(values[branch_p], 1.0);
    assert_eq!(values[branch_n], -1.0);
    assert_eq!(rhs, vec![0.0, 0.0, 0.0]);
}

#[cfg(feature = "veriloga-builtins")]
#[test]
fn generated_builtin_allocates_internal_nodes_from_metadata() {
    if !builtins::builtin_names()
        .iter()
        .any(|name| name.eq_ignore_ascii_case("internal_res"))
    {
        eprintln!("internal_res generated builtin not present; skipping fixture-specific test");
        return;
    }

    assert_eq!(builtins::node_count("internal_res"), Some(2));
    assert_eq!(builtins::total_node_count("internal_res"), Some(3));
    assert_eq!(
        builtins::internal_node_names("internal_res"),
        Some(["x"].as_slice())
    );

    let mut circuit = CircuitData::new();
    let device = instantiate_builtin(
        "internal_res",
        "X1",
        &["p".to_string(), "n".to_string()],
        &[],
        &ParamContext::new(),
        &mut circuit,
    )
    .expect("instantiate generated internal-node builtin")
    .expect("internal_res builtin must instantiate");

    assert_eq!(device.nodes.len(), 3);
    assert_eq!(device.nodes[0], circuit.get_node_by_name("p").unwrap());
    assert_eq!(device.nodes[1], circuit.get_node_by_name("n").unwrap());
    assert_eq!(
        device.nodes[2],
        circuit.get_node_by_name("X1.__x.internal").unwrap()
    );
    assert_eq!(circuit.num_nodes(), 3);
}

#[cfg(all(
    feature = "veriloga-model-diode-cmc",
    feature = "veriloga-builtins-noise"
))]
#[test]
fn generated_noise_processes_take_their_xyce_branch_names() {
    use rspice_core::analysis::NoiseContributionProbe;
    use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
    use rspice_core::netlist::{Netlist, NetlistParseOptions};

    // DIODE_CMC's thermal source sits on the flow-probed branch (aik,k), so
    // it injects through that branch's flow unknown but keeps its name.
    let netlist = Netlist::parse_with_options(
        include_str!("../../../../tests/xyce/Netlists/DIODE_CMC/DiodeClipper_noise.cir"),
        NetlistParseOptions {
            expression_dialect: rspice_core::config::ExpressionDialect::Xyce,
            ..NetlistParseOptions::default()
        },
    )
    .expect("DiodeClipper_noise parses");
    let engine = Engine::new(SimulationConfig {
        spice_dialect: SpiceDialect::Xyce,
        temperature: 300.15,
        ..SimulationConfig::default()
    });
    let points = engine
        .run_noise_named_with_input_source_and_abort(
            &netlist,
            "4",
            None,
            "VIN",
            &[100.0],
            300.15,
            &rspice_core::NoAbort,
        )
        .expect("DiodeClipper_noise runs");
    // Xyce 7.10, OutputData/DIODE_CMC/DiodeClipper_noise.cir.NOISE.prn at
    // 100 Hz: Xyce's log() is base 10 there, and -1e50 is log(0).
    let point = &points[0];
    assert!(
        (point.output_noise_density.log10() + 16.5461083).abs() <= 1e-3,
        "log(ONOISE) = {}",
        point.output_noise_density.log10()
    );
    for (probe, expected_log) in [
        ("DNO(D1,flicker_a_aik_flicker)", None),
        ("DNO(D1,white_aik_k_thermal)", None),
        ("DNO(D1,white_a_aik_shot)", Some(-19.1777751)),
    ] {
        let parsed = NoiseContributionProbe::parse(probe).expect("probe parses");
        let value = point
            .contribution(&parsed)
            .unwrap_or_else(|error| panic!("{probe}: {error}"));
        match expected_log {
            None => assert!(value.abs() <= f64::MIN_POSITIVE, "{probe} = {value:e}"),
            Some(expected) => assert!(
                (value.log10() - expected).abs() <= 1e-3,
                "log({probe}) = {}, Xyce 7.10 gives {expected}",
                value.log10()
            ),
        }
    }
}

/// A thermal terminal the card ties to ground, on a model that holds its own
/// thermal node at ambient (`V(t) <+ 0` with self-heating off), solves as
/// the same card with the terminal on a net of its own: the model's tie then
/// joins ground to ground, so it carries no unknown, as Xyce collapses a
/// node a `V(a,b) <+ 0` ties (N_DEV_ADMSbsimcmg_111.C collapses its thermal
/// node to GND when SHMOD=0, and N_DEV_ADMShic0_full.C its internal nodes).
#[cfg(any(
    feature = "veriloga-model-hicuml0va",
    feature = "veriloga-model-bsimimg"
))]
#[test]
fn a_grounded_thermal_terminal_solves_as_the_models_own_tie_to_ambient() {
    use rspice_core::engine::Engine;
    use rspice_core::netlist::Netlist;
    let decks: Vec<(&str, &str, &[&str])> = vec![
        #[cfg(feature = "veriloga-model-hicuml0va")]
        (
            "HICUM/L0",
            "VCC vcc 0 3\nVB in 0 0.8\nRB in b 10k\nRC vcc c 1k\nXQ c b 0 0 {t} hicuml0va\n",
            &["b", "c"],
        ),
        #[cfg(feature = "veriloga-model-bsimimg")]
        (
            "BSIM-IMG",
            "VDD vdd 0 1\nVG in 0 0.6\nRG in g 1k\nRD vdd d 1k\nXM d g 0 0 {t} bsimimg\n",
            &["g", "d"],
        ),
    ];
    for (family, card, nodes) in decks {
        let solve = |thermal: &str| {
            let deck = format!(
                "* {family} thermal terminal\n{}.end\n",
                card.replace("{t}", thermal)
            );
            let netlist = Netlist::parse(&deck).expect("parse");
            let result = Engine::default()
                .run_dc_op(&netlist)
                .unwrap_or_else(|error| panic!("{family} with t on {thermal}: {error}"));
            nodes
                .iter()
                .map(|node| result.try_voltage_named(node).expect("a node voltage"))
                .collect::<Vec<_>>()
        };
        let own_net = solve("t");
        let grounded = solve("0");
        for ((node, own), grounded) in nodes.iter().zip(&own_net).zip(&grounded) {
            assert!(
                (own - grounded).abs() <= 1e-9 * own.abs().max(1.0),
                "{family}: V({node}) {grounded} with t grounded, {own} with t on its own net"
            );
        }
    }
}

/// The generated EKV 2.6 cards of the plan's inverter and ring decks.
#[cfg(feature = "veriloga-model-ekv-va")]
const EKV_INVERTER_MODELS: &str = "\
.model nm nmos (level=260 vto=0.5 gamma=0.6 phi=0.7 kp=150e-6 e0=1e12 ucrit=2e6 lambda=0.5 cox=3.45e-3)
.model pm pmos (level=260 vto=-0.6 gamma=0.5 phi=0.7 kp=50e-6 e0=1e12 ucrit=2e6 lambda=0.5 cox=3.45e-3)
";

#[cfg(feature = "veriloga-model-ekv-va")]
#[test]
fn generated_ekv_inverter_operating_point_is_a_direct_newton_solve() {
    use rspice_core::engine::{Engine, SimulationConfig};
    use rspice_core::netlist::Netlist;

    // EKV 2.6 limits nothing, so the operating-point Newton line-searches its
    // step. Raw, the first step put the output at 17 V on the 1.8 V supply
    // and the direct solve never converged.
    let deck = format!(
        "* EKV inverter\nVDD vdd 0 1.8\nVIN in 0 0\n\
         MP out in vdd vdd pm W=2u L=0.5u\nMN out in 0 0 nm W=1u L=0.5u\n\
         CL out 0 5f\n{EKV_INVERTER_MODELS}.op\n.end\n"
    );
    let mut direct_only = SimulationConfig::default();
    let aids = &mut direct_only.convergence_config;
    aids.gmin_stepping = false;
    aids.source_stepping = false;
    aids.pseudo_transient = false;
    aids.arc_length = false;
    let result = Engine::new(direct_only)
        .run_dc_op(&Netlist::parse(&deck).expect("parse"))
        .unwrap_or_else(|error| panic!("the direct Newton solve converges: {error}"));
    let out = result.try_voltage_named("out").expect("V(out)");
    assert!((out - 1.8).abs() < 1e-3, "V(out) = {out}, not the supply");
}

#[cfg(feature = "veriloga-model-ekv-va")]
#[test]
fn generated_ekv_ring_starts_from_an_initial_condition() {
    use rspice_core::engine::Engine;
    use rspice_core::execution::resolve_dialect_transient_maximum_step;
    use rspice_core::netlist::Netlist;

    // The held start of `.ic v(n0)=0` refused the ring outright when a trial
    // iterate took a model out of its domain.
    let mut deck = String::from("* 3-stage EKV ring\nVDD vdd 0 1.8\n");
    for (stage, input) in [(0, 2), (1, 0), (2, 1)] {
        deck.push_str(&format!(
            "MP{stage} n{stage} n{input} vdd vdd pm W=2u L=0.5u\n\
             MN{stage} n{stage} n{input} 0 0 nm W=1u L=0.5u\n\
             CL{stage} n{stage} 0 5f\n"
        ));
    }
    deck.push_str(EKV_INVERTER_MODELS);
    deck.push_str(".ic v(n0)=0\n.tran 10p 5n\n.end\n");
    let engine = Engine::default();
    // The step bound `rspice run` gives `.tran 10p 5n`.
    let max_step = resolve_dialect_transient_maximum_step(
        engine.config().spice_dialect,
        10e-12,
        5e-9,
        Some(0.0),
        None,
    )
    .expect("a step bound");
    let result = engine
        .run_tran(&Netlist::parse(&deck).expect("parse"), 5e-9, max_step)
        .unwrap_or_else(|error| panic!("the ring starts: {error}"));
    let n0 = result.try_voltage_waveform_named("n0").expect("V(n0)");
    assert!(n0[0].abs() < 1e-6, "V(n0) starts at {}, not 0", n0[0]);
    // The native EKV 2.6 port produced these values on this deck before it
    // was removed. LEVEL=260 now runs only on the generated model, and
    // LTspice's EKV 2.6 is another implementation that cannot stand in for
    // them. While the generated model integrated the charges of its
    // effective drain and source, which trade terminals whenever VD - VS
    // changes sign, the ring sat up to 0.6 mV off them at these points;
    // integrating each terminal's own charge, it sits within 0.08 mV.
    for (time, name, native) in [
        (2.6e-9, "n1", 1.634_691_263),
        (3.0e-9, "n2", 1.386_041_578),
        (3.05e-9, "n0", 1.222_200_926),
        (5.0e-9, "n1", 1.460_877_154),
    ] {
        let wave = result.try_voltage_waveform_named(name).expect("a node");
        let after = result
            .time
            .partition_point(|&t| t < time)
            .clamp(1, result.time.len() - 1);
        let (t0, t1) = (result.time[after - 1], result.time[after]);
        let got = wave[after - 1] + (wave[after] - wave[after - 1]) * (time - t0) / (t1 - t0);
        assert!(
            (got - native).abs() < 2e-4,
            "V({name}) at {time:e} s is {got}, the native's {native}"
        );
    }
}

#[cfg(feature = "veriloga-model-ekv-va")]
#[test]
fn generated_ekv_inverter_moves_each_terminals_charge_through_its_mode_flips() {
    use rspice_core::engine::Engine;
    use rspice_core::netlist::Netlist;

    // Ten 5 ps edges into 1 fF drive the output past both rails on every
    // edge, through the gate-drain coupling, so each transistor's drain and
    // source trade roles twice an edge. EKV 2.6 takes `ddt` of its effective
    // drain's and source's charges and routes them to the physical terminals
    // by `Mode`, so a history kept per operand would change terminals at each
    // flip. The input is back at 0 V from 975 ps and the circuit has settled
    // by 1.3 ns, so the run closes a cycle. A zero-volt source in series with
    // each terminal reads the current into it.
    let mut input = String::from("0 0");
    for pulse in 0..10 {
        let start = 20 + 100 * pulse;
        input.push_str(&format!(
            " {start}p 0 {}p 1.8 {}p 1.8 {}p 0",
            start + 5,
            start + 50,
            start + 55
        ));
    }
    let deck = format!(
        "* EKV inverter through its mode flips\nVDD vdd 0 1.8\nVIN in 0 PWL({input})\n\
         MP pd pg ps pb pm W=2u L=0.5u\n\
         VPD out pd 0\nVPG in pg 0\nVPS vdd ps 0\nVPB vdd pb 0\n\
         MN nd ng ns nb nm W=1u L=0.5u\n\
         VND out nd 0\nVNG in ng 0\nVNS 0 ns 0\nVNB 0 nb 0\n\
         CL out 0 1f\n{EKV_INVERTER_MODELS}.tran 1p 1.3n\n.end\n"
    );
    let netlist = Netlist::parse(&deck).expect("parse");
    let terminals = ["vpd", "vpg", "vps", "vpb", "vnd", "vng", "vns", "vnb"];
    let stop = 1.3e-9;
    let run = |max_step: f64| {
        let result = Engine::default()
            .run_tran(&netlist, stop, max_step)
            .unwrap_or_else(|error| panic!("the inverter runs at {max_step:e} s: {error}"));
        let out = result.try_voltage_waveform_named("out").expect("V(out)");
        // Entries into reverse mode: the n-channel device's drain below its
        // grounded source, the p-channel device's above its source at VDD.
        let entries = |reverse: &dyn Fn(f64) -> bool| {
            out.windows(2)
                .filter(|pair| !reverse(pair[0]) && reverse(pair[1]))
                .count()
        };
        let flips = [entries(&|v| v < 0.0), entries(&|v| v > 1.8)];
        // Net and gross charge into each terminal, by the trapezoid rule over
        // the run's own time points.
        let moved: Vec<(f64, f64)> = terminals
            .iter()
            .map(|terminal| {
                let current = result
                    .try_branch_current_waveform_named(terminal)
                    .unwrap_or_else(|| panic!("I({terminal})"));
                result.time.windows(2).zip(current.windows(2)).fold(
                    (0.0, 0.0),
                    |(net, gross), (time, current)| {
                        let step = time[1] - time[0];
                        (
                            net + step * (current[0] + current[1]) / 2.0,
                            gross + step * (current[0].abs() + current[1].abs()) / 2.0,
                        )
                    },
                )
            })
            .collect();
        (flips, moved)
    };
    // The dialect's own bound for this stop time, and a step 25 times finer.
    let (coarse_flips, coarse) = run(stop / 1024.0);
    let (fine_flips, fine) = run(0.05e-12);
    for flips in [coarse_flips, fine_flips] {
        assert!(
            flips.iter().all(|&count| count >= 10),
            "reverse-mode entries {flips:?}: each device flips on every edge"
        );
    }
    // The reference closes the cycle: a gate passes current only through its
    // charge, and ends where it started.
    for gate in [1, 5] {
        let (net, gross) = fine[gate];
        assert!(
            net.abs() < 1e-3 * gross,
            "{}: {net:e} C net of {gross:e} C gross at the fine step",
            terminals[gate]
        );
    }
    // What the coarse run misses is the trapezoid rule over its own samples:
    // it restarts with backward Euler at each of the input's 40 corners, and
    // a drain's or source's current is not linear between samples. The
    // gates, whose charge `Mode` never routes, show that floor at 0.6 % and
    // 0.9 % of their gross charge; the drains and sources sit at 0.6-1.2 %
    // beside them, the bulks, with the least gross charge, at 2.2 % and
    // 2.7 %. The reference's own gates close to 3e-4 of theirs.
    for (terminal, ((net, _), (reference, gross))) in terminals.iter().zip(coarse.iter().zip(&fine))
    {
        assert!(
            (net - reference).abs() < 0.04 * gross,
            "{terminal}: {net:e} C net at the coarse step, {reference:e} C at the fine, \
             of {gross:e} C gross"
        );
    }
}

/// `pulses` pairs of 5 ps input edges, 100 ps apart, as an inverter deck's
/// PWL source: into 1 fF the output swings past both rails on every edge, so
/// each transistor trades drain and source twice an edge.
#[cfg(any(
    all(feature = "veriloga", feature = "veriloga-model-ekv-va"),
    feature = "veriloga-model-ekv3-rf"
))]
fn flipping_input(pulses: usize) -> String {
    let mut input = String::from("0 0");
    for pulse in 0..pulses {
        let start = 20 + 100 * pulse;
        input.push_str(&format!(
            " {start}p 0 {}p 1.8 {}p 1.8 {}p 0",
            start + 5,
            start + 50,
            start + 55
        ));
    }
    input
}

/// The zero-volt sources in series with each terminal of a flipping
/// inverter's two transistors, p-channel first.
#[cfg(any(
    all(feature = "veriloga", feature = "veriloga-model-ekv-va"),
    feature = "veriloga-model-ekv3-rf"
))]
const INVERTER_METERS: [&str; 8] = ["vpd", "vpg", "vps", "vpb", "vnd", "vng", "vns", "vnb"];

/// A flipping inverter around the two transistor lines `devices` (terminals
/// `pd pg ps pb` and `nd ng ns nb`), every terminal metered.
#[cfg(any(
    all(feature = "veriloga", feature = "veriloga-model-ekv-va"),
    feature = "veriloga-model-ekv3-rf"
))]
fn flipping_inverter_deck(pulses: usize, devices: &str, stop: &str) -> String {
    format!(
        "* inverter through its mode flips\nVDD vdd 0 1.8\nVIN in 0 PWL({})\n\
         VPD out pd 0\nVPG in pg 0\nVPS vdd ps 0\nVPB vdd pb 0\n\
         VND out nd 0\nVNG in ng 0\nVNS 0 ns 0\nVNB 0 nb 0\n\
         CL out 0 1f\n{devices}.tran 1p {stop}\n.end\n",
        flipping_input(pulses)
    )
}

#[cfg(all(feature = "veriloga", feature = "veriloga-model-ekv-va"))]
#[test]
fn user_loaded_ekv_inverter_tracks_the_built_in_through_its_mode_flips() {
    use rspice_core::engine::Engine;
    use rspice_core::netlist::Netlist;

    // The shipped EKV 2.6 source, upstream's text, under a module name of
    // its own so the deck cannot reach the built-in through it. It takes
    // `ddt` of its effective drain's and source's charges and routes them to
    // the physical terminals by `Mode`; the runtime route integrates each
    // terminal row's summed charge, as the built-in does, rather than each
    // operand's, which carried one terminal's charge into the other's current
    // at every flip and left V(out) 20 mV off the built-in at this step.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let source =
        std::fs::read_to_string(root.join("models/veriloga/ekv26_2.6/ekv26_SDext_Verilog-A.va"))
            .expect("the shipped EKV 2.6 source");
    let renamed = source.replacen("module ekv_va(", "module ekv26_user(", 1);
    assert_ne!(renamed, source, "the source declares module ekv_va");
    let path = std::env::temp_dir().join(format!("rspice_user_ekv26_{}.va", std::process::id()));
    std::fs::write(&path, renamed).expect("write the user copy");
    let path = path.display().to_string().replace('\\', "/");
    let user = format!(
        ".hdl \"{path}\"\n\
         XMP pd pg ps pb ekv26_user TYPE=-1 VTO=-0.6 GAMMA=0.5 PHI=0.7 KP=50e-6 E0=1e12 \
         UCRIT=2e6 LAMBDA=0.5 COX=3.45e-3 W=2u L=0.5u\n\
         XMN nd ng ns nb ekv26_user TYPE=1 VTO=0.5 GAMMA=0.6 PHI=0.7 KP=150e-6 E0=1e12 \
         UCRIT=2e6 LAMBDA=0.5 COX=3.45e-3 W=1u L=0.5u\n"
    );
    let built_in = format!(
        "MP pd pg ps pb pm W=2u L=0.5u\nMN nd ng ns nb nm W=1u L=0.5u\n{EKV_INVERTER_MODELS}"
    );
    // Four edge pairs; the input is back at 0 V from 375 ps.
    let stop = 0.5e-9;
    let run = |devices: &str| {
        let deck = flipping_inverter_deck(4, devices, "0.5n");
        let result = Engine::default()
            .run_tran(&Netlist::parse(&deck).expect("parse"), stop, stop / 1024.0)
            .unwrap_or_else(|error| panic!("the inverter runs: {error}"));
        let mut waves = vec![
            result
                .try_voltage_waveform_named("out")
                .expect("V(out)")
                .to_vec(),
        ];
        waves.extend(INVERTER_METERS.iter().map(|meter| {
            result
                .try_branch_current_waveform_named(meter)
                .unwrap_or_else(|| panic!("I({meter})"))
                .to_vec()
        }));
        (result.time.clone(), waves)
    };
    let (user_time, user_waves) = run(&user);
    let (time, waves) = run(&built_in);
    let _ = std::fs::remove_file(&path);
    let flips = waves[0]
        .windows(2)
        .filter(|pair| pair[0] >= 0.0 && pair[1] < 0.0)
        .count();
    assert!(
        flips >= 4,
        "{flips} reverse-mode entries: the n-channel device flips on every edge"
    );
    assert_eq!(
        user_time.len(),
        time.len(),
        "the user file takes the built-in's time points"
    );
    for (index, (user, built_in)) in user_waves.iter().zip(&waves).enumerate() {
        let scale = built_in
            .iter()
            .fold(0.0_f64, |peak, value| peak.max(value.abs()));
        let worst = user
            .iter()
            .zip(built_in.iter())
            .fold(0.0_f64, |worst, (a, b)| worst.max((a - b).abs()));
        let label = if index == 0 {
            "V(out)"
        } else {
            INVERTER_METERS[index - 1]
        };
        assert!(
            worst <= 1e-6 * scale,
            "{label}: the user file is {worst:e} off the built-in, of {scale:e} peak"
        );
    }
}

#[cfg(feature = "veriloga-model-ekv3-rf")]
#[test]
fn generated_ekv3_inverter_moves_each_terminals_charge_through_its_mode_flips() {
    use rspice_core::engine::Engine;
    use rspice_core::netlist::Netlist;

    // EKV3 routes its charges to the drain and source by the 0/1 flags
    // `d_gt_s` and `s_gt_d`, which only choose a terminal: each row's summed
    // charge is integrated, so no flip carries one terminal's charge into
    // another's current. Three edge pairs; the input is back at 0 V from
    // 275 ps and the circuit has settled by 0.4 ns.
    let devices = "MP pd pg ps pb pm W=2u L=1u\nMN nd ng ns nb nm W=1u L=1u\n\
                   .model nm nmos (level=301 vto=0.4 cox=8.58m kp=390u)\n\
                   .model pm pmos (level=301 vto=-0.4 cox=8.58m kp=150u)\n";
    let netlist = Netlist::parse(&flipping_inverter_deck(3, devices, "0.4n")).expect("parse");
    let stop = 0.4e-9;
    let run = |max_step: f64| {
        let result = Engine::default()
            .run_tran(&netlist, stop, max_step)
            .unwrap_or_else(|error| panic!("the inverter runs at {max_step:e} s: {error}"));
        let out = result
            .try_voltage_waveform_named("out")
            .expect("V(out)")
            .to_vec();
        let flips = out
            .windows(2)
            .filter(|pair| pair[0] >= 0.0 && pair[1] < 0.0)
            .count();
        // The charge into each terminal so far, by the trapezoid rule over
        // the run's own time points, and its gross.
        let moved: Vec<(Vec<f64>, f64)> = INVERTER_METERS
            .iter()
            .map(|meter| {
                let current = result
                    .try_branch_current_waveform_named(meter)
                    .unwrap_or_else(|| panic!("I({meter})"));
                let mut charge = vec![0.0];
                let mut gross = 0.0;
                for (time, current) in result.time.windows(2).zip(current.windows(2)) {
                    let step = time[1] - time[0];
                    charge.push(charge[charge.len() - 1] + step * (current[0] + current[1]) / 2.0);
                    gross += step * (current[0].abs() + current[1].abs()) / 2.0;
                }
                (charge, gross)
            })
            .collect();
        (result.time.clone(), out, flips, moved)
    };
    let (time, out, coarse_flips, coarse) = run(stop / 1024.0);
    let (fine_time, fine_out, fine_flips, fine) = run(0.05e-12);
    for flips in [coarse_flips, fine_flips] {
        assert!(
            flips >= 3,
            "{flips} reverse-mode entries: the n-channel device flips on every edge"
        );
    }
    let at = |wave: &[f64], when: f64| {
        let after = fine_time
            .partition_point(|&t| t < when)
            .clamp(1, fine_time.len() - 1);
        let (t0, t1) = (fine_time[after - 1], fine_time[after]);
        wave[after - 1] + (wave[after] - wave[after - 1]) * (when - t0) / (t1 - t0)
    };
    // The output node holds the charge both drains deliver. Integrating each
    // flag-routed operand with its own history left V(out) 0.29 % rms of its
    // swing off the fine run at this step; each row's own, 0.005 %.
    let swing = fine_out.iter().fold(0.0_f64, |peak, v| peak.max(v.abs()));
    let rms = (time
        .iter()
        .zip(out.iter())
        .map(|(&when, v)| (v - at(&fine_out, when)).powi(2))
        .sum::<f64>()
        / time.len() as f64)
        .sqrt();
    assert!(
        rms < 5e-4 * swing,
        "V(out) is {rms:e} V rms off the fine run, of a {swing} V swing"
    );
    // Every terminal's charge stays with the fine run's throughout: the gate,
    // whose charge no flag routes, shows the trapezoid floor of the coarse
    // samples at 0.33 % of its gross.
    for (meter, ((charge, _), (reference, gross))) in
        INVERTER_METERS.iter().zip(coarse.iter().zip(&fine))
    {
        let worst = time.iter().zip(charge).fold(0.0_f64, |worst, (&when, q)| {
            worst.max((q - at(reference, when)).abs())
        });
        assert!(
            worst < 5e-3 * gross,
            "{meter}: the charge into it is {worst:e} C off the fine run's, of {gross:e} C gross"
        );
    }
}
