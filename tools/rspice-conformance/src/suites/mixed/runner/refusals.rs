//! Negative circuit controls. Keep the expected cause independent of both
//! outcomes.tsv and the error classifier so an unchanged status is insufficient.
use super::CaseResult;

#[derive(Clone, Copy, Debug)]
pub(super) struct Refusal {
    token: &'static str,
    instance: &'static str,
    module: Option<&'static str>,
    phase: Phase,
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Preparation(&'static str),
    Execution(&'static str),
}

const DISCRETE: &str = "analysis.mixed_signal.discrete_state";
const CONTROLS: [(&str, &str, &str, Refusal); 7] = [
    (
        "C2",
        "xs",
        "pss",
        Refusal {
            token: DISCRETE,
            instance: "ABRIDGEREF",
            module: Some("adc_bridge"),
            phase: Phase::Execution("pss"),
        },
    ),
    (
        "C2",
        "mx",
        "pss",
        Refusal {
            token: DISCRETE,
            instance: "xpfd",
            module: Some("div20_pfd"),
            phase: Phase::Execution("pss"),
        },
    ),
    // The PLL refuses at the prerequisite PSS. The switched-capacitor
    // circuit below reaches the requested periodic small-signal task.
    (
        "C2",
        "mx",
        "pnoise",
        Refusal {
            token: DISCRETE,
            instance: "xpfd",
            module: Some("div20_pfd"),
            phase: Phase::Execution("pss"),
        },
    ),
    (
        "C3",
        "555",
        "op",
        Refusal {
            token: "analysis.mixed_signal.astable",
            instance: "X555.xverilog",
            module: None,
            phase: Phase::Execution("op"),
        },
    ),
    (
        "C11",
        "proc",
        "tran",
        Refusal {
            token: "netlist.code_model.outside_program",
            instance: "APROC",
            module: None,
            phase: Phase::Preparation("proc.tran.cir:7"),
        },
    ),
    (
        "C11",
        "mx",
        "pac",
        Refusal {
            token: DISCRETE,
            instance: "xclk",
            module: Some("nonov_clk"),
            phase: Phase::Execution("pac"),
        },
    ),
    (
        "C11",
        "mx",
        "pnoise",
        Refusal {
            token: DISCRETE,
            instance: "xclk",
            module: Some("nonov_clk"),
            phase: Phase::Execution("pnoise"),
        },
    ),
];

pub(super) fn expected(design: &str, variant: &str, analysis: &str) -> Option<Refusal> {
    CONTROLS
        .iter()
        .find_map(|&(id, v, a, cause)| ((id, v, a) == (design, variant, analysis)).then_some(cause))
}

impl Refusal {
    /// Require the actual failure site, independent of the diagnostic text.
    /// For example, the two noise refusals differ by a completed PSS.
    pub(super) fn verify_dispatch(
        self,
        proof: &super::live::DispatchEvidence,
        requested: &str,
        route: &str,
    ) -> Result<(), String> {
        let valid = match self.phase {
            Phase::Preparation(_) => {
                proof.preparing
                    && proof.analyses.is_empty()
                    && proof.observed.is_empty()
                    && proof.completed.is_empty()
                    && proof.snapshot.is_empty()
            }
            Phase::Execution(kind) => {
                // The manual deck queue inserts a DC seed for every PSS.
                const SEED: (&str, bool) = ("DC Operating Point", true);
                const SPECTRUM: (&str, bool) = ("PSS Spectrum", true);
                let expected: &[(&str, bool)] = match kind {
                    "op" => &[("DC Operating Point", false)],
                    "pss" => &[SEED, ("PSS", false)],
                    "pac" => &[SEED, ("PSS", true), SPECTRUM, ("PAC", false)],
                    "pnoise" => &[SEED, ("PSS", true), SPECTRUM, ("PNoise", false)],
                    _ => return Err(format!("unrecognized refusal site {kind}")),
                };
                let count = match requested {
                    "pac" | "pnoise" => 4,
                    "pss" => 3,
                    _ => 1,
                };
                !proof.preparing
                    && !proof.source.is_empty()
                    && !proof.snapshot.is_empty()
                    && !proof.receipt.is_empty()
                    && proof.analyses.len() == count
                    && proof
                        .analyses
                        .iter()
                        .collect::<std::collections::BTreeSet<_>>()
                        .len()
                        == count
                    && proof.observed.len() == expected.len()
                    && proof.completed.iter().enumerate().all(|(i, (slot, _))| {
                        expected
                            .get(*slot)
                            .is_some_and(|(label, _)| *label != SPECTRUM.0)
                            && !proof.completed[..i].iter().any(|(prev, _)| prev == slot)
                    })
                    && proof.observed.iter().zip(expected).enumerate().all(
                        |(i, ((slot, label, actual_route, ok), (name, success)))| {
                            i == *slot
                                && label == name
                                && actual_route == route
                                && ok == success
                                && (!ok
                                    || label == SPECTRUM.0
                                    || proof.completed.iter().any(|(at, _)| at == slot))
                        },
                    )
            }
        };
        if !valid {
            return Err(format!(
                "expected live {self:?} for {requested} on {route}, observed {:?}",
                proof.observed
            ));
        }
        Ok(())
    }

    pub(super) fn check(self, result: &CaseResult) -> Result<(), String> {
        let error = result
            .error
            .as_ref()
            .ok_or_else(|| format!("missing {self:?}"))?;
        let phase = match self.phase {
            Phase::Preparation(location) => {
                error.stage.as_deref() == Some("preparation")
                    && error.category == "parse"
                    && error.location.as_deref() == Some(location)
                    && error.analysis_kind.is_none()
            }
            Phase::Execution(kind) => {
                error.stage.as_deref() == Some("execution")
                    && error.category == "capability"
                    && error.analysis_kind.as_deref() == Some(kind)
                    && error.location.is_none()
            }
        };
        if result.outcome == "error"
            && result.dispatch == "simulation"
            && phase
            && error.analysis.is_none()
            && error.token_form.as_deref() == Some("structured")
            && error.token.as_deref() == Some(self.token)
            && error.instance.as_deref() == Some(self.instance)
            && error.module.as_deref() == self.module
        {
            return Ok(());
        }
        Err(format!(
            "expected {self:?}, observed {} {} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
            result.dispatch,
            error.category,
            error.stage,
            error.token,
            error.instance,
            error.module,
            error.analysis_kind,
            error.analysis,
            error.location
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::suites::mixed::case::ErrorRecord;

    #[test]
    fn a_periodic_prerequisite_must_finish_before_a_downstream_refusal() {
        let pll = expected("C2", "mx", "pnoise").unwrap();
        let filter = expected("C11", "mx", "pnoise").unwrap();
        let mut proof = super::super::live::DispatchEvidence::default();
        proof.source = "source".into();
        proof.snapshot = "snapshot".into();
        proof.receipt = "receipt".into();
        proof.analyses = vec![
            "dc".into(),
            "prerequisite".into(),
            "spectrum".into(),
            "noise".into(),
        ];
        proof
            .observed
            .push((0, "DC Operating Point".into(), "native".into(), true));
        proof.completed.push((0, Default::default()));
        proof
            .observed
            .push((1, "PSS".into(), "native".into(), false));
        let check = |cause: Refusal, proof: &_| cause.verify_dispatch(proof, "pnoise", "native");
        check(pll, &proof).unwrap();
        assert!(check(filter, &proof).is_err());
        proof.observed[1].3 = true;
        proof
            .observed
            .push((2, "PSS Spectrum".into(), "native".into(), true));
        proof
            .observed
            .push((3, "PNoise".into(), "native".into(), false));
        assert!(check(filter, &proof).is_err());
        proof.completed.push((1, Default::default()));
        check(filter, &proof).unwrap();
        assert!(check(pll, &proof).is_err());
        assert!(filter.verify_dispatch(&proof, "pnoise", "worker").is_err());
        proof.completed.push((2, Default::default()));
        assert!(check(filter, &proof).is_err());
        proof.completed.pop();
        proof.completed.push((0, Default::default()));
        assert!(check(filter, &proof).is_err());
        proof.completed.pop();
        proof.observed[0].0 = 1;
        assert!(check(filter, &proof).is_err());
    }

    #[test]
    fn same_status_with_changed_phase_site_or_prerequisite_is_not_the_expected_refusal() {
        for (id, v, a, cause) in CONTROLS {
            let expected = expected(id, v, a).unwrap();
            let mut error = ErrorRecord {
                token: Some(cause.token.into()),
                instance: Some(cause.instance.into()),
                module: cause.module.map(str::to_owned),
                token_form: Some("structured".into()),
                detail: "unsupported circuit".into(),
                ..Default::default()
            };
            match cause.phase {
                Phase::Preparation(site) => {
                    error.category = "parse".into();
                    error.stage = Some("preparation".into());
                    error.location = Some(site.into());
                }
                Phase::Execution(kind) => {
                    error.category = "capability".into();
                    error.stage = Some("execution".into());
                    error.analysis_kind = Some(kind.into());
                }
            }
            let mut result = CaseResult::new("interp", "simulation").failed(error);
            expected.check(&result).unwrap();
            let reject = |f: fn(&mut ErrorRecord)| {
                let mut altered = result.clone();
                f(altered.error.as_mut().unwrap());
                assert!(
                    expected.check(&altered).is_err(),
                    "{id} {v} {a}: {altered:?}"
                );
            };
            reject(|e| e.stage = Some("compile".into()));
            reject(|e| e.instance = Some("wrong".into()));
            reject(|e| e.module = Some("wrong".into()));
            reject(|e| e.location = Some("proc.tran.cir:8".into()));
            reject(|e| e.token = Some("unrelated".into()));
            reject(|e| e.token_form = Some("prose".into()));
            reject(|e| {
                let other = if e.analysis_kind.as_deref() == Some("pss") {
                    "pnoise"
                } else {
                    "pss"
                };
                e.analysis_kind = Some(other.into());
            });
            result.dispatch = "none".into();
            assert!(expected.check(&result).is_err());
        }
    }
}
