//! Retained network topology, channel references and exact matrix report values.
use crate::{
    analysis_result::AnalysisResult, analysis_type::AnalysisType,
    family_metadata::AnalysisResultFamilyMetadata, waveform::RetainedWaveform,
};
use std::collections::BTreeMap;

pub mod forms;
pub mod two_port;

/// How far a figure of a retained scattering matrix may stand from a bound
/// and still be at it. A coefficient of a passive port is at most 1, and the
/// solve that made it leaves rounding far above its last digit where the
/// network's impedances differ by many decades; this stands above that, and
/// far below what a coefficient is ever measured to.
pub const SCATTERING_TOLERANCE: f64 = 1.0e-10;

/// Convert a physical reflection coefficient to (resistance, reactance) in ohms.
/// The reference impedance must be the retained reference for that port.
/// Returns `None` at the open-circuit singularity, using the viewer's existing
/// denominator threshold of 1e-12.
pub fn impedance_from_gamma(gamma_re: f64, gamma_im: f64, z0: f64) -> Option<(f64, f64)> {
    let denominator = (1.0 - gamma_re).powi(2) + gamma_im.powi(2);
    (denominator > 1.0e-12).then(|| {
        (
            z0 * (1.0 - gamma_re * gamma_re - gamma_im * gamma_im) / denominator,
            z0 * (2.0 * gamma_im) / denominator,
        )
    })
}

/// The network term one retained trace name spells.
///
/// Shared with the polar sheet: both read the same S-parameter naming
/// contract, and a second parser would be a second answer to what `Sdd21`
/// means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SParameterTraceIdentity {
    pub output_port: usize,
    pub input_port: usize,
    pub physical_ports: bool,
}

pub fn trace_identity(name: &str) -> Option<SParameterTraceIdentity> {
    let core = name
        .trim()
        .trim_matches('|')
        .split_once('[')
        .map_or_else(|| name.trim().trim_matches('|'), |(core, _)| core);
    let suffix = core.strip_prefix('S').or_else(|| core.strip_prefix('s'))?;
    let (physical_ports, indices) = match suffix.get(..2) {
        Some(prefix)
            if matches!(
                prefix.to_ascii_lowercase().as_str(),
                "dd" | "dc" | "cd" | "cc"
            ) =>
        {
            (false, &suffix[2..])
        }
        _ => (true, suffix),
    };
    let (output_port, input_port) = if let Some((output, input)) = indices.split_once('_') {
        (output.parse().ok()?, input.parse().ok()?)
    } else if indices.len() == 2 && indices.bytes().all(|byte| byte.is_ascii_digit()) {
        let bytes = indices.as_bytes();
        ((bytes[0] - b'0') as usize, (bytes[1] - b'0') as usize)
    } else {
        return None;
    };
    (output_port > 0 && input_port > 0).then_some(SParameterTraceIdentity {
        output_port,
        input_port,
        physical_ports,
    })
}

/// Whether a coefficient joins a sideband to itself: every plain `S21`,
/// and `S11[k=(1,-1),m=(1,-1)]`, but not `S11[k=(1,-1),m=(0,0)]`, which
/// carries a wave from one frequency to another and so names no impedance.
pub fn joins_one_sideband(name: &str) -> bool {
    let name = name.trim().trim_matches('|');
    let Some((_, tail)) = name.split_once('[') else {
        return true;
    };
    let Some((output, rest)) = tail
        .strip_suffix(']')
        .and_then(|tail| tail.strip_prefix("k="))
        .and_then(Sideband::read)
    else {
        return false;
    };
    rest.strip_prefix(",m=")
        .and_then(Sideband::read)
        .is_some_and(|(input, rest)| rest.is_empty() && input == output)
}

/// Whether a coefficient reads a wave at a sideband other than zero at
/// either end: `S21[k=+1,m=+0]` and `S11[k=(1,-1),m=(1,-1)]` do, while a
/// plain `S21` and `S21[k=+0,m=+0]` do not. Such a term sits at a frequency
/// other than the swept offset, so a file holding one frequency per point
/// has no place for it.
pub fn reads_another_sideband(name: &str) -> bool {
    let name = name.trim().trim_matches('|');
    let Some((_, tail)) = name.split_once('[') else {
        return false;
    };
    let Some((output, rest)) = tail
        .strip_suffix(']')
        .and_then(|tail| tail.strip_prefix("k="))
        .and_then(Sideband::read)
    else {
        return false;
    };
    rest.strip_prefix(",m=")
        .and_then(Sideband::read)
        .is_some_and(|(input, rest)| rest.is_empty() && !(output.is_zero() && input.is_zero()))
}

/// One wave's sideband: a harmonic of a single carrier (`k=+1`), or a
/// vector with one index per tone of a quasi-periodic lattice (`k=(1,-1)`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Sideband {
    Harmonic(i32),
    Lattice(Vec<i32>),
}

impl Sideband {
    /// Read one sideband from the front of `text`, returning what follows it.
    fn read(text: &str) -> Option<(Self, &str)> {
        if let Some(rest) = text.strip_prefix('(') {
            let (inner, rest) = rest.split_once(')')?;
            let indices = inner
                .split(',')
                .map(|index| index.trim().parse().ok())
                .collect::<Option<Vec<i32>>>()?;
            return (indices.len() >= 2).then_some((Self::Lattice(indices), rest));
        }
        let end = text.find(',').unwrap_or(text.len());
        Some((Self::Harmonic(text[..end].parse().ok()?), &text[end..]))
    }

    /// Whether this is the carrier's own sideband, at the swept offset.
    fn is_zero(&self) -> bool {
        match self {
            Self::Harmonic(index) => *index == 0,
            Self::Lattice(indices) => indices.iter().all(|index| *index == 0),
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Harmonic(index) => format!("{index:+}"),
            Self::Lattice(indices) => format!(
                "({})",
                indices
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct BlockKey {
    mixed: bool,
    sidebands: Option<(Sideband, Sideband)>,
}

impl BlockKey {
    fn basis(&self) -> &'static str {
        if self.mixed {
            "Differential / common"
        } else {
            "Single-ended"
        }
    }

    fn label(&self) -> String {
        let basis = self.basis();
        match &self.sidebands {
            Some((output, input)) => {
                format!("{basis} · k={}, m={}", output.label(), input.label())
            }
            None => basis.to_owned(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct MatrixBlock {
    key: BlockKey,
    /// Row-major indexes into the immutable analysis waveform inventory.
    cells: Vec<usize>,
    /// A quasi-periodic run's tone count, on the block its plain `S21` names
    /// hold: the terms between the zero sidebands, which its picker names as
    /// it names every other sideband pair.
    zero_sidebands: Option<usize>,
}

impl MatrixBlock {
    pub fn label(&self) -> String {
        match (&self.key.sidebands, self.zero_sidebands) {
            (None, Some(tones)) => {
                let zero = Sideband::Lattice(vec![0; tones]).label();
                format!("{} · k={zero}, m={zero}", self.key.basis())
            }
            _ => self.key.label(),
        }
    }
    pub fn is_mixed(&self) -> bool {
        self.key.mixed
    }
    /// Whether the block couples two sidebands of a periodic conversion.
    pub fn is_conversion(&self) -> bool {
        self.key.sidebands.is_some()
    }
    /// Row-major positions in the analysis used to resolve this layout.
    pub fn cells(&self) -> &[usize] {
        &self.cells
    }
}

/// Resolved shape only. The caller owns source-generation tracking and sample qualification.
#[derive(Debug, Clone)]
pub struct NetworkLayout {
    references: Vec<f64>,
    blocks: Vec<MatrixBlock>,
}

/// Exact textual report facts; these do not confer result qualification.
pub struct NetworkMatrixTable {
    pub title: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

fn coefficient_name(waveform: &RetainedWaveform) -> &str {
    waveform.complex.as_ref().map_or(&waveform.name, |complex| {
        if complex.source_name.trim().is_empty() {
            &waveform.name
        } else {
            &complex.source_name
        }
    })
}
fn term(name: &str, ports: usize) -> Option<(BlockKey, usize, usize)> {
    let name = name.trim().trim_matches('|');
    let (base, sidebands) = if let Some((base, tail)) = name.split_once('[') {
        let tail = tail.strip_suffix(']')?;
        let (output, rest) = Sideband::read(tail.strip_prefix("k=")?)?;
        let (input, rest) = Sideband::read(rest.strip_prefix(",m=")?)?;
        let comparable = match (&output, &input) {
            (Sideband::Harmonic(_), Sideband::Harmonic(_)) => true,
            (Sideband::Lattice(output), Sideband::Lattice(input)) => output.len() == input.len(),
            _ => false,
        };
        if !rest.is_empty() || !comparable {
            return None;
        }
        (base, Some((output, input)))
    } else {
        (name, None)
    };
    let identity = trace_identity(base)?;
    let mixed = !identity.physical_ports;
    let (row, column) = if mixed {
        if !ports.is_multiple_of(2) {
            return None;
        }
        let pairs = ports / 2;
        if identity.output_port > pairs || identity.input_port > pairs {
            return None;
        }
        let prefix = base.get(1..3)?.to_ascii_lowercase();
        let modes = prefix.as_bytes();
        (
            identity.output_port - 1 + usize::from(modes[0] == b'c') * pairs,
            identity.input_port - 1 + usize::from(modes[1] == b'c') * pairs,
        )
    } else {
        if identity.output_port > ports || identity.input_port > ports {
            return None;
        }
        (identity.output_port - 1, identity.input_port - 1)
    };
    Some((BlockKey { mixed, sidebands }, row, column))
}

pub fn resolve<W: AsRef<RetainedWaveform>>(analysis: &AnalysisResult<W>) -> Option<NetworkLayout> {
    if !analysis.success
        || !matches!(
            analysis.analysis_type,
            AnalysisType::SParameter | AnalysisType::Psp | AnalysisType::Hbsp | AnalysisType::Qpsp
        )
    {
        return None;
    }
    let Some(AnalysisResultFamilyMetadata::SParameter {
        reference_impedances_ohm: references,
        ..
    }) = &analysis.family_metadata
    else {
        return None;
    };
    let ports = references.len();
    let cells = ports.checked_mul(ports)?;
    if ports == 0 || references.iter().any(|z| !z.is_finite() || *z <= 0.0) {
        return None;
    }
    let mut blocks: BTreeMap<BlockKey, BTreeMap<usize, usize>> = BTreeMap::new();
    for (index, waveform) in analysis.waveforms.iter().map(AsRef::as_ref).enumerate() {
        let Some(complex) = &waveform.complex else {
            continue;
        };
        let name = if complex.source_name.trim().is_empty() {
            &waveform.name
        } else {
            &complex.source_name
        };
        let Some((key, row, column)) = term(name, ports) else {
            continue;
        };
        if waveform.x.is_empty()
            || waveform.x.len() != complex.real.len()
            || waveform.x.len() != complex.imag.len()
        {
            return None;
        }
        if key.mixed
            && references.chunks_exact(2).any(|pair| {
                pair[0] != pair[1] || !(pair[0] * 2.0).is_finite() || pair[0] / 2.0 <= 0.0
            })
        {
            return None;
        }
        if blocks
            .entry(key)
            .or_default()
            .insert(row * ports + column, index)
            .is_some()
        {
            return None;
        }
    }
    // Every advertised block must be complete. A partial matrix cannot prove
    // mode conversion, reciprocity, or the absence of a coupling term.
    if blocks.is_empty() || blocks.values().any(|block| block.len() != cells) {
        return None;
    }
    let tones = (analysis.analysis_type == AnalysisType::Qpsp)
        .then(|| {
            blocks.keys().find_map(|key| match &key.sidebands {
                Some((Sideband::Lattice(tuple), _)) => Some(tuple.len()),
                _ => None,
            })
        })
        .flatten();
    let blocks = blocks
        .into_iter()
        .map(|(key, cells)| MatrixBlock {
            zero_sidebands: tones.filter(|_| key.sidebands.is_none()),
            key,
            cells: cells.into_values().collect(),
        })
        .collect();
    Some(NetworkLayout {
        references: references.to_vec(),
        blocks,
    })
}

pub fn channel_label(index: usize, ports: usize, mixed: bool) -> String {
    if mixed {
        let pairs = ports / 2;
        format!(
            "{}{}",
            if index < pairs { "D" } else { "C" },
            index % pairs + 1
        )
    } else {
        format!("P{}", index + 1)
    }
}

pub fn channel_reference(index: usize, references: &[f64], mixed: bool) -> f64 {
    if mixed {
        let pairs = references.len() / 2;
        references[2 * (index % pairs)] * if index < pairs { 2.0 } else { 0.5 }
    } else {
        references[index]
    }
}

impl NetworkLayout {
    pub fn references(&self) -> &[f64] {
        &self.references
    }
    pub fn blocks(&self) -> &[MatrixBlock] {
        &self.blocks
    }
    fn matches_analysis<W: AsRef<RetainedWaveform>>(&self, analysis: &AnalysisResult<W>) -> bool {
        analysis.success
            && matches!(
                analysis.analysis_type,
                AnalysisType::SParameter
                    | AnalysisType::Psp
                    | AnalysisType::Hbsp
                    | AnalysisType::Qpsp
            )
            && matches!(&analysis.family_metadata, Some(AnalysisResultFamilyMetadata::SParameter { reference_impedances_ohm, .. }) if reference_impedances_ohm == &self.references)
    }
    /// Check full grids and components once per retained generation, outside rendering.
    pub fn samples_are_finite_and_aligned<W: AsRef<RetainedWaveform>>(
        &self,
        analysis: &AnalysisResult<W>,
    ) -> bool {
        if !self.matches_analysis(analysis) {
            return false;
        }
        let ports = self.references.len();
        self.blocks.iter().all(|block| {
            let Some(first) = analysis.waveforms.get(block.cells[0]) else {
                return false;
            };
            let grid = &first.as_ref().x;
            !grid.is_empty()
                && grid.samples(..).all(|x| x.is_finite() && x >= 0.0)
                && grid.ascends_strictly()
                && block.cells.iter().enumerate().all(|(cell, &index)| {
                    let Some(waveform) = analysis.waveforms.get(index).map(AsRef::as_ref) else {
                        return false;
                    };
                    term(coefficient_name(waveform), ports)
                        == Some((block.key.clone(), cell / ports, cell % ports))
                        && waveform.x == *grid
                        && waveform.complex.as_ref().is_some_and(|c| {
                            c.real.len() == grid.len()
                                && c.imag.len() == grid.len()
                                && c.real
                                    .samples(..)
                                    .chain(c.imag.samples(..))
                                    .all(f64::is_finite)
                        })
                })
        })
    }
    /// Project one sample after source-generation and structural admission.
    /// Reject incompatible rebinding and out-of-range indexes without a whole-grid scan.
    pub fn exact_table<W: AsRef<RetainedWaveform>>(
        &self,
        analysis: &AnalysisResult<W>,
        block_index: usize,
        sample: usize,
    ) -> Option<NetworkMatrixTable> {
        if !self.matches_analysis(analysis) {
            return None;
        }
        let block = self.blocks.get(block_index)?;
        let ports = self.references.len();
        let rows = block
            .cells
            .iter()
            .enumerate()
            .map(|(cell, &index)| {
                let waveform = analysis.waveforms.get(index)?.as_ref();
                let complex = waveform.complex.as_ref()?;
                if term(coefficient_name(waveform), ports)
                    != Some((block.key.clone(), cell / ports, cell % ports))
                {
                    return None;
                }
                let frequency = waveform.x.sample(sample)?;
                let real = complex.real.sample(sample)?;
                let imaginary = complex.imag.sample(sample)?;
                Some(vec![
                    complex.source_name.clone(),
                    format!("{:.17e}", frequency),
                    channel_label(cell / ports, ports, block.key.mixed),
                    channel_label(cell % ports, ports, block.key.mixed),
                    format!(
                        "{:.17e}",
                        channel_reference(cell / ports, &self.references, block.key.mixed)
                    ),
                    format!(
                        "{:.17e}",
                        channel_reference(cell % ports, &self.references, block.key.mixed)
                    ),
                    format!("{:.17e}", real),
                    format!("{:.17e}", imaginary),
                ])
            })
            .collect::<Option<Vec<_>>>()?;
        Some(NetworkMatrixTable {
            title: format!("Network matrix · {}", block.key.label()),
            columns: [
                "Coefficient",
                "Frequency (Hz)",
                "Output",
                "Input",
                "Output reference (ohm)",
                "Input reference (ohm)",
                "Real",
                "Imaginary",
            ]
            .map(str::to_owned)
            .to_vec(),
            rows,
        })
    }
}
impl NetworkLayout {
    /// [`Self::exact_table`] read in `form`: each coefficient's name, the
    /// frequency, its channels and their references, and its parts in the
    /// form's unit, at full precision. `None` where the exact table is, and
    /// when the network has no such form at this frequency.
    pub fn exact_form_table<W: AsRef<RetainedWaveform>>(
        &self,
        analysis: &AnalysisResult<W>,
        block_index: usize,
        sample: usize,
        form: forms::NetworkForm,
    ) -> Option<NetworkMatrixTable> {
        let mut table = self.exact_table(analysis, block_index, sample)?;
        if form == forms::NetworkForm::S {
            return Some(table);
        }
        let block = self.blocks.get(block_index)?;
        let ports = self.references.len();
        let scattering = table
            .rows
            .iter()
            .map(|row| {
                Some(num_complex::Complex64::new(
                    row[6].parse().ok()?,
                    row[7].parse().ok()?,
                ))
            })
            .collect::<Option<Vec<_>>>()?;
        let references = (0..ports)
            .map(|index| channel_reference(index, &self.references, block.key.mixed))
            .collect::<Vec<_>>();
        let values = forms::convert(&scattering, &references, form)?;
        for (cell, (row, value)) in table.rows.iter_mut().zip(values).enumerate() {
            let (output, input) = (cell / ports, cell % ports);
            row[0] = form.coefficient(output, input, |index| {
                channel_label(index, ports, block.key.mixed)
                    .trim_start_matches('P')
                    .to_owned()
            });
            row[6] = format!("{:.17e}", value.re);
            row[7] = format!("{:.17e}", value.im);
        }
        table.title = format!(
            "Network matrix · {} · {}-parameters",
            block.key.label(),
            form.label()
        );
        Some(table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nondefault_reference_impedance_controls_impedance_conversion() {
        let (resistance, reactance) =
            impedance_from_gamma(0.2, 0.0, 75.0).expect("finite impedance");
        assert!((resistance - 112.5).abs() < 1.0e-12);
        assert_eq!(reactance, 0.0);
    }

    #[test]
    fn trace_identity_distinguishes_reflection_transmission_and_mixed_mode() {
        assert_eq!(
            trace_identity("S22"),
            Some(SParameterTraceIdentity {
                output_port: 2,
                input_port: 2,
                physical_ports: true,
            })
        );
        assert_eq!(
            trace_identity("S2_10[k=+0,m=+0]"),
            Some(SParameterTraceIdentity {
                output_port: 2,
                input_port: 10,
                physical_ports: true,
            })
        );
        assert_eq!(
            trace_identity("Sdd11"),
            Some(SParameterTraceIdentity {
                output_port: 1,
                input_port: 1,
                physical_ports: false,
            })
        );
    }

    #[test]
    fn translated_terms_preserve_large_port_and_sideband_identity() {
        assert_eq!(
            term("S12_10[k=-2,m=+3]", 12),
            Some((
                BlockKey {
                    mixed: false,
                    sidebands: Some((Sideband::Harmonic(-2), Sideband::Harmonic(3)))
                },
                11,
                9
            ))
        );
        let (key, row, column) = term("S21[k=(1,-1),m=(0,0)]", 2).unwrap();
        assert_eq!(
            key,
            BlockKey {
                mixed: false,
                sidebands: Some((
                    Sideband::Lattice(vec![1, -1]),
                    Sideband::Lattice(vec![0, 0])
                ))
            }
        );
        assert_eq!((row, column), (1, 0));
        assert_eq!(key.label(), "Single-ended · k=(1,-1), m=(0,0)");
        for refused in [
            "S21[k=(1,-1),m=(0,0,0)]",
            "S21[k=(1,-1),m=+0]",
            "S21[k=(1),m=(0)]",
            "S21[k=(1,-1),m=(0,0)x]",
            "S21[k=(1,-1)]",
        ] {
            assert!(term(refused, 2).is_none(), "{refused}");
        }
        assert!(term("S12[k=0]", 2).is_none());
        assert!(term("S00", 2).is_none());
    }
    #[test]
    fn only_a_term_between_one_sideband_and_itself_joins_one_sideband() {
        for name in ["S11", "|S21|", "S11[k=(1,-1),m=(1,-1)]", "S22[k=+1,m=+1]"] {
            assert!(joins_one_sideband(name), "{name}");
        }
        for name in ["S11[k=(1,-1),m=(0,0)]", "|S11[k=+1,m=0]|", "S11[k=(1,-1)]"] {
            assert!(!joins_one_sideband(name), "{name}");
        }
    }

    #[test]
    fn only_a_term_away_from_the_zero_sidebands_reads_another_sideband() {
        for name in [
            "S21[k=+1,m=+0]",
            "|Cw1_2[k=+0,m=-1]|",
            "S11[k=(1,-1),m=(1,-1)]",
            "S11[k=(0,0),m=(1,0)]",
        ] {
            assert!(reads_another_sideband(name), "{name}");
        }
        for name in [
            "S21",
            "|S21[k=+0,m=+0]|",
            "S12[k=(0,0),m=(0,0)]",
            "S11[k=+1]",
        ] {
            assert!(!reads_another_sideband(name), "{name}");
        }
    }

    #[test]
    fn a_quasi_periodic_run_names_its_zero_sideband_block_as_it_names_the_others() {
        let coefficient = |name: &str| {
            RetainedWaveform::new(format!("|{name}|"), vec![1.0], vec![0.5])
                .with_complex_components(name, vec![0.5], vec![0.0])
        };
        let mut waveforms = Vec::new();
        for (output, input) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
            waveforms.push(coefficient(&format!("S{output}{input}")));
            for (k, m) in [
                ("(1,-1)", "(0,0)"),
                ("(0,0)", "(1,-1)"),
                ("(1,-1)", "(1,-1)"),
            ] {
                waveforms.push(coefficient(&format!("S{output}{input}[k={k},m={m}]")));
            }
        }
        let analysis = |analysis_type: AnalysisType| -> AnalysisResult {
            AnalysisResult::new(1, analysis_type, "network", 0.0)
                .with_family_metadata(AnalysisResultFamilyMetadata::SParameter {
                    reference_impedances_ohm: vec![50.0, 50.0],
                    noise_reference_temperature_kelvin: None,
                })
                .with_waveforms(waveforms.clone())
        };
        let layout = resolve(&analysis(AnalysisType::Qpsp)).unwrap();
        let labels = layout
            .blocks()
            .iter()
            .map(MatrixBlock::label)
            .collect::<Vec<_>>();
        assert_eq!(
            labels,
            [
                "Single-ended · k=(0,0), m=(0,0)",
                "Single-ended · k=(0,0), m=(1,-1)",
                "Single-ended · k=(1,-1), m=(0,0)",
                "Single-ended · k=(1,-1), m=(1,-1)",
            ]
        );
        // The zero block is an ordinary network at the offset, read in every form.
        assert!(!layout.blocks()[0].is_conversion());
        assert!(layout.blocks()[1..].iter().all(MatrixBlock::is_conversion));
        // A single-carrier run keeps its plain block's name.
        let mut harmonic = analysis(AnalysisType::Hbsp);
        harmonic
            .waveforms
            .retain(|waveform| !waveform.name.contains('('));
        assert_eq!(
            resolve(&harmonic).unwrap().blocks()[0].label(),
            "Single-ended"
        );
    }

    #[test]
    fn resolved_layout_refuses_incompatible_rebinding_and_out_of_range_samples() {
        let mut analysis: AnalysisResult =
            AnalysisResult::new(1, AnalysisType::SParameter, "network", 0.0)
                .with_family_metadata(AnalysisResultFamilyMetadata::SParameter {
                    reference_impedances_ohm: vec![50.0],
                    noise_reference_temperature_kelvin: None,
                })
                .with_waveforms(vec![
                    RetainedWaveform::new("|S11|", vec![1.0], vec![0.5]).with_complex_components(
                        "S11",
                        vec![0.5],
                        vec![-0.0],
                    ),
                ]);
        let layout = resolve(&analysis).unwrap();
        assert!(layout.samples_are_finite_and_aligned(&analysis));
        let table = layout.exact_table(&analysis, 0, 0).unwrap();
        assert_eq!(
            table.rows[0][7].parse::<f64>().unwrap().to_bits(),
            (-0.0_f64).to_bits()
        );
        assert!(layout.exact_table(&analysis, 1, 0).is_none());
        assert!(layout.exact_table(&analysis, 0, 1).is_none());
        analysis.waveforms[0].complex.as_mut().unwrap().source_name = "S22".into();
        assert!(!layout.samples_are_finite_and_aligned(&analysis));
        assert!(layout.exact_table(&analysis, 0, 0).is_none());
        analysis.waveforms.clear();
        assert!(!layout.samples_are_finite_and_aligned(&analysis));
        assert!(layout.exact_table(&analysis, 0, 0).is_none());
    }
}
