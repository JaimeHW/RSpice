//! Release qualification of the shipped compact-model census through whichever
//! machine backend the host provides.
//!
//! Both backends compile from the same canonical plan, but they encode,
//! allocate, and verify independently, so a census that runs on only one of
//! them qualifies only that one.
//!
//! `NATIVE_SHIPPED_CENSUS=` JSON records declare the corpus and selection,
//! bracket every model attempt, and summarize all results. A model failure
//! keeps the gate failing while allowing later rows to execute; a missing
//! summary means an incomplete census. The optional comma-separated
//! `RSPICE_NATIVE_SHIPPED_MODEL_FILTER` must resolve every requested name.
#![cfg(all(
    feature = "native",
    feature = "rust-codegen",
    any(target_arch = "aarch64", target_arch = "x86_64"),
    any(target_os = "macos", target_os = "linux", windows)
))]

#[path = "../src/native/shipped_catalog.rs"]
mod shipped_catalog;
use std::sync::Arc;
use std::time::Instant;

use rspice_veriloga as va;
use rspice_veriloga::device::VerilogADevice;

/// Release tests have no application logger. Preserve the compiler's route
/// refusals alongside each census row so an oversized image can be attributed
/// to the plan that actually produced it.
struct CompilerDiagnostics;

impl log::Log for CompilerDiagnostics {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Warn
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            eprintln!(
                "native-compiler target={} {}",
                record.target(),
                record.args()
            );
        }
    }

    fn flush(&self) {}
}

#[test]
#[ignore = "release qualification for the shipped device census; run with --release --features native -- --ignored --nocapture"]
fn shipped_models_compile_and_execute_through_the_public_native_jit() {
    log::set_logger(&CompilerDiagnostics).expect("one compiler logger per census process");
    log::set_max_level(log::LevelFilter::Warn);
    shipped_catalog::run(
        "shipped_models_compile_and_execute_through_the_public_native_jit",
        qualify_shipped_model,
    );
}

fn initialize(name: &str, device: &mut VerilogADevice, solution: &[f64]) {
    device
        .try_update_all_voltages(solution)
        .unwrap_or_else(|error| panic!("{name}: update voltages: {error}"));
    device
        .try_set_analysis_step(true, false)
        .unwrap_or_else(|error| panic!("{name}: enter initial step: {error}"));
    device
        .try_evaluate()
        .unwrap_or_else(|error| panic!("{name}: initial evaluation: {error}"));
    // Accept the initial step as the engine does. VBIC restores tiniK from
    // accepted state on each evaluation and divides by it to compute rT.
    device
        .try_advance_state()
        .unwrap_or_else(|error| panic!("{name}: accept initial step: {error}"));
    device
        .try_set_analysis_step(false, false)
        .unwrap_or_else(|error| panic!("{name}: leave initial step: {error}"));
}

fn qualify_shipped_model(case: &shipped_catalog::ShippedModel) -> serde_json::Value {
    let name = case.name;
    let frontend_started = Instant::now();
    let runtime = case.compile();
    let frontend_elapsed = frontend_started.elapsed();

    let model = Arc::new(runtime.model);
    let terminal_nodes = (1..=model.num_terminals).collect::<Vec<_>>();
    let native_started = Instant::now();
    let mut device = VerilogADevice::try_new_with_canonical_ir(
        format!("{name}_native_qualification"),
        Arc::clone(&model),
        &runtime.canonical_ir,
        &terminal_nodes,
    )
    .unwrap_or_else(|error| panic!("{name}: construct native device: {error}"));
    let native_elapsed = native_started.elapsed();
    assert!(device.is_using_native(), "{name}: interpreter fallback");
    let plan_stats = device.native_plan_stats();
    assert_eq!(plan_stats.evaluation_kernel_entry_points, 1);
    assert_eq!(plan_stats.stamp_kernel_entry_points, 1);
    if matches!(name, "hicuml0" | "hicuml2") {
        device
            .try_set_analysis_type(2)
            .unwrap_or_else(|error| panic!("{name}: set transient analysis: {error}"));
    }

    let terminal_count = model.num_terminals;
    let internal_count = device.num_internal_nodes();
    let branch_count = device.num_branch_unknowns();
    let internal_indices =
        ((terminal_count + 1)..=(terminal_count + internal_count)).collect::<Vec<_>>();
    device.set_internal_node_indices(&internal_indices);
    let branch_indices = ((terminal_count + internal_count + 1)
        ..=(terminal_count + internal_count + branch_count))
        .collect::<Vec<_>>();
    device
        .try_set_branch_current_indices(&branch_indices)
        .unwrap_or_else(|error| panic!("{name}: set branch-current indices: {error}"));

    let mut solution = vec![0.0_f64; (terminal_count + internal_count + branch_count).max(1)];
    let (terminals, other) = solution.split_at_mut(terminal_count);
    case.apply_bias(
        &runtime.canonical_ir,
        terminals,
        &mut other[..internal_count],
    );
    let charge_control = case.charge_control(&runtime.canonical_ir).map(|control| {
        let mut charged = device.clone();
        for &(parameter, value) in control.parameters {
            assert!(
                charged.try_set_parameter(parameter, value).unwrap(),
                "{name}: {parameter}"
            );
        }
        (charged, control.expected)
    });
    initialize(name, &mut device, &solution);

    let currents = device
        .try_evaluate()
        .unwrap_or_else(|error| panic!("{name}: native evaluation: {error}"));
    assert_eq!(currents.len(), model.stamp_programs.len());
    let finite_currents = currents.iter().filter(|value| value.is_finite()).count();
    assert!(finite_currents > 0, "{name}: no finite native currents");
    assert_eq!(
        finite_currents,
        currents.len(),
        "{name}: non-finite native currents"
    );

    let mut matrix_entries = 0_usize;
    let mut rhs_entries = 0_usize;
    device
        .try_stamp(
            &solution,
            |row, column, value| {
                assert!(
                    value.is_finite(),
                    "{name}: non-finite matrix entry ({row}, {column})"
                );
                matrix_entries += 1;
            },
            |row, value| {
                assert!(value.is_finite(), "{name}: non-finite RHS entry {row}");
                rhs_entries += 1;
            },
        )
        .unwrap_or_else(|error| panic!("{name}: native stamp: {error}"));
    assert!(matrix_entries > 0, "{name}: no matrix entries");
    assert!(rhs_entries > 0, "{name}: no RHS entries");

    let expected_charge = charge_control.map(|(mut charged, expected)| {
        device
            .try_stamp_reactive(&solution, |row, column, value| {
                assert_eq!(
                    value, 0.0,
                    "{name}: unexpected default charge at ({row}, {column})"
                );
            })
            .unwrap();
        assert!(
            charged.is_using_native(),
            "{name}: interpreter fallback on charge control"
        );
        charged.try_resolve_parameter_defaults().unwrap();
        charged.try_set_analysis_type(1).unwrap();
        initialize(name, &mut charged, &solution);
        assert!(
            charged
                .try_evaluate()
                .unwrap()
                .iter()
                .all(|value| value.is_finite())
        );
        device = charged;
        expected
    });
    let mut measured_charge = Vec::new();
    let mut reactive_entries = 0_usize;
    device
        .try_stamp_reactive(&solution, |row, column, value| {
            assert!(
                value.is_finite(),
                "{name}: non-finite reactive entry ({row}, {column})"
            );
            if expected_charge.is_some() {
                measured_charge.push((row, column, value));
            }
            reactive_entries += 1;
        })
        .unwrap_or_else(|error| panic!("{name}: native reactive stamp: {error}"));
    case.check_reactive_count(reactive_entries);
    if let Some(expected) = expected_charge {
        let mut admittance = Vec::new();
        const FREQUENCY: f64 = 1e6;
        device
            .try_stamp_small_signal_complex(&solution, FREQUENCY, |r, c, re, im| {
                assert!(
                    re.is_finite() && im.is_finite(),
                    "{name}: non-finite AC entry"
                );
                if im != 0.0 {
                    admittance.push((r, c, im));
                }
            })
            .unwrap();
        for (kind, mut entries, scale) in [
            ("C", measured_charge, 1.0),
            ("Im(Y)", admittance, std::f64::consts::TAU * FREQUENCY),
        ] {
            entries.sort_unstable_by_key(|&(r, c, _)| (r, c));
            assert_eq!(entries.len(), expected.len(), "{name}: {kind} entry count");
            for ((r, c, value), (row, column, cap)) in
                entries.into_iter().zip(expected.iter().copied())
            {
                assert_eq!((r, c), (row, column), "{name}: {kind} entry position");
                let target = scale * cap;
                assert!(
                    (value / target - 1.0).abs() <= 8.0 * f64::EPSILON,
                    "{name}: {kind} at ({r}, {c}) was {value:e}, expected {target:e}"
                );
            }
        }
    }

    eprintln!(
        "native-shipped model={name} frontend_ms={:.3} native_ms={:.3} code_bytes={} code_chunks={} currents={} matrix_entries={matrix_entries} rhs_entries={rhs_entries} reactive_entries={reactive_entries}",
        frontend_elapsed.as_secs_f64() * 1_000.0,
        native_elapsed.as_secs_f64() * 1_000.0,
        device.native_code_size_bytes(),
        device.native_chunk_count(),
        finite_currents,
    );
    serde_json::json!({
        "frontend_ms": frontend_elapsed.as_secs_f64() * 1_000.0,
        "native_ms": native_elapsed.as_secs_f64() * 1_000.0,
        "code_bytes": device.native_code_size_bytes(),
        "code_chunks": device.native_chunk_count(),
        "currents": finite_currents,
        "matrix_entries": matrix_entries,
        "rhs_entries": rhs_entries,
        "reactive_entries": reactive_entries,
    })
}
