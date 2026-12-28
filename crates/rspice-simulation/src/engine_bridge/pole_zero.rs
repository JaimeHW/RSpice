//! Pole-zero analysis over the engine bridge.

use rspice_core::abort_signal::AbortSignal;
use rspice_core::engine::NodeResolver;

use super::{EngineBridge, ensure_not_aborted};
use crate::error::SimulationError;
use crate::results::SimulationResult;
use rspice_results::pole_zero::PoleZeroRootSetEvidence;
use rspice_results::pole_zero::PoleZeroSpectrumCertificate;
use rspice_simulation_contract::config::{PoleZeroConfig, PzAnalysisType};

impl EngineBridge {
    /// Run pole-zero analysis.
    pub(super) fn run_pz(
        &self,
        netlist: &rspice_core::Netlist,
        config: &PoleZeroConfig,
        abort: &dyn AbortSignal,
    ) -> Result<SimulationResult, SimulationError> {
        ensure_not_aborted(abort)?;
        let engine = self.engine_for_netlist(netlist);
        let resolver = NodeResolver::build_with_abort(&engine, netlist, abort)
            .map_err(|error| self.translate_error(error))?;
        let node = |name: &str, role: &str| {
            resolver
                .resolve(name, role)
                .map_err(|error| self.translate_error(error))
        };
        let input_idx = node(&config.input_node, "The pole-zero input")?;
        let input_ref_idx = node(&config.input_ref, "The pole-zero input's reference")?;
        let output_idx = node(&config.output_node, "The pole-zero output")?;
        let output_ref_idx = node(&config.output_ref, "The pole-zero output's reference")?;

        let (input_pos, input_neg, input_sign) =
            canonicalize_port(input_idx, input_ref_idx, "input")?;
        let (output_pos, output_neg, output_sign) =
            canonicalize_port(output_idx, output_ref_idx, "output")?;

        let input_is_current = config.transfer_type.trim().eq_ignore_ascii_case("CUR");
        let (compute_poles, compute_zeros) = match config.analysis_type {
            PzAnalysisType::PolesOnly => (true, false),
            PzAnalysisType::ZerosOnly => (false, true),
            PzAnalysisType::PoleZero => (true, true),
        };

        let pz_result = engine
            .run_pz_ports_with_abort(
                netlist,
                input_pos,
                input_neg,
                output_pos,
                output_neg,
                input_is_current,
                compute_poles,
                compute_zeros,
                abort,
            )
            .map_err(|e| self.translate_error(e))?;
        Self::pole_zero_result(pz_result, input_sign * output_sign, abort)
    }

    /// Retain one pole-zero solve, its DC gain scaled by `gain_sign`: the
    /// sign the solve's port orientation took from the requested one.
    pub(super) fn pole_zero_result(
        pz_result: rspice_core::analysis::PoleZeroResult,
        gain_sign: f64,
        abort: &dyn AbortSignal,
    ) -> Result<SimulationResult, SimulationError> {
        if pz_result.dc_gain.is_some_and(|gain| !gain.is_finite())
            || pz_result
                .poles
                .iter()
                .chain(&pz_result.zeros)
                .any(|value| !value.re.is_finite() || !value.im.is_finite())
        {
            return Err(SimulationError::SolverError(
                "pole-zero engine returned a non-finite pole, zero, or gain".to_owned(),
            ));
        }

        let mut poles = Vec::with_capacity(pz_result.poles.len());
        for pole in &pz_result.poles {
            ensure_not_aborted(abort)?;
            poles.push((pole.re, pole.im));
        }
        let mut zeros = Vec::with_capacity(pz_result.zeros.len());
        for zero in &pz_result.zeros {
            ensure_not_aborted(abort)?;
            zeros.push((zero.re, zero.im));
        }

        Ok(SimulationResult::PoleZero {
            poles,
            zeros,
            pole_evidence: retained_root_evidence(&pz_result.pole_evidence)?,
            zero_evidence: retained_root_evidence(&pz_result.zero_evidence)?,
            gain: pz_result.dc_gain.map(|gain| gain_sign * gain),
        })
    }
}

fn retained_certificate(
    certificate: rspice_core::analysis::pole_zero::SpectrumCertificate,
) -> Result<PoleZeroSpectrumCertificate, SimulationError> {
    Ok(PoleZeroSpectrumCertificate {
        asymptotically_stable: certificate.asymptotically_stable,
        problem_order: u64::try_from(certificate.problem_order).map_err(|_| {
            SimulationError::SolverError(
                "pole-zero certificate problem order exceeds the retained result contract"
                    .to_owned(),
            )
        })?,
        infinite_count: u64::try_from(certificate.infinite_count).map_err(|_| {
            SimulationError::SolverError(
                "pole-zero certificate infinite-root count exceeds the retained result contract"
                    .to_owned(),
            )
        })?,
        max_backward_error: certificate.max_backward_error,
        qualification_tolerance: certificate.qualification_tolerance,
    })
}

fn retained_root_evidence(
    evidence: &rspice_core::analysis::pole_zero::RootSetEvidence,
) -> Result<PoleZeroRootSetEvidence, SimulationError> {
    use rspice_core::analysis::pole_zero::RootSetEvidence;

    match evidence {
        RootSetEvidence::NotRequested => Ok(PoleZeroRootSetEvidence::NotRequested),
        RootSetEvidence::QualifiedEmpty { certificate } => {
            Ok(PoleZeroRootSetEvidence::QualifiedEmpty {
                certificate: retained_certificate(*certificate)?,
            })
        }
        RootSetEvidence::Qualified { certificate } => Ok(PoleZeroRootSetEvidence::Qualified {
            certificate: retained_certificate(*certificate)?,
        }),
        RootSetEvidence::Approximate { certificate } => Ok(PoleZeroRootSetEvidence::Approximate {
            certificate: retained_certificate(*certificate)?,
        }),
    }
}

fn canonicalize_port(
    pos: usize,
    neg: usize,
    label: &str,
) -> Result<(usize, Option<usize>, f64), SimulationError> {
    if pos == neg {
        return Err(SimulationError::InvalidConfig(format!(
            "Invalid {} port: positive and reference nodes are the same",
            label
        )));
    }
    if pos != 0 {
        return Ok((pos, if neg == 0 { None } else { Some(neg) }, 1.0));
    }
    if neg == 0 {
        return Err(SimulationError::InvalidConfig(format!(
            "Invalid {} port: ground-ground is not allowed",
            label
        )));
    }
    Ok((neg, None, -1.0))
}

#[cfg(test)]
mod tests {
    use rspice_core::abort_signal::ImmediateAbort;

    use super::*;

    const DECK: &str = "\
pole-zero bridge
V1 in 0 1
R1 in out 1k
C1 out 0 1n
.end
";

    fn config() -> PoleZeroConfig {
        PoleZeroConfig {
            input_node: "in".to_string(),
            input_ref: "0".to_string(),
            output_node: "out".to_string(),
            output_ref: "0".to_string(),
            transfer_type: "VOL".to_string(),
            analysis_type: PzAnalysisType::PoleZero,
        }
    }

    /// The abort is heard before a node's name is looked up, so a cancelled
    /// run reports `Aborted` rather than the name it would also have refused.
    #[test]
    fn a_cancelled_run_is_not_reported_as_a_configuration_error() {
        let netlist = rspice_core::Netlist::parse(DECK).expect("deck parses");
        let mut invalid = config();
        invalid.input_node = "no_such_node".to_string();

        let result = EngineBridge::new().run_pz(&netlist, &invalid, &ImmediateAbort);

        assert!(matches!(result, Err(SimulationError::Aborted)));
    }

    /// The node the deck calls `3` is its second: `R1` and `C1` give it the
    /// pole at 1/(1k * 1n) alone, so a zero cancels the slower pole of the
    /// circuit, which the deck's last node has.
    #[test]
    fn a_number_names_the_port_the_deck_calls_by_it() {
        let netlist = rspice_core::Netlist::parse(
            "numbered ports\nV1 1 0 1\nR1 1 3 1k\nC1 3 0 1n\nE1 4 0 3 0 1\n\
             R2 4 2 10k\nC2 2 0 1n\n.end\n",
        )
        .expect("deck parses");
        let ports = PoleZeroConfig {
            input_node: "1".to_string(),
            output_node: "3".to_string(),
            ..config()
        };
        let result = EngineBridge::new()
            .run_pz(&netlist, &ports, &rspice_core::abort_signal::NoAbort)
            .expect("runs");
        let SimulationResult::PoleZero { poles, zeros, .. } = result else {
            panic!("a pole-zero result");
        };
        let mut own = poles
            .iter()
            .filter(|pole| zeros.iter().all(|zero| (zero.0 - pole.0).abs() > 1.0));
        let pole = own.next().expect("a pole of the node's own");
        assert!((pole.0 + 1e6).abs() < 1.0, "{poles:?} {zeros:?}");
        assert!(own.next().is_none(), "{poles:?} {zeros:?}");
    }

    #[test]
    fn a_ground_referenced_port_keeps_its_sign() {
        let (pos, neg, sign) = canonicalize_port(3, 0, "input").expect("node-to-ground is a port");

        assert_eq!((pos, neg), (3, None));
        assert_eq!(sign, 1.0);
    }

    #[test]
    fn an_inverted_port_is_canonicalized_and_carries_the_sign() {
        // V(0, n) is measured as -V(n, 0); the port is flipped and the sign
        // is what puts the measurement back the right way up.
        let (pos, neg, sign) = canonicalize_port(0, 4, "output").expect("ground-to-node is a port");

        assert_eq!((pos, neg), (4, None));
        assert_eq!(sign, -1.0);
    }

    #[test]
    fn degenerate_ports_are_rejected_rather_than_solved() {
        assert!(matches!(
            canonicalize_port(2, 2, "input"),
            Err(SimulationError::InvalidConfig(_))
        ));
        assert!(matches!(
            canonicalize_port(0, 0, "output"),
            Err(SimulationError::InvalidConfig(_))
        ));
    }

    #[test]
    fn core_root_evidence_is_retained_without_losing_certificate_fields() {
        let mut certificate = rspice_core::analysis::pole_zero::SpectrumCertificate::exact(1, 0)
            .expect("canonical certificate");
        certificate.asymptotically_stable = Some(true);
        let retained = retained_root_evidence(
            &rspice_core::analysis::pole_zero::RootSetEvidence::Qualified { certificate },
        )
        .expect("supported core evidence converts");

        assert_eq!(
            retained,
            PoleZeroRootSetEvidence::Qualified {
                certificate: PoleZeroSpectrumCertificate {
                    asymptotically_stable: Some(true),
                    problem_order: 1,
                    infinite_count: 0,
                    max_backward_error: certificate.max_backward_error,
                    qualification_tolerance: certificate.qualification_tolerance,
                },
            }
        );
    }
}
