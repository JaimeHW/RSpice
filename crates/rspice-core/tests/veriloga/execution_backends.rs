//! Every result names the code that ran it: the Verilog-A runtime this build
//! runs runtime-compiled modules on, the generated compact models, the
//! Verilog host and XSPICE's event-driven models.

use rspice_core::backends::{AnalogBackend, BackendRecorder, DigitalBackend, ExecutionBackends};
use rspice_core::engine::{SimulationConfig, SpiceDialect};
use rspice_core::{Engine, Netlist};
use std::sync::atomic::{AtomicU64, Ordering};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// The runtime a native build runs Verilog-A on, and every other host build.
const RUNTIME: AnalogBackend = if cfg!(feature = "veriloga-native") {
    AnalogBackend::NativeJit
} else {
    AnalogBackend::Interpreter
};

struct SourceFile(std::path::PathBuf);

impl SourceFile {
    fn new(extension: &str, source: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "rspice_execution_backends_{}_{}.{extension}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, source).expect("write source file");
        Self(path)
    }

    fn path(&self) -> String {
        self.0.display().to_string().replace('\\', "/")
    }
}

impl Drop for SourceFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// What the operating point of `deck` ran.
fn ran(deck: &str) -> ExecutionBackends {
    ran_as(SpiceDialect::Ngspice, deck)
}

/// What the operating point of `deck` ran, read in `dialect`.
fn ran_as(dialect: SpiceDialect, deck: &str) -> ExecutionBackends {
    let netlist =
        Netlist::parse(deck).unwrap_or_else(|error| panic!("deck parses: {error}\n{deck}"));
    let recorder = BackendRecorder::new();
    {
        let _recording = recorder.install();
        Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
            .run_dc_op(&netlist)
            .unwrap_or_else(|error| panic!("the operating point solves: {error}\n{deck}"));
    }
    recorder.snapshot().expect("the run built a circuit")
}

const RESISTOR: &str = "`include \"disciplines.vams\"\n\
                        module vres(p, n);\n\
                        \x20 inout p, n;\n\
                        \x20 electrical p, n;\n\
                        \x20 parameter real r = 1000.0 from (0:inf);\n\
                        \x20 analog I(p, n) <+ V(p, n) / r;\n\
                        endmodule\n";

#[test]
fn built_in_devices_name_no_backend() {
    let ran = ran("* divider\nv1 in 0 1\nr1 in out 1k\nr2 out 0 1k\n.op\n.end\n");
    assert_eq!(ran, ExecutionBackends::default());
    assert_eq!(ran.to_string(), "analog: built-in devices; digital: none");
}

#[test]
fn a_runtime_compiled_module_names_the_runtime_of_this_build() {
    let model = SourceFile::new("va", RESISTOR);
    let ran = ran(&format!(
        "* divider\nv1 in 0 1\nx1 in out vres r=1k\nr2 out 0 1k\n.va \"{}\" vres\n.op\n.end\n",
        model.path()
    ));
    assert_eq!(ran.analog, [RUNTIME]);
    assert!(ran.digital.is_empty(), "{ran}");
    assert_eq!(
        ran.to_string(),
        format!(
            "analog: {}; digital: none; runtime limexp: strict",
            RUNTIME.label()
        )
    );
}

#[test]
fn a_result_names_the_runtime_limexp_equation() {
    use rspice_veriloga_runtime::LimexpMode;
    let model = SourceFile::new("va", RESISTOR);
    let mut combined = ExecutionBackends::default();
    for mode in [LimexpMode::Strict, LimexpMode::Legacy] {
        let result = ran(&format!(
            "* conductance\n.options limexp={}\nv1 in 0 1\nx1 in 0 vres\n.va \"{}\" vres\n.op\n.end\n",
            mode.keyword(),
            model.path()
        ));
        assert_eq!(result.runtime_limexp, Some(mode));
        assert!(result.generated_limexp.is_none());
        combined.merge(&result);
    }
    assert!(combined.mixed_runtime_limexp);
    assert_eq!(combined.runtime_limexp, None);
    assert!(
        combined
            .to_string()
            .contains("runtime limexp: strict, legacy")
    );
}

/// A small-signal analysis names what measured the runtime module's
/// linearization and its noise: the runtime of this build alone. An operating
/// point names none.
#[test]
fn a_small_signal_analysis_names_what_measured_the_runtime_module() {
    let model = SourceFile::new(
        "va",
        "`include \"disciplines.vams\"\n\
         module nres(p, n);\n\
         \x20 inout p, n;\n\
         \x20 electrical p, n;\n\
         \x20 parameter real r = 1000.0 from (0:inf);\n\
         \x20 analog I(p, n) <+ V(p, n) / r + white_noise(1.6e-20, \"thermal\");\n\
         endmodule\n",
    );
    let netlist = Netlist::parse(&format!(
        "* divider\nv1 in 0 dc 1 ac 1\nx1 in out nres r=1k\nr2 out 0 1k\n.va \"{}\" nres\n.end\n",
        model.path()
    ))
    .expect("deck parses");
    let ran = |analysis: &dyn Fn(&Engine)| {
        let recorder = BackendRecorder::new();
        {
            let _recording = recorder.install();
            analysis(&Engine::new(SimulationConfig::default()));
        }
        recorder.snapshot().expect("the run built a circuit")
    };
    let op = ran(&|engine| {
        engine
            .run_dc_op(&netlist)
            .expect("the operating point solves");
    });
    assert_eq!(op.small_signal, None, "{op}");
    let ac = ran(&|engine| {
        engine
            .run_ac(&netlist, &[1.0e3, 1.0e6])
            .expect("the sweep solves");
    });
    assert_eq!(ac.small_signal, Some(RUNTIME), "{ac}");
    assert_eq!(
        ac.to_string(),
        format!(
            "analog: {0}; small-signal: {0}; digital: none; runtime limexp: strict",
            RUNTIME.label()
        )
    );
    let noise = ran(&|engine| {
        engine
            .run_noise(&netlist, 1, &[1.0e3], 300.15)
            .expect("the noise sweep solves");
    });
    assert_eq!(noise.small_signal, Some(RUNTIME), "{noise}");
    assert_eq!(
        noise.to_string(),
        format!(
            "analog: {0}; small-signal: {0}; digital: none; runtime limexp: strict",
            RUNTIME.label()
        )
    );
}

/// A design whose discrete half drives the deck through the boundary inside
/// it: the Verilog host runs it, and with no analog block of its own no
/// Verilog-A runtime is named.
#[test]
fn a_mixed_design_names_the_verilog_host() {
    let design = SourceFile::new(
        "vams",
        "`include \"disciplines.vams\"\n\
         `timescale 1ns/1ps\n\
         module drv(o);\n\
         \x20 output o;\n\
         \x20 reg o;\n\
         \x20 initial o = 1'b1;\n\
         endmodule\n\
         module t(n);\n\
         \x20 inout n;\n\
         \x20 electrical n;\n\
         \x20 drv u(n);\n\
         endmodule\n",
    );
    let ran = ran(&format!(
        "* held one\n.hdl \"{}\" module=t\n.param vcc=3.3\nxt out t\nrload out 0 1k\n.op\n.end\n",
        design.path()
    ));
    assert_eq!(ran.digital, [DigitalBackend::VerilogHost], "{ran}");
    assert!(ran.analog.is_empty(), "{ran}");
}

/// An authored event-driven code model is XSPICE's digital engine; the
/// bridges into and out of it are part of that engine too.
#[test]
fn an_xspice_digital_model_names_xspice() {
    let ran = ran("* inverter\n\
         v1 in 0 1\n\
         a1 [in] [din] adc1\n\
         .model adc1 adc_bridge(in_low=0.3 in_high=0.7)\n\
         a2 din dout inv1\n\
         .model inv1 d_inverter\n\
         a3 [dout] [out] dac1\n\
         .model dac1 dac_bridge(out_low=0 out_high=1)\n\
         r1 out 0 1k\n\
         .op\n\
         .end\n");
    assert_eq!(ran.digital, [DigitalBackend::Xspice], "{ran}");
    assert!(ran.analog.is_empty(), "{ran}");
}

#[cfg(feature = "veriloga-model-diode-cmc")]
#[test]
fn a_generated_compact_model_is_named_by_its_module() {
    let ran = ran(
        "* diode\n.options limexp=strict\nv1 in 0 0.6\nr1 in a 1k\nxd a 0 diode_cmc\n.op\n.end\n",
    );
    assert_eq!(
        ran.generated_limexp,
        Some(rspice_veriloga_runtime::LimexpMode::Legacy)
    );
    assert!(ran.runtime_limexp.is_none());
    assert_eq!(ran.analog, [AnalogBackend::GeneratedModel], "{ran}");
    assert!(
        ran.generated_models
            .iter()
            .any(|model| model.eq_ignore_ascii_case("diode_cmc")),
        "{ran}"
    );
}
