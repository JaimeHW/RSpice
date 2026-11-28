//! One analysis draft's summary line and first validation problem, read from
//! the draft itself.

use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::drafts::AcSetup;

use super::SimSetupState;
use crate::quantity::spice_value::parse_spice_value_checked as parse;

impl SimSetupState {
    /// The first problem in one instance draft, if any — the same parse the
    /// controller performs when it builds the run plan.
    pub fn analysis_draft_validation_error(&self, draft: &AnalysisDraft) -> Option<String> {
        if let Some(error) = draft.manifest_configuration_error() {
            return Some(error);
        }
        draft_validation_error(draft, self.reference_pvt.temperature_celsius)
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
        AnalysisDraft::MonteCarlo(mc) => format!(
            "{} runs · {}",
            mc.num_runs,
            ["gaussian", "uniform", "worst-case"][mc.distribution_idx.min(2)]
        ),
        AnalysisDraft::Pss(pss) => {
            format!("f0 {} · {} harmonics", pss.fund_freq, pss.num_harmonics)
        }
        AnalysisDraft::Stb(stb) => format!(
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
        AnalysisDraft::Pac(pac) => format!(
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
        AnalysisDraft::Optimization(optimization) => format!(
            "{} {} · {}",
            ["minimize", "maximize", "target"][optimization.goal_mode.min(2)],
            optimization.objective_node,
            ["gradient", "pattern", "anneal"][optimization.algorithm.min(2)]
        ),
        AnalysisDraft::Soa(soa) => {
            let flags = [
                (soa.check_vgs_max, "vgs"),
                (soa.check_vds_max, "vds"),
                (soa.check_vbe_max, "vbe"),
                (soa.check_vce_max, "vce"),
            ];
            let on: Vec<&str> = flags.iter().filter(|(f, _)| *f).map(|(_, n)| *n).collect();
            format!(
                "to {} · {}",
                soa.stop_time,
                if on.is_empty() {
                    "no checks".to_owned()
                } else {
                    on.join(" ")
                }
            )
        }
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
        AnalysisDraft::MonteCarlo(mc) => mc.to_config().err(),
        AnalysisDraft::Pss(pss) => pss.to_config().err(),
        AnalysisDraft::Stb(stb) => stb.to_config().err(),
        AnalysisDraft::HarmonicBalance(hb) => hb.to_config().err(),
        // Design-blind, and it says so: this checks the sweep, the impedance
        // and the ad-hoc table the draft owns, and leaves the placed-port
        // roster to the dispatching path that can read the design.
        AnalysisDraft::SParameter(sp) => sp.to_config(None).err(),
        AnalysisDraft::Pac(pac) => pac.to_config().err(),
        AnalysisDraft::Pnoise(pnoise) => pnoise.to_config().err(),
        AnalysisDraft::Pxf(pxf) => pxf.to_config().err(),
        AnalysisDraft::Pstb(pstb) => pstb.to_config().err(),
        AnalysisDraft::TransferFunction(xf) => xf.to_config().err(),
        AnalysisDraft::Envelope(envelope) => envelope.to_config().err(),
        AnalysisDraft::Fourier(fourier) => fourier.to_config().err(),
        AnalysisDraft::Optimization(optimization) => optimization.to_config().err(),
        AnalysisDraft::Soa(soa) => soa.to_config().err(),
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
