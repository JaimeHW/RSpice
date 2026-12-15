//! A logic net or a declared bus, `D(name)`, read by an output from the event
//! histories its transient traced, as `.MEASURE` and the calculator read one.

use rspice_results::analysis_payload::AnalysisResultPayload;
use rspice_results::calculator::evaluator::{CalcValue, EvaluationContext, EvaluationError};
use rspice_results::calculator::functions::{EventWord, measured_steps};
use rspice_results::engine_evidence::{
    BusMemberHistory, VcdBit, bus_events, event_code_to_vcd_bit,
};
use rspice_results::waveform::{RetainedWaveform, WaveformValues};

/// `inner`'s operands, and beside them each logic net or declared bus the
/// analysis traced, read as `D(name)`: a step at each instant the run
/// accepted an event, never resampled onto the analog grid.
pub(super) struct WithEvents<'a, C> {
    inner: &'a C,
    payload: Option<&'a AnalysisResultPayload>,
    /// The analysis' last instant, through which the last word holds.
    end: f64,
}

impl<'a, C: EvaluationContext> WithEvents<'a, C> {
    /// `inner` over `waveforms`, the analysis' traces, with the event
    /// histories `payload` holds.
    pub(super) fn new<W: AsRef<RetainedWaveform>>(
        inner: &'a C,
        payload: Option<&'a AnalysisResultPayload>,
        waveforms: &[W],
    ) -> Self {
        let end = waveforms
            .iter()
            .filter_map(|waveform| waveform.as_ref().x.ends().map(|(_, last)| last))
            .fold(f64::NEG_INFINITY, f64::max);
        Self {
            inner,
            payload,
            end,
        }
    }

    /// The word `signal` names, each bit held from its last event: one bit
    /// for a net, a declared bus's members MSB first.
    fn event_word(&self, signal: &str) -> Result<EventWord, EvaluationError> {
        let missing = || EvaluationError::IdentifierNotFound(signal.to_owned());
        let name = signal
            .strip_prefix("D(")
            .and_then(|name| name.strip_suffix(')'))
            .ok_or_else(missing)?;
        let Some(AnalysisResultPayload::TransientEvents {
            digital_traces,
            digital_buses,
            ..
        }) = self.payload
        else {
            return Err(missing());
        };
        let nets = digital_buses
            .iter()
            .find(|bus| {
                bus.name.eq_ignore_ascii_case(name)
                    || format!("{}[{}:{}]", bus.name, bus.msb, bus.lsb).eq_ignore_ascii_case(name)
            })
            .map_or_else(
                || vec![name],
                |bus| bus.members.iter().map(String::as_str).collect(),
            );
        let histories =
            nets.iter()
                .map(|net| {
                    let trace = digital_traces
                        .iter()
                        .find(|trace| trace.node_name.eq_ignore_ascii_case(net))
                        .ok_or_else(missing)?;
                    let points = trace.points.try_points().map_err(|error| {
                        EvaluationError::MathError(format!("{signal}: {error}"))
                    })?;
                    Ok(points
                        .iter()
                        .map(|point| (point.time_s, point.value_code))
                        .collect::<Vec<_>>())
                })
                .collect::<Result<Vec<_>, EvaluationError>>()?;
        let members = histories
            .iter()
            .map(|points| BusMemberHistory { points })
            .collect::<Vec<_>>();
        let table = bus_events(&members)
            .map_err(|refusal| EvaluationError::MathError(format!("{signal}: {refusal}")))?;
        let (times, words): (Vec<f64>, Vec<Vec<Option<bool>>>) = table
            .into_iter()
            .map(|(time, codes)| {
                let bits = codes
                    .into_iter()
                    .map(|code| match event_code_to_vcd_bit(code) {
                        Some(VcdBit::Zero) => Some(false),
                        Some(VcdBit::One) => Some(true),
                        _ => None,
                    })
                    .collect();
                (time, bits)
            })
            .unzip();
        let end = times.last().map_or(self.end, |last| self.end.max(*last));
        Ok(EventWord {
            times,
            words,
            signed: false,
            end,
        })
    }
}

impl<C: EvaluationContext> EvaluationContext for WithEvents<'_, C> {
    fn get_waveform(
        &self,
        signal: &str,
        dataset: Option<&str>,
    ) -> Result<CalcValue, EvaluationError> {
        match self.inner.get_waveform(signal, dataset) {
            Err(EvaluationError::IdentifierNotFound(_))
                if signal.starts_with("D(") && dataset.is_none() =>
            {
                measured_steps(&self.event_word(signal)?).map(CalcValue::Real)
            }
            read => read,
        }
    }

    fn get_magnitude(
        &self,
        signal: &str,
        dataset: Option<&str>,
    ) -> Result<CalcValue, EvaluationError> {
        self.inner.get_magnitude(signal, dataset)
    }

    fn stored_columns(
        &self,
        signal: &str,
        dataset: Option<&str>,
    ) -> Option<(&WaveformValues, &WaveformValues)> {
        self.inner.stored_columns(signal, dataset)
    }

    fn get_event_word(
        &self,
        signal: &str,
        dataset: Option<&str>,
    ) -> Result<EventWord, EvaluationError> {
        rspice_results::calculator::retained::require_local_event(signal, dataset)?;
        self.event_word(signal)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rspice_results::analysis_payload::AnalysisResultPayload;
    use rspice_results::analysis_result::AnalysisResult;
    use rspice_results::analysis_type::AnalysisType;
    use rspice_results::events::{DigitalEventPointEvidence, DigitalEventTraceEvidence};
    use rspice_results::saved_output::ComplexExpressionPolicy;
    use rspice_results::waveform::RetainedWaveform;

    /// A 10 ns transient with V(x) over it, and the logic net `clk`, low
    /// from 0, high at 1 ns and low again at 3 ns.
    fn clocked() -> AnalysisResult {
        let mut analysis = AnalysisResult::new(1, AnalysisType::Transient, "tran", 0.0);
        let time = Arc::new(vec![0.0, 5e-9, 10e-9]);
        analysis.waveforms = vec![RetainedWaveform::new("V(x)", time, vec![0.0, 1.0, 0.0])];
        let point = |time_s, value_code| DigitalEventPointEvidence { time_s, value_code };
        analysis.result_payload = Some(AnalysisResultPayload::TransientEvents {
            current_impulses: None,
            voltage_impulses: None,
            digital_traces: vec![DigitalEventTraceEvidence {
                node_name: "clk".to_owned(),
                points: vec![point(0.0, 0), point(1e-9, 1), point(3e-9, 0)].into(),
            }],
            real_traces: Vec::new(),
            digital_buses: Vec::new(),
            hdl_sources: Vec::new(),
        });
        analysis
    }

    /// What `expression` reads as an output of `analysis`: its one number,
    /// or why it has none.
    fn read(analysis: &AnalysisResult, expression: &str) -> Result<f64, String> {
        super::super::resolve_derived_expression(
            expression,
            analysis,
            &analysis.waveforms,
            "out",
            ComplexExpressionPolicy::Rectangular,
        )
        .and_then(|(_, value)| value.map(|value| value.value()).ok_or_else(String::new))
    }

    #[test]
    fn saved_outputs_never_substitute_active_events_for_another_run() {
        let message = read(&clocked(), "analog(D(clk)@baseline)").unwrap_err();
        assert!(message.contains("@baseline"), "{message}");
    }

    /// An output reads a logic net by its event history, as the deck's
    /// `.MEASURE` does: the clock's rise to its fall is 2 ns.
    #[test]
    fn an_output_reads_a_logic_net_from_its_events() {
        let width = read(
            &clocked(),
            r#"delay(D(clk), D(clk), 0.5, "rising", 1, 0.5, "falling", 1)"#,
        )
        .expect("the clock's high time");
        assert!((width - 2e-9).abs() < 1e-15, "{width:e}");
    }

    /// A net the run did not trace is named as not found.
    #[test]
    fn a_net_the_run_did_not_trace_is_not_found() {
        let refused = read(
            &clocked(),
            r#"delay(D(clk), D(eoc), 0.5, "rising", 1, 0.5, "rising", 1)"#,
        )
        .expect_err("eoc is not traced");
        assert!(refused.contains("D(eoc)"), "{refused}");
    }
}
