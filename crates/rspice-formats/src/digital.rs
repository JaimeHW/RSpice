//! Bounded VCD/FST decoding, retained event evidence and sampled projection.

use crate::numeric::MAX_EXACT_F64_INTEGER;
use rspice_results::analysis_payload::AnalysisResultPayload;
use rspice_results::events::{imported_event_dump, imported_event_payload};
use rspice_results::result_import::waveforms::{
    ImportedWaveforms, WaveformImportLimits, assemble_imported_changes, validate_name,
};
use rspice_results::result_import::{ImportedEventDump, ResultImportFormat};
use rspice_results::waveform::{RetainedWaveform, SampleChanges};
use std::collections::HashSet;
use std::io::Cursor;

/// Resource policy supplied by the importing host, including decoded sample limits.
#[derive(Debug, Clone, Copy)]
pub struct DigitalImportLimits {
    pub max_bytes: u64,
    pub samples: WaveformImportLimits,
    /// The memory the import can have, where the host knows it.
    pub free_memory: Option<u64>,
}

/// Decoded samples and exact evidence before the host grants import authority.
#[derive(Debug)]
pub struct DecodedDigital {
    pub data: ImportedWaveforms,
    pub notes: Vec<String>,
    pub event_payload: Option<AnalysisResultPayload>,
    /// Where and in what order the source declared the variables `event_payload` holds.
    pub event_dump: Option<ImportedEventDump>,
}

#[derive(Debug)]
pub enum DigitalReadError {
    InvalidData {
        format: ResultImportFormat,
        detail: String,
    },
    Vcd {
        format: ResultImportFormat,
        source: rspice_core::io::VcdError,
    },
    EventProjection {
        format: ResultImportFormat,
        source: rspice_core::execution::EventProjectionError,
    },
    EventTimeCount {
        format: ResultImportFormat,
        count: usize,
        min: usize,
        max: usize,
    },
    InexactTimestamp {
        format: ResultImportFormat,
        tick: u64,
    },
    /// The changes the dump records need more memory than the import can have.
    Memory {
        format: ResultImportFormat,
        changes: u64,
        needed: u64,
        free: u64,
    },
    #[cfg(feature = "fst")]
    Fst(crate::fst::FstReadError),
    ResultData(String),
}

impl std::fmt::Display for DigitalReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidData { format, detail } => {
                write!(f, "{} import: {detail}", format.label())
            }
            Self::Vcd {
                format,
                source: rspice_core::io::VcdError::ResourceLimit(limit),
            } => write!(f, "{} import: {}", format.label(), plain_limit(limit)),
            Self::Vcd { format, source } => write!(f, "{} import: {source}", format.label()),
            Self::EventProjection { format, source } => {
                write!(f, "{} import: {source}", format.label())
            }
            Self::EventTimeCount {
                format,
                count,
                min,
                max,
            } => write!(
                f,
                "{} import: the dump changes at {count} distinct times; a trace takes {min} to {max}",
                format.label()
            ),
            Self::InexactTimestamp { format, tick } => write!(
                f,
                "{} import: tick {tick} is a time past 2^53 ticks that cannot be represented exactly",
                format.label()
            ),
            Self::Memory {
                format,
                changes,
                needed,
                free,
            } => write!(
                f,
                "{} import: its {changes} changes need about {needed} bytes of memory; {free} are free",
                format.label()
            ),
            #[cfg(feature = "fst")]
            Self::Fst(source) => source.fmt(f),
            Self::ResultData(detail) => f.write_str(detail),
        }
    }
}

impl std::error::Error for DigitalReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Vcd { source, .. } => Some(source),
            Self::EventProjection { source, .. } => Some(source),
            #[cfg(feature = "fst")]
            Self::Fst(source) => Some(source),
            _ => None,
        }
    }
}

/// A read limit the file reached, in the words of what the file holds rather than the limit's
/// internal name.
fn plain_limit(limit: &rspice_core::ResourceLimitError) -> String {
    match limit.resource {
        rspice_core::ResourceKind::ExternalDataBytes => format!(
            "the file holds more than the {} bytes an import reads",
            limit.limit
        ),
        rspice_core::ResourceKind::ExternalDataValues | rspice_core::ResourceKind::ResultValues => {
            format!(
                "the file holds more than the {} values an import keeps",
                limit.limit
            )
        }
        _ => format!(
            "the file needs {} where an import allows {}",
            limit.requested, limit.limit
        ),
    }
}

fn adapter_error(format: ResultImportFormat, detail: impl std::fmt::Display) -> DigitalReadError {
    DigitalReadError::InvalidData {
        format,
        detail: detail.to_string(),
    }
}

/// The memory an import takes at its peak for each change it keeps: a point of the history the
/// codec gives, one of the evidence made of it and one of the column, 16 bytes each, and the room
/// they grow into. 35 million changes of a 5,000-signal dump took 55 bytes each.
const BYTES_PER_CHANGE: u64 = 56;

/// The changes an import of `document` keeps: a vector's are those of each of its bits.
fn recorded_changes(document: &rspice_core::io::VcdDocument) -> u64 {
    let mut kept = 0_u64;
    for signal in &document.signals {
        let mut before: Option<&[rspice_core::io::VcdBit]> = None;
        for change in &signal.changes {
            kept += match &change.value {
                rspice_core::io::VcdValue::Real(_) => 1,
                rspice_core::io::VcdValue::Logic(bits) => {
                    let changed = match before.replace(bits) {
                        Some(before) => bits.iter().zip(before).filter(|(a, b)| a != b).count(),
                        None => bits.len(),
                    };
                    changed as u64
                }
            };
        }
    }
    kept
}

/// The rows of the projection: every distinct tick a signal of the dump changes at.
struct TickRows(Vec<u64>);

impl TickRows {
    fn of(document: &rspice_core::io::VcdDocument) -> Self {
        let changes = document.signals.iter().flat_map(|signal| &signal.changes);
        let mut ticks: Vec<u64> = changes.map(|change| change.tick).collect();
        ticks.sort_unstable();
        ticks.dedup();
        Self(ticks)
    }

    /// The time of each row, checked against the rows an import takes.
    fn seconds(
        &self,
        timescale_seconds: f64,
        format: ResultImportFormat,
        limits: WaveformImportLimits,
    ) -> Result<Vec<f64>, DigitalReadError> {
        if !timescale_seconds.is_finite() || timescale_seconds <= 0.0 {
            return Err(adapter_error(
                format,
                "digital timescale is not finite and positive",
            ));
        }
        if self.0.len() < limits.min_rows || self.0.len() > limits.max_rows {
            return Err(DigitalReadError::EventTimeCount {
                format,
                count: self.0.len(),
                min: limits.min_rows,
                max: limits.max_rows,
            });
        }
        let ticks = self.0.iter().map(|&tick| {
            if tick > MAX_EXACT_F64_INTEGER {
                return Err(DigitalReadError::InexactTimestamp { format, tick });
            }
            let time = tick_seconds(tick, timescale_seconds);
            if !time.is_finite() {
                return Err(adapter_error(
                    format,
                    "scaled digital timestamp is not finite",
                ));
            }
            Ok(time)
        });
        ticks.collect()
    }

    /// The column of a signal that takes each value of `changes` at its tick: the last of those
    /// at one tick, and none that repeats the one before.
    fn column(
        &self,
        changes: impl Iterator<Item = (u64, f64)>,
        format: ResultImportFormat,
    ) -> Result<SampleChanges, DigitalReadError> {
        let (mut at, mut values) = (Vec::new(), Vec::<f64>::new());
        for (tick, value) in changes {
            let row = self.0.partition_point(|known| *known < tick);
            if at.last() == Some(&row) {
                at.pop();
                values.pop();
            }
            if values.last() != Some(&value) {
                at.push(row);
                values.push(value);
            }
        }
        if at.first() != Some(&0) {
            let tick = self.0.first().copied().unwrap_or_default();
            return Err(adapter_error(
                format,
                format_args!(
                    "not every digital signal has a known 0/1/vector value at initial tick {tick}"
                ),
            ));
        }
        at.shrink_to_fit();
        values.shrink_to_fit();
        SampleChanges::new(self.0.len(), at, values).map_err(|detail| adapter_error(format, detail))
    }
}

/// The sample an unknown or high-impedance logic value imports as.
///
/// The same level a native run's own tabular projection gives a digital value
/// that is neither 0 nor 1, so an imported waveform and a solved one draw an
/// unresolved net the same way.
///
/// This is a property of the *analog grid* only. The exact event evidence
/// beside it keeps the four-state code the file recorded, so nothing about
/// what the source said is lost by this level existing.
const UNKNOWN_LOGIC_LEVEL: f64 = 0.5;

/// The widest vector whose unsigned integer value an `f64` sample holds
/// exactly.
///
/// A wider vector is not refused: it reaches the grid as one column per bit,
/// named the way the codec names a bus member, and reaches the retained
/// evidence as a declaration over those members like any other bus. The
/// widths a *bus* is bounded by are the engine's —
/// `rspice_core::engine::MAX_DIGITAL_BUS_WIDTH` and
/// `rspice_core::execution::MAX_BUS_EVENT_CELLS` — and the codec applies them.
const MAX_EXACT_VECTOR_BITS: u32 = 53;

/// Import a VCD file through the core codec.
///
/// The codec owns the grammar — four-state values, aliases, dump blocks,
/// timescales, vector variables and every refusal. This adapter owns two
/// mappings of what the codec returns:
///
/// - the **exact event evidence**, which is
///   [`rspice_core::execution::vcd_event_histories`] verbatim: four-state
///   codes at the ticks the writer recorded, with each vector variable as a
///   `Import` bus declaration over `name[k]` member traces. Nothing is
///   flattened and nothing is refused for width here.
/// - the **analog-grid projection** the table and waveform sheets read: one
///   union grid of event times and one column per signal, kept as the rows it
///   changes at, so its memory follows the dump and not signals times times. That grid has
///   no four-state value and no word wider than [`MAX_EXACT_VECTOR_BITS`], so
///   an `x` or `z` lands at [`UNKNOWN_LOGIC_LEVEL`] and a wider vector is
///   spread over one column per bit. Both are counted and stated in the
///   dataset's notes.
pub fn decode_vcd(
    bytes: &[u8],
    format: ResultImportFormat,
    policy: DigitalImportLimits,
) -> Result<DecodedDigital, DigitalReadError> {
    let mut limits = rspice_core::ResourceLimits::default();
    limits.max_external_data_bytes = usize::try_from(policy.max_bytes).unwrap_or(usize::MAX);
    limits.max_external_data_values = policy.samples.max_values;
    limits.max_result_values = policy.samples.max_values;
    let document = rspice_core::io::parse_vcd_reader_with_limits(Cursor::new(bytes), limits)
        .map_err(|source| DigitalReadError::Vcd { format, source })?;
    let timescale_seconds = document.timescale.seconds();
    present_document(document, timescale_seconds, true, format, policy)
}

/// The evidence and the sampled projection of a dump, as [`decode_vcd`] describes them. Its
/// ticks are `timescale_seconds` long; `evidence` is false when the document's own timescale
/// only stands in for that, so its event times are not the file's and are not kept.
fn present_document(
    document: rspice_core::io::VcdDocument,
    timescale_seconds: f64,
    evidence: bool,
    format: ResultImportFormat,
    policy: DigitalImportLimits,
) -> Result<DecodedDigital, DigitalReadError> {
    if let Some(free) = policy.free_memory {
        let changes = recorded_changes(&document);
        let needed = changes.saturating_mul(BYTES_PER_CHANGE);
        if needed > free {
            return Err(DigitalReadError::Memory {
                format,
                changes,
                needed,
                free,
            });
        }
    }
    // The evidence first, and from the whole document: every refusal a bus
    // can earn — a width past the engine's ceiling, a declared range that
    // disagrees with the variable's width, two variables that reduce to one
    // name — is the codec's, in the codec's words.
    let histories = rspice_core::execution::vcd_event_histories(&document)
        .map_err(|source| DigitalReadError::EventProjection { format, source })?;
    let event_payload = evidence
        .then(|| imported_event_payload(&histories))
        .flatten();
    let event_dump = imported_event_dump(&histories);

    if document.signals.is_empty() {
        return Err(adapter_error(format, "digital source declares no signals"));
    }
    let rows = TickRows::of(&document);
    let time = rows.seconds(timescale_seconds, format, policy.samples)?;
    let mut signals: Vec<(String, SampleChanges)> = Vec::new();
    let mut logic = Vec::new();
    let mut aliases = Vec::new();
    let mut change_count = 0_usize;
    let mut unknown_changes = 0_usize;
    let mut expanded_vectors = 0_usize;
    // The codec pushes one declaration per vector variable in the order the
    // document declares them, which is the order this loop walks, so the
    // n-th wide vector here is the n-th wide declaration there. That is where
    // the member names come from: this adapter never spells one itself.
    let mut wide_buses = histories
        .digital_buses
        .iter()
        .filter(|bus| bus.members.len() > MAX_EXACT_VECTOR_BITS as usize);
    for signal in document.signals {
        let mut names = signal
            .variables
            .iter()
            .map(rspice_core::io::VcdVariable::scoped_name);
        let Some(name) = names.next() else {
            continue;
        };
        let wide = signal.kind == rspice_core::io::VcdSignalKind::Logic
            && signal.width > MAX_EXACT_VECTOR_BITS;
        let columns: Vec<String> = if wide {
            let bus = wide_buses.next().ok_or_else(|| {
                adapter_error(
                    format,
                    format_args!("vector '{name}' has no declaration to spread over its bits"),
                )
            })?;
            expanded_vectors += 1;
            // The codec names a member `base[k]` against the *unscoped* base,
            // because reading a dump back drops the scope path every variable
            // shares. A grid column is named the way every other column of
            // this grid is — scoped — so the bit-select the codec produced is
            // carried over onto the scoped base. Neither half is spelled
            // here: the base comes from the codec's own range grammar, and
            // the suffix from the member name the codec built.
            let (scoped_base, _) = rspice_core::execution::split_bus_notation(&name);
            bus.members
                .iter()
                .map(|member| {
                    let suffix = member.get(bus.name.len()..).unwrap_or_default();
                    format!("{scoped_base}{suffix}")
                })
                .collect()
        } else {
            vec![name]
        };
        if signals.len() + columns.len() > policy.samples.max_columns.saturating_sub(1) {
            return Err(adapter_error(format, "signal-count limit exceeded"));
        }
        change_count =
            change_count.saturating_add(signal.changes.len().saturating_mul(columns.len()));
        if change_count > policy.samples.max_values {
            return Err(adapter_error(format, "event-count limit exceeded"));
        }
        // An alias of a spread vector names the whole word, which no single
        // column of the grid is; it is dropped there and kept in the evidence.
        if !wide {
            let column = signals.len();
            aliases.extend(names.map(|alias| (column, alias)));
        }
        let mut known = |value: Option<f64>| {
            value.unwrap_or_else(|| {
                unknown_changes += 1;
                UNKNOWN_LOGIC_LEVEL
            })
        };
        for (offset, name) in columns.into_iter().enumerate() {
            let changes = signal.changes.iter().filter_map(|change| {
                let value = match &change.value {
                    rspice_core::io::VcdValue::Real(value) => *value,
                    rspice_core::io::VcdValue::Logic(bits) if wide => {
                        known(vcd_bits_to_f64(bits.get(offset..=offset)?))
                    }
                    rspice_core::io::VcdValue::Logic(bits) => known(vcd_bits_to_f64(bits)),
                };
                Some((change.tick, value))
            });
            signals.push((name, rows.column(changes, format)?));
            logic.push(signal.kind == rspice_core::io::VcdSignalKind::Logic);
        }
    }

    let mut data = assemble_imported_changes(format, time, signals, policy.samples)
        .map_err(DigitalReadError::ResultData)?;
    // A level or a word's code is a bare number; unstated, a transient's
    // signal reads as a voltage. What a real variable measures stays open.
    for (waveform, _) in data
        .waveforms
        .iter_mut()
        .zip(logic)
        .filter(|(_, logic)| *logic)
    {
        waveform.unit = Some("1".to_owned());
    }
    let mut parsed = DecodedDigital {
        data,
        notes: Vec::new(),
        event_payload: None,
        event_dump: None,
    };
    append_digital_aliases(format, &mut parsed.data, aliases, policy.samples)?;
    parsed.notes.extend(unknown_values_note(unknown_changes));
    if expanded_vectors > 0 {
        parsed.notes.push(format!(
            "{} wider than {MAX_EXACT_VECTOR_BITS} bits. Each is plotted as one signal per bit, \
             and the run keeps it whole as a bus.",
            vector_variables(expanded_vectors)
        ));
    }
    if let Some(payload) = event_payload {
        if let AnalysisResultPayload::TransientEvents { digital_buses, .. } = &payload
            && !digital_buses.is_empty()
        {
            parsed.notes.push(if digital_buses.len() == 1 {
                "1 vector variable is also kept as a bus.".to_owned()
            } else {
                format!(
                    "{} also kept as buses.",
                    vector_variables(digital_buses.len())
                )
            });
        }
        parsed.event_payload = Some(payload);
        parsed.event_dump = event_dump;
    }
    Ok(parsed)
}

/// What the review says of the values a dump records as unknown or high impedance, if any.
fn unknown_values_note(count: usize) -> Option<String> {
    let counted = match count {
        0 => return None,
        1 => "1 sampled value was".to_owned(),
        _ => format!("{count} sampled values were"),
    };
    Some(format!(
        "{counted} unknown (x) or high impedance (z); each is plotted at the \
         {UNKNOWN_LOGIC_LEVEL} level a solved run's digital projection uses. The retained event \
         history keeps the four-state code the file recorded."
    ))
}

/// "1 vector variable is" / "3 vector variables are", so a note reads as a
/// sentence at either count.
fn vector_variables(count: usize) -> String {
    if count == 1 {
        "1 vector variable is".to_owned()
    } else {
        format!("{count} vector variables are")
    }
}

/// The unsigned integer a four-state vector denotes, or `None` when any bit is
/// unknown or high impedance and the vector therefore denotes no integer.
fn vcd_bits_to_f64(bits: &[rspice_core::io::VcdBit]) -> Option<f64> {
    let mut value = 0_u64;
    for bit in bits {
        value = value.checked_mul(2)?;
        match bit {
            rspice_core::io::VcdBit::Zero => {}
            rspice_core::io::VcdBit::One => value += 1,
            rspice_core::io::VcdBit::Unknown | rspice_core::io::VcdBit::HighImpedance => {
                return None;
            }
        }
    }
    Some(value as f64)
}

#[cfg(feature = "fst")]
fn fst_limits(policy: DigitalImportLimits) -> crate::fst::FstLimits {
    crate::fst::FstLimits {
        max_bytes: policy.max_bytes,
        max_columns: policy.samples.max_columns,
        max_rows: policy.samples.max_rows,
        max_values: policy.samples.max_values,
        max_signal_name_bytes: policy.samples.max_signal_name_bytes,
    }
}

#[cfg(feature = "fst")]
pub fn decode_fst(
    bytes: &[u8],
    format: ResultImportFormat,
    policy: DigitalImportLimits,
) -> Result<DecodedDigital, DigitalReadError> {
    let mut recorded: Vec<Vec<rspice_core::io::VcdChange>> = Vec::new();
    let decoded = crate::fst::decode_fst(bytes, fst_limits(policy), format.label(), |event| {
        if recorded.len() <= event.signal {
            recorded.resize_with(event.signal + 1, Vec::new);
        }
        let value = match event.raw {
            crate::fst::FstRawValue::Logic(bits) => rspice_core::io::VcdValue::Logic(
                bits.iter().copied().map(fst_bit).collect::<Vec<_>>(),
            ),
            crate::fst::FstRawValue::Real(value) => rspice_core::io::VcdValue::Real(value),
        };
        recorded[event.signal].push(rspice_core::io::VcdChange {
            tick: event.tick,
            value,
        });
    })
    .map_err(DigitalReadError::Fst)?;
    let (timescale_seconds, text_variables) = (decoded.timescale_seconds, decoded.text_variables);
    let (document, stated) = fst_document(decoded, recorded, format)?;
    let mut parsed = present_document(document, timescale_seconds, stated, format, policy)?;
    if text_variables > 0 {
        parsed.notes.push(if text_variables == 1 {
            "1 variable holds text, which has no value to plot, and is left out.".to_owned()
        } else {
            format!(
                "{text_variables} variables hold text, which has no value to plot, and are left \
                 out."
            )
        });
    }
    Ok(parsed)
}

/// One FST four-state character as the VCD bit it means.
///
/// FST's alphabet is wider than VCD's: `h`/`l` are weak drives and `u`/`w`/`-`
/// are flavours of not-known. VCD has four states, so the weak drives keep
/// their level and everything else that is not a level is unknown — the same
/// collapse the dump writer applies to the twelve XSPICE states.
#[cfg(feature = "fst")]
const fn fst_bit(byte: u8) -> rspice_core::io::VcdBit {
    match byte {
        b'0' | b'l' | b'L' => rspice_core::io::VcdBit::Zero,
        b'1' | b'h' | b'H' => rspice_core::io::VcdBit::One,
        b'z' | b'Z' => rspice_core::io::VcdBit::HighImpedance,
        _ => rspice_core::io::VcdBit::Unknown,
    }
}

/// What an FST file holds, restated as the dump that says the same, and whether the dump's
/// timescale is the file's own.
///
/// One rule then reads both formats: an FST vector becomes the same declaration over the same
/// `name[k]` members as a VCD vector, and one too wide for a sample is spread over its bits the
/// same way. Nothing about bus naming, ranges or widths is decided here.
///
/// A tick VCD cannot state (an attosecond's) is given one that stands in for it, so the file's
/// names and columns are read all the same.
#[cfg(feature = "fst")]
fn fst_document(
    decoded: crate::fst::DecodedFst,
    recorded: Vec<Vec<rspice_core::io::VcdChange>>,
    format: ResultImportFormat,
) -> Result<(rspice_core::io::VcdDocument, bool), DigitalReadError> {
    use rspice_core::io::{VcdDocument, VcdSignal, VcdSignalKind, VcdTimescale, VcdVariable};
    let stated = VcdTimescale::ALL
        .into_iter()
        .find(|scale| (scale.seconds() / decoded.timescale_seconds - 1.0).abs() < 1e-9);
    let mut document = VcdDocument::new(stated.unwrap_or(VcdTimescale::ALL[0]));
    let variable = |name: String| VcdVariable {
        scope: Vec::new(),
        name,
    };
    let mut recorded = recorded.into_iter();
    for (index, signal) in decoded.signals.into_iter().enumerate() {
        let (kind, width) = match signal.width {
            Some(width) => (
                VcdSignalKind::Logic,
                u32::try_from(width)
                    .map_err(|_| adapter_error(format, "FST signal width overflow"))?,
            ),
            None => (VcdSignalKind::Real, 64),
        };
        document.signals.push(VcdSignal {
            identifier: index.to_string(),
            variables: vec![variable(signal.name)],
            width,
            kind,
            changes: recorded.next().unwrap_or_default(),
        });
    }
    for (signal, name) in decoded.aliases {
        if let Some(signal) = document.signals.get_mut(signal) {
            signal.variables.push(variable(name));
        }
    }
    Ok((document, stated.is_some()))
}

/// A tick's time: the decimal multiple of the timescale the dump states, as the double nearest
/// it. Three ticks of 1 ns is 3e-9 s, where multiplying by 1e-9 (itself not exact) lands a step
/// off it. A timescale that is no power of ten, which no dump writes, is multiplied.
fn tick_seconds(tick: u64, timescale_seconds: f64) -> f64 {
    const POWERS: [f64; 23] = [
        1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
        1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
    ];
    let exponent = timescale_seconds.log10().round();
    let decade = format!("1e{exponent}").parse::<f64>().unwrap_or(f64::NAN);
    // Written so a NaN reads as not a decade.
    let is_decade = (decade - timescale_seconds).abs() <= timescale_seconds * 4.0 * f64::EPSILON;
    if !is_decade {
        return tick as f64 * timescale_seconds;
    }
    // Both operands exact, so the one rounding is the quotient's or the product's.
    match usize::try_from(exponent.abs() as i64) {
        Ok(power) if power < POWERS.len() && exponent < 0.0 => tick as f64 / POWERS[power],
        Ok(power) if power < POWERS.len() => tick as f64 * POWERS[power],
        _ => format!("{tick}e{exponent}")
            .parse()
            .unwrap_or(tick as f64 * timescale_seconds),
    }
}

fn append_digital_aliases(
    format: ResultImportFormat,
    parsed: &mut ImportedWaveforms,
    aliases: Vec<(usize, String)>,
    limits: WaveformImportLimits,
) -> Result<(), DigitalReadError> {
    if parsed.waveforms.len().saturating_add(aliases.len()) > limits.max_columns.saturating_sub(1) {
        return Err(adapter_error(
            format,
            "digital aliases exceed the signal-count limit",
        ));
    }
    let mut known = parsed
        .waveforms
        .iter()
        .map(|waveform| waveform.name.to_ascii_lowercase())
        .collect::<HashSet<_>>();
    let mut alias_waveforms = Vec::with_capacity(aliases.len());
    for (canonical_index, name) in aliases {
        validate_name(format, "signal", &name, limits.max_signal_name_bytes)
            .map_err(DigitalReadError::ResultData)?;
        if !known.insert(name.to_ascii_lowercase()) {
            return Err(adapter_error(
                format,
                format_args!("duplicate digital signal identity '{name}'"),
            ));
        }
        let canonical = parsed.waveforms.get(canonical_index).ok_or_else(|| {
            adapter_error(
                format,
                "digital alias references an unknown canonical signal",
            )
        })?;
        alias_waveforms.push(RetainedWaveform::new(
            name,
            canonical.x.clone(),
            canonical.y.clone(),
        ));
    }
    parsed.waveforms.extend(alias_waveforms);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> DigitalImportLimits {
        DigitalImportLimits {
            max_bytes: 64 * 1024 * 1024,
            samples: WaveformImportLimits {
                min_rows: 1,
                max_rows: 1_000_000,
                max_columns: 1_024,
                max_values: 64 * 1024 * 1024 / std::mem::size_of::<f64>(),
                max_signal_name_bytes: 1_024,
            },
            free_memory: None,
        }
    }

    /// A dump whose changes the memory left cannot hold is refused before they are kept, with
    /// what they need. A bit that keeps its value while its vector changes needs none.
    #[test]
    fn a_dump_the_memory_cannot_hold_is_refused_with_what_it_needs() {
        let vcd = b"$timescale 1 ns $end\n$var wire 1 ! a $end\n$var wire 4 # d [3:0] $end\n$enddefinitions $end\n#0\n0!\nb0000 #\n#1\n1!\nb0001 #\n#2\nb1001 #\n";
        let mut policy = limits();
        policy.free_memory = Some(8 * BYTES_PER_CHANGE - 1);
        let error = decode_vcd(vcd, ResultImportFormat::Vcd, policy).unwrap_err();
        assert!(
            matches!(
                error,
                DigitalReadError::Memory { changes: 8, needed, .. } if needed == 8 * BYTES_PER_CHANGE
            ),
            "{error}"
        );
        policy.free_memory = Some(8 * BYTES_PER_CHANGE);
        decode_vcd(vcd, ResultImportFormat::Vcd, policy).expect("what fits is read");
    }

    /// A dump written from an imported one declares its variables in the source's scope and in
    /// the source's order, a real among the wires and a vector as one variable.
    #[cfg(feature = "result-vcd")]
    #[test]
    fn an_imported_dump_is_written_back_in_its_own_scope_and_order() {
        let source = b"$timescale 1 ns $end\n$scope module top $end\n$var real 64 ! level $end\n$var wire 1 \" clk $end\n$var wire 4 # data [3:0] $end\n$var wire 1 $ en $end\n$upscope $end\n$enddefinitions $end\n#0\nr0.5 !\n0\"\nb0000 #\n1$\n#5\n1\"\nb1010 #\n";
        let decoded = decode_vcd(source, ResultImportFormat::Vcd, limits()).unwrap();
        let mut analysis: rspice_results::analysis_result::AnalysisResult =
            rspice_results::analysis_result::AnalysisResult::new(
                1,
                rspice_results::analysis_type::AnalysisType::Transient,
                "Imported VCD",
                0.0,
            );
        analysis.result_payload = decoded.event_payload;
        analysis.import_source = Some(rspice_results::result_import::ResultImportSource {
            source_name: "hand.vcd".to_owned(),
            format: ResultImportFormat::Vcd,
            coordinate: None,
            family_member: None,
            event_dump: decoded.event_dump,
        });
        let text = String::from_utf8(crate::vcd::encode_result_vcd(&analysis).unwrap().bytes)
            .expect("a dump is ASCII text");
        assert!(text.contains("$scope module top $end"), "{text}");
        let declared: Vec<&str> = text
            .lines()
            .filter_map(|line| line.trim_start().strip_prefix("$var "))
            .filter_map(|fields| fields.split_whitespace().nth(3))
            .collect();
        assert_eq!(declared, ["level", "clk", "data", "en"], "{text}");
    }

    /// A dump of many signals that change at many times is as large as its changes, not as its
    /// signals times its times.
    #[test]
    fn a_dump_is_kept_as_its_changes_whatever_its_signals_and_times() {
        const NETS: usize = 100;
        const TIMES: usize = 2_000;
        let mut source = String::from("$timescale 1 ns $end\n$scope module top $end\n");
        for net in 0..NETS {
            source.push_str(&format!("$var wire 1 n{net}_ n{net} $end\n"));
        }
        source.push_str("$upscope $end\n$enddefinitions $end\n#0\n");
        for net in 0..NETS {
            source.push_str(&format!("0n{net}_\n"));
        }
        for tick in 1..TIMES {
            source.push_str(&format!("#{tick}\n{}n{}_\n", tick / NETS % 2, tick % NETS));
        }
        // The changes, and not the 200,000 values they stand for.
        let mut policy = limits();
        policy.samples.max_values = 8 * TIMES;
        let decoded = decode_vcd(source.as_bytes(), ResultImportFormat::Vcd, policy).unwrap();
        assert_eq!(decoded.data.sample_count, TIMES);
        assert_eq!(decoded.data.waveforms.len(), NETS);
        let bytes: u64 = decoded
            .data
            .waveforms
            .iter()
            .map(|w| w.y.memory_bytes())
            .sum();
        assert!(bytes <= 16 * (NETS + TIMES) as u64, "{bytes} bytes");
        let samples: Vec<f64> = decoded.data.waveforms[7].y.samples(..).collect();
        let expected = (0..TIMES).map(|tick| {
            let last = (0..=tick).rev().find(|tick| tick % NETS == 7).unwrap_or(0);
            (last / NETS % 2) as f64
        });
        assert!(samples.into_iter().eq(expected));
        assert!(decoded.event_payload.is_some());
    }

    /// The last value of a tick is the one the signal takes there, and a value it already holds
    /// is no change.
    #[test]
    fn a_column_keeps_the_last_value_of_a_tick_and_no_repeats() {
        let rows = TickRows(vec![0, 5, 9]);
        let column = |changes: &[(u64, f64)]| {
            rows.column(changes.iter().copied(), ResultImportFormat::Vcd)
                .map(|column| (column.at().to_vec(), column.values().to_vec()))
        };
        assert_eq!(
            column(&[(0, 0.0), (0, 1.0), (5, 0.0), (5, 1.0), (9, 1.0), (9, 0.5)]).unwrap(),
            (vec![0, 2], vec![1.0, 0.5])
        );
        let error = column(&[(5, 1.0)]).unwrap_err().to_string();
        assert!(error.contains("at initial tick 0"), "{error}");
    }

    #[test]
    fn vcd_imports_unknown_and_high_impedance_at_the_projection_level() {
        let vcd = b"$timescale 1 ns $end\n$scope module top $end\n$var wire 1 ! a $end\n$var wire 2 \" bus $end\n$upscope $end\n$enddefinitions $end\n#0\nx!\nb0x \"\n#1\n1!\nb01 \"\n#2\nz!\nb11 \"\n";
        let parsed =
            decode_vcd(vcd, ResultImportFormat::Vcd, limits()).expect("four-state VCD imports");
        assert_eq!(parsed.data.waveforms[0].y, vec![0.5, 1.0, 0.5]);
        assert_eq!(
            parsed.data.waveforms[1].y,
            vec![0.5, 1.0, 3.0],
            "a vector with any unknown bit denotes no integer"
        );
        let note = &parsed.notes[0];
        assert!(
            note.starts_with("3 sampled values were unknown (x) or high impedance (z)"),
            "unexpected note: {note}"
        );
        assert!(note.contains("0.5"), "unexpected note: {note}");
        assert!(
            note.contains("keeps the four-state code the file recorded"),
            "the level is the grid's decision, not a loss: {note}"
        );
    }

    #[test]
    fn tick_times_are_the_decimal_multiples_of_the_timescale() {
        // Multiplying by the timescale lands a step off the decimal time.
        assert_ne!(3.0 * 1e-9, 3e-9);
        let vcd = b"$timescale 1 ns $end\n$scope module top $end\n$var wire 1 ! a $end\n$upscope $end\n$enddefinitions $end\n#0\n0!\n#3\n1!\n#7\n0!\n#1000000007\n1!\n";
        let parsed = decode_vcd(vcd, ResultImportFormat::Vcd, limits()).unwrap();
        assert_eq!(
            parsed.data.waveforms[0].x.in_memory().unwrap(),
            &[0.0, 3e-9, 7e-9, 1.000000007]
        );
        for (tick, timescale, seconds) in [
            (3, 100e-12, 3e-10),
            (7, 10e-15, 7e-14),
            (11, 1.0, 11.0),
            (5, 1e-24, 5e-24),
            (9, 10.0, 90.0),
        ] {
            assert_eq!(
                tick_seconds(tick, timescale),
                seconds,
                "{tick} x {timescale}"
            );
        }
    }

    #[test]
    fn a_limit_the_dump_reaches_is_named_by_what_the_file_holds() {
        let mut small = limits();
        small.samples.max_values = 2;
        let vcd = b"$timescale 1 ns $end\n$var wire 1 ! a $end\n$enddefinitions $end\n#0\n0!\n#1\n1!\n#2\n0!\n#3\n1!\n";
        let error = decode_vcd(vcd, ResultImportFormat::Vcd, small)
            .unwrap_err()
            .to_string();
        assert!(
            !error.contains("external_data") && !error.contains("result_values"),
            "{error}"
        );
        assert!(
            error.starts_with("VCD import: the file holds more than the 2 values"),
            "{error}"
        );
    }

    #[cfg(all(feature = "fst", not(target_arch = "wasm32")))]
    #[test]
    fn fst_unknown_bits_import_at_the_projection_level_and_reals_as_themselves() {
        use fst_writer::{
            FstFileType, FstInfo, FstScopeType, FstSignalType, FstVarDirection, FstVarType,
        };
        let path = std::env::temp_dir().join(format!(
            "rspice-formats-digital-fst-{}.fst",
            std::process::id()
        ));
        let info = FstInfo {
            start_time: 0,
            timescale_exponent: -9,
            version: "RSpice formats test".to_owned(),
            date: "2026-11-24".to_owned(),
            file_type: FstFileType::Verilog,
        };
        let mut header = fst_writer::open_fst(&path, &info).unwrap();
        header.scope("top", "top", FstScopeType::Module).unwrap();
        let bit = header
            .var(
                "en",
                FstSignalType::bit_vec(1),
                FstVarType::Wire,
                FstVarDirection::Implicit,
                None,
            )
            .unwrap();
        let bus = header
            .var(
                "data",
                FstSignalType::bit_vec(2),
                FstVarType::Wire,
                FstVarDirection::Implicit,
                None,
            )
            .unwrap();
        let level = header
            .var(
                "level",
                FstSignalType::real(),
                FstVarType::Real,
                FstVarDirection::Implicit,
                None,
            )
            .unwrap();
        header.up_scope().unwrap();
        let mut body = header.finish().unwrap();
        for (tick, en, data, value) in [
            (0, b"x", b"0z", 0.25_f64),
            (3, b"1", b"10", 1.5),
            (7, b"z", b"11", -0.5),
        ] {
            body.time_change(tick).unwrap();
            body.signal_change(bit, en).unwrap();
            body.signal_change(bus, data).unwrap();
            body.signal_change(level, &value.to_le_bytes()).unwrap();
        }
        body.finish().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();

        let parsed = decode_fst(&bytes, ResultImportFormat::Fst, limits()).unwrap();
        let column = |index: usize| parsed.data.waveforms[index].y.clone().into_vec();
        assert_eq!(
            parsed.data.waveforms[0].x.in_memory().unwrap(),
            &[0.0, 3e-9, 7e-9]
        );
        assert_eq!(column(0), [0.5, 1.0, 0.5]);
        assert_eq!(column(1), [0.5, 2.0, 3.0]);
        assert_eq!(column(2), [0.25, 1.5, -0.5]);
        assert!(
            parsed
                .notes
                .iter()
                .any(|note| note
                    .starts_with("3 sampled values were unknown (x) or high impedance (z)")),
            "{:?}",
            parsed.notes
        );
    }

    /// One block of an FST file, its type and its payload after the section length.
    #[cfg(all(feature = "fst", not(target_arch = "wasm32")))]
    fn fst_block(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut block = vec![kind];
        block.extend((8 + payload.len() as u64).to_be_bytes());
        block.extend(payload);
        block
    }

    /// `bytes`, an FST file, with its signal table replaced by what `edit` makes of the table's
    /// bytes: the size it declares and the payload.
    #[cfg(all(feature = "fst", not(target_arch = "wasm32")))]
    fn with_geometry(bytes: &[u8], edit: impl Fn(&[u8]) -> (u64, Vec<u8>)) -> Vec<u8> {
        const GEOMETRY: u8 = 3;
        let u64_at = |at: usize| u64::from_be_bytes(bytes[at..at + 8].try_into().unwrap());
        let mut out = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            let end = at + 1 + usize::try_from(u64_at(at + 1)).unwrap();
            if bytes[at] == GEOMETRY {
                let (declared, table) = edit(&bytes[at + 25..end]);
                let mut payload = declared.to_be_bytes().to_vec();
                payload.extend(&bytes[at + 17..at + 25]);
                payload.extend(table);
                out.extend(fst_block(GEOMETRY, &payload));
            } else {
                out.extend(&bytes[at..end]);
            }
            at = end;
        }
        out
    }

    /// The simulators' own library compresses the signal table of any file it makes shorter,
    /// traces the buses of the design whatever their width, and, asked to, compresses the whole
    /// file once more as it closes it.
    #[cfg(all(feature = "fst", not(target_arch = "wasm32")))]
    #[test]
    fn an_fst_file_opens_as_the_simulators_write_it() {
        use flate2::{Compression, write::GzEncoder, write::ZlibEncoder};
        use fst_writer::{
            FstFileType, FstInfo, FstScopeType, FstSignalType, FstVarDirection, FstVarType,
        };
        use std::io::Write as _;
        let path = std::env::temp_dir().join(format!(
            "rspice-formats-simulator-fst-{}.fst",
            std::process::id()
        ));
        let info = FstInfo {
            start_time: 0,
            timescale_exponent: -12,
            version: "RSpice formats test".to_owned(),
            date: "2026-12-28".to_owned(),
            file_type: FstFileType::Verilog,
        };
        let mut header = fst_writer::open_fst(&path, &info).unwrap();
        header.scope("top", "top", FstScopeType::Module).unwrap();
        let mut wire = |name: &str, bits: u32| {
            header
                .var(
                    name,
                    FstSignalType::bit_vec(bits),
                    FstVarType::Wire,
                    FstVarDirection::Implicit,
                    None,
                )
                .unwrap()
        };
        let bus = wire("data [63:0]", 64);
        let nets: Vec<_> = (0..60).map(|net| wire(&format!("n{net}"), 1)).collect();
        // Its first change comes after the others': the file states what it holds until then
        // apart from the changes.
        let late = wire("late", 1);
        header.up_scope().unwrap();
        let mut body = header.finish().unwrap();
        let (zero, mut one_high) = ([b'0'; 64], [b'0'; 64]);
        one_high[0] = b'1';
        one_high[63] = b'x';
        for (tick, word, level) in [(0, &zero, b"0"), (5, &one_high, b"1")] {
            body.time_change(tick).unwrap();
            body.signal_change(bus, word).unwrap();
            for net in &nets {
                body.signal_change(*net, level).unwrap();
            }
            if tick > 0 {
                body.signal_change(late, level).unwrap();
            }
        }
        body.finish().unwrap();
        let written = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();

        let packed = with_geometry(&written, |table| {
            let mut zlib = ZlibEncoder::new(Vec::new(), Compression::best());
            zlib.write_all(table).unwrap();
            let packed = zlib.finish().unwrap();
            assert!(packed.len() < table.len());
            (table.len() as u64, packed)
        });
        let mut wrapped = (packed.len() as u64).to_be_bytes().to_vec();
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(&packed).unwrap();
        wrapped.extend(gzip.finish().unwrap());

        for bytes in [packed, fst_block(254, &wrapped)] {
            let parsed = decode_fst(&bytes, ResultImportFormat::Fst, limits()).unwrap();
            let column = |name: &str| {
                let trace = parsed
                    .data
                    .waveforms
                    .iter()
                    .find(|trace| trace.name == name);
                let trace = trace.unwrap_or_else(|| panic!("no column '{name}'"));
                trace.y.samples(..).collect::<Vec<_>>()
            };
            assert_eq!(parsed.data.waveforms.len(), 64 + 61);
            assert_eq!(column("top.data[63]"), [0.0, 1.0]);
            assert_eq!(column("top.data[62]"), [0.0, 0.0]);
            assert_eq!(column("top.data[0]"), [0.0, UNKNOWN_LOGIC_LEVEL]);
            assert_eq!(column("top.n59"), [0.0, 1.0]);
            assert_eq!(column("top.late"), [UNKNOWN_LOGIC_LEVEL, 1.0]);
            let Some(AnalysisResultPayload::TransientEvents { digital_buses, .. }) =
                &parsed.event_payload
            else {
                panic!("the file's events are kept");
            };
            assert_eq!(digital_buses.len(), 1);
            assert_eq!((digital_buses[0].msb, digital_buses[0].lsb), (63, 0));
            assert!(
                parsed
                    .notes
                    .iter()
                    .any(|note| note.starts_with("1 vector variable is wider than 53 bits")),
                "{:?}",
                parsed.notes
            );
        }

        // A table that inflates past what it declares, one that declares more than its signals
        // take, and one whose widths are not the frame's: none reaches the reader library.
        let zlib = |table: &[u8]| {
            let mut zlib = ZlibEncoder::new(Vec::new(), Compression::best());
            zlib.write_all(table).unwrap();
            zlib.finish().unwrap()
        };
        type Edit<'a> = &'a dyn Fn(&[u8]) -> (u64, Vec<u8>);
        let refused = |edit: Edit<'_>| {
            decode_fst(
                &with_geometry(&written, edit),
                ResultImportFormat::Fst,
                limits(),
            )
            .unwrap_err()
            .to_string()
        };
        let error = refused(&|table| (table.len() as u64, zlib(&vec![1; 1 << 20])));
        assert!(
            error.contains("does not decompress to the 62 bytes"),
            "{error}"
        );
        let error = refused(&|_| (1 << 20, zlib(&vec![1; 1 << 20])));
        assert!(
            error.contains("more than the widths of its 62 signals"),
            "{error}"
        );
        let error = refused(&|table| {
            let mut wide = table.to_vec();
            wide[1..5].copy_from_slice(&[0xff, 0xff, 0xff, 0x7f]);
            wide.extend([1; 3]);
            (wide.len() as u64, zlib(&wide))
        });
        assert!(error.contains("initial-frame size disagrees"), "{error}");
    }

    #[test]
    fn vcd_aliases_share_one_timeline_under_their_own_names() {
        let vcd = b"$timescale 1 ns $end\n$scope module top $end\n$var wire 1 ! clk $end\n$var wire 1 ! clock $end\n$upscope $end\n$enddefinitions $end\n#0\n0!\n#5\n1!\n";
        let parsed = decode_vcd(vcd, ResultImportFormat::Vcd, limits()).expect("aliased VCD");
        assert_eq!(
            parsed
                .data
                .waveforms
                .iter()
                .map(|waveform| waveform.name.as_str())
                .collect::<Vec<_>>(),
            vec!["top.clk", "top.clock"]
        );
        assert_eq!(parsed.data.waveforms[0].y, parsed.data.waveforms[1].y);
        assert!(rspice_results::waveform::WaveformValues::ptr_eq(
            &parsed.data.waveforms[0].y,
            &parsed.data.waveforms[1].y
        ));
    }

    #[test]
    fn vcd_keeps_the_changes_a_dumpoff_block_records() {
        let vcd = b"$timescale 1 ns $end\n$scope module top $end\n$var wire 1 ! a $end\n$upscope $end\n$enddefinitions $end\n#0\n$dumpvars\n0!\n$end\n#5\n1!\n#10\n$dumpoff\nx!\n$end\n";
        let parsed =
            decode_vcd(vcd, ResultImportFormat::Vcd, limits()).expect("VCD with a dump block");
        assert_eq!(
            parsed.data.waveforms[0].y,
            vec![0.0, 1.0, 0.5],
            "a $dumpoff block records that the signals stopped being dumped"
        );
        assert_eq!(parsed.data.sample_count, 3);
    }

    #[test]
    fn host_limits_refuse_columns_and_rows_without_underflow() {
        let vcd =
            b"$timescale 1 ns $end\n$var wire 1 ! clk $end\n$enddefinitions $end\n#0\n0!\n#1\n1!\n";
        for max_columns in [0, 1] {
            let mut policy = limits();
            policy.samples.max_columns = max_columns;
            assert!(
                decode_vcd(vcd, ResultImportFormat::Vcd, policy)
                    .unwrap_err()
                    .to_string()
                    .contains("signal-count limit exceeded")
            );
        }
        let mut policy = limits();
        policy.samples.max_rows = 1;
        assert!(
            decode_vcd(vcd, ResultImportFormat::Vcd, policy)
                .unwrap_err()
                .to_string()
                .contains("changes at 2 distinct times; a trace takes 1 to 1")
        );
    }

    #[test]
    fn vcd_encoding_failure_retains_the_core_parser_cause() {
        use std::error::Error as _;
        let error = decode_vcd(&[0xff], ResultImportFormat::Vcd, limits()).unwrap_err();
        let DigitalReadError::Vcd { format, source } = &error else {
            panic!("expected parser failure: {error}");
        };
        assert_eq!(*format, ResultImportFormat::Vcd);
        assert!(matches!(source, rspice_core::io::VcdError::Encoding(_)));
        assert!(error.source().unwrap().is::<rspice_core::io::VcdError>());
        assert_eq!(error.to_string(), format!("VCD import: {source}"));
    }
}
