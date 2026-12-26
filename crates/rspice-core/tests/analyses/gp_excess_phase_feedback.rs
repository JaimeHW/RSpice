//! Resuming a Gummel-Poon stage with excess phase inside its own feedback.
//!
//! RB/RC/RE, collector feedback and emitter degeneration leave every
//! transistor terminal unknown. The large-signal decks add nonlinear RB,
//! Early/high-injection terms and bias-dependent diffusion charge.
use rspice_core::engine::{TransientCheckpoint, TransientCheckpointEncoding, TransientStartupMode};
use rspice_core::numerics::integration::IntegrationMethod;
use rspice_core::{Engine, Netlist, SimulationConfig, SpiceDialect};

struct Case {
    name: &'static str,
    source: &'static str,
    /// Node voltages an operating point starts from, for an NPN.
    held: [Option<(&'static str, f64)>; 2],
    startup: TransientStartupMode,
}

const CASES: [Case; 4] = [
    Case {
        name: "linear PTF90",
        source: include_str!("../testdata/gp_feedback_linear_p90.cir"),
        held: [None; 2],
        startup: TransientStartupMode::OperatingPoint,
    },
    Case {
        name: "nonlinear PTF90",
        source: include_str!("../testdata/gp_feedback_nonlinear_p90.cir"),
        held: [None; 2],
        startup: TransientStartupMode::OperatingPoint,
    },
    Case {
        name: "nonlinear PTF90 IC",
        source: include_str!("../testdata/gp_feedback_nonlinear_p90.cir"),
        held: [Some(("b", 0.7)), Some(("c", 0.9))],
        startup: TransientStartupMode::OperatingPoint,
    },
    Case {
        name: "nonlinear PTF90 UIC",
        source: include_str!("../testdata/gp_feedback_nonlinear_p90.cir"),
        held: [None; 2],
        startup: TransientStartupMode::Uic,
    },
];

impl Case {
    fn source(&self, polarity: f64) -> String {
        let mut source = self.source.to_owned();
        for (node, voltage) in self.held.into_iter().flatten() {
            source += &format!(".ic V({node})={}\n", polarity * voltage);
        }
        source += ".end\n";
        if polarity < 0.0 {
            source = source
                .replace("NPN(", "PNP(")
                .replace("VS supply 0 ", "VS supply 0 -")
                .replace("DC 0.78 SIN(0.78 ", "DC -0.78 SIN(-0.78 -");
        }
        source
    }
}

fn config() -> SimulationConfig {
    let mut config = SimulationConfig {
        integration_method: IntegrationMethod::Trapezoidal,
        ..SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice)
    };
    // Remove the separate numerical nodal shunt as well as authored GMIN.
    config.convergence_config.gmin_target = 0.0;
    config
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn adaptive_feedback_checkpoints_preserve_the_accepted_trajectory() {
    for case in &CASES {
        for polarity in [1.0, -1.0] {
            // Exact resume is independent of the accuracy target.
            let source = case.source(polarity);
            assert!(source.contains(" RELTOL=1e-8 "));
            let netlist =
                Netlist::parse(&source.replace(" RELTOL=1e-8 ", " RELTOL=1e-5 ")).unwrap();
            let engine = Engine::new(config());
            // An off-grid checkpoint splits an adaptive interval. Resume
            // must retain the controller, nonlinear storage and phase state.
            let (full, checkpoints) = engine
                .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                    &netlist,
                    4.8e-9,
                    8e-12,
                    case.startup,
                    &[1.911e-9],
                    &rspice_core::NoAbort,
                )
                .unwrap_or_else(|e| panic!("{}/{polarity}: {e}", case.name));
            let checkpoint = TransientCheckpoint::from_bytes(
                &checkpoints[0]
                    .checkpoint
                    .to_bytes(TransientCheckpointEncoding::Packed)
                    .unwrap(),
            )
            .unwrap();
            let (resumed, _) = engine
                .run_tran_resume_with_abort(
                    &netlist,
                    &checkpoint,
                    4.8e-9,
                    8e-12,
                    &rspice_core::NoAbort,
                )
                .unwrap_or_else(|e| panic!("resume {}/{polarity}: {e}", case.name));
            let offset = full
                .time
                .iter()
                .position(|t| t.to_bits() == checkpoint.time.to_bits())
                .unwrap();
            assert_eq!(
                resumed.time,
                full.time[offset..],
                "grid {}/{polarity}",
                case.name
            );
            assert_eq!(resumed.step_sizes[1..], full.step_sizes[offset + 1..]);
            assert_eq!(resumed.voltages.len(), full.voltages.len());
            assert_eq!(resumed.branch_currents.len(), full.branch_currents.len());
            for (a, b) in resumed
                .voltages
                .iter()
                .chain(&resumed.branch_currents)
                .zip(full.voltages.iter().chain(&full.branch_currents))
            {
                assert_eq!(a, &b[offset..], "state {}/{polarity}", case.name);
            }
        }
    }
}
