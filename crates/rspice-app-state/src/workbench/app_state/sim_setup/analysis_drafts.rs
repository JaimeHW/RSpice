//! One analysis draft's summary line and first validation problem, read from
//! the draft itself.

use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::drafts::AcSetup;
use rspice_simulation_contract::field_refusal::{FieldRefusal, sweep_point_label};

use super::SimSetupState;
use crate::quantity::spice_value::parse_spice_value_checked as parse;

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
    /// form that holds it where one field does. A kind whose fields are not
    /// read one by one yet states its first problem, about the settings
    /// together.
    pub fn analysis_draft_refusals(&self, draft: &AnalysisDraft) -> Vec<FieldRefusal> {
        if let Some(error) = draft.manifest_configuration_error() {
            return vec![FieldRefusal::whole(error)];
        }
        match draft {
            AnalysisDraft::Ac(ac) => ac_refusals(ac),
            AnalysisDraft::Pac(pac) | AnalysisDraft::Hbac(pac) => pac.field_refusals(),
            _ => draft_validation_error(draft, self.reference_pvt.temperature_celsius)
                .map(FieldRefusal::whole)
                .into_iter()
                .collect(),
        }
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

fn draft_validation_error(draft: &AnalysisDraft, reference_celsius: f64) -> Option<String> {
    let field = |name: &str, error: String| Some(format!("{name}: {error}"));
    match draft {
        AnalysisDraft::OperatingPoint(op) => {
            let mut op = op.clone();
            op.temperature = operating_point_temperature(&op, reference_celsius);
            op.to_config().err()
        }
        AnalysisDraft::Transient(tran) => {
            if let Err(e) = parse(&tran.stop) {
                return field("stop time", e);
            }
            if let Err(e) = parse(&tran.step) {
                return field("step time", e);
            }
            if let Err(e) = parse(&tran.start) {
                return field("start time", e);
            }
            let max = tran.max_step.trim();
            if !max.is_empty()
                && !max.eq_ignore_ascii_case("auto")
                && let Err(e) = parse(max)
            {
                return field("max step", e);
            }
            None
        }
        AnalysisDraft::Ac(ac) => sweep_error(ac),
        AnalysisDraft::DcSweep(dc) => {
            if dc.source.trim().is_empty() {
                return Some("sweep source is empty".to_owned());
            }
            if let Err(e) = parse(&dc.start) {
                return field("start", e);
            }
            if let Err(e) = parse(&dc.stop) {
                return field("stop", e);
            }
            if let Err(e) = parse(&dc.step) {
                return field("step", e);
            }
            if dc.nested {
                if dc.source2.trim().is_empty() {
                    return Some("nested sweep source is empty".to_owned());
                }
                if let Err(e) = parse(&dc.start2) {
                    return field("nested start", e);
                }
                if let Err(e) = parse(&dc.stop2) {
                    return field("nested stop", e);
                }
                if let Err(e) = parse(&dc.step2) {
                    return field("nested step", e);
                }
            }
            None
        }
        AnalysisDraft::Noise(noise) => {
            if noise.output.trim().is_empty() {
                return Some("output node is empty".to_owned());
            }
            if let Err(e) = parse(&noise.fstart) {
                return field("start frequency", e);
            }
            if let Err(e) = parse(&noise.fstop) {
                return field("stop frequency", e);
            }
            points_error(&noise.points)
        }
        AnalysisDraft::PoleZero(pz) => pz.to_config().err(),
        AnalysisDraft::Sensitivity(sens) => sens.to_config().err(),
        AnalysisDraft::Pss(pss) => pss.to_config().err(),
        AnalysisDraft::Stb(stb) | AnalysisDraft::Hbstb(stb) => stb.to_config().err(),
        AnalysisDraft::HarmonicBalance(hb) => hb.to_config().err(),
        // Design-blind, and it says so: this checks the sweep, the impedance
        // and the ad-hoc table the draft owns, and leaves the placed-port
        // roster to the dispatching path that can read the design.
        AnalysisDraft::SParameter(sp) => sp.to_config(None).err(),
        AnalysisDraft::Pac(pac) | AnalysisDraft::Hbac(pac) => pac.to_config().err(),
        AnalysisDraft::Pnoise(pnoise) => pnoise.to_config().err(),
        AnalysisDraft::Pxf(pxf) => pxf.to_config().err(),
        AnalysisDraft::Pstb(pstb) => pstb.to_config().err(),
        AnalysisDraft::TransferFunction(xf) => xf.to_config().err(),
        AnalysisDraft::Envelope(envelope) => envelope.to_config().err(),
        AnalysisDraft::Fourier(fourier) => fourier.to_config().err(),
        AnalysisDraft::Disto(disto) => {
            if let Some(error) = sweep_error(&disto.sweep) {
                return Some(error);
            }
            let ratio = disto.f2_over_f1.trim();
            if !ratio.is_empty() && !ratio.eq_ignore_ascii_case("auto") {
                match parse(ratio) {
                    Ok(value) if value.is_finite() && value > 0.0 && value < 1.0 => {}
                    Ok(_) => {
                        return Some("f2/f1 ratio: must be strictly between 0 and 1".to_owned());
                    }
                    Err(error) => return field("f2/f1 ratio", error),
                }
            }
            None
        }
        _ => None,
    }
}

/// An AC sweep's refusals, each keyed to its field: Start and Stop that do
/// not read, a Stop below Start, and a point count that is not a whole
/// number above zero.
fn ac_refusals(ac: &AcSetup) -> Vec<FieldRefusal> {
    let mut refused = Vec::new();
    let start = parse(&ac.fstart)
        .map_err(|e| refused.push(FieldRefusal::at("Start", format!("start frequency: {e}"))))
        .ok();
    let stop = parse(&ac.fstop)
        .map_err(|e| refused.push(FieldRefusal::at("Stop", format!("stop frequency: {e}"))))
        .ok();
    if let (Some(start), Some(stop)) = (start, stop)
        && stop < start
    {
        refused.push(FieldRefusal::at("Stop", "Stop must not be below Start"));
    }
    let points = sweep_point_label(ac.sweep);
    if !matches!(ac.points.trim().parse::<usize>(), Ok(count) if count > 0) {
        refused.push(FieldRefusal::at(
            points,
            format!(
                "{points} must be a whole number above 0, not '{}'",
                ac.points.trim()
            ),
        ));
    }
    refused
}

fn sweep_error(ac: &AcSetup) -> Option<String> {
    if let Err(e) = parse(&ac.fstart) {
        return Some(format!("start frequency: {e}"));
    }
    if let Err(e) = parse(&ac.fstop) {
        return Some(format!("stop frequency: {e}"));
    }
    points_error(&ac.points)
}

fn points_error(points: &str) -> Option<String> {
    match points.trim().parse::<usize>() {
        Ok(count) if count > 0 => None,
        _ => Some(format!("points: '{points}' is not a positive integer")),
    }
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
}
