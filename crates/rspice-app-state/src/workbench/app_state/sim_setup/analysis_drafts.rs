//! One analysis draft's summary line and first validation problem, read from
//! the draft itself.

use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::drafts::{AcSetup, DcSetup, TranSetup};
use rspice_simulation_contract::field_refusal::{FieldRefusal, Refusals, sweep_point_label};

use super::SimSetupState;

impl SimSetupState {
    /// The first problem in one instance draft, if any — the same parse the
    /// controller performs when it builds the run plan.
    pub fn analysis_draft_validation_error(&self, draft: &AnalysisDraft) -> Option<String> {
        self.analysis_draft_refusals(draft)
            .into_iter()
            .next()
            .map(|refusal| refusal.reason)
    }

    /// Every problem in one instance draft, each keyed to the field of its
    /// form that holds it where one field does; a problem with the settings
    /// together names no field. What the draft alone refuses comes first, so
    /// the first problem is the one the controller meets.
    pub fn analysis_draft_refusals(&self, draft: &AnalysisDraft) -> Vec<FieldRefusal> {
        let mut refused = Refusals::default();
        refused.extend(draft.manifest_refusals());
        refused.extend(draft_refusals(
            draft,
            self.reference_pvt.temperature_celsius,
        ));
        refused.into_vec()
    }

    /// One-line mono summary of one instance draft, for list rows.
    pub fn analysis_draft_summary(&self, draft: &AnalysisDraft) -> String {
        if let Some(summary) = draft.manifest_summary() {
            return summary;
        }
        draft_summary(draft, self.reference_pvt.temperature_celsius)
    }
}

/// The temperature an operating point solves at, as its summary states it:
/// the plan's reference while it follows the run set.
fn operating_point_temperature(
    draft: &rspice_simulation_contract::op_draft::OpDialogState,
    reference_celsius: f64,
) -> String {
    if draft.follows_run_set() {
        reference_celsius.to_string()
    } else {
        draft.temperature.clone()
    }
}

fn draft_summary(draft: &AnalysisDraft, reference_celsius: f64) -> String {
    let sweep_kind = ["dec", "oct", "lin"];
    let sweep = |ac: &AcSetup| {
        format!(
            "{} -> {} · {}/{}",
            ac.fstart,
            ac.fstop,
            ac.points,
            sweep_kind[ac.sweep.min(2)]
        )
    };
    match draft {
        AnalysisDraft::OperatingPoint(op) => {
            format!(
                "T = {} C",
                operating_point_temperature(op, reference_celsius)
            )
        }
        AnalysisDraft::Transient(tran) => {
            format!("{} -> {} · step {}", tran.start, tran.stop, tran.step)
        }
        AnalysisDraft::Ac(ac) => sweep(ac),
        AnalysisDraft::DcSweep(dc) => {
            let mut text = format!("{}: {} -> {} · {}", dc.source, dc.start, dc.stop, dc.step);
            if dc.nested {
                text.push_str(" · nested");
            }
            text
        }
        AnalysisDraft::Noise(noise) => format!(
            "{} <- {} · {} -> {}",
            noise.output, noise.input, noise.fstart, noise.fstop
        ),
        AnalysisDraft::PoleZero(pz) => format!("{} -> {}", pz.input_pos, pz.output_pos),
        AnalysisDraft::Sensitivity(sens) => sens.output_expr.clone(),
        AnalysisDraft::Pss(pss) => {
            format!("f0 {} · {} harmonics", pss.fund_freq, pss.num_harmonics)
        }
        AnalysisDraft::Stb(stb) | AnalysisDraft::Hbstb(stb) => format!(
            "{} · {} -> {}",
            stb.probe_source, stb.start_freq, stb.stop_freq
        ),
        AnalysisDraft::HarmonicBalance(hb) => format!(
            "f0 {} · {} tone{}",
            hb.fundamental,
            1 + hb.additional_tones.len(),
            if hb.additional_tones.is_empty() {
                ""
            } else {
                "s"
            }
        ),
        // Which ports, not how many rows: this summary cannot see the design,
        // and stating the ad-hoc table's length for an analysis reading the
        // sheet's placed ports would name a count the run never has.
        AnalysisDraft::SParameter(sp) => match sp.port_source_idx.and_then(|index| {
            rspice_simulation_contract::sp_draft::SpPortSource::ALL
                .get(index)
                .copied()
        }) {
            Some(rspice_simulation_contract::sp_draft::SpPortSource::Placed) => {
                format!("placed RF ports · Z0 {}", sp.z0)
            }
            _ => format!("{} ports · Z0 {}", sp.ports.len(), sp.z0),
        },
        AnalysisDraft::Pac(pac) | AnalysisDraft::Hbac(pac) => format!(
            "{} <- {} · {} -> {}",
            pac.output_node, pac.input_source, pac.start_freq, pac.stop_freq
        ),
        AnalysisDraft::Pnoise(pnoise) => format!(
            "{} · {} -> {}",
            pnoise.output_node, pnoise.start_freq, pnoise.stop_freq
        ),
        AnalysisDraft::Pxf(pxf) => format!(
            "{} <- {} · {} -> {}",
            pxf.output_node, pxf.input_source, pxf.start_freq, pxf.stop_freq
        ),
        AnalysisDraft::Pstb(pstb) => {
            format!("probe {} · {} harmonics", pstb.probe, pstb.max_harmonics)
        }
        AnalysisDraft::TransferFunction(xf) => format!(
            "{} <- {} - DC operating point",
            xf.output_expression, xf.input_source
        ),
        AnalysisDraft::Envelope(envelope) => format!(
            "tones {} · to {}",
            envelope.carrier_tones, envelope.stop_time
        ),
        AnalysisDraft::Fourier(fourier) => format!(
            "f0 {} · {}h @ {}",
            fourier.fundamental, fourier.harmonics, fourier.output_node
        ),
        AnalysisDraft::Disto(disto) => {
            let ratio = disto.f2_over_f1.trim();
            if ratio.is_empty() {
                format!("{} -> {}", disto.sweep.fstart, disto.sweep.fstop)
            } else {
                format!(
                    "{} -> {} · f2/f1 {}",
                    disto.sweep.fstart, disto.sweep.fstop, ratio
                )
            }
        }
        _ => String::new(),
    }
}

/// Every refusal of one draft's own settings, each at the field of its form
/// that holds it where one does: the same reads the controller performs when
/// it builds the run plan.
fn draft_refusals(draft: &AnalysisDraft, reference_celsius: f64) -> Vec<FieldRefusal> {
    match draft {
        AnalysisDraft::OperatingPoint(op) => {
            let mut op = op.clone();
            op.temperature = operating_point_temperature(&op, reference_celsius);
            op.field_refusals()
        }
        AnalysisDraft::Transient(tran) => transient_refusals(tran),
        AnalysisDraft::Ac(ac) => sweep_refusals(ac, true),
        AnalysisDraft::DcSweep(dc) => dc_sweep_refusals(dc),
        AnalysisDraft::PoleZero(pz) => pz.field_refusals(),
        AnalysisDraft::Sensitivity(sens) => sens.field_refusals(),
        AnalysisDraft::Pss(pss) => pss.field_refusals(),
        AnalysisDraft::Stb(stb) | AnalysisDraft::Hbstb(stb) => stb.field_refusals(),
        AnalysisDraft::HarmonicBalance(hb) => hb.field_refusals(),
        // Design-blind, and it says so: this checks the sweep, the impedance
        // and the ad-hoc table the draft owns, and leaves the placed-port
        // roster to the dispatching path that can read the design.
        AnalysisDraft::SParameter(sp) => sp.field_refusals(None),
        AnalysisDraft::Pac(pac) | AnalysisDraft::Hbac(pac) => pac.field_refusals(),
        AnalysisDraft::Pnoise(pnoise) => pnoise.field_refusals(),
        AnalysisDraft::Pxf(pxf) => pxf.field_refusals(),
        AnalysisDraft::Pstb(pstb) => pstb.field_refusals(),
        AnalysisDraft::TransferFunction(xf) => xf.field_refusals(),
        AnalysisDraft::Envelope(envelope) => envelope.field_refusals(),
        AnalysisDraft::Fourier(fourier) => fourier.field_refusals(),
        AnalysisDraft::Disto(disto) => {
            let mut refused = Refusals::default();
            refused.extend(sweep_refusals(&disto.sweep, false));
            let ratio = disto.f2_over_f1.trim();
            if !ratio.is_empty()
                && !ratio.eq_ignore_ascii_case("auto")
                && let Some(value) = refused.value("f2/f1", "f2/f1 ratio", ratio)
                && (value <= 0.0 || value >= 1.0)
            {
                refused.refuse("f2/f1", "f2/f1 ratio: must be strictly between 0 and 1");
            }
            refused.into_vec()
        }
        // The noise draft's fields are read with the drafts the plan reads
        // from the draft alone.
        _ => Vec::new(),
    }
}

/// A transient's times, each at its field.
fn transient_refusals(tran: &TranSetup) -> Vec<FieldRefusal> {
    let mut refused = Refusals::default();
    refused.value("Stop time", "stop time", &tran.stop);
    refused.value("Step time", "step time", &tran.step);
    refused.value("Start time", "start time", &tran.start);
    let max = tran.max_step.trim();
    if !max.is_empty() && !max.eq_ignore_ascii_case("auto") {
        refused.value("Max step", "max step", max);
    }
    refused.into_vec()
}

/// A DC sweep's source and values, each at its field: the nested sweep's
/// rows carry the form's " 2".
fn dc_sweep_refusals(dc: &DcSetup) -> Vec<FieldRefusal> {
    let mut refused = Refusals::default();
    if dc.source.trim().is_empty() {
        refused.refuse("Source", "sweep source is empty");
    }
    refused.value("Start", "start", &dc.start);
    refused.value("Stop", "stop", &dc.stop);
    refused.value("Step", "step", &dc.step);
    if dc.nested {
        if dc.source2.trim().is_empty() {
            refused.refuse("Source 2", "nested sweep source is empty");
        }
        refused.value("Start 2", "nested start", &dc.start2);
        refused.value("Stop 2", "nested stop", &dc.stop2);
        refused.value("Step 2", "nested step", &dc.step2);
    }
    refused.into_vec()
}

/// A frequency sweep's refusals, each keyed to its field: Start and Stop
/// that do not read, a point count that is not a whole number above zero,
/// and, where `ordered`, a Stop below Start.
fn sweep_refusals(ac: &AcSetup, ordered: bool) -> Vec<FieldRefusal> {
    let mut refused = Refusals::default();
    let start = refused.value("Start", "start frequency", &ac.fstart);
    let stop = refused.value("Stop", "stop frequency", &ac.fstop);
    if ordered
        && let (Some(start), Some(stop)) = (start, stop)
        && stop < start
    {
        refused.refuse("Stop", "Stop must not be below Start");
    }
    let points = sweep_point_label(ac.sweep);
    if !matches!(ac.points.trim().parse::<usize>(), Ok(count) if count > 0) {
        refused.refuse(
            points,
            format!(
                "{points} must be a whole number above 0, not '{}'",
                ac.points.trim()
            ),
        );
    }
    refused.into_vec()
}

#[cfg(test)]
mod tests {
    use rspice_simulation_contract::pac_draft::{PacConfig, PacDialogState};

    use super::*;

    /// Two wrong fields of one AC are each refused, at the field the form
    /// shows them in, and the run is refused on the first.
    #[test]
    fn every_wrong_field_of_an_ac_is_refused_at_its_field() {
        let setup = SimSetupState::new();
        let draft = AnalysisDraft::Ac(AcSetup {
            fstart: "10k".to_owned(),
            fstop: "1k".to_owned(),
            points: "0".to_owned(),
            ..AcSetup::default()
        });
        let refused = setup.analysis_draft_refusals(&draft);
        assert_eq!(
            refused,
            vec![
                FieldRefusal::at("Stop", "Stop must not be below Start"),
                FieldRefusal::at(
                    "Points per decade",
                    "Points per decade must be a whole number above 0, not '0'"
                ),
            ]
        );
        assert_eq!(
            setup.analysis_draft_validation_error(&draft).as_deref(),
            Some("Stop must not be below Start")
        );
    }

    /// Each kind of value that does not read is refused at its field in a
    /// sentence that names the field and says what to do, and keeps its kind
    /// for a reader that words its own headline.
    #[test]
    fn each_kind_of_value_that_does_not_read_says_what_to_do() {
        use crate::quantity::spice_value::SpiceValueError;

        let setup = SimSetupState::new();
        for (typed, error, reason) in [
            ("", SpiceValueError::Empty, "stop time: enter a value."),
            (
                "abc",
                SpiceValueError::NotANumber("abc".to_owned()),
                "stop time: 'abc' is not a number.",
            ),
            (
                "1q",
                SpiceValueError::UnknownUnit {
                    typed: "1q".to_owned(),
                    unit: "q".to_owned(),
                },
                "stop time: '1q' ends in 'q', which is not a unit; use f, p, n, u, m, k, meg, g or t.",
            ),
            (
                "1e999",
                SpiceValueError::TooLarge,
                "stop time: the value is too large.",
            ),
        ] {
            let draft = AnalysisDraft::Transient(TranSetup {
                stop: typed.to_owned(),
                ..TranSetup::default()
            });
            let refused = setup.analysis_draft_refusals(&draft);
            assert_eq!(
                refused,
                vec![FieldRefusal::unread("Stop time", "stop time", error)],
                "{typed:?}"
            );
            assert_eq!(refused[0].reason, reason, "{typed:?}");
        }
    }

    /// A relative sweep's harmonic is refused at From harmonic.
    #[test]
    fn a_fractional_from_harmonic_is_refused_at_its_field() {
        let mut pac = PacDialogState::from_config(&PacConfig::default());
        pac.sweep_relative = true;
        pac.relative_harmonic = "1.5".to_owned();
        let refused = SimSetupState::new().analysis_draft_refusals(&AnalysisDraft::Hbac(pac));
        assert_eq!(
            refused.iter().map(|r| r.field).collect::<Vec<_>>(),
            vec![Some("From harmonic")]
        );
    }

    /// A transient's two unreadable times are each refused at their own
    /// field, and so are a periodic noise analysis's: the form of every kind
    /// keys what it refuses, not only the AC's.
    #[test]
    fn each_kind_refuses_its_wrong_fields_at_their_rows() {
        let setup = SimSetupState::new();
        let transient = AnalysisDraft::Transient(TranSetup {
            stop: "soon".to_owned(),
            step: "fast".to_owned(),
            ..TranSetup::default()
        });
        assert_eq!(
            setup
                .analysis_draft_refusals(&transient)
                .iter()
                .map(|refusal| refusal.field)
                .collect::<Vec<_>>(),
            vec![Some("Stop time"), Some("Step time")]
        );

        let mut pnoise = rspice_simulation_contract::pnoise_draft::PnoiseDialogState::default();
        pnoise.ensure_initialized();
        pnoise.start_freq = "fast".to_owned();
        pnoise.max_sideband = "-1".to_owned();
        let fields = setup
            .analysis_draft_refusals(&AnalysisDraft::Pnoise(pnoise))
            .into_iter()
            .map(|refusal| refusal.field)
            .collect::<Vec<_>>();
        assert!(
            fields.contains(&Some("Start")) && fields.contains(&Some("Max sideband")),
            "{fields:?}"
        );

        let mut mismatch = rspice_simulation_contract::drafts::AcMismatchDraft::default();
        mismatch.sweep.fstop = "high".to_owned();
        mismatch.sigma_multiplier = "wide".to_owned();
        assert_eq!(
            setup
                .analysis_draft_refusals(&AnalysisDraft::AcMismatch(mismatch))
                .iter()
                .map(|refusal| refusal.field)
                .collect::<Vec<_>>(),
            vec![Some("Stop"), Some("Sigma multiplier")]
        );

        let mut reversed = rspice_simulation_contract::drafts::AcMismatchDraft::default();
        reversed.sweep.fstart = "10k".to_owned();
        reversed.sweep.fstop = "1k".to_owned();
        assert_eq!(
            setup
                .analysis_draft_refusals(&AnalysisDraft::AcMismatch(reversed))
                .iter()
                .map(|refusal| refusal.field)
                .collect::<Vec<_>>(),
            vec![Some("Stop")]
        );

        // The loop gain around a harmonic balance reads the loop-stability
        // draft, and its form has the same rows.
        let mut around_hb =
            AnalysisDraft::for_kind(rspice_simulation_contract::analysis_kind::AnalysisKind::Hbstb);
        if let AnalysisDraft::Hbstb(stb) = &mut around_hb {
            stb.probe_source.clear();
            stb.start_freq = "fast".to_owned();
        }
        assert_eq!(
            setup
                .analysis_draft_refusals(&around_hb)
                .iter()
                .map(|refusal| refusal.field)
                .collect::<Vec<_>>(),
            vec![Some("Start"), Some("Probe")]
        );
    }
}
