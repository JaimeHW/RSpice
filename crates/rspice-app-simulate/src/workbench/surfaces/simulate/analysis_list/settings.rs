//! What an analysis row's Settings cell says: the analysis's arguments, each
//! value in the primary text and the units, range marks and separators
//! around it muted, built from the draft's fields rather than from words.

use crate::quantity::engineering::{EngineeringPrecision, format_engineering_display_with};
use crate::quantity::parse_engineering_value;
use crate::simulation::plan::{AnalysisDraft, QpspSidebandSelection};
use crate::ui::widgets::table::TextRun;
use rspice_simulation_contract::config::{NoiseSweepType, OpSaveDevice, OpTemperatureMode};
use rspice_simulation_contract::small_signal_sweep::VariableSweep;
use rspice_simulation_contract::stb_draft::StbLoop;

/// Between one argument and the next.
const SEPARATOR: &str = " \u{b7} ";

/// Between a range's two ends.
const RANGE: &str = " \u{2013} ";

/// The runs of one Settings cell, appended in reading order.
#[derive(Default)]
struct Runs(Vec<TextRun>);

impl Runs {
    fn value(&mut self, text: impl Into<String>) -> &mut Self {
        let text = text.into();
        if !text.is_empty() {
            self.0.push(TextRun::Value(text));
        }
        self
    }

    fn muted(&mut self, text: impl Into<String>) -> &mut Self {
        let text = text.into();
        if !text.is_empty() {
            self.0.push(TextRun::Muted(text));
        }
        self
    }

    /// Start the next argument: a separator unless nothing is written yet.
    fn next(&mut self) -> &mut Self {
        if !self.0.is_empty() {
            self.muted(SEPARATOR);
        }
        self
    }

    /// A value with its unit: the number bright, its prefix and unit muted.
    /// Zero carries no unit, and text that is not a number (an expression,
    /// `auto`) is written as typed.
    fn quantity(&mut self, text: &str, unit: &str) -> &mut Self {
        let text = text.trim();
        if text.is_empty() {
            return self.muted("\u{2014}");
        }
        let Ok(value) = parse_engineering_value(text) else {
            return self.value(text);
        };
        if value == 0.0 {
            return self.value("0");
        }
        let printed = format_engineering_display_with(value, EngineeringPrecision::UpTo(3));
        let split = printed
            .find(|character: char| character.is_alphabetic())
            .unwrap_or(printed.len());
        let (digits, prefix) = printed.split_at(split);
        self.value(digits);
        let suffix = format!("{prefix}{unit}");
        if suffix.is_empty() {
            self
        } else {
            self.muted(format!(" {suffix}"))
        }
    }

    /// `start – stop` in `unit`.
    fn range(&mut self, start: &str, stop: &str, unit: &str) -> &mut Self {
        self.quantity(start, unit).muted(RANGE).quantity(stop, unit)
    }

    /// A graded frequency sweep's density: `20/dec`, `10/oct`, `100 points`.
    fn density(&mut self, points: &str, sweep: usize) -> &mut Self {
        let points = points.trim();
        if points.is_empty() {
            return self;
        }
        self.value(points);
        match sweep {
            0 => self.muted("/dec"),
            1 => self.muted("/oct"),
            _ => self.muted(" points"),
        }
    }

    /// A frequency sweep: its range and its density.
    fn sweep(&mut self, start: &str, stop: &str, points: &str, sweep: usize) -> &mut Self {
        self.next().range(start, stop, "Hz");
        if !points.trim().is_empty() {
            self.next().density(points, sweep);
        }
        self
    }

    /// A sweep over the temperature or a test variable at one frequency:
    /// what it steps and across what, its density, and the frequency, as
    /// `rser 100 – 100 k · 10/dec · at 10 kHz`.
    fn over(&mut self, sweep: &VariableSweep) -> &mut Self {
        let (name, unit) = if sweep.is_temperature() {
            ("temperature", "\u{00b0}C")
        } else {
            (sweep.variable.trim(), "")
        };
        self.next().value(name).muted(" ");
        self.range(&sweep.start, &sweep.stop, unit);
        if !sweep.points.trim().is_empty() {
            self.next().density(&sweep.points, sweep.spacing);
        }
        self.labelled("at", &sweep.frequency, "Hz")
    }

    /// `label value`, as `step 1 ns`: the label muted, the value bright.
    fn labelled(&mut self, label: &str, text: &str, unit: &str) -> &mut Self {
        if text.trim().is_empty() {
            return self;
        }
        self.next().muted(format!("{label} ")).quantity(text, unit)
    }

    /// `label name`, as `probe IPRB0`: a name the reader typed, bright.
    fn named(&mut self, label: &str, name: &str) -> &mut Self {
        let name = name.trim();
        if name.is_empty() {
            return self;
        }
        self.next().muted(format!("{label} ")).value(name)
    }

    /// `output from input`, as `V(out) from VIN`.
    fn signal_path(&mut self, output: &str, input: &str) -> &mut Self {
        let (output, input) = (output.trim(), input.trim());
        if output.is_empty() && input.is_empty() {
            return self;
        }
        self.next().value(output);
        if !input.is_empty() {
            self.muted(" from ").value(input);
        }
        self
    }
}

/// The unit a DC sweep's values are in, from what it sweeps: a voltage
/// source's volts, a current source's amperes, temperature's degrees.
fn swept_unit(name: &str) -> &'static str {
    let name = name.trim();
    if name.eq_ignore_ascii_case("temp") || name.eq_ignore_ascii_case("temper") {
        return "\u{00b0}C";
    }
    match name.chars().next().map(|first| first.to_ascii_uppercase()) {
        Some('V') => "V",
        Some('I') => "A",
        _ => "",
    }
}

/// The Settings cell of an analysis whose draft is `draft`, at a plan whose
/// reference temperature is `reference_celsius`.
pub(in crate::workbench::surfaces::simulate) fn settings_runs(
    draft: &AnalysisDraft,
    reference_celsius: f64,
) -> Vec<TextRun> {
    let mut runs = Runs::default();
    match draft {
        AnalysisDraft::OperatingPoint(op) => {
            let mode = OpTemperatureMode::ALL
                .get(op.temperature_mode_idx)
                .copied()
                .unwrap_or_default();
            match mode {
                OpTemperatureMode::RunSet => {
                    runs.muted("At each point's temperature");
                }
                OpTemperatureMode::Nominal => {
                    runs.value(format!("{reference_celsius}"))
                        .muted(" \u{00b0}C nominal");
                }
                OpTemperatureMode::Fixed => {
                    runs.quantity(&op.temperature, "\u{00b0}C");
                }
            }
            let saves = OpSaveDevice::ALL
                .get(op.save_device_op_idx)
                .copied()
                .unwrap_or_default();
            match saves {
                OpSaveDevice::Enabled => {
                    runs.next().muted("saves ").value("device operating points");
                }
                OpSaveDevice::FinalPointOnly => {
                    runs.next()
                        .muted("saves ")
                        .value("device operating points")
                        .muted(" at the last point");
                }
                OpSaveDevice::Disabled => {}
            }
        }
        AnalysisDraft::Transient(tran) => {
            runs.range(&tran.start, &tran.stop, "s");
            runs.labelled("step", &tran.step, "s");
            let max = tran.max_step.trim();
            if !max.is_empty() && !max.eq_ignore_ascii_case("auto") {
                runs.labelled("max step", max, "s");
            }
            if tran.noise.enabled {
                runs.labelled("noise to", &tran.noise.fmax, "Hz");
            }
            if tran.uic {
                runs.next().value("initial conditions");
            }
        }
        AnalysisDraft::Ac(ac) => match &ac.over {
            Some(sweep) => {
                runs.over(sweep);
            }
            None => {
                runs.sweep(&ac.fstart, &ac.fstop, &ac.points, ac.sweep);
            }
        },
        AnalysisDraft::DcSweep(dc) => {
            let unit = swept_unit(&dc.source);
            runs.next().value(dc.source.trim()).muted(" ");
            runs.range(&dc.start, &dc.stop, unit);
            runs.labelled("step", &dc.step, unit);
            if dc.nested {
                let unit = swept_unit(&dc.source2);
                runs.next().muted("by ").value(dc.source2.trim()).muted(" ");
                runs.range(&dc.start2, &dc.stop2, unit);
                runs.labelled("step", &dc.step2, unit);
            }
        }
        AnalysisDraft::Noise(noise) => {
            runs.signal_path(&noise.output, &noise.input);
            if let Some(sweep) = &noise.over {
                runs.over(sweep);
                return runs.0;
            }
            match noise.sweep {
                NoiseSweepType::ExplicitFrequencyList => {
                    runs.named("at", &noise.explicit_frequencies);
                }
                NoiseSweepType::Decade => {
                    runs.sweep(&noise.fstart, &noise.fstop, &noise.points, 0);
                }
                NoiseSweepType::Octave => {
                    runs.sweep(&noise.fstart, &noise.fstop, &noise.points, 1);
                }
                NoiseSweepType::Linear | NoiseSweepType::Unsupported(_) => {
                    runs.sweep(&noise.fstart, &noise.fstop, &noise.points, 2);
                }
            }
        }
        AnalysisDraft::PoleZero(pz) => {
            runs.signal_path(&pz.output_pos, &pz.input_pos);
        }
        AnalysisDraft::Sensitivity(sens) => {
            runs.next().value(sens.output_expr.trim());
            runs.labelled("at", &sens.ac_freq, "Hz");
        }
        // A driven PSS leads with its fundamental, as a harmonic balance
        // does; an oscillator's fundamental is only where the search starts,
        // and its node is what it is found at.
        AnalysisDraft::Pss(pss) => {
            if pss.osc_mode {
                runs.named("oscillator", &pss.osc_node);
                runs.labelled("near", &pss.fund_freq, "Hz");
            } else {
                runs.next().quantity(&pss.fund_freq, "Hz");
                runs.named("tones from", &pss.tone_sources);
            }
            runs.next()
                .value(pss.num_harmonics.trim())
                .muted(" harmonics");
            runs.labelled("settle", &pss.tstab, "s");
        }
        AnalysisDraft::Stb(stb) | AnalysisDraft::Hbstb(stb) => {
            runs.named("probe", &stb.probe_source);
            match stb.pair {
                Some(StbLoop::Differential) => {
                    runs.next().value("differential").muted(" loop");
                }
                Some(StbLoop::CommonMode) => {
                    runs.next().value("common-mode").muted(" loop");
                }
                None => {}
            }
            runs.sweep(&stb.start_freq, &stb.stop_freq, &stb.num_points, 0);
        }
        AnalysisDraft::HarmonicBalance(hb) => {
            runs.next().quantity(&hb.fundamental, "Hz");
            let tones = 1 + hb.additional_tones.len();
            if tones > 1 {
                runs.muted(" + ")
                    .value(format!("{}", tones - 1))
                    .muted(if tones == 2 { " tone" } else { " tones" });
            }
            runs.next().value(hb.harmonics.trim()).muted(" harmonics");
        }
        AnalysisDraft::SParameter(sp) => {
            let placed = sp
                .port_source_idx
                .and_then(|index| {
                    rspice_simulation_contract::sp_draft::SpPortSource::ALL
                        .get(index)
                        .copied()
                })
                .is_some_and(|source| {
                    source == rspice_simulation_contract::sp_draft::SpPortSource::Placed
                });
            if placed {
                runs.next().value("placed ports");
            } else {
                runs.next()
                    .value(format!("{}", sp.ports.len()))
                    .muted(if sp.ports.len() == 1 {
                        " port"
                    } else {
                        " ports"
                    });
            }
            runs.sweep(
                &sp.start_freq,
                &sp.stop_freq,
                &sp.num_points,
                sp.sweep_type_idx,
            );
            runs.labelled("Z0", &sp.z0, "\u{03a9}");
            if sp.do_noise {
                runs.next().value("noise");
            }
        }
        AnalysisDraft::Pac(pac) | AnalysisDraft::Hbac(pac) => {
            runs.sweep(
                &pac.start_freq,
                &pac.stop_freq,
                &pac.num_points,
                pac.sweep_type_idx,
            );
            sidebands(&mut runs, &pac.max_sideband);
        }
        AnalysisDraft::Pnoise(pnoise) => {
            runs.signal_path(&pnoise.output_node, &pnoise.input_source);
            runs.sweep(
                &pnoise.start_freq,
                &pnoise.stop_freq,
                &pnoise.num_points,
                pnoise.sweep_type_idx,
            );
            sidebands(&mut runs, &pnoise.max_sideband);
        }
        AnalysisDraft::Pxf(pxf) => {
            runs.next().value(pxf.output_node.trim());
            runs.labelled("from", &pxf.start_freq, "Hz");
            runs.named("points", &pxf.num_points);
        }
        AnalysisDraft::Pstb(pstb) => {
            runs.named("probe", &pstb.probe);
        }
        AnalysisDraft::TransferFunction(xf) if xf.swept => {
            let output = xf.output_expression.trim();
            if !output.is_empty() {
                runs.next().value(output).muted(" from every source");
            }
            runs.sweep(
                &xf.band.fstart,
                &xf.band.fstop,
                &xf.band.points,
                xf.band.sweep,
            );
        }
        AnalysisDraft::TransferFunction(xf) => {
            runs.signal_path(&xf.output_expression, &xf.input_source);
        }
        AnalysisDraft::Envelope(envelope) => {
            runs.named("tones", &envelope.carrier_tones);
            runs.labelled("to", &envelope.stop_time, "s");
            runs.labelled("step", &envelope.envelope_step, "s");
        }
        AnalysisDraft::Fourier(fourier) => {
            runs.next().value(fourier.output_ref.trim());
            runs.labelled("at", &fourier.fundamental, "Hz");
            runs.next().value(fourier.periods.trim()).muted(" periods");
        }
        AnalysisDraft::Disto(disto) => {
            runs.sweep(
                &disto.sweep.fstart,
                &disto.sweep.fstop,
                &disto.sweep.points,
                disto.sweep.sweep,
            );
            runs.named("f2/f1", &disto.f2_over_f1);
        }
        AnalysisDraft::Qpss(qpss) => {
            runs.named("tones", &qpss.tones);
            if qpss.autonomous {
                runs.next().value("oscillator");
            }
        }
        AnalysisDraft::Hbsp(network) | AnalysisDraft::Psp(network) => {
            runs.sweep(
                &network.sweep.start,
                &network.sweep.stop,
                &network.sweep.points,
                network.sweep.sweep,
            );
            sidebands(&mut runs, &network.max_sideband);
            if network.noise_parameters {
                runs.next().value("noise");
            }
        }
        AnalysisDraft::Hbnoise(noise) => {
            runs.signal_path(&noise.output_node, &noise.input_source);
            runs.named("sideband", &noise.output_sideband);
        }
        AnalysisDraft::Qpac(qpac) => {
            runs.sweep(
                &qpac.sweep.start,
                &qpac.sweep.stop,
                &qpac.sweep.points,
                qpac.sweep.sweep,
            );
            runs.named("from", &qpac.input_source);
        }
        AnalysisDraft::Qpnoise(qpnoise) => {
            runs.next().value(qpnoise.output_ref.trim());
            runs.sweep(
                &qpnoise.sweep.start,
                &qpnoise.sweep.stop,
                &qpnoise.sweep.points,
                qpnoise.sweep.sweep,
            );
        }
        AnalysisDraft::Qpxf(qpxf) => {
            runs.next().value(qpxf.output_node.trim());
            runs.sweep(
                &qpxf.sweep.start,
                &qpxf.sweep.stop,
                &qpxf.sweep.points,
                qpxf.sweep.sweep,
            );
        }
        AnalysisDraft::Qpsp(qpsp) => {
            runs.sweep(
                &qpsp.sweep.start,
                &qpsp.sweep.stop,
                &qpsp.sweep.points,
                qpsp.sweep.sweep,
            );
            runs.named("ports", &qpsp.ports);
            match qpsp.sideband_selection {
                QpspSidebandSelection::Zero => {}
                QpspSidebandSelection::Listed => {
                    let listed = qpsp
                        .lattices
                        .split([';', '\n'])
                        .filter(|tuple| !tuple.trim().is_empty())
                        .count();
                    runs.named("sidebands", &listed.to_string());
                }
                QpspSidebandSelection::All => {
                    runs.next().value("every sideband");
                }
            }
        }
        AnalysisDraft::DcMismatch(mismatch) => {
            runs.named("\u{00b1}", &mismatch.sigma_multiplier);
            runs.muted(" \u{03c3}");
            if mismatch.include_mismatch {
                runs.next().value("mismatch");
            }
        }
        AnalysisDraft::AcMismatch(mismatch) => {
            runs.next().value(mismatch.output_expression.trim());
            runs.sweep(
                &mismatch.sweep.fstart,
                &mismatch.sweep.fstop,
                &mismatch.sweep.points,
                mismatch.sweep.sweep,
            );
            runs.named("\u{00b1}", &mismatch.sigma_multiplier);
            runs.muted(" \u{03c3}");
            if mismatch.include_mismatch {
                runs.next().value("mismatch");
            }
        }
        AnalysisDraft::AcData(data) => {
            if data.from_netlist {
                runs.next().muted("table ").value(data.table_name.trim());
            } else {
                runs.named("at", &data.frequencies);
            }
        }
        AnalysisDraft::Fft(fft) => {
            runs.next().value(fft.output.trim());
            runs.next().range(&fft.start, &fft.stop, "s");
            runs.next()
                .value(format!("{}", fft.points))
                .muted(" points");
            runs.named("window", &fft.window);
        }
    }
    runs.0
}

/// `sidebands ±3`.
fn sidebands(runs: &mut Runs, max: &str) {
    let max = max.trim();
    if max.is_empty() {
        return;
    }
    runs.next().muted("sidebands \u{00b1}").value(max);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simulation::plan::AnalysisKind;

    fn text(runs: &[TextRun]) -> String {
        runs.iter().map(TextRun::text).collect()
    }

    #[test]
    fn a_transient_states_its_window_step_and_noise_with_units_muted() {
        let mut draft = AnalysisDraft::for_kind(AnalysisKind::Transient);
        if let AnalysisDraft::Transient(tran) = &mut draft {
            tran.start = "0".to_owned();
            tran.stop = "2u".to_owned();
            tran.step = "1n".to_owned();
            tran.max_step = "auto".to_owned();
            tran.noise.enabled = true;
            tran.noise.fmax = "10G".to_owned();
        }
        let runs = settings_runs(&draft, 27.0);
        assert_eq!(
            text(&runs),
            "0 \u{2013} 2 \u{00b5}s \u{b7} step 1 ns \u{b7} noise to 10 GHz"
        );
        assert!(runs.contains(&TextRun::Value("2".to_owned())));
        assert!(runs.contains(&TextRun::Muted(" \u{00b5}s".to_owned())));
    }

    #[test]
    fn a_swept_transfer_states_its_band_and_reads_every_source() {
        let mut draft = AnalysisDraft::for_kind(AnalysisKind::TransferFunction);
        if let AnalysisDraft::TransferFunction(xf) = &mut draft {
            xf.output_expression = "V(out)".to_owned();
            // Left over from the DC transfer: the sweep reads every source.
            xf.input_source = "VIN".to_owned();
            xf.swept = true;
            xf.band.fstart = "10".to_owned();
            xf.band.fstop = "10Meg".to_owned();
            xf.band.points = "20".to_owned();
            xf.band.sweep = 0;
        }
        assert_eq!(
            text(&settings_runs(&draft, 27.0)),
            "V(out) from every source \u{b7} 10 Hz \u{2013} 10 MHz \u{b7} 20/dec"
        );
    }

    #[test]
    fn a_probe_pair_states_the_loop_it_measures() {
        let mut draft = AnalysisDraft::for_kind(AnalysisKind::Stb);
        if let AnalysisDraft::Stb(stb) = &mut draft {
            stb.probe_source = "VDLOOP1".to_owned();
            stb.start_freq = "1".to_owned();
            stb.stop_freq = "1G".to_owned();
            stb.num_points = "10".to_owned();
            stb.pair = Some(StbLoop::CommonMode);
        }
        assert_eq!(
            text(&settings_runs(&draft, 27.0)),
            "probe VDLOOP1 \u{b7} common-mode loop \u{b7} 1 Hz \u{2013} 1 GHz \u{b7} 10/dec"
        );
    }

    #[test]
    fn a_sweep_over_a_variable_states_what_it_steps_and_the_one_frequency() {
        let ac = AnalysisDraft::Ac(rspice_simulation_contract::drafts::AcSetup {
            over: Some(VariableSweep {
                start: "100".to_owned(),
                stop: "100k".to_owned(),
                points: "10".to_owned(),
                spacing: 0,
                frequency: "10k".to_owned(),
                ..VariableSweep::of_variable("rser")
            }),
            ..Default::default()
        });
        assert_eq!(
            text(&settings_runs(&ac, 27.0)),
            "rser 100 \u{2013} 100 k \u{b7} 10/dec \u{b7} at 10 kHz"
        );
        let noise = AnalysisDraft::Noise(rspice_simulation_contract::drafts::NoiseDraft {
            output: "out".to_owned(),
            input: "VIN".to_owned(),
            over: Some(VariableSweep::temperature()),
            ..Default::default()
        });
        assert_eq!(
            text(&settings_runs(&noise, 27.0)),
            "out from VIN \u{b7} temperature -40 \u{00b0}C \u{2013} 125 \u{00b0}C \u{b7} 12 points \
             \u{b7} at 1 kHz"
        );
    }

    /// A driven PSS states the fundamental it runs at; an oscillator states
    /// its node and where the search for its frequency starts, and a node
    /// left over from oscillator mode is not stated on a driven run.
    #[test]
    fn a_pss_states_its_fundamental_and_names_a_node_only_when_it_oscillates() {
        let mut draft = AnalysisDraft::for_kind(AnalysisKind::Pss);
        let AnalysisDraft::Pss(pss) = &mut draft else {
            unreachable!("a PSS draft");
        };
        pss.fund_freq = "1Meg".to_owned();
        pss.tone_sources = "V1".to_owned();
        pss.num_harmonics = "10".to_owned();
        pss.tstab = String::new();
        pss.osc_node = "out".to_owned();
        assert_eq!(
            text(&settings_runs(&draft, 27.0)),
            "1 MHz \u{b7} tones from V1 \u{b7} 10 harmonics"
        );
        let AnalysisDraft::Pss(pss) = &mut draft else {
            unreachable!("a PSS draft");
        };
        pss.osc_mode = true;
        pss.tone_sources = String::new();
        pss.fund_freq = "10Meg".to_owned();
        assert_eq!(
            text(&settings_runs(&draft, 27.0)),
            "oscillator out \u{b7} near 10 MHz \u{b7} 10 harmonics"
        );
    }

    #[test]
    fn every_kind_says_something() {
        for kind in AnalysisKind::ALL {
            let mut draft = AnalysisDraft::for_kind(kind);
            // A transfer function opens naming neither end of its path: the
            // design names them, and its row says it cannot run until then.
            if let AnalysisDraft::TransferFunction(xf) = &mut draft {
                xf.output_expression = "V(out)".to_owned();
                xf.input_source = "VIN".to_owned();
            }
            assert!(
                !settings_runs(&draft, 27.0).is_empty(),
                "{kind:?} has an empty Settings cell"
            );
        }
    }
}
