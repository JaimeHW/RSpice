#![allow(dead_code)]

use std::collections::HashMap;
use std::ffi::OsString;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};

use rspice_veriloga::canonical_ir::CanonicalIrArtifact;
use rspice_veriloga::device::VerilogADevice;
use rspice_veriloga::{CompiledModel, CompilerOptions, VerilogACompiler};

pub const BSIM4_VA_ENV: &str = "RSPICE_BSIM4_VA";

#[derive(Debug, Clone)]
pub struct DeviceFixture {
    pub model: CompiledModel,
    /// Held in every configuration, not only the native one. A grouped-noise
    /// model refuses to construct without it — "no legacy fallback is
    /// permitted" — and every compiler writes `noise_process_schema = 1`, so
    /// the interpreter build needs the artifact for exactly the same reason
    /// the engine's own builder passes one.
    pub canonical_ir: rspice_veriloga::canonical_ir::CanonicalIrArtifact,
}

impl DeviceFixture {
    pub fn compile(source: &str) -> Self {
        Self::compile_with(source, CompilerOptions::default())
    }

    /// [`Self::compile`] with each contribution statement its own equation
    /// ([`CompilerOptions::equation_per_statement`]), for a test that reads
    /// the statements written on one branch apart.
    pub fn compile_per_statement(source: &str) -> Self {
        Self::compile_with(
            source,
            CompilerOptions {
                equation_per_statement: true,
                ..CompilerOptions::default()
            },
        )
    }

    /// [`Self::compile`] with `options`.
    pub fn compile_with(source: &str, options: CompilerOptions) -> Self {
        let compiler = VerilogACompiler::new(options);
        // Runtime compilation pairs both artifacts and renumbers state per
        // source site. Separately compiled legacy bytecode retains independent
        // derivative histories and cannot be paired with a canonical artifact.
        let report = compiler
            .compile_runtime(source, None)
            .expect("runtime compilation failed");
        Self {
            model: report.model,
            canonical_ir: report.canonical_ir,
        }
    }

    pub fn device(&self, name: &str, nodes: &[usize]) -> VerilogADevice {
        self.try_device(name, nodes)
            .expect("native device construction failed")
    }

    /// Publish a device's named variables so a test can read one back.
    ///
    /// An evaluation computes what the equations read; a name a test asserts on
    /// comes from the observation pass, and asks for it here.
    pub fn observe(&self, device: &mut VerilogADevice) {
        device
            .observe_variables(&self.canonical_ir)
            .expect("observation pass publishes the named variables");
    }

    pub fn try_device(
        &self,
        name: &str,
        nodes: &[usize],
    ) -> Result<VerilogADevice, rspice_veriloga::vm::VmError> {
        VerilogADevice::try_new_with_canonical_ir(
            name,
            self.model.clone(),
            &self.canonical_ir,
            nodes,
        )
    }

    /// The device the *bytecode* lowering produces from the same compilation.
    ///
    /// [`Self::try_device`] pairs the canonical artifact, so it is the CFG
    /// lowering; this one hands the backend only the `CompiledModel`, which is
    /// the lowering the interpreter executes. A route-parity test needs both
    /// out of one `compile_runtime`, because separately compiled artifacts
    /// renumber state and could not be compared step for step.
    ///
    /// Reachable only where the bytecode backend is: a non-`native` build, or
    /// `native-bytecode-contract-tests`. Elsewhere native construction refuses
    /// an absent artifact, and that refusal is what this returns.
    pub fn try_bytecode_device(
        &self,
        name: &str,
        nodes: &[usize],
    ) -> Result<VerilogADevice, rspice_veriloga::vm::VmError> {
        VerilogADevice::try_new(name, self.model.clone(), nodes)
    }
}

impl Deref for DeviceFixture {
    type Target = CompiledModel;

    fn deref(&self) -> &Self::Target {
        &self.model
    }
}

impl DerefMut for DeviceFixture {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.model
    }
}

pub fn optional_bsim4_va_path(manifest_dir: &str) -> Option<PathBuf> {
    let fallback = Path::new(manifest_dir)
        .join("..")
        .join("..")
        .join("models")
        .join("veriloga")
        .join("bsim4.va");
    optional_bsim4_va_path_from(std::env::var_os(BSIM4_VA_ENV), &fallback)
}

pub fn optional_bsim4_va_path_from(
    configured: Option<OsString>,
    fallback: &Path,
) -> Option<PathBuf> {
    if let Some(raw) = configured {
        let path = PathBuf::from(raw);
        assert!(
            path.is_file(),
            "{BSIM4_VA_ENV} must point at an externally supplied BSIM4 Verilog-A source file: {}",
            path.display()
        );
        return Some(path);
    }

    fallback.is_file().then(|| fallback.to_path_buf())
}

/// The repository's Verilog-A model tree.
pub fn model_root() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("models")
        .join("veriloga");
    assert!(root.exists(), "model tree missing: {}", root.display());
    root
}

pub fn artifact(source: &str) -> CanonicalIrArtifact {
    VerilogACompiler::default()
        .compile_canonical_ir(source)
        .expect("fixture must compile to canonical IR")
}

/// Collect matrix and RHS stamps into maps for inspection.
pub fn collect_stamps(
    device: &mut VerilogADevice,
    voltages: &[f64],
) -> (HashMap<(usize, usize), f64>, HashMap<usize, f64>) {
    let mut matrix: HashMap<(usize, usize), f64> = HashMap::new();
    let mut rhs: HashMap<usize, f64> = HashMap::new();
    device.stamp(
        voltages,
        |row, col, value| *matrix.entry((row, col)).or_insert(0.0) += value,
        |node, value| *rhs.entry(node).or_insert(0.0) += value,
    );
    (matrix, rhs)
}

/// HiSIM-SOTB 1.3.0 at equilibrium, through the runtime backend the
/// caller selected. The source and drain terminals are shorted to dp and
/// sp respectively. Their four real AC entries follow the two one-sided
/// DC slopes checked independently in the generated-model tests.
pub fn check_sotb_equilibrium(mut device: VerilogADevice) {
    // The Newton slopes used by the equilibrium tangent must be local to
    // this evaluation. Retaining them blocks harmonic balance and shooting.
    let retained = device.retained_variables();
    assert!(retained.is_empty(), "unexpected SOTB history {retained:?}");
    let mut next = 5..;
    device.set_internal_node_indices(
        &next
            .by_ref()
            .take(device.num_internal_nodes())
            .collect::<Vec<_>>(),
    );
    device.set_branch_current_indices(
        &next
            .by_ref()
            .take(device.num_branch_unknowns())
            .collect::<Vec<_>>(),
    );
    let bias = vec![0.0; next.start - 1];
    device.try_begin_analysis(1).unwrap();
    device.try_set_analysis_step(true, false).unwrap();
    device
        .try_stamp(&bias, |_, _, _| {}, |_, rhs| assert_eq!(rhs, 0.0))
        .unwrap();
    device.try_advance_state().unwrap();
    device.try_set_analysis_step(false, false).unwrap();

    let mut block = [[0.; 2]; 2];
    device
        .try_stamp_small_signal_complex(&bias, 1.0, |row, col, re, im| {
            assert!(re.is_finite() && im.is_finite());
            if (11..=12).contains(&row) && (11..=12).contains(&col) {
                block[row - 11][col - 11] += re;
            }
        })
        .unwrap();
    const G: f64 = 1.803_769_64e-7;
    for (row, signs) in block.into_iter().zip([[1., -1.], [-1., 1.]]) {
        for (value, sign) in row.into_iter().zip(signs) {
            assert!((value / G - sign).abs() <= 1e-5, "{block:?}");
        }
    }
}
