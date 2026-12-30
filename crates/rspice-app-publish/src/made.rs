//! What a run did, in words: "10 Hz to 100 kHz, 60 points per decade", and
//! "AC sweep" before it for a result that the author gave a name of its own.

use rspice_app_state::state::{AnalysisResult, SimulationRun};
use rspice_results::analysis_payload::AnalysisResultPayload;
use rspice_results::analysis_type::AnalysisType;
use rspice_results::family_metadata::AnalysisResultFamilyMetadata;
use rspice_results::number_format::{fmt_si_significant, reading_coordinate, spice_coordinate};
use rspice_results::provenance::{AnalysisResultFamilyMember, AnalysisResultProvenance};
use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::config::NoiseSweepType;
use rspice_simulation_contract::drafts::{AcSetup, DcSetup, FrequencySweepDraft};
use rspice_simulation_contract::plan_model::AnalysisInstance;
use rspice_simulation_contract::small_signal_sweep::VariableSweep;
use rspice_simulation_contract::spice_value::parse_spice_value_checked;

use crate::results::listed::Listed;

/// The digits of a setting: every digit someone types.
const DIGITS: usize = 9;
/// The most values of a stepped run that are named one by one.
const NAMED: usize = 4;
/// The temperature that a run is taken to have when nothing says otherwise.
const USUAL_CELSIUS: f64 = 27.0;

/// How `result` was made: by the analysis `ran` where a plan ran it, and by
/// what its samples cover where a deck did.
pub(crate) fn words(
    run: &SimulationRun,
    result: &Listed,
    ran: Option<&AnalysisInstance>,
) -> String {
    let analysis = &run.analyses[result.analysis];
    let mut words = Words::default();
    let mut kind = kind(analysis);
    match ran.map(AnalysisInstance::draft) {
        Some(draft) => {
            words.setup(draft);
            // The spectrum that an analysis adds is authored by the analysis.
            if !analysis.analysis_type.is_time_domain() {
                match draft {
                    AnalysisDraft::Transient(_) => words.about = " of the transient".to_owned(),
                    AnalysisDraft::Pss(_) => {
                        kind = "Spectrum";
                        words.about = " of the periodic steady state".to_owned();
                    }
                    _ => {}
                }
            }
        }
        // What a family measured is a value for each of its runs.
        None if is_of_a_family(analysis) => {}
        None => words.covered(analysis),
    }
    words.details.extend(impedance(analysis));
    words.details.extend(steps(run, result));
    if let Some(celsius) = temperature(run, result) {
        let said = fmt_si_significant(celsius, "\u{b0}C", DIGITS);
        match analysis.analysis_type {
            AnalysisType::DcOp => words.about.push_str(&format!(" at {said}")),
            AnalysisType::Noise => words.details.push(said),
            _ if celsius != USUAL_CELSIUS => words.details.push(said),
            _ => {}
        }
    }
    // The name of a result is the name of its analysis until the author gives
    // it another one, and saying it twice says nothing.
    let is_named = match ran {
        Some(ran) => ran.name().is_some_and(|name| {
            ![kind, ran.kind().label()]
                .iter()
                .any(|said| said.eq_ignore_ascii_case(name))
        }),
        None => analysis.import_source.is_some(),
    };
    words.sentence(if is_named { kind } else { "" })
}

fn kind(analysis: &AnalysisResult) -> &'static str {
    if let Some(AnalysisResultPayload::FftSpectrum { .. }) = analysis.result_payload {
        return "Spectrum";
    }
    match analysis.analysis_type {
        AnalysisType::DcOp => "Operating point",
        AnalysisType::DcSweep => "DC sweep",
        AnalysisType::Ac => "AC sweep",
        AnalysisType::Disto => "Distortion analysis",
        AnalysisType::Transient => "Transient",
        AnalysisType::TransientNoise => "Transient with noise",
        AnalysisType::Noise => "Noise analysis",
        AnalysisType::PoleZero => "Pole-zero analysis",
        AnalysisType::Tf => "Transfer function",
        AnalysisType::Sensitivity => "Sensitivity analysis",
        AnalysisType::Stb => "Loop stability analysis",
        AnalysisType::SParameter => "S-parameters",
        AnalysisType::Fourier => "Fourier analysis",
        AnalysisType::Envelope => "Envelope analysis",
        AnalysisType::MonteCarlo => "Monte Carlo",
        AnalysisType::Parametric => "Parameter sweep",
        AnalysisType::Corner => "Corners",
        AnalysisType::Optimization => "Optimization",
        AnalysisType::DcMismatch => "DC mismatch analysis",
        AnalysisType::AcMismatch => "AC mismatch analysis",
        AnalysisType::Pss => "Periodic steady state",
        AnalysisType::Pac => "Periodic AC sweep",
        AnalysisType::Pnoise => "Periodic noise analysis",
        AnalysisType::Pxf => "Periodic transfer functions",
        AnalysisType::Psp => "Periodic S-parameters",
        AnalysisType::Qpss => "Quasi-periodic steady state",
        AnalysisType::Qpac => "Quasi-periodic AC sweep",
        AnalysisType::Qpnoise => "Quasi-periodic noise analysis",
        AnalysisType::Qpxf => "Quasi-periodic transfer functions",
        AnalysisType::Qpsp => "Quasi-periodic S-parameters",
        AnalysisType::HarmonicBalance => "Harmonic balance",
        AnalysisType::Hbac => "Harmonic-balance AC sweep",
        AnalysisType::Hbxf => "Harmonic-balance transfer functions",
        AnalysisType::Hbnoise => "Harmonic-balance noise analysis",
        AnalysisType::Hbsp => "Large-signal S-parameters",
    }
}

#[derive(Default)]
struct Words {
    /// What follows the kind: " from V1 to V(out)".
    about: String,
    details: Vec<String>,
}

impl Words {
    fn sentence(self, kind: &str) -> String {
        // "DC sweep of V1", but "V1" without the kind.
        let swept = self.about.strip_prefix(" of ");
        let swept = swept.filter(|what| kind.is_empty() && !what.starts_with("the "));
        let first = match swept {
            Some(swept) => swept.to_owned(),
            None => format!("{kind}{}", self.about).trim().to_owned(),
        };
        let text = std::iter::once(first)
            .chain(self.details)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        // A name keeps its spelling.
        let mut letters = text.chars();
        match letters.next() {
            Some(first) if swept.is_none() => first.to_uppercase().chain(letters).collect(),
            _ => text,
        }
    }

    fn setup(&mut self, draft: &AnalysisDraft) {
        match draft {
            AnalysisDraft::OperatingPoint(_) => {}
            AnalysisDraft::Transient(tran) => {
                self.range(&tran.start, &tran.stop, "s");
                self.setting("step", &tran.step, "s");
            }
            AnalysisDraft::Ac(ac) => self.ac(ac),
            AnalysisDraft::DcSweep(dc) => self.dc(dc),
            AnalysisDraft::Noise(noise) => {
                self.at(&voltage(&noise.output, &noise.reference));
                let points = match noise.sweep {
                    NoiseSweepType::Decade => 0,
                    NoiseSweepType::Octave => 1,
                    NoiseSweepType::Linear => 2,
                    NoiseSweepType::ExplicitFrequencyList | NoiseSweepType::Unsupported(_) => {
                        return self.listed(&noise.explicit_frequencies);
                    }
                };
                match &noise.over {
                    Some(over) => self.over(over),
                    None => self.sweep(&noise.fstart, &noise.fstop, &noise.points, points),
                }
            }
            AnalysisDraft::PoleZero(pz) => self.from_to(
                &voltage(&pz.input_pos, &pz.input_neg),
                &voltage(&pz.output_pos, &pz.output_neg),
            ),
            AnalysisDraft::Sensitivity(sens) => {
                self.of(&voltage(&sens.output_expr, ""));
                match sens.sens_type_idx {
                    0 => self.details.push("at DC".to_owned()),
                    _ if sens.ac_stop.trim().is_empty() => {
                        self.setting("at", &sens.ac_freq, "Hz");
                    }
                    _ => self.sweep(
                        &sens.ac_freq,
                        &sens.ac_stop,
                        &sens.ac_points,
                        sens.ac_sweep_idx,
                    ),
                }
            }
            AnalysisDraft::Pss(pss) => {
                self.setting("", &pss.fund_freq, "Hz");
                self.harmonics(&pss.num_harmonics);
            }
            AnalysisDraft::Stb(stb) | AnalysisDraft::Hbstb(stb) | AnalysisDraft::Pstb(stb) => {
                self.at(&stb.probe_source);
                match draft {
                    AnalysisDraft::Hbstb(_) => {
                        (self.details).push("around the harmonic-balance steady state".to_owned())
                    }
                    AnalysisDraft::Pstb(_) => {
                        (self.details).push("around the periodic steady state".to_owned());
                    }
                    _ => {}
                }
                self.sweep(
                    &stb.start_freq,
                    &stb.stop_freq,
                    &stb.num_points,
                    stb.sweep_type_idx,
                );
            }
            AnalysisDraft::HarmonicBalance(hb) => {
                let others = hb.additional_tones.iter();
                let tones = std::iter::once(&hb.fundamental)
                    .chain(others.map(|tone| &tone.frequency))
                    .map(|tone| typed(tone, "Hz"));
                self.details.push(joined(&tones.collect::<Vec<_>>()));
                self.harmonics(&hb.harmonics);
            }
            AnalysisDraft::SParameter(sp) => self.sweep(
                &sp.start_freq,
                &sp.stop_freq,
                &sp.num_points,
                sp.sweep_type_idx,
            ),
            AnalysisDraft::Pac(pac) | AnalysisDraft::Hbac(pac) => {
                self.from_to(
                    pac.input_source.trim(),
                    &voltage(&pac.output_node, &pac.output_ref),
                );
                self.sweep(
                    &pac.start_freq,
                    &pac.stop_freq,
                    &pac.num_points,
                    pac.sweep_type_idx,
                );
            }
            AnalysisDraft::Pnoise(pnoise) => {
                self.at(&voltage(&pnoise.output_node, &pnoise.output_ref));
                self.sweep(
                    &pnoise.start_freq,
                    &pnoise.stop_freq,
                    &pnoise.num_points,
                    pnoise.sweep_type_idx,
                );
            }
            AnalysisDraft::Pxf(pxf) => {
                self.from_to(
                    pxf.input_source.trim(),
                    &voltage(&pxf.output_node, &pxf.output_ref),
                );
                self.sweep(
                    &pxf.start_freq,
                    &pxf.stop_freq,
                    &pxf.num_points,
                    pxf.sweep_type_idx,
                );
            }
            AnalysisDraft::TransferFunction(xf) => {
                self.from_to(xf.input_source.trim(), &voltage(&xf.output_expression, ""));
                match xf.swept {
                    true => self.ac(&xf.band),
                    false => self.details.push("at DC".to_owned()),
                }
            }
            AnalysisDraft::Envelope(envelope) => {
                self.range("0", &envelope.stop_time, "s");
                self.tones(&envelope.carrier_tones);
            }
            AnalysisDraft::Fourier(fourier) => {
                self.of(&voltage(&fourier.output_node, &fourier.output_ref));
                self.setting("", &fourier.fundamental, "Hz");
                self.harmonics(&fourier.harmonics);
            }
            AnalysisDraft::Disto(disto) => self.ac(&disto.sweep),
            AnalysisDraft::Qpss(qpss) => {
                self.tones(&qpss.tones);
                self.harmonics(&qpss.harmonics);
            }
            AnalysisDraft::Hbsp(network) | AnalysisDraft::Psp(network) => {
                self.frequencies(&network.sweep);
            }
            AnalysisDraft::Hbnoise(noise) => {
                self.at(&voltage(&noise.output_node, &noise.output_ref));
                self.frequencies(&noise.sweep);
            }
            AnalysisDraft::Qpac(qpac) => {
                self.from_to(
                    qpac.input_source.trim(),
                    &voltage(&qpac.output_node, &qpac.output_ref),
                );
                self.listed_or(&qpac.explicit_offsets, &qpac.sweep);
            }
            AnalysisDraft::Qpnoise(noise) => {
                self.at(&match noise.current_output {
                    true => current(&noise.output_branch),
                    false => voltage(&noise.output_node, &noise.output_ref),
                });
                self.listed_or(&noise.explicit_frequencies, &noise.sweep);
            }
            AnalysisDraft::Qpxf(qpxf) => {
                self.about_what(
                    "to",
                    &match qpxf.current_output {
                        true => current(&qpxf.output_branch),
                        false => voltage(&qpxf.output_node, &qpxf.output_ref),
                    },
                );
                self.listed_or(&qpxf.explicit_frequencies, &qpxf.sweep);
            }
            AnalysisDraft::Qpsp(qpsp) => self.listed_or(&qpsp.explicit_offsets, &qpsp.sweep),
            AnalysisDraft::DcMismatch(mismatch) => {
                self.of(&voltage(&mismatch.output_expression, ""));
            }
            AnalysisDraft::AcMismatch(mismatch) => {
                self.of(&voltage(&mismatch.output_expression, ""));
                self.ac(&mismatch.sweep);
            }
            AnalysisDraft::AcData(data) => match data.from_netlist {
                true => self.details.push("at the points of a table".to_owned()),
                false => self.listed(&data.frequencies),
            },
            AnalysisDraft::Fft(fft) => {
                self.of(&voltage(&fft.output, ""));
                if !fft.stop.trim().is_empty() {
                    self.range(&fft.start, &fft.stop, "s");
                }
                self.details.push(format!("{} points", fft.points));
            }
        }
    }

    /// What the samples of `analysis` cover.
    fn covered(&mut self, analysis: &AnalysisResult) {
        let Some((axis, (first, last))) = analysis.waveforms.iter().find_map(|waveform| {
            let axis = &waveform.x;
            Some((axis, axis.ends().filter(|(first, last)| first != last)?))
        }) else {
            return;
        };
        let unit = analysis.waveform_coordinate_unit().unwrap_or("");
        let end = |value: f64| match value {
            0.0 => "0".to_owned(),
            value => reading_coordinate(value, unit),
        };
        self.details
            .push(format!("{} to {}", end(first), end(last)));
        // A transient takes its steps as it needs them, so their number says
        // nothing.
        if !analysis.analysis_type.is_time_domain() {
            self.details.push(format!("{} points", axis.len()));
        }
    }

    fn at(&mut self, what: &str) {
        self.about_what("at", what);
    }

    fn of(&mut self, what: &str) {
        self.about_what("of", what);
    }

    fn from_to(&mut self, from: &str, to: &str) {
        self.about_what("from", from);
        self.about_what("to", to);
    }

    fn about_what(&mut self, word: &str, what: &str) {
        if !what.is_empty() {
            self.about.push_str(&format!(" {word} {what}"));
        }
    }

    fn range(&mut self, from: &str, to: &str, unit: &str) {
        self.details
            .push(format!("{} to {}", typed(from, unit), typed(to, unit)));
    }

    fn setting(&mut self, name: &str, value: &str, unit: &str) {
        if !value.trim().is_empty() {
            let said = format!("{name} {}", typed(value, unit));
            self.details.push(said.trim_start().to_owned());
        }
    }

    fn harmonics(&mut self, number: &str) {
        let numbers: Vec<String> = values_in(number).map(str::to_owned).collect();
        match joined(&numbers).as_str() {
            "" => {}
            "1" => self.details.push("1 harmonic".to_owned()),
            numbers => self.details.push(format!("{numbers} harmonics")),
        }
    }

    fn tones(&mut self, listed: &str) {
        let tones: Vec<String> = values_in(listed).map(|tone| typed(tone, "Hz")).collect();
        self.details.push(joined(&tones));
    }

    fn sweep(&mut self, from: &str, to: &str, points: &str, spacing: usize) {
        self.range(from, to, "Hz");
        self.points(points, spacing);
    }

    fn points(&mut self, points: &str, spacing: usize) {
        let points = points.trim();
        if !points.is_empty() {
            self.details.push(match spacing {
                0 => format!("{points} points per decade"),
                1 => format!("{points} points per octave"),
                _ => format!("{points} points"),
            });
        }
    }

    fn ac(&mut self, ac: &AcSetup) {
        match &ac.over {
            Some(over) => self.over(over),
            None => self.sweep(&ac.fstart, &ac.fstop, &ac.points, ac.sweep),
        }
    }

    /// One frequency, with a variable swept.
    fn over(&mut self, over: &VariableSweep) {
        let is_temperature = over.is_temperature();
        let (name, unit) = match is_temperature {
            true => ("temperature", "\u{b0}C"),
            false => (over.variable.trim(), ""),
        };
        self.setting("at", &over.frequency, "Hz");
        self.details.push(format!(
            "{name} {} to {}",
            typed(&over.start, unit),
            typed(&over.stop, unit)
        ));
        self.points(&over.points, over.spacing);
    }

    fn frequencies(&mut self, sweep: &FrequencySweepDraft) {
        self.sweep(&sweep.start, &sweep.stop, &sweep.points, sweep.sweep);
    }

    fn listed_or(&mut self, listed: &str, sweep: &FrequencySweepDraft) {
        match listed.trim() {
            "" => self.frequencies(sweep),
            listed => self.listed(listed),
        }
    }

    fn listed(&mut self, frequencies: &str) {
        let frequencies: Vec<String> = values_in(frequencies)
            .map(|frequency| typed(frequency, "Hz"))
            .collect();
        self.details.push(match frequencies.len() {
            0 => return,
            1..=NAMED => format!("at {}", joined(&frequencies)),
            number => format!("at {number} frequencies"),
        });
    }

    fn dc(&mut self, dc: &DcSetup) {
        self.of(dc.source.trim());
        self.swept(
            "",
            [&dc.source, &dc.start, &dc.stop, &dc.step],
            dc.mode,
            [&dc.values, &dc.points],
        );
        if dc.nested {
            self.swept(
                &format!("{} ", dc.source2.trim()),
                [&dc.source2, &dc.start2, &dc.stop2, &dc.step2],
                dc.mode2,
                [&dc.values2, &dc.points2],
            );
        }
        if dc.hysteresis {
            self.details.push("up and down".to_owned());
        }
    }

    /// One source of a DC sweep, `mode` being its spacing: linear, a list,
    /// by decade or by octave.
    fn swept(
        &mut self,
        name: &str,
        [source, from, to, step]: [&String; 4],
        mode: usize,
        [values, points]: [&String; 2],
    ) {
        let unit = match source.trim().as_bytes().first().map(u8::to_ascii_uppercase) {
            _ if source.trim().eq_ignore_ascii_case("temp") => "\u{b0}C",
            Some(b'V') => "V",
            Some(b'I') => "A",
            _ => "",
        };
        if mode == 1 {
            let values: Vec<String> = values_in(values).map(|value| typed(value, unit)).collect();
            self.details.push(match values.len() {
                1..=NAMED => format!("{name}at {}", joined(&values)),
                number => format!("{name}at {number} values"),
            });
            return;
        }
        self.details.push(format!(
            "{name}{} to {}",
            typed(from, unit),
            typed(to, unit)
        ));
        match mode {
            0 => self.setting("step", step, unit),
            mode => self.points(points, mode - 2),
        }
    }
}

/// The impedance that every port was measured against, where they agree.
fn impedance(analysis: &AnalysisResult) -> Option<String> {
    let Some(AnalysisResultFamilyMetadata::SParameter {
        reference_impedances_ohm,
        ..
    }) = &analysis.family_metadata
    else {
        return None;
    };
    let first = *reference_impedances_ohm.first()?;
    (reference_impedances_ohm.iter())
        .all(|ohms| *ohms == first)
        .then(|| said(first, "\u{3a9}"))
}

/// The temperature of the result, where every run of it had the same.
fn temperature(run: &SimulationRun, result: &Listed) -> Option<f64> {
    let of_runs: Vec<f64> = (result.members.iter())
        .filter_map(|member| run.analyses.get(*member)?.provenance()?.pvt_point())
        .map(|point| point.temperature_celsius())
        .collect();
    let known = match &run.facts {
        Some(facts) if of_runs.is_empty() => &facts.temperatures,
        _ => &of_runs,
    };
    let first = *known.first()?;
    known
        .iter()
        .all(|celsius| *celsius == first)
        .then_some(first)
}

/// Whether `analysis` holds what the runs of a family measured, and none of
/// their curves.
fn is_of_a_family(analysis: &AnalysisResult) -> bool {
    use AnalysisResultFamilyMetadata as Family;
    matches!(
        analysis.family_metadata,
        Some(Family::MonteCarlo { .. } | Family::Parametric { .. } | Family::Corner { .. })
    )
}

/// What the runs of a family differ in.
fn steps(run: &SimulationRun, result: &Listed) -> Option<String> {
    let analysis = &run.analyses[result.analysis];
    let said_values = |name: &str, values: &[f64], unit: &str| {
        let (name, unit) = parameter(name, unit);
        let values: Vec<String> = values.iter().map(|value| stepped(*value, unit)).collect();
        values_of(name, &values)
    };
    match &analysis.family_metadata {
        Some(AnalysisResultFamilyMetadata::MonteCarlo { runs_completed, .. }) => {
            return Some(format!("{runs_completed} runs"));
        }
        Some(AnalysisResultFamilyMetadata::Parametric {
            target,
            sweep_values,
            ..
        }) => return said_values(target, sweep_values, ""),
        Some(AnalysisResultFamilyMetadata::Corner {
            x_values,
            x_label,
            x_unit,
            ..
        }) => return said_values(x_label, x_values, x_unit),
        _ => {}
    }
    if result.members.len() < 2 {
        return None;
    }
    let members: Vec<&AnalysisResultProvenance> = (result.members.iter())
        .filter_map(|member| run.analyses.get(*member)?.provenance())
        .collect();
    let trials = (members.iter())
        .filter(|from| {
            matches!(
                from.family_member(),
                Some(AnalysisResultFamilyMember::MonteCarloTrial { .. })
            )
        })
        .count();
    if trials > 0 {
        return Some(format!("{trials} Monte Carlo runs"));
    }
    // The values of each thing that is not the same in every run.
    let mut stepped: Vec<(String, Vec<String>)> = Vec::new();
    for (name, value) in members.iter().flat_map(|from| settings(from)) {
        match stepped.iter_mut().find(|(known, _)| *known == name) {
            Some((_, values)) if values.contains(&value) => {}
            Some((_, values)) => values.push(value),
            None => stepped.push((name, vec![value])),
        }
    }
    stepped.retain(|(_, values)| values.len() > 1);
    match stepped.as_slice() {
        [(name, values)] => values_of(name, values),
        [] => Some(format!("{} runs", result.members.len())),
        several => {
            let names: Vec<String> = several.iter().map(|(name, _)| name.clone()).collect();
            Some(format!(
                "{} runs over {}",
                result.members.len(),
                joined(&names)
            ))
        }
    }
}

/// "RL at 50 Ω, 200 Ω and 1 kΩ", or "200 values of RL, 50 Ω to 10 kΩ".
fn values_of(name: &str, values: &[String]) -> Option<String> {
    let (first, last) = (values.first()?, values.last()?);
    Some(match values.len() {
        1..=NAMED => format!("{name} at {}", joined(values)),
        number => format!("{number} values of {name}, {first} to {last}"),
    })
}

/// What a run of a family was set to.
fn settings(from: &AnalysisResultProvenance) -> Vec<(String, String)> {
    let mut settings = Vec::new();
    if let Some(AnalysisResultFamilyMember::StepPoint { coordinate, .. }) = from.family_member() {
        settings.extend(coordinate.iter().map(|step| {
            let (name, unit) = parameter(&step.name, &step.unit);
            (name.to_owned(), stepped(step.value, unit))
        }));
    }
    let Some(point) = from.pvt_point() else {
        return settings;
    };
    if let Some(corner) = point.corner() {
        settings.push(("corner".to_owned(), corner.to_owned()));
        return settings;
    }
    if !point.sections().is_empty() {
        settings.push(("model section".to_owned(), point.sections().to_owned()));
    }
    if let Some(volts) = point.supply_voltage() {
        settings.push(("supply".to_owned(), said(volts, "V")));
    }
    let celsius = said(point.temperature_celsius(), "\u{b0}C");
    if !settings.iter().any(|(name, _)| name == "temperature") {
        settings.push(("temperature".to_owned(), celsius));
    }
    let swept = point.swept_values().iter();
    settings.extend(swept.map(|swept| (swept.name.clone(), swept.value.clone())));
    settings
}

fn voltage(node: &str, reference: &str) -> String {
    let (node, reference) = (node.trim(), reference.trim());
    match reference {
        _ if node.is_empty() || node.contains(['(', '{', '-', '+', '*', '/', '@']) => {
            node.to_owned()
        }
        "" | "0" => format!("V({node})"),
        reference => format!("V({node}, {reference})"),
    }
}

fn current(branch: &str) -> String {
    match branch.trim() {
        branch if branch.is_empty() || branch.contains('(') => branch.to_owned(),
        branch => format!("I({branch})"),
    }
}

/// A setting as the author typed it, with its unit; as it stands where it is
/// no number.
fn typed(text: &str, unit: &str) -> String {
    parse_spice_value_checked(text.trim())
        .map_or_else(|_| text.trim().to_owned(), |value| said(value, unit))
}

/// "2 µs"; zero needs no unit.
fn said(value: f64, unit: &str) -> String {
    if value == 0.0 && unit != "\u{b0}C" {
        return "0".to_owned();
    }
    fmt_si_significant(value, unit, DIGITS)
}

/// What a stepped parameter is called, and its unit: SPICE has a name of its
/// own for the temperature.
fn parameter<'a>(name: &'a str, unit: &'a str) -> (&'a str, &'a str) {
    match name.eq_ignore_ascii_case("temp") {
        true => ("temperature", "\u{b0}C"),
        false => (name, unit),
    }
}

/// A value that a parameter is stepped to, "200k", or "1 kΩ" where it has a
/// unit.
fn stepped(value: f64, unit: &str) -> String {
    match unit {
        "" => spice_coordinate(value, ""),
        unit => reading_coordinate(value, unit),
    }
}

/// The values of a list that is typed into one field: between commas, or
/// between spaces where it has none and is not one value, "1 MHz".
fn values_in(list: &str) -> impl Iterator<Item = &str> {
    let has_commas = list.contains([',', ';']) || parse_spice_value_checked(list.trim()).is_ok();
    list.split(move |letter: char| match has_commas {
        true => matches!(letter, ',' | ';'),
        false => letter.is_whitespace(),
    })
    .map(str::trim)
    .filter(|value| !value.is_empty())
}

/// "a, b and c".
fn joined(words: &[String]) -> String {
    match words {
        [] => String::new(),
        [only] => only.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use rspice_simulation_contract::analysis_kind::AnalysisKind;

    use super::*;

    fn words_of(draft: &AnalysisDraft) -> String {
        let mut words = Words::default();
        words.setup(draft);
        format!("{}|{}", words.about, words.details.join("|"))
    }

    #[test]
    fn settings_are_said_with_their_units() {
        let mut transient = AnalysisDraft::for_kind(AnalysisKind::Transient);
        if let AnalysisDraft::Transient(tran) = &mut transient {
            (tran.start, tran.stop, tran.step) = ("0".into(), "3m".into(), "2u".into());
        }
        assert_eq!(words_of(&transient), "|0 to 3 ms|step 2 \u{b5}s");
        let sentence = |kind: &str| {
            let mut words = Words::default();
            words.setup(&transient);
            words.sentence(kind)
        };
        let of = |about: &str, kind: &str| {
            let words = Words {
                about: about.to_owned(),
                details: vec!["0 to 5 V".to_owned()],
            };
            words.sentence(kind)
        };
        assert_eq!(of(" of vcc", ""), "vcc, 0 to 5 V");
        assert_eq!(of(" of vcc", "DC sweep"), "DC sweep of vcc, 0 to 5 V");
        assert_eq!(of(" at 27 C", ""), "At 27 C, 0 to 5 V");
        assert_eq!(sentence(""), "0 to 3 ms, step 2 \u{b5}s");
        assert_eq!(
            sentence("Transient"),
            "Transient, 0 to 3 ms, step 2 \u{b5}s"
        );

        let mut ac = AnalysisDraft::for_kind(AnalysisKind::Ac);
        if let AnalysisDraft::Ac(ac) = &mut ac {
            (ac.fstart, ac.fstop) = ("10".into(), "100k".into());
            (ac.points, ac.sweep) = ("60".into(), 0);
        }
        assert_eq!(words_of(&ac), "|10 Hz to 100 kHz|60 points per decade");

        // A setting that names a variable stays as it was typed.
        let mut sweep = AnalysisDraft::for_kind(AnalysisKind::DcSweep);
        if let AnalysisDraft::DcSweep(dc) = &mut sweep {
            (dc.source, dc.start, dc.stop) = ("V1".into(), "-1".into(), "{vdd}".into());
            dc.step = "10m".into();
        }
        assert_eq!(words_of(&sweep), " of V1|\u{2212}1 V to {vdd}|step 10 mV");
    }

    /// No analysis is left without the words for its settings, or with a
    /// field that is empty.
    #[test]
    fn every_analysis_has_words() {
        for kind in AnalysisKind::ALL {
            let words = words_of(&AnalysisDraft::for_kind(kind));
            assert!(
                words.len() > 1 || kind == AnalysisKind::OperatingPoint,
                "{kind:?}"
            );
            assert!(
                !words.contains("()") && !words.contains("||") && !words.ends_with(' '),
                "{kind:?}: {words}"
            );
        }
    }
}
