//! Exact Bode projection from retained traces with an explicit magnitude preference.

use super::{AcBodeMetrics, metrics_from_curves};
use crate::analysis_type::AnalysisType;
use crate::nyquist::{LOOP_GAIN_DECIBELS_TRACE, LOOP_PHASE_TRACE};
use crate::waveform::{Fetched, RetainedWaveform, SharedWaveformValues};

#[derive(Debug, Clone, PartialEq)]
pub struct AcBodeSummary {
    pub signal: String,
    pub frequency: SharedWaveformValues,
    pub gain_db: SharedWaveformValues,
    pub phase_deg: Option<SharedWaveformValues>,
    pub metrics: AcBodeMetrics,
    pub analysis_index: usize,
    pub mag_index: usize,
    pub phase_index: Option<usize>,
}

/// Which retained traces a frequency response is made of, and nothing more.
///
/// The shape question — is there a magnitude trace with a phase trace that
/// matches it? — is answered from names and indices alone, in time
/// proportional to the number of traces rather than the number of samples.
/// [`AcBodeSummary`] is the shape plus the measurement: a decibel conversion
/// of the whole magnitude vector, an unwrapped copy of the phase, and every
/// crossing search over both. Asking the shape question through the summary
/// meant a caller who only wanted to know whether a Bode sheet could be
/// offered paid for all of it — once per analysis in the run, on every frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcBodeShape {
    pub signal: String,
    pub analysis_index: usize,
    pub mag_index: usize,
    pub phase_index: Option<usize>,
}

fn stb_trace_suffix<'a>(name: &'a str, prefix: &str) -> Option<&'a str> {
    let suffix = name.strip_prefix(prefix)?;
    if suffix.is_empty()
        || suffix
            .strip_prefix(" [segment ")
            .and_then(|s| s.strip_suffix(']'))
            .and_then(|s| s.parse::<usize>().ok())
            .is_some_and(|n| n > 0)
    {
        Some(suffix)
    } else {
        None
    }
}

/// Identify the core's complete Bode traces and its separately retained defined segments.
pub fn is_stb_bode_trace(name: &str) -> bool {
    stb_trace_suffix(name, LOOP_GAIN_DECIBELS_TRACE).is_some()
        || stb_trace_suffix(name, LOOP_PHASE_TRACE).is_some()
}

/// The response one retained trace measures, by the name a Bode card gives
/// it, when the trace is a response's magnitude: a stability analysis's
/// `Loop Gain` (or one of its segments) is named as it is retained, and any
/// other response's `|V(out)|` is `V(out)`.
pub fn response_signal(analysis_type: AnalysisType, trace: &str) -> Option<String> {
    if analysis_type == AnalysisType::Stb {
        stb_trace_suffix(trace, LOOP_GAIN_DECIBELS_TRACE).map(|_| trace.to_owned())
    } else {
        trace.starts_with('|').then(|| {
            trace
                .trim_start_matches('|')
                .trim_end_matches('|')
                .to_owned()
        })
    }
}

/// Every response one analysis's retained traces can be measured as, by the
/// name a Bode card gives it, in retained order. No sample is read.
pub fn bode_responses<W: AsRef<RetainedWaveform>>(
    analysis_type: AnalysisType,
    waveforms: &[W],
) -> Vec<String> {
    if !analysis_type.is_bode_response() {
        return Vec::new();
    }
    waveforms
        .iter()
        .filter_map(|waveform| response_signal(analysis_type, &waveform.as_ref().name))
        .collect()
}

/// Resolve named magnitude/phase traces without scanning their samples.
/// The caller supplies preference; the last matching trace wins equal preference.
pub fn ac_bode_shape_for_analysis<W: AsRef<RetainedWaveform>>(
    analysis_type: AnalysisType,
    waveforms: &[W],
    analysis_index: usize,
    prefer_magnitude: impl Fn(&W) -> bool,
) -> Option<AcBodeShape> {
    if !analysis_type.is_bode_response() || waveforms.is_empty() {
        return None;
    }
    let (signal, mag_index, phase_index) = if analysis_type == AnalysisType::Stb {
        let mag_index = waveforms
            .iter()
            .enumerate()
            .filter(|(_, w)| stb_trace_suffix(&w.as_ref().name, LOOP_GAIN_DECIBELS_TRACE).is_some())
            .max_by_key(|(_, w)| prefer_magnitude(w))?
            .0;
        let magnitude = &waveforms[mag_index].as_ref().name;
        let suffix = stb_trace_suffix(magnitude, LOOP_GAIN_DECIBELS_TRACE)?;
        let phase_name = format!("{LOOP_PHASE_TRACE}{suffix}");
        let phase_index = waveforms
            .iter()
            .position(|waveform| waveform.as_ref().name == phase_name);
        (magnitude.clone(), mag_index, phase_index)
    } else {
        let (mag_index, mag) = select_magnitude_trace(waveforms, prefer_magnitude)?;
        let signal = mag
            .name
            .trim_start_matches('|')
            .trim_end_matches('|')
            .to_owned();
        let phase_name = format!("phase({signal})");
        let phase_index = waveforms
            .iter()
            .position(|waveform| waveform.as_ref().name == phase_name);
        (signal, mag_index, phase_index)
    };
    Some(AcBodeShape {
        signal,
        analysis_index,
        mag_index,
        phase_index,
    })
}

/// [`fetch_ac_bode_summary`], for one with every sample at hand: `None` too while they are being
/// read, and when they cannot be.
pub fn ac_bode_summary_for_analysis<W: AsRef<RetainedWaveform>>(
    analysis_type: AnalysisType,
    waveforms: &[W],
    analysis_index: usize,
    prefer_magnitude: impl Fn(&W) -> bool,
) -> Option<AcBodeSummary> {
    fetch_ac_bode_summary(analysis_type, waveforms, analysis_index, prefer_magnitude)?.ready()
}

/// Project the retained response and derive its exact frequency-domain metrics.
///
/// `None` for an analysis that holds no such response.
///
/// Margins and bandwidth are searched over the whole sweep at once, so a stored sweep is asked
/// of the reader service whole ([`crate::waveform::WaveformValues::fetch_whole_or_wait`]): on
/// the thread that draws the window it is pending while it is being read, as a later frame has
/// it; and it is refused when its samples cannot be read.
pub fn fetch_ac_bode_summary<W: AsRef<RetainedWaveform>>(
    analysis_type: AnalysisType,
    waveforms: &[W],
    analysis_index: usize,
    prefer_magnitude: impl Fn(&W) -> bool,
) -> Option<Fetched<AcBodeSummary>> {
    // A translated multi-tone transfer is not a scalar feedback loop.
    // Its signed offset axis does not support ordinary AC bandwidth/margin claims.
    if matches!(analysis_type, AnalysisType::Qpac | AnalysisType::Qpxf) {
        return None;
    }
    let AcBodeShape {
        signal,
        analysis_index,
        mag_index,
        phase_index,
    } = ac_bode_shape_for_analysis(analysis_type, waveforms, analysis_index, prefer_magnitude)?;

    let mag = waveforms.get(mag_index)?.as_ref();
    let frequency = mag.x.clone();
    let phase_deg = phase_index
        .and_then(|index| waveforms.get(index))
        .map(|waveform| waveform.as_ref().y.clone());
    let whole = SharedWaveformValues::fetch_whole_or_wait;
    let samples = (
        whole(&frequency),
        whole(&mag.y),
        phase_deg.as_ref().map(whole),
    );
    let (frequency_samples, magnitude, phase_samples) = match samples {
        (Fetched::Ready(x), Fetched::Ready(y), None) => (x, y, None),
        (Fetched::Ready(x), Fetched::Ready(y), Some(Fetched::Ready(phase))) => (x, y, Some(phase)),
        (Fetched::Refused(reason), _, _)
        | (_, Fetched::Refused(reason), _)
        | (_, _, Some(Fetched::Refused(reason))) => return Some(Fetched::Refused(reason)),
        _ => return Some(Fetched::Pending),
    };
    // STB retains decibels; every other response retains linear magnitude, converted from the
    // samples the reader holds.
    let (gain_db, gain_samples) = if analysis_type == AnalysisType::Stb {
        (mag.y.clone(), magnitude)
    } else {
        let decibels: Vec<f64> = magnitude.iter().map(|m| 20.0 * m.log10()).collect();
        let gain_db = SharedWaveformValues::from(decibels);
        let held = gain_db.fetch_whole().ready()?;
        (gain_db, held)
    };
    let metrics = metrics_from_curves(&frequency_samples, &gain_samples, phase_samples.as_deref());

    Some(Fetched::Ready(AcBodeSummary {
        signal,
        frequency,
        gain_db,
        phase_deg,
        metrics,
        analysis_index,
        mag_index,
        phase_index,
    }))
}

fn select_magnitude_trace<W: AsRef<RetainedWaveform>>(
    waveforms: &[W],
    prefer_magnitude: impl Fn(&W) -> bool,
) -> Option<(usize, &RetainedWaveform)> {
    waveforms
        .iter()
        .enumerate()
        .filter(|(_, waveform)| waveform.as_ref().name.starts_with('|'))
        .max_by_key(|(_, waveform)| prefer_magnitude(waveform))
        .map(|(index, waveform)| (index, waveform.as_ref()))
}

#[cfg(test)]
mod tests;
