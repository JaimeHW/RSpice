//! What is wrong with one analysis draft, read from the draft itself.

use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::drafts::AcSetup;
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
}

/// The temperature an operating point is checked at: the plan's reference
/// while it follows the run set.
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
        AnalysisDraft::Transient(tran) => tran.time_refusals(),
        AnalysisDraft::Ac(ac) => sweep_refusals(ac, true),
        AnalysisDraft::DcSweep(dc) => dc.field_refusals(),
        AnalysisDraft::PoleZero(pz) => pz.field_refusals(),
        AnalysisDraft::Sensitivity(sens) => sens.field_refusals(),
        AnalysisDraft::Pss(pss) => pss.field_refusals(),
        AnalysisDraft::Stb(stb) | AnalysisDraft::Hbstb(stb) | AnalysisDraft::Pstb(stb) => {
            stb.field_refusals()
        }
        AnalysisDraft::HarmonicBalance(hb) => hb.field_refusals(),
        // Design-blind, and it says so: this checks the sweep, the impedance
        // and the ad-hoc table the draft owns, and leaves the placed-port
        // roster to the dispatching path that can read the design.
        AnalysisDraft::SParameter(sp) => sp.field_refusals(None),
        AnalysisDraft::Pac(pac) | AnalysisDraft::Hbac(pac) => pac.field_refusals(),
        AnalysisDraft::Pnoise(pnoise) => pnoise.field_refusals(),
        AnalysisDraft::Pxf(pxf) => pxf.field_refusals(),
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

/// A frequency sweep's refusals, each keyed to its field: Start and Stop
/// that do not read, a point count that is not a whole number above zero,
/// and, where `ordered`, a Stop below Start.
fn sweep_refusals(ac: &AcSetup, ordered: bool) -> Vec<FieldRefusal> {
    let mut refused = Refusals::default();
    let start = refused.frequency("Start", "start frequency", &ac.fstart);
    let stop = refused.frequency("Stop", "stop frequency", &ac.fstop);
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
    use rspice_simulation_contract::drafts::TranSetup;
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

    /// A transient's times are refused where they do not fit each other, and
    /// a zero step time only where the run injects noise.
    #[test]
    fn a_transients_times_are_checked_against_each_other() {
        let setup = SimSetupState::new();
        let times = |stop: &str, step: &str, start: &str, max_step: &str| TranSetup {
            stop: stop.to_owned(),
            step: step.to_owned(),
            start: start.to_owned(),
            max_step: max_step.to_owned(),
            ..TranSetup::default()
        };
        let refused = |tran: TranSetup| {
            setup
                .analysis_draft_refusals(&AnalysisDraft::Transient(tran))
                .into_iter()
                .map(|refusal| (refusal.field.unwrap_or_default(), refusal.reason))
                .collect::<Vec<_>>()
        };
        assert!(refused(times("1m", "0", "0", "0")).is_empty());
        for (tran, field, reason) in [
            (
                times("0", "1u", "0", "auto"),
                "Stop time",
                "Stop time must be above 0",
            ),
            (
                times("1m", "1u", "2m", "auto"),
                "Start time",
                "Start time must be below Stop time",
            ),
            (
                times("1m", "-1u", "0", "auto"),
                "Step time",
                "Step time must not be below 0",
            ),
            (
                times("1m", "1u", "0", "-1u"),
                "Max step",
                "Max step must not be below 0",
            ),
        ] {
            assert_eq!(refused(tran), [(field, reason.to_owned())]);
        }
        let mut noisy = times("1m", "0", "0", "auto");
        noisy.noise.enabled = true;
        assert_eq!(
            refused(noisy),
            [(
                "Step time",
                "Step time must be above 0 while the run injects noise".to_owned()
            )]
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
