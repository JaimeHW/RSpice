//! PCM `.wav` files, written as LTspice's `.WAVE` writes them and read as its
//! `wavefile=` source reads them.
//!
//! A file is a 44-byte header (`RIFF`, a 16-byte `fmt ` chunk with format tag 1,
//! and a `data` chunk) and interleaved frames, one sample per channel. A
//! sample of `bits` bits (1 to 32) sits left-justified in a container of
//! `ceil(bits / 8)` bytes, little-endian; the low bits are zero. An 8-bit
//! container is offset binary, the wider ones two's complement.
//!
//! Full scale is ±1. LTspice 26.1.1 quantizes a value by its container:
//!
//! | container | code                                   | range           |
//! |-----------|----------------------------------------|-----------------|
//! | 1 byte    | `floor(127 v + 1/2)`                   | ±127, then +128 |
//! | 2 bytes   | `floor(32767 v + 1/2)`                 | ±32767          |
//! | 3 bytes   | `floor((2^31 - 1) v + 1/2)`, shifted 8 | ±(2^31 - 1)     |
//! | 4 bytes   | `trunc((2^31 - 1) v)`                  | ±(2^31 - 1)     |
//!
//! clipped to the range and then cut to `bits` by clearing the low bits, so a
//! 12-bit file reaches -2048 and a 1-bit file holds 0 or 128. Its reader
//! divides a container by 127 (after the offset) for one byte and by 2^15,
//! 2^23 or 2^31 for two, three and four.
//!
//! LTspice writes no pad byte after an odd-sized `data` chunk, never writes
//! `WAVE_FORMAT_EXTENSIBLE` (three channels and 12 bits are plain PCM too),
//! and wraps the header's byte rate at 32 bits. The writer here does the
//! same, so its header is byte for byte LTspice's.

use std::io::{Read, Seek, SeekFrom};

use crate::resource::{ResourceKind, ResourceLimitError, ResourceLimits};

/// The fewest and most bits a sample may have.
pub const BITS: std::ops::RangeInclusive<u16> = 1..=32;

/// The most channels a file may have.
pub const MAX_CHANNELS: usize = u16::MAX as usize;

/// The bytes before the samples in a file this writer writes.
pub const HEADER_BYTES: usize = 44;

/// Why a `.wav` file cannot be read or written.
#[derive(Debug)]
pub enum WavError {
    /// The file could not be read.
    Io(std::io::Error),
    /// The file is not a PCM `.wav` file, or the format cannot be written.
    Format(String),
    /// The file is larger than the run's external-data policy allows.
    ResourceLimit(ResourceLimitError),
}

impl std::fmt::Display for WavError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
            Self::Format(message) => formatter.write_str(message),
            Self::ResourceLimit(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for WavError {}

impl From<std::io::Error> for WavError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<ResourceLimitError> for WavError {
    fn from(error: ResourceLimitError) -> Self {
        Self::ResourceLimit(error)
    }
}

fn format_error(message: impl Into<String>) -> WavError {
    WavError::Format(message.into())
}

/// A PCM layout: channels, frames per second and bits per sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WavFormat {
    channels: u16,
    sample_rate: u32,
    bits: u16,
}

impl WavFormat {
    /// A layout of `channels` channels, at least one, of `bits` bits (1 to 32)
    /// at `sample_rate` frames per second, at least one.
    pub fn new(channels: u16, sample_rate: u32, bits: u16) -> Result<Self, WavError> {
        if channels == 0 {
            return Err(format_error("a .wav file has at least one channel"));
        }
        if sample_rate == 0 {
            return Err(format_error("a .wav file's sample rate is at least 1"));
        }
        if !BITS.contains(&bits) {
            return Err(format_error(format!(
                "a .wav sample has 1 to 32 bits, not {bits}"
            )));
        }
        Ok(Self {
            channels,
            sample_rate,
            bits,
        })
    }

    pub fn channels(self) -> u16 {
        self.channels
    }

    pub fn sample_rate(self) -> u32 {
        self.sample_rate
    }

    pub fn bits(self) -> u16 {
        self.bits
    }

    /// The bytes each sample's container takes.
    pub fn container_bytes(self) -> usize {
        usize::from(self.bits.div_ceil(8))
    }

    /// The bytes one frame, a sample of every channel, takes.
    pub fn frame_bytes(self) -> usize {
        usize::from(self.channels) * self.container_bytes()
    }

    /// The most frames a file holds: the `RIFF` chunk's size is 32 bits.
    pub fn max_frames(self) -> u64 {
        (u64::from(u32::MAX) - (HEADER_BYTES as u64 - 8)) / self.frame_bytes() as u64
    }

    /// The header of a file of `frames` frames.
    pub fn header(self, frames: u64) -> Result<[u8; HEADER_BYTES], WavError> {
        let data = frames
            .checked_mul(self.frame_bytes() as u64)
            .and_then(|bytes| u32::try_from(bytes).ok())
            .filter(|_| frames <= self.max_frames())
            .ok_or_else(|| {
                format_error(format!(
                    "{frames} frames of {} bytes do not fit in one .wav file",
                    self.frame_bytes()
                ))
            })?;
        let align = u16::try_from(self.frame_bytes()).map_err(|_| {
            format_error(format!(
                "a frame of {} bytes does not fit in a .wav header",
                self.frame_bytes()
            ))
        })?;
        let mut header = [0u8; HEADER_BYTES];
        let mut at = 0;
        let mut put = |bytes: &[u8]| {
            header[at..at + bytes.len()].copy_from_slice(bytes);
            at += bytes.len();
        };
        put(b"RIFF");
        put(&(data + (HEADER_BYTES as u32 - 8)).to_le_bytes());
        put(b"WAVE");
        put(b"fmt ");
        put(&16u32.to_le_bytes());
        put(&1u16.to_le_bytes());
        put(&self.channels.to_le_bytes());
        put(&self.sample_rate.to_le_bytes());
        put(&self
            .sample_rate
            .wrapping_mul(u32::from(align))
            .to_le_bytes());
        put(&align.to_le_bytes());
        put(&self.bits.to_le_bytes());
        put(b"data");
        put(&data.to_le_bytes());
        Ok(header)
    }

    /// Append `value`, in full-scale units, as one sample.
    pub fn encode_sample(self, value: f64, out: &mut Vec<u8>) {
        let cut =
            |code: i64, container_bits: u16| code & !((1i64 << (container_bits - self.bits)) - 1);
        match self.container_bytes() {
            1 => {
                let code = (127.0 * value + 0.5).floor().clamp(-127.0, 127.0) as i64;
                out.push((cut(code, 8) + 128) as u8);
            }
            2 => {
                let code = (32767.0 * value + 0.5).floor().clamp(-32767.0, 32767.0) as i64;
                out.extend_from_slice(&(cut(code, 16) as i16).to_le_bytes());
            }
            3 => {
                let full = f64::from(i32::MAX);
                let code = (full * value + 0.5).floor().clamp(-full, full) as i64 >> 8;
                out.extend_from_slice(&(cut(code, 24) as i32).to_le_bytes()[..3]);
            }
            _ => {
                let full = f64::from(i32::MAX);
                let code = (full * value).trunc().clamp(-full, full) as i64;
                out.extend_from_slice(&(cut(code, 32) as i32).to_le_bytes());
            }
        }
    }

    /// The value, in full-scale units, of the sample whose container is `bytes`.
    pub fn decode_sample(self, bytes: &[u8]) -> f64 {
        match *bytes {
            [byte] => (f64::from(byte) - 128.0) / 127.0,
            [low, high] => f64::from(i16::from_le_bytes([low, high])) / 32_768.0,
            [low, middle, high] => {
                f64::from(i32::from_le_bytes([0, low, middle, high]) >> 8) / 8_388_608.0
            }
            [b0, b1, b2, b3] => f64::from(i32::from_le_bytes([b0, b1, b2, b3])) / 2_147_483_648.0,
            _ => 0.0,
        }
    }
}

/// A file's samples, as read.
#[derive(Debug, Clone)]
pub struct WavData {
    format: WavFormat,
    samples: Vec<u8>,
}

impl WavData {
    pub fn format(&self) -> WavFormat {
        self.format
    }

    /// The frames the file holds.
    pub fn frames(&self) -> usize {
        self.samples.len() / self.format.frame_bytes()
    }

    /// The value of `channel`'s sample in frame `frame`, in full-scale units.
    pub fn sample(&self, frame: usize, channel: u16) -> f64 {
        let container = self.format.container_bytes();
        let at = frame * self.format.frame_bytes() + usize::from(channel) * container;
        self.format.decode_sample(&self.samples[at..at + container])
    }
}

/// Read a PCM `.wav` file under `limits`: no chunk the file declares is held
/// past the external-data byte limit.
pub fn read_wav<R: Read + Seek>(
    reader: &mut R,
    limits: ResourceLimits,
) -> Result<WavData, WavError> {
    let length = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(0))?;
    ResourceLimitError::ensure(
        ResourceKind::ExternalDataBytes,
        usize::try_from(length).unwrap_or(usize::MAX),
        limits.max_external_data_bytes,
    )?;
    let mut riff = [0u8; 12];
    reader
        .read_exact(&mut riff)
        .map_err(|_| format_error("the file is too small for a .wav header"))?;
    if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
        return Err(format_error("not a .wav file"));
    }
    let mut format = None;
    loop {
        let mut chunk = [0u8; 8];
        match reader.read_exact(&mut chunk) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Err(format_error("the file has no data chunk"));
            }
            Err(error) => return Err(error.into()),
        }
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        match &chunk[0..4] {
            b"fmt " => {
                let bytes = read_chunk(reader, size, length, limits, "fmt")?;
                format = Some(parse_fmt(&bytes)?);
            }
            b"data" => {
                let format = format
                    .ok_or_else(|| format_error("the data chunk comes before the fmt chunk"))?;
                let samples = read_chunk(reader, size, length, limits, "data")?;
                if samples.len() % format.frame_bytes() != 0 {
                    return Err(format_error(format!(
                        "data chunk size {} is not a whole number of {}-byte frames",
                        samples.len(),
                        format.frame_bytes()
                    )));
                }
                return Ok(WavData { format, samples });
            }
            _ => {
                reader.seek(SeekFrom::Current(
                    i64::try_from(size + (size % 2)).unwrap_or(i64::MAX),
                ))?;
            }
        }
    }
}

/// The `size` bytes of a chunk, and its pad byte skipped when one follows.
fn read_chunk<R: Read + Seek>(
    reader: &mut R,
    size: u64,
    length: u64,
    limits: ResourceLimits,
    name: &str,
) -> Result<Vec<u8>, WavError> {
    let at = reader.stream_position()?;
    let remaining = length.saturating_sub(at);
    if size > remaining {
        return Err(format_error(format!(
            "the {name} chunk declares {size} bytes but the file has {remaining} left"
        )));
    }
    let size = usize::try_from(size)
        .map_err(|_| format_error(format!("the {name} chunk does not fit in memory")))?;
    ResourceLimitError::ensure(
        ResourceKind::ExternalDataBytes,
        size,
        limits.max_external_data_bytes,
    )?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size).map_err(|error| {
        format_error(format!(
            "unable to reserve {size} bytes for the {name} chunk: {error}"
        ))
    })?;
    bytes.resize(size, 0);
    reader.read_exact(&mut bytes)?;
    // LTspice writes no pad byte after an odd chunk; skip one only if it is there.
    if size % 2 == 1 && at + (size as u64) < length {
        let mut pad = [0u8; 1];
        reader.read_exact(&mut pad)?;
        if pad[0] != 0 {
            reader.seek(SeekFrom::Current(-1))?;
        }
    }
    Ok(bytes)
}

fn parse_fmt(fmt: &[u8]) -> Result<WavFormat, WavError> {
    if fmt.len() < 16 {
        return Err(format_error("the fmt chunk is too small"));
    }
    let word = |at: usize| u16::from_le_bytes([fmt[at], fmt[at + 1]]);
    if word(0) != 1 {
        return Err(format_error(format!(
            "only PCM .wav files are read; this one has format tag {}",
            word(0)
        )));
    }
    let channels = word(2);
    if channels == 0 {
        return Err(format_error(
            "the file's channel count must be greater than zero",
        ));
    }
    let sample_rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
    if sample_rate == 0 {
        return Err(format_error(
            "the file's sample rate must be greater than zero",
        ));
    }
    let align = usize::from(word(12));
    let bits = word(14);
    if !BITS.contains(&bits) {
        return Err(format_error(format!(
            "unsupported bits per sample: {bits}; a sample has 1 to 32"
        )));
    }
    let format = WavFormat {
        channels,
        sample_rate,
        bits,
    };
    if align != format.frame_bytes() {
        return Err(format_error(format!(
            "block alignment {align} does not match {}-byte sample frames",
            format.frame_bytes()
        )));
    }
    Ok(format)
}

/// A file being written frame by frame: the samples so far, and the header
/// once every frame is in.
#[derive(Debug, Clone)]
pub struct WavEncoder {
    format: WavFormat,
    samples: Vec<u8>,
}

impl WavEncoder {
    pub fn new(format: WavFormat) -> Self {
        Self {
            format,
            samples: Vec::new(),
        }
    }

    pub fn format(&self) -> WavFormat {
        self.format
    }

    /// Frames written so far.
    pub fn frames(&self) -> u64 {
        (self.samples.len() / self.format.frame_bytes()) as u64
    }

    /// Append one frame: a value per channel, in full-scale units.
    pub fn push_frame(&mut self, values: impl IntoIterator<Item = f64>) {
        for value in values {
            self.format.encode_sample(value, &mut self.samples);
        }
    }

    /// The whole file.
    pub fn finish(self) -> Result<Vec<u8>, WavError> {
        let header = self.format.header(self.frames())?;
        let mut file = Vec::new();
        file.try_reserve_exact(HEADER_BYTES + self.samples.len())
            .map_err(|error| format_error(format!("unable to reserve the .wav file: {error}")))?;
        file.extend_from_slice(&header);
        file.extend_from_slice(&self.samples);
        Ok(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(bits: u16, value: f64) -> Vec<u8> {
        let mut out = Vec::new();
        WavFormat::new(1, 100, bits)
            .unwrap()
            .encode_sample(value, &mut out);
        out
    }

    /// The header LTspice 26.1.1 wrote for `.wave three.wav 16 8 V(a) I(R1) I(V2)` over
    /// five frames, and for one 8-bit channel of three frames, which it leaves unpadded.
    #[test]
    fn a_header_is_byte_for_byte_ltspices() {
        let three = WavFormat::new(3, 8, 16).unwrap().header(5).unwrap();
        assert_eq!(
            three.to_vec(),
            [
                0x52, 0x49, 0x46, 0x46, 0x42, 0, 0, 0, 0x57, 0x41, 0x56, 0x45, 0x66, 0x6d, 0x74,
                0x20, 0x10, 0, 0, 0, 1, 0, 3, 0, 8, 0, 0, 0, 0x30, 0, 0, 0, 6, 0, 0x10, 0, 0x64,
                0x61, 0x74, 0x61, 0x1e, 0, 0, 0
            ]
        );
        let odd = WavFormat::new(1, 4, 8).unwrap().header(3).unwrap();
        assert_eq!(&odd[4..8], &39u32.to_le_bytes());
        assert_eq!(&odd[40..44], &3u32.to_le_bytes());
        // The byte rate wraps as LTspice's does at the highest rate.
        let fast = WavFormat::new(3, u32::MAX, 16).unwrap().header(5).unwrap();
        assert_eq!(&fast[28..32], &[0xfa, 0xff, 0xff, 0xff]);
    }

    /// Codes LTspice 26.1.1 wrote for a ramp: half a code rounds up at 8 and 16 bits, the
    /// 32-bit code truncates, and a 12-bit code is the 16-bit one with its low bits cleared.
    #[test]
    fn samples_quantize_as_ltspices_do() {
        assert_eq!(encoded(8, -1.25), [1]);
        assert_eq!(encoded(8, 1.25), [255]);
        assert_eq!(encoded(8, -0.5), [128 - 63]);
        assert_eq!(encoded(16, -0.5), (-16383i16).to_le_bytes());
        assert_eq!(encoded(16, -0.975), (-31948i16).to_le_bytes());
        assert_eq!(encoded(16, -1.25), (-32767i16).to_le_bytes());
        assert_eq!(encoded(32, -0.975), (-2_093_796_555i32).to_le_bytes());
        assert_eq!(encoded(32, -1.25), (-i32::MAX).to_le_bytes());
        assert_eq!(encoded(12, -1.25), (-32768i16).to_le_bytes());
        assert_eq!(encoded(12, 1.25), (32752i16).to_le_bytes());
        assert_eq!(encoded(12, 0.625), ((1279i16) << 4).to_le_bytes());
        assert_eq!(encoded(24, 0.125), 0x10_0000i32.to_le_bytes()[..3]);
        assert_eq!(encoded(24, 0.625), 5_242_879i32.to_le_bytes()[..3]);
        assert_eq!(encoded(24, -1.25), (-8_388_608i32).to_le_bytes()[..3]);
        assert_eq!(encoded(1, -0.5), [0]);
        assert_eq!(encoded(1, 0.25), [128]);
    }

    /// LTspice reads a byte as its offset over 127 and a wider container over 2^(bits - 1).
    #[test]
    fn samples_read_back_as_ltspices_reader_reads_them() {
        let format = |bits| WavFormat::new(1, 100, bits).unwrap();
        assert_eq!(format(8).decode_sample(&[1]), -1.0);
        assert_eq!(format(1).decode_sample(&[0]), -128.0 / 127.0);
        assert_eq!(format(12).decode_sample(&(-32768i16).to_le_bytes()), -1.0);
        assert_eq!(
            format(16).decode_sample(&(-32767i16).to_le_bytes()),
            -32767.0 / 32768.0
        );
        assert_eq!(
            format(24).decode_sample(&8_388_607i32.to_le_bytes()[..3]),
            8_388_607.0 / 8_388_608.0
        );
        assert_eq!(
            format(32).decode_sample(&(-i32::MAX).to_le_bytes()),
            -f64::from(i32::MAX) / 2_147_483_648.0
        );
    }

    /// A sample's code at its own bit depth.
    fn code(format: WavFormat, container: &[u8]) -> i64 {
        let shift = format.container_bytes() as u32 * 8 - u32::from(format.bits());
        let value = match *container {
            [byte] => i64::from(byte) - 128,
            [low, high] => i64::from(i16::from_le_bytes([low, high])),
            [low, middle, high] => i64::from(i32::from_le_bytes([0, low, middle, high]) >> 8),
            [b0, b1, b2, b3] => i64::from(i32::from_le_bytes([b0, b1, b2, b3])),
            _ => unreachable!(),
        };
        value >> shift
    }

    /// Every sample written, read back and written again comes within one code of itself.
    #[test]
    fn a_written_file_reads_back_within_one_code() {
        for bits in BITS {
            let format = WavFormat::new(2, 1000, bits).unwrap();
            let mut encoder = WavEncoder::new(format);
            let values: Vec<f64> = (0..=400).map(|k| -1.0 + f64::from(k) / 200.0).collect();
            for &value in &values {
                encoder.push_frame([value, -value]);
            }
            let file = encoder.finish().unwrap();
            let samples = file[HEADER_BYTES..].to_vec();
            let read =
                read_wav(&mut std::io::Cursor::new(file), ResourceLimits::default()).unwrap();
            assert_eq!(read.format(), format);
            assert_eq!(read.frames(), values.len());
            let container = format.container_bytes();
            for frame in 0..values.len() {
                for channel in 0..2u16 {
                    let at = (frame * 2 + usize::from(channel)) * container;
                    let written = code(format, &samples[at..at + container]);
                    let mut again = Vec::new();
                    format.encode_sample(read.sample(frame, channel), &mut again);
                    let rewritten = code(format, &again);
                    assert!(
                        (written - rewritten).abs() <= 1,
                        "{bits} bits, frame {frame}: code {written} read back as {rewritten}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_format_outside_the_file_layout_is_refused() {
        assert!(WavFormat::new(0, 100, 16).is_err());
        assert!(WavFormat::new(1, 0, 16).is_err());
        assert!(WavFormat::new(1, 100, 0).is_err());
        assert!(WavFormat::new(1, 100, 33).is_err());
        let format = WavFormat::new(2, 100, 32).unwrap();
        assert!(format.header(format.max_frames()).is_ok());
        assert!(format.header(format.max_frames() + 1).is_err());
    }
}
