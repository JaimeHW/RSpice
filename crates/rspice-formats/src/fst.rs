//! Bounded FST framing, allocation preflight, and event decoding.

use std::borrow::Cow;
use std::io::Read;

#[cfg(feature = "fst")]
mod reader;
#[cfg(feature = "fst")]
pub use reader::{decode_fst, looks_like_fst};

pub const FST_HEADER_SECTION_BYTES: u64 = 329;
/// A block's type and its section length, the least a block takes.
const FST_BLOCK_HEAD_BYTES: usize = 9;
/// A whole FST file compressed into one block, as a writer asked to repack at the end leaves it.
const FST_WRAPPER_BLOCK: u8 = 254;
/// The most bytes the signal table spells one width in.
const FST_WIDTH_BYTES: usize = 5;

#[derive(Debug, Clone, Copy)]
pub struct FstLimits {
    pub max_bytes: u64,
    pub max_columns: usize,
    pub max_rows: usize,
    pub max_values: usize,
    pub max_signal_name_bytes: usize,
}

#[derive(Debug)]
pub struct FstReadError {
    pub format: String,
    pub reason: FstReadFailure,
}

#[derive(Debug)]
pub enum FstReadFailure {
    InvalidData(String),
    InputBytes {
        bytes: u64,
        limit: u64,
    },
    DeclaredBytes {
        field: String,
        bytes: u64,
        limit: u64,
    },
    CountLimit {
        field: String,
        count: usize,
        limit: usize,
    },
    #[cfg(feature = "fst")]
    Container(fst_reader::ReaderError),
    #[cfg(feature = "fst")]
    Hierarchy(fst_reader::ReaderError),
    #[cfg(feature = "fst")]
    Events(fst_reader::ReadSignalsError<String>),
}

impl std::fmt::Display for FstReadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidData(detail) => f.write_str(detail),
            Self::InputBytes { .. } => f.write_str("FST input exceeds the byte limit"),
            Self::DeclaredBytes {
                field,
                bytes,
                limit,
            } => write!(
                f,
                "FST {field} declares {bytes} bytes; the limit is {limit}"
            ),
            Self::CountLimit {
                field,
                count,
                limit,
            } => write!(f, "FST {field} count {count} exceeds the limit {limit}"),
            #[cfg(feature = "fst")]
            Self::Container(source) => write!(f, "invalid FST container: {source}"),
            #[cfg(feature = "fst")]
            Self::Hierarchy(source) => write!(f, "could not read FST hierarchy: {source}"),
            #[cfg(feature = "fst")]
            Self::Events(fst_reader::ReadSignalsError::CallbackError(detail)) => {
                f.write_str(detail)
            }
            #[cfg(feature = "fst")]
            Self::Events(fst_reader::ReadSignalsError::ReadError(source)) => {
                write!(f, "could not read FST events: {source}")
            }
        }
    }
}

impl std::error::Error for FstReadFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            #[cfg(feature = "fst")]
            Self::Container(source) | Self::Hierarchy(source) => Some(source),
            #[cfg(feature = "fst")]
            Self::Events(source) => Some(source),
            Self::InvalidData(_)
            | Self::InputBytes { .. }
            | Self::DeclaredBytes { .. }
            | Self::CountLimit { .. } => None,
        }
    }
}

impl std::fmt::Display for FstReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} import: {}", self.format, self.reason)
    }
}

impl std::error::Error for FstReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.reason)
    }
}

fn read_error(format: &str, reason: FstReadFailure) -> FstReadError {
    FstReadError {
        format: format.to_owned(),
        reason,
    }
}

fn adapter_error(format: &str, detail: impl std::fmt::Display) -> FstReadError {
    read_error(format, FstReadFailure::InvalidData(detail.to_string()))
}

#[derive(Debug, Clone, Copy)]
struct FstHeaderPreflight {
    var_count: usize,
    max_handle: usize,
    value_change_sections: usize,
}

#[derive(Debug)]
pub struct FstGeometryPreflight {
    /// Each signal's bytes in a frame: 8 for a real, one per bit of a logic vector, and none
    /// for text, whose values have no fixed length.
    pub widths: Vec<usize>,
    /// Where the first section of changes keeps what every signal holds as it starts.
    #[cfg_attr(not(feature = "fst"), allow(dead_code))]
    starting_frame: Option<FstFrame>,
}

/// Every signal's value at one time, one after another in the order of the signal table.
#[derive(Debug)]
#[cfg_attr(not(feature = "fst"), allow(dead_code))]
struct FstFrame {
    tick: u64,
    payload: std::ops::Range<usize>,
    expanded: usize,
}

impl FstFrame {
    /// The values' bytes: as they are, or inflated to the size the signal widths give them.
    #[cfg(feature = "fst")]
    fn values<'a>(&self, bytes: &'a [u8], format: &str) -> Result<Cow<'a, [u8]>, FstReadError> {
        let payload = &bytes[self.payload.clone()];
        if payload.len() == self.expanded {
            return Ok(Cow::Borrowed(payload));
        }
        inflated(
            flate2::read::ZlibDecoder::new(payload),
            self.expanded,
            format,
            "initial frame",
        )
        .map(Cow::Owned)
    }
}

#[cfg(feature = "fst")]
#[derive(Debug)]
pub struct FstSignal {
    pub name: String,
    pub width: Option<usize>,
}

#[cfg(feature = "fst")]
#[derive(Debug)]
pub struct DecodedFst {
    pub timescale_seconds: f64,
    pub signals: Vec<FstSignal>,
    pub aliases: Vec<(usize, String)>,
    /// Variables that hold text, which no column of numbers and no logic state can: they are
    /// counted here and their values left out.
    pub text_variables: usize,
}

#[cfg(feature = "fst")]
#[derive(Debug, Clone, Copy)]
pub enum FstRawValue<'a> {
    Logic(&'a [u8]),
    Real(f64),
}

#[cfg(feature = "fst")]
#[derive(Debug, Clone, Copy)]
pub struct FstEvent<'a> {
    pub tick: u64,
    pub signal: usize,
    pub raw: FstRawValue<'a>,
}

#[derive(Debug, Clone, Copy)]
struct FstDataPreflight {
    block_type: u8,
    section_start: usize,
    section_end: usize,
    section_length: usize,
    memory_required: usize,
}

/// Validate every allocation-relevant FST framing field before handing the
/// bytes to `fst-reader`. That crate trusts several sizes with `Vec` capacity
/// reservations and contains arithmetic assertions intended for trusted
/// files, so the public import boundary cannot delegate this job to it.
pub fn preflight_fst(
    bytes: &[u8],
    limits: FstLimits,
    format: &str,
) -> Result<FstGeometryPreflight, FstReadError> {
    preflight_fst_blocks(&unwrapped_fst(bytes, limits, format)?, limits, format)
}

/// The blocks of `bytes`: the bytes themselves, or, for a file its writer compressed whole into
/// one wrapper block, the file inside it, inflated here to the size the wrapper declares and no
/// further.
fn unwrapped_fst<'a>(
    bytes: &'a [u8],
    limits: FstLimits,
    format: &str,
) -> Result<Cow<'a, [u8]>, FstReadError> {
    if bytes.first() != Some(&FST_WRAPPER_BLOCK) {
        return Ok(Cow::Borrowed(bytes));
    }
    let expanded = limits.bounded_size(
        fst_be_u64(
            bytes,
            FST_BLOCK_HEAD_BYTES,
            format,
            "gzip wrapper expanded size",
        )?,
        format,
        "gzip wrapper expanded allocation",
    )?;
    let payload = &bytes[FST_BLOCK_HEAD_BYTES + 8..];
    inflated(
        flate2::read::GzDecoder::new(payload),
        expanded,
        format,
        "gzip wrapper",
    )
    .map(Cow::Owned)
}

/// The `expanded` bytes `packed` inflates to, which it is read no further than.
fn inflated(
    packed: impl Read,
    expanded: usize,
    format: &str,
    what: &str,
) -> Result<Vec<u8>, FstReadError> {
    let mut bytes = Vec::new();
    packed
        .take((expanded as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| {
            adapter_error(
                format,
                format_args!("FST {what} does not decompress: {error}"),
            )
        })?;
    if bytes.len() != expanded {
        return Err(adapter_error(
            format,
            format_args!("FST {what} does not decompress to the {expanded} bytes it declares"),
        ));
    }
    Ok(bytes)
}

fn preflight_fst_blocks(
    bytes: &[u8],
    limits: FstLimits,
    format: &str,
) -> Result<FstGeometryPreflight, FstReadError> {
    if bytes.len() as u64 > limits.max_bytes {
        return Err(read_error(
            format,
            FstReadFailure::InputBytes {
                bytes: bytes.len() as u64,
                limit: limits.max_bytes,
            },
        ));
    }
    let mut cursor = 0_usize;
    let mut header = None;
    let mut geometry = None;
    let mut hierarchy_seen = false;
    let mut blackout_seen = false;
    let mut data_sections = Vec::new();
    let mut terminated = false;

    while cursor < bytes.len() {
        let block_offset = cursor;
        let block_type = *bytes
            .get(cursor)
            .ok_or_else(|| adapter_error(format, "truncated FST block type"))?;
        cursor += 1;
        let section_start = cursor;
        let section_length_u64 = fst_be_u64(bytes, section_start, format, "section length")?;

        if block_type == 255 && section_length_u64 == 0 {
            cursor = section_start + 8;
            if cursor != bytes.len() {
                return Err(adapter_error(
                    format,
                    "FST contains trailing bytes after its end marker",
                ));
            }
            terminated = true;
            break;
        }
        if section_length_u64 < 8 {
            return Err(adapter_error(
                format,
                format_args!(
                    "FST block at byte {block_offset} declares a section shorter than its length field"
                ),
            ));
        }
        let section_length = limits.bounded_size(
            section_length_u64,
            format,
            format_args!("block at byte {block_offset} section"),
        )?;
        let section_end = section_start
            .checked_add(section_length)
            .ok_or_else(|| adapter_error(format, "FST section offset overflow"))?;
        if section_end > bytes.len() {
            return Err(adapter_error(
                format,
                format_args!("truncated FST block at byte {block_offset}"),
            ));
        }

        match block_type {
            0 => {
                if header.is_some() {
                    return Err(adapter_error(format, "FST repeats its header block"));
                }
                if section_length_u64 != FST_HEADER_SECTION_BYTES {
                    return Err(adapter_error(
                        format,
                        format_args!(
                            "FST header length is {section_length_u64}; expected {FST_HEADER_SECTION_BYTES}"
                        ),
                    ));
                }
                let body = section_start + 8;
                let start_time = fst_be_u64(bytes, body, format, "header start time")?;
                let end_time = fst_be_u64(bytes, body + 8, format, "header end time")?;
                if end_time < start_time {
                    return Err(adapter_error(
                        format,
                        "FST header end time precedes its start time",
                    ));
                }
                let endian_marker: [u8; 8] = bytes
                    .get(body + 16..body + 24)
                    .ok_or_else(|| {
                        adapter_error(format, "truncated FST floating-point endian marker")
                    })?
                    .try_into()
                    .expect("eight-byte slice");
                if endian_marker != std::f64::consts::E.to_le_bytes()
                    && endian_marker != std::f64::consts::E.to_be_bytes()
                {
                    return Err(adapter_error(
                        format,
                        "FST header has an invalid floating-point endian marker",
                    ));
                }
                let _scope_count = fst_count(
                    fst_be_u64(bytes, body + 32, format, "header scope count")?,
                    limits.max_columns,
                    format,
                    "scope",
                )?;
                let var_count = fst_count(
                    fst_be_u64(bytes, body + 40, format, "header variable count")?,
                    limits.max_columns.saturating_sub(1),
                    format,
                    "variable",
                )?;
                let max_handle = fst_count(
                    fst_be_u64(bytes, body + 48, format, "header signal count")?,
                    limits.max_columns.saturating_sub(1),
                    format,
                    "unique signal",
                )?;
                let value_change_sections = fst_count(
                    fst_be_u64(bytes, body + 56, format, "header data-block count")?,
                    bytes.len() / FST_BLOCK_HEAD_BYTES,
                    format,
                    "data block",
                )?;
                if var_count == 0
                    || max_handle == 0
                    || max_handle > var_count
                    || value_change_sections == 0
                {
                    return Err(adapter_error(
                        format,
                        "FST header declares inconsistent scope, variable, signal, or data-block counts",
                    ));
                }
                header = Some(FstHeaderPreflight {
                    var_count,
                    max_handle,
                    value_change_sections,
                });
            }
            1 | 5 | 8 => {
                if section_length < 32 {
                    return Err(adapter_error(format, "truncated FST value-change header"));
                }
                let memory_required = limits.bounded_size(
                    fst_be_u64(
                        bytes,
                        section_start + 24,
                        format,
                        "value-change allocation size",
                    )?,
                    format,
                    "value-change allocation",
                )?;
                data_sections.push(FstDataPreflight {
                    block_type,
                    section_start,
                    section_end,
                    section_length,
                    memory_required,
                });
            }
            2 => {
                if blackout_seen {
                    return Err(adapter_error(format, "FST repeats its blackout block"));
                }
                preflight_fst_blackout(bytes, section_start, section_end, limits, format)?;
                blackout_seen = true;
            }
            3 => {
                if geometry.is_some() {
                    return Err(adapter_error(format, "FST repeats its geometry block"));
                }
                geometry = Some(preflight_fst_geometry(
                    bytes,
                    section_start,
                    section_end,
                    section_length,
                    limits,
                    format,
                )?);
            }
            4 | 6 | 7 => {
                if hierarchy_seen {
                    return Err(adapter_error(format, "FST repeats its hierarchy block"));
                }
                preflight_fst_hierarchy(
                    bytes,
                    block_type,
                    section_start,
                    section_end,
                    section_length,
                    limits,
                    format,
                )?;
                hierarchy_seen = true;
            }
            FST_WRAPPER_BLOCK => {
                return Err(adapter_error(
                    format,
                    "FST holds another file's gzip wrapper among its blocks",
                ));
            }
            255 => {}
            other => {
                return Err(adapter_error(
                    format,
                    format_args!("unknown FST top-level block type {other}"),
                ));
            }
        }
        cursor = section_end;
    }

    if !terminated && cursor != bytes.len() {
        return Err(adapter_error(
            format,
            "FST framing did not end at the input boundary",
        ));
    }
    let header = header.ok_or_else(|| adapter_error(format, "FST header block is missing"))?;
    let mut geometry =
        geometry.ok_or_else(|| adapter_error(format, "FST geometry block is missing"))?;
    if !hierarchy_seen {
        return Err(adapter_error(format, "FST hierarchy block is missing"));
    }
    if geometry.widths.len() != header.max_handle {
        return Err(adapter_error(
            format,
            "FST geometry signal count disagrees with its header",
        ));
    }
    if data_sections.len() != header.value_change_sections {
        return Err(adapter_error(
            format,
            "FST data-block count disagrees with its header",
        ));
    }
    if header.var_count < geometry.widths.len() {
        return Err(adapter_error(
            format,
            "FST variable count is smaller than its unique signal count",
        ));
    }
    for section in data_sections {
        let frame = preflight_fst_data_section(bytes, section, &geometry.widths, limits, format)?;
        geometry.starting_frame.get_or_insert(frame);
    }
    Ok(geometry)
}

fn fst_be_u64(
    bytes: &[u8],
    offset: usize,
    format: &str,
    field: impl std::fmt::Display,
) -> Result<u64, FstReadError> {
    let end = offset
        .checked_add(8)
        .ok_or_else(|| adapter_error(format, format_args!("{field} offset overflow")))?;
    let raw = bytes
        .get(offset..end)
        .ok_or_else(|| adapter_error(format, format_args!("truncated FST {field}")))?;
    Ok(u64::from_be_bytes(
        raw.try_into().expect("eight-byte slice"),
    ))
}

impl FstLimits {
    fn bounded_size(
        self,
        value: u64,
        format: &str,
        field: impl std::fmt::Display,
    ) -> Result<usize, FstReadError> {
        if value > self.max_bytes {
            return Err(read_error(
                format,
                FstReadFailure::DeclaredBytes {
                    field: field.to_string(),
                    bytes: value,
                    limit: self.max_bytes,
                },
            ));
        }
        usize::try_from(value).map_err(|_| {
            adapter_error(format, format_args!("FST {field} does not fit this target"))
        })
    }
}

fn fst_count(value: u64, maximum: usize, format: &str, field: &str) -> Result<usize, FstReadError> {
    let value = usize::try_from(value)
        .map_err(|_| adapter_error(format, format_args!("FST {field} count overflow")))?;
    if value > maximum {
        Err(read_error(
            format,
            FstReadFailure::CountLimit {
                field: field.to_owned(),
                count: value,
                limit: maximum,
            },
        ))
    } else {
        Ok(value)
    }
}

fn fst_uleb(
    bytes: &[u8],
    cursor: &mut usize,
    limit: usize,
    maximum_bits: u32,
    format: &str,
    field: &str,
) -> Result<(u64, usize), FstReadError> {
    let start = *cursor;
    let max_bytes = maximum_bits.div_ceil(7) as usize;
    let mut value = 0_u128;
    for index in 0..max_bytes {
        if *cursor >= limit {
            return Err(adapter_error(format, format_args!("truncated FST {field}")));
        }
        let byte = bytes[*cursor];
        *cursor += 1;
        value |= u128::from(byte & 0x7f) << (7 * index);
        if byte & 0x80 == 0 {
            let maximum = if maximum_bits == 64 {
                u128::from(u64::MAX)
            } else {
                (1_u128 << maximum_bits) - 1
            };
            if value > maximum {
                return Err(adapter_error(format, format_args!("FST {field} overflow")));
            }
            return Ok((value as u64, *cursor - start));
        }
    }
    Err(adapter_error(
        format,
        format_args!("FST {field} uses an overlong integer"),
    ))
}

fn fst_sleb_i64(
    bytes: &[u8],
    cursor: &mut usize,
    limit: usize,
    format: &str,
    field: &str,
) -> Result<i64, FstReadError> {
    let mut value = 0_i128;
    for index in 0..10_usize {
        if *cursor >= limit {
            return Err(adapter_error(format, format_args!("truncated FST {field}")));
        }
        let byte = bytes[*cursor];
        *cursor += 1;
        let shift = 7 * index;
        value |= i128::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            if byte & 0x40 != 0 {
                value |= (!0_i128) << (shift + 7);
            }
            return i64::try_from(value)
                .map_err(|_| adapter_error(format, format_args!("FST {field} overflow")));
        }
    }
    Err(adapter_error(
        format,
        format_args!("FST {field} uses an overlong integer"),
    ))
}

fn preflight_fst_blackout(
    bytes: &[u8],
    section_start: usize,
    section_end: usize,
    limits: FstLimits,
    format: &str,
) -> Result<(), FstReadError> {
    let mut cursor = section_start + 8;
    let (count, _) = fst_uleb(
        bytes,
        &mut cursor,
        section_end,
        32,
        format,
        "blackout count",
    )?;
    let count = fst_count(count, limits.max_rows, format, "blackout")?;
    let mut time = 0_u64;
    for _ in 0..count {
        if cursor >= section_end {
            return Err(adapter_error(format, "truncated FST blackout entry"));
        }
        cursor += 1;
        let (delta, _) = fst_uleb(
            bytes,
            &mut cursor,
            section_end,
            64,
            format,
            "blackout time delta",
        )?;
        time = time
            .checked_add(delta)
            .ok_or_else(|| adapter_error(format, "FST blackout time overflow"))?;
    }
    if cursor != section_end {
        return Err(adapter_error(
            format,
            "FST blackout section has inconsistent framing",
        ));
    }
    Ok(())
}

fn preflight_fst_geometry(
    bytes: &[u8],
    section_start: usize,
    section_end: usize,
    section_length: usize,
    limits: FstLimits,
    format: &str,
) -> Result<FstGeometryPreflight, FstReadError> {
    if section_length < 24 {
        return Err(adapter_error(format, "truncated FST geometry block"));
    }
    let uncompressed = limits.bounded_size(
        fst_be_u64(bytes, section_start + 8, format, "geometry expanded size")?,
        format,
        "geometry expanded allocation",
    )?;
    let handle_count = fst_count(
        fst_be_u64(bytes, section_start + 16, format, "geometry signal count")?,
        limits.max_columns.saturating_sub(1),
        format,
        "geometry signal",
    )?;
    if handle_count == 0 {
        return Err(adapter_error(format, "FST geometry declares no signals"));
    }
    let payload = bytes
        .get(section_start + 24..section_end)
        .ok_or_else(|| adapter_error(format, "truncated FST geometry block"))?;
    // The library reserves a frame as wide as the widths this table states, so they are read
    // here first. The table is compressed whenever that makes it shorter, and is inflated here
    // to its declared size, which its signals bound.
    if uncompressed > handle_count.saturating_mul(FST_WIDTH_BYTES) {
        return Err(adapter_error(
            format,
            format_args!(
                "FST geometry declares {uncompressed} bytes, more than the widths of its \
                 {handle_count} signals take"
            ),
        ));
    }
    let table = if uncompressed == payload.len() {
        Cow::Borrowed(payload)
    } else {
        Cow::Owned(inflated(
            flate2::read::ZlibDecoder::new(payload),
            uncompressed,
            format,
            "geometry",
        )?)
    };
    let mut cursor = 0;
    let mut widths = Vec::with_capacity(handle_count);
    for _ in 0..handle_count {
        let (encoded, _) = fst_uleb(
            &table,
            &mut cursor,
            table.len(),
            32,
            format,
            "geometry signal width",
        )?;
        widths.push(match encoded {
            0 => 8, // FST's geometry marker for an IEEE-754 real signal.
            encoded if encoded == u64::from(u32::MAX) => 0,
            encoded => usize::try_from(encoded)
                .map_err(|_| adapter_error(format, "FST signal width overflow"))?,
        });
    }
    if cursor != table.len() {
        return Err(adapter_error(
            format,
            "FST geometry payload has inconsistent signal-count framing",
        ));
    }
    Ok(FstGeometryPreflight {
        widths,
        starting_frame: None,
    })
}

fn preflight_fst_hierarchy(
    bytes: &[u8],
    block_type: u8,
    section_start: usize,
    section_end: usize,
    section_length: usize,
    limits: FstLimits,
    format: &str,
) -> Result<(), FstReadError> {
    if section_length < 16 {
        return Err(adapter_error(format, "truncated FST hierarchy block"));
    }
    let expanded = limits.bounded_size(
        fst_be_u64(bytes, section_start + 8, format, "hierarchy expanded size")?,
        format,
        "hierarchy expanded allocation",
    )?;
    let compressed = section_length - 16;
    if expanded == 0 || compressed == 0 {
        return Err(adapter_error(format, "FST hierarchy block is empty"));
    }
    if compressed as u64 > limits.max_bytes {
        return Err(adapter_error(
            format,
            "FST hierarchy compressed-size limit exceeded",
        ));
    }
    if block_type == 4 {
        let payload = bytes
            .get(section_start + 16..section_end)
            .ok_or_else(|| adapter_error(format, "truncated FST gzip hierarchy payload"))?;
        if payload.len() < 10 || payload[0..2] != [0x1f, 0x8b] || payload[2] != 8 || payload[3] != 0
        {
            return Err(adapter_error(
                format,
                "FST gzip hierarchy has an unsupported or truncated header",
            ));
        }
    }
    if block_type == 7 {
        let mut cursor = section_start + 16;
        let (first_stage, encoded_bytes) = fst_uleb(
            bytes,
            &mut cursor,
            section_end,
            64,
            format,
            "LZ4-duo first-stage size",
        )?;
        let first_stage =
            limits.bounded_size(first_stage, format, "LZ4-duo first-stage allocation")?;
        if first_stage == 0 || encoded_bytes > compressed || cursor >= section_end {
            return Err(adapter_error(
                format,
                "FST LZ4-duo hierarchy has inconsistent compressed framing",
            ));
        }
    }
    Ok(())
}

fn preflight_fst_data_section(
    bytes: &[u8],
    section: FstDataPreflight,
    widths: &[usize],
    limits: FstLimits,
    format: &str,
) -> Result<FstFrame, FstReadError> {
    let mut cursor = section.section_start + 32;
    let (frame_expanded, _) = fst_uleb(
        bytes,
        &mut cursor,
        section.section_end,
        64,
        format,
        "initial-frame expanded size",
    )?;
    let frame_expanded =
        limits.bounded_size(frame_expanded, format, "initial-frame expanded allocation")?;
    let (frame_compressed, _) = fst_uleb(
        bytes,
        &mut cursor,
        section.section_end,
        64,
        format,
        "initial-frame compressed size",
    )?;
    let frame_compressed = limits.bounded_size(
        frame_compressed,
        format,
        "initial-frame compressed allocation",
    )?;
    let (frame_handles, _) = fst_uleb(
        bytes,
        &mut cursor,
        section.section_end,
        64,
        format,
        "initial-frame signal count",
    )?;
    let frame_handles = fst_count(
        frame_handles,
        limits.max_columns.saturating_sub(1),
        format,
        "initial-frame signal",
    )?;
    if frame_handles != widths.len() {
        return Err(adapter_error(
            format,
            "FST initial-frame signal count disagrees with geometry",
        ));
    }
    let minimum_frame_bytes = widths.iter().try_fold(0_usize, |total, width| {
        total
            .checked_add(*width)
            .ok_or_else(|| adapter_error(format, "FST initial-frame width accounting overflow"))
    })?;
    if minimum_frame_bytes != frame_expanded {
        return Err(adapter_error(
            format,
            "FST initial-frame size disagrees with its declared signal widths",
        ));
    }
    if frame_compressed == 0 {
        return Err(adapter_error(format, "FST initial frame is empty"));
    }
    if frame_compressed != frame_expanded && bytes.get(cursor).copied() != Some(0x78) {
        return Err(adapter_error(
            format,
            "FST compressed initial frame does not have zlib framing",
        ));
    }
    let frame_start = cursor;
    cursor = cursor
        .checked_add(frame_compressed)
        .ok_or_else(|| adapter_error(format, "FST initial-frame offset overflow"))?;
    if cursor > section.section_end {
        return Err(adapter_error(format, "truncated FST initial frame"));
    }
    let frame = FstFrame {
        tick: fst_be_u64(
            bytes,
            section.section_start + 8,
            format,
            "section start time",
        )?,
        payload: frame_start..cursor,
        expanded: frame_expanded,
    };

    let (data_handles, _) = fst_uleb(
        bytes,
        &mut cursor,
        section.section_end,
        64,
        format,
        "value-change signal count",
    )?;
    let data_handles = fst_count(
        data_handles,
        limits.max_columns.saturating_sub(1),
        format,
        "value-change signal",
    )?;
    if data_handles != widths.len() {
        return Err(adapter_error(
            format,
            "FST value-change signal count disagrees with geometry",
        ));
    }
    let value_change_start = cursor;
    let pack_type = *bytes
        .get(cursor)
        .ok_or_else(|| adapter_error(format, "truncated FST value-change packing type"))?;
    cursor += 1;
    let value_payload_start = cursor;

    if section.section_length < 24 {
        return Err(adapter_error(format, "truncated FST time-table metadata"));
    }
    let time_meta_start = section.section_end - 24;
    let time_expanded = limits.bounded_size(
        fst_be_u64(bytes, time_meta_start, format, "time-table expanded size")?,
        format,
        "time-table expanded allocation",
    )?;
    let time_compressed = limits.bounded_size(
        fst_be_u64(
            bytes,
            time_meta_start + 8,
            format,
            "time-table compressed size",
        )?,
        format,
        "time-table compressed allocation",
    )?;
    let time_count = fst_count(
        fst_be_u64(bytes, time_meta_start + 16, format, "time-table item count")?,
        limits.max_rows,
        format,
        "time-table item",
    )?;
    if time_count > time_expanded {
        return Err(adapter_error(
            format,
            "FST time table declares more items than its expanded byte stream can contain",
        ));
    }
    let time_data_start = time_meta_start
        .checked_sub(time_compressed)
        .ok_or_else(|| adapter_error(format, "FST time-table offset underflow"))?;
    if (time_expanded == 0) != (time_compressed == 0) {
        return Err(adapter_error(
            format,
            "FST time table has inconsistent empty framing",
        ));
    }
    if time_compressed != 0
        && time_compressed != time_expanded
        && bytes.get(time_data_start).copied() != Some(0x78)
    {
        return Err(adapter_error(
            format,
            "FST compressed time table does not have zlib framing",
        ));
    }
    if time_compressed == time_expanded {
        let mut time_cursor = time_data_start;
        let mut time = 0_u64;
        for _ in 0..time_count {
            let (delta, _) = fst_uleb(
                bytes,
                &mut time_cursor,
                time_meta_start,
                64,
                format,
                "time-table delta",
            )?;
            time = time
                .checked_add(delta)
                .ok_or_else(|| adapter_error(format, "FST time-table value overflow"))?;
        }
        if time_cursor != time_meta_start {
            return Err(adapter_error(
                format,
                "FST uncompressed time table has inconsistent item-count framing",
            ));
        }
    }
    let chain_length_offset = time_data_start
        .checked_sub(8)
        .ok_or_else(|| adapter_error(format, "FST offset-table length underflow"))?;
    if chain_length_offset < value_payload_start {
        return Err(adapter_error(
            format,
            "FST time table overlaps its value-change payload",
        ));
    }
    let offset_table_bytes = limits.bounded_size(
        fst_be_u64(
            bytes,
            chain_length_offset,
            format,
            "offset-table compressed size",
        )?,
        format,
        "offset-table allocation",
    )?;
    let offset_table_start = chain_length_offset
        .checked_sub(offset_table_bytes)
        .ok_or_else(|| adapter_error(format, "FST offset-table start underflow"))?;
    if offset_table_start < value_payload_start {
        return Err(adapter_error(
            format,
            "FST offset table overlaps its value-change header",
        ));
    }
    let last_payload_offset = offset_table_start
        .checked_sub(value_change_start)
        .ok_or_else(|| adapter_error(format, "FST value-change offset underflow"))?;
    if last_payload_offset > u32::MAX as usize {
        return Err(adapter_error(format, "FST value-change offsets exceed u32"));
    }
    let ranges = preflight_fst_offset_table(
        bytes,
        section.block_type,
        offset_table_start,
        chain_length_offset,
        widths.len(),
        last_payload_offset,
        format,
    )?;
    let mut actual_memory = 0_usize;
    for (offset, length) in ranges {
        let signal_start = value_change_start
            .checked_add(offset)
            .ok_or_else(|| adapter_error(format, "FST signal payload offset overflow"))?;
        let signal_end = signal_start
            .checked_add(length)
            .ok_or_else(|| adapter_error(format, "FST signal payload length overflow"))?;
        if signal_start < value_payload_start || signal_end > offset_table_start {
            return Err(adapter_error(
                format,
                "FST signal payload points outside the value-change region",
            ));
        }
        let mut signal_cursor = signal_start;
        let (declared_expanded, marker_bytes) = fst_uleb(
            bytes,
            &mut signal_cursor,
            signal_end,
            32,
            format,
            "packed signal expanded size",
        )?;
        let compressed_bytes = match pack_type {
            b'4' | b'F' => length
                .checked_sub(marker_bytes)
                .ok_or_else(|| adapter_error(format, "FST packed signal length underflow"))?,
            _ => length,
        };
        if compressed_bytes as u64 > limits.max_bytes {
            return Err(adapter_error(
                format,
                "FST packed signal compressed-size limit exceeded",
            ));
        }
        let expanded_bytes = if declared_expanded == 0 {
            length
                .checked_sub(marker_bytes)
                .ok_or_else(|| adapter_error(format, "FST direct signal length underflow"))?
        } else {
            let expanded = limits.bounded_size(
                declared_expanded,
                format,
                match pack_type {
                    b'4' => "LZ4 signal expanded allocation",
                    b'F' => "FastLZ signal expanded allocation",
                    _ => "zlib signal expanded allocation",
                },
            )?;
            if pack_type != b'4'
                && pack_type != b'F'
                && bytes.get(signal_cursor).copied() != Some(0x78)
            {
                return Err(adapter_error(
                    format,
                    "FST packed zlib signal does not have zlib framing",
                ));
            }
            expanded
        };
        actual_memory = actual_memory
            .checked_add(expanded_bytes)
            .ok_or_else(|| adapter_error(format, "FST signal allocation accounting overflow"))?;
        if actual_memory as u64 > limits.max_bytes {
            return Err(adapter_error(
                format,
                "FST aggregate expanded signal allocation exceeds the byte limit",
            ));
        }
    }
    if actual_memory > section.memory_required {
        return Err(adapter_error(
            format,
            "FST value-change allocation is larger than its section memory declaration",
        ));
    }
    Ok(frame)
}

fn preflight_fst_offset_table(
    bytes: &[u8],
    block_type: u8,
    table_start: usize,
    table_end: usize,
    signal_count: usize,
    payload_end_offset: usize,
    format: &str,
) -> Result<Vec<(usize, usize)>, FstReadError> {
    let mut cursor = table_start;
    let mut signal_index = 0_usize;
    let mut offsets = Vec::with_capacity(signal_count);
    let mut direct_signals = Vec::with_capacity(signal_count);
    let mut current_offset = 0_usize;
    let mut previous_alias = None;

    while cursor < table_end {
        if block_type == 8 {
            let kind = bytes[cursor];
            if kind & 1 == 1 {
                let encoded = fst_sleb_i64(
                    bytes,
                    &mut cursor,
                    table_end,
                    format,
                    "dynamic-alias offset",
                )?;
                let value = encoded >> 1;
                match value.cmp(&0) {
                    std::cmp::Ordering::Greater => {
                        let delta = usize::try_from(value).map_err(|_| {
                            adapter_error(format, "FST dynamic-alias offset overflow")
                        })?;
                        current_offset = current_offset.checked_add(delta).ok_or_else(|| {
                            adapter_error(format, "FST dynamic-alias offset overflow")
                        })?;
                        offsets.push(current_offset);
                        direct_signals.push(true);
                        signal_index = signal_index.checked_add(1).ok_or_else(|| {
                            adapter_error(format, "FST offset-table count overflow")
                        })?;
                    }
                    std::cmp::Ordering::Less => {
                        let alias = value
                            .checked_neg()
                            .and_then(|value| value.checked_sub(1))
                            .and_then(|value| usize::try_from(value).ok())
                            .ok_or_else(|| {
                                adapter_error(format, "FST dynamic alias index overflow")
                            })?;
                        if alias >= signal_index || !direct_signals[alias] {
                            return Err(adapter_error(
                                format,
                                "FST dynamic alias does not refer to an earlier direct signal",
                            ));
                        }
                        previous_alias = Some(alias);
                        direct_signals.push(false);
                        signal_index += 1;
                    }
                    std::cmp::Ordering::Equal => {
                        if previous_alias.is_none() {
                            return Err(adapter_error(
                                format,
                                "FST repeated dynamic alias has no preceding alias",
                            ));
                        }
                        direct_signals.push(false);
                        signal_index += 1;
                    }
                }
            } else {
                let (encoded, _) = fst_uleb(
                    bytes,
                    &mut cursor,
                    table_end,
                    32,
                    format,
                    "dynamic-alias empty-signal run",
                )?;
                let empty = usize::try_from(encoded >> 1)
                    .map_err(|_| adapter_error(format, "FST empty-signal count overflow"))?;
                if empty == 0 {
                    return Err(adapter_error(
                        format,
                        "FST offset table contains an empty zero-length run",
                    ));
                }
                let next_signal_index = signal_index
                    .checked_add(empty)
                    .ok_or_else(|| adapter_error(format, "FST offset-table count overflow"))?;
                if next_signal_index > signal_count {
                    return Err(adapter_error(
                        format,
                        "FST offset table declares more signals than geometry",
                    ));
                }
                direct_signals.resize(next_signal_index, false);
                signal_index = next_signal_index;
            }
        } else {
            let (raw, _) = fst_uleb(
                bytes,
                &mut cursor,
                table_end,
                32,
                format,
                "offset-table entry",
            )?;
            let raw = u32::try_from(raw)
                .map_err(|_| adapter_error(format, "FST offset-table entry overflow"))?;
            if raw == 0 {
                let (alias, _) =
                    fst_uleb(bytes, &mut cursor, table_end, 32, format, "signal alias")?;
                let alias = usize::try_from(alias)
                    .ok()
                    .and_then(|alias| alias.checked_sub(1))
                    .ok_or_else(|| adapter_error(format, "FST signal alias index underflow"))?;
                if alias >= signal_index || !direct_signals[alias] {
                    return Err(adapter_error(
                        format,
                        "FST signal alias does not refer to an earlier direct signal",
                    ));
                }
                direct_signals.push(false);
                signal_index += 1;
            } else if raw & 1 == 1 {
                let delta = (raw >> 1) as usize;
                if delta == 0 {
                    return Err(adapter_error(format, "FST signal offset does not advance"));
                }
                current_offset = current_offset
                    .checked_add(delta)
                    .ok_or_else(|| adapter_error(format, "FST signal offset overflow"))?;
                offsets.push(current_offset);
                direct_signals.push(true);
                signal_index += 1;
            } else {
                let empty = (raw >> 1) as usize;
                if empty == 0 {
                    return Err(adapter_error(
                        format,
                        "FST offset table contains an empty zero-length run",
                    ));
                }
                let next_signal_index = signal_index
                    .checked_add(empty)
                    .ok_or_else(|| adapter_error(format, "FST offset-table count overflow"))?;
                if next_signal_index > signal_count {
                    return Err(adapter_error(
                        format,
                        "FST offset table declares more signals than geometry",
                    ));
                }
                direct_signals.resize(next_signal_index, false);
                signal_index = next_signal_index;
            }
        }
        if signal_index > signal_count {
            return Err(adapter_error(
                format,
                "FST offset table declares more signals than geometry",
            ));
        }
    }
    if signal_index != signal_count {
        return Err(adapter_error(
            format,
            "FST offset-table signal count disagrees with geometry",
        ));
    }
    if offsets
        .last()
        .is_some_and(|offset| *offset >= payload_end_offset)
    {
        return Err(adapter_error(
            format,
            "FST signal offset points outside the value-change payload",
        ));
    }
    let mut ranges = Vec::with_capacity(offsets.len());
    for (index, offset) in offsets.iter().copied().enumerate() {
        let next = offsets
            .get(index + 1)
            .copied()
            .unwrap_or(payload_end_offset);
        let length = next
            .checked_sub(offset)
            .ok_or_else(|| adapter_error(format, "FST signal offsets are not ordered"))?;
        if length == 0 || length > u32::MAX as usize {
            return Err(adapter_error(
                format,
                "FST signal payload length is zero or exceeds u32",
            ));
        }
        ranges.push((offset, length));
    }
    Ok(ranges)
}
