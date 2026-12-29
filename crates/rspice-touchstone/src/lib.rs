//! Touchstone network files: versions 1.0, 1.1, 2.0 and 2.1.
//!
//! [`read`] turns the bytes of a `.sNp` (or `.ts`, `.yNp`, `.zNp`) file into a
//! [`Network`]: its frequencies in hertz, one matrix per frequency in the
//! parameter kind the file states (S, Y, Z, H or G), every port's reference
//! resistance, and a two-port's noise parameters. Values are stored in
//! absolute units: a version 1 file's normalised Y, Z, H and G data are
//! scaled back by the option line's reference, and mixed-mode data are
//! converted to single-ended ports, so a consumer never has to know which
//! version or arrangement the file used. [`Network::s_matrices`] gives S at
//! the file's own references whatever kind the file holds.
//!
//! The reader is fail-closed: anything the specification does not permit is
//! refused with the line it was found on.
//!
//! The rules followed are the IBIS Touchstone File Format Specification,
//! versions 2.0 and 2.1.

#![allow(clippy::needless_range_loop)]

mod convert;
mod mixed_mode;
mod noise;
mod parse;
#[cfg(test)]
mod tests;

pub use mixed_mode::{Mode, ModeDescriptor};
pub use noise::{NoiseParameters, NoiseRecord};
pub use num_complex::Complex64;

/// A file that could not be read, with the cause the parser hit.
#[derive(Debug)]
pub enum Error {
    /// The file holds more numbers than the caller admits.
    ValueLimit { requested: usize, limit: usize },
    /// The file breaks a rule of the format; the text says which and where.
    InvalidData(String),
    /// The bytes are not UTF-8.
    Encoding(std::str::Utf8Error),
    /// A number could not be read.
    InvalidFloat {
        detail: String,
        source: std::num::ParseFloatError,
    },
    /// A count could not be read.
    InvalidInteger {
        detail: String,
        source: std::num::ParseIntError,
    },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ValueLimit { requested, limit } => write!(
                f,
                "Touchstone numeric value limit exceeded: requested {requested}, limit {limit}"
            ),
            Self::InvalidData(detail)
            | Self::InvalidFloat { detail, .. }
            | Self::InvalidInteger { detail, .. } => f.write_str(detail),
            Self::Encoding(source) => write!(f, "Touchstone source is not valid UTF-8: {source}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Encoding(source) => Some(source),
            Self::InvalidFloat { source, .. } => Some(source),
            Self::InvalidInteger { source, .. } => Some(source),
            Self::InvalidData(_) | Self::ValueLimit { .. } => None,
        }
    }
}

impl From<String> for Error {
    fn from(detail: String) -> Self {
        Self::InvalidData(detail)
    }
}

impl From<&str> for Error {
    fn from(detail: &str) -> Self {
        Self::InvalidData(detail.to_owned())
    }
}

/// Which version of the format a file is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    /// No `[Version]` keyword and one reference resistance.
    V1_0,
    /// No `[Version]` keyword and a reference resistance per port on the
    /// option line (`R 50 75`), which version 2.1 of the specification
    /// names version 1.1.
    V1_1,
    V2_0,
    V2_1,
}

impl Version {
    /// 1 for the option-line versions, 2 for the keyword versions.
    pub fn major(self) -> u32 {
        match self {
            Self::V1_0 | Self::V1_1 => 1,
            Self::V2_0 | Self::V2_1 => 2,
        }
    }
}

/// The parameter kind the option line names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParameterKind {
    S,
    Y,
    Z,
    /// Hybrid-h, two-port only: `[V1, I2] = H [I1, V2]`.
    H,
    /// Hybrid-g, two-port only: `[I1, V2] = G [V1, I2]`.
    G,
}

impl ParameterKind {
    /// The letter the option line uses.
    pub fn letter(self) -> char {
        match self {
            Self::S => 'S',
            Self::Y => 'Y',
            Self::Z => 'Z',
            Self::H => 'H',
            Self::G => 'G',
        }
    }
}

/// How the file writes each complex value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataFormat {
    /// Real and imaginary parts.
    Ri,
    /// Magnitude and angle in degrees.
    Ma,
    /// Magnitude in decibels and angle in degrees.
    Db,
}

/// What a caller admits. The defaults admit every file the format permits.
#[derive(Debug, Clone, Copy)]
pub struct ReadOptions {
    /// The most numbers the file may hold, counted before they are stored,
    /// including the matrices they expand to.
    pub max_values: usize,
    /// The most ports the file may declare. `None` sets no limit.
    pub max_ports: Option<usize>,
    /// Whether Y, Z, H and G data are read, or refused at the option line.
    pub non_s_data: bool,
    /// Whether mixed-mode data are read, or refused at `[Mixed-Mode Order]`.
    pub mixed_mode: bool,
}

impl Default for ReadOptions {
    fn default() -> Self {
        Self {
            max_values: usize::MAX,
            max_ports: None,
            non_s_data: true,
            mixed_mode: true,
        }
    }
}

/// A network read from a Touchstone file.
#[derive(Debug, Clone, PartialEq)]
pub struct Network {
    pub version: Version,
    /// The kind the file wrote; [`Network::matrices`] holds this kind.
    pub kind: ParameterKind,
    /// How the file wrote its values.
    pub data_format: DataFormat,
    /// The line the option line is on, for messages about it.
    pub option_line: usize,
    pub ports: usize,
    /// Strictly increasing, non-negative.
    pub frequencies_hz: Vec<f64>,
    /// Each port's reference resistance in ohms: `[Reference]`, the option
    /// line's per-port list, or its one value.
    pub reference_ohms: Vec<f64>,
    /// The option line's reference, which the noise block always uses.
    pub option_reference_ohms: f64,
    /// One `ports` x `ports` row-major matrix per frequency, in absolute
    /// units (ohms, siemens), single-ended.
    matrices: Vec<Complex64>,
    /// One bit per entry, only allocated for direct polar S with unit waves.
    unit_waves: Vec<u64>,
    /// The mixed-mode arrangement the file was written in, if any. The
    /// matrices have already been converted to single-ended ports.
    pub mixed_mode_order: Option<Vec<ModeDescriptor>>,
    /// A two-port's noise records as written.
    pub noise: Vec<NoiseRecord>,
}

impl Network {
    /// Every matrix, frequency after frequency, each row-major.
    pub fn matrices(&self) -> &[Complex64] {
        &self.matrices
    }

    /// Flat indices in [Self::matrices] written as exactly 1 MA or 0 dB
    /// before conversion to Cartesian components. Only single-ended S
    /// samples preserve this information across import.
    pub fn unit_s_entries(&self) -> impl Iterator<Item = usize> + '_ {
        self.unit_waves
            .iter()
            .enumerate()
            .flat_map(|(word, &bits)| {
                let mut remaining = bits;
                std::iter::from_fn(move || {
                    if remaining == 0 {
                        return None;
                    }
                    let bit = remaining.trailing_zeros() as usize;
                    remaining &= remaining - 1;
                    Some(64 * word + bit)
                })
            })
    }

    /// The matrix at frequency index `index`, row-major.
    pub fn matrix(&self, index: usize) -> &[Complex64] {
        let size = self.ports * self.ports;
        &self.matrices[index * size..(index + 1) * size]
    }

    /// Entry (`row`, `column`), counted from zero, at frequency index `index`.
    pub fn entry(&self, index: usize, row: usize, column: usize) -> Complex64 {
        self.matrix(index)[row * self.ports + column]
    }

    /// The scattering matrices at the file's own port references, one per
    /// frequency, row-major. S data are returned as read. Y, Z, H and G data
    /// are converted with power waves (Touchstone 2.1, "Option Line"); a
    /// frequency where no S matrix exists is refused with its index.
    pub fn s_matrices(&self) -> Result<Vec<Complex64>, Error> {
        if self.kind == ParameterKind::S {
            return Ok(self.matrices.clone());
        }
        let size = self.ports * self.ports;
        let mut out = Vec::with_capacity(self.matrices.len());
        for (index, frequency) in self.frequencies_hz.iter().enumerate() {
            let matrix = &self.matrices[index * size..(index + 1) * size];
            let s = convert::to_s(self.kind, matrix, &self.reference_ohms).ok_or_else(|| {
                format!(
                    "the {} data at {} Hz has no scattering matrix (the conversion is singular)",
                    self.kind.letter(),
                    frequency
                )
            })?;
            out.extend(s);
        }
        Ok(out)
    }

    /// The noise parameters in absolute units, with the optimum source
    /// reflection taken at the option line's reference, as the format states
    /// it. A block a simulator cannot rely on (frequencies that do not
    /// increase, a negative figure or resistance, |Γopt| above 1) is refused
    /// with its line.
    pub fn noise_parameters(&self) -> Result<Vec<NoiseParameters>, Error> {
        let last = self.frequencies_hz.last().copied().unwrap_or(0.0);
        noise::validate(&self.noise, last)?;
        Ok(self
            .noise
            .iter()
            .map(|record| record.parameters(self.version, self.option_reference_ohms))
            .collect())
    }
}

/// Read a Touchstone file with nothing refused but what the format forbids.
/// `source_name` is the file's name: its extension (`.s2p`, `.y3p`) gives a
/// version 1 file its port count.
pub fn read(source_name: &str, bytes: &[u8]) -> Result<Network, Error> {
    read_with(source_name, bytes, &ReadOptions::default())
}

/// Read a Touchstone file under a caller's limits.
pub fn read_with(source_name: &str, bytes: &[u8], options: &ReadOptions) -> Result<Network, Error> {
    parse::read(source_name, bytes, options)
}

/// Whether a file is named as Touchstone data is: `.snp` with the port count
/// for `n`, the same for Y, Z, H and G data, or the `.ts` of version 2.
pub fn is_touchstone_name(source_name: &str) -> bool {
    matches!(ports_from_file_name(source_name), Ok(Some(_)))
        || std::path::Path::new(source_name)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("ts"))
}

/// The port count and the kind of data a file's header states, without the
/// data being read: `None` where the header does not say.
pub fn header(source_name: &str, bytes: &[u8]) -> Option<(usize, ParameterKind)> {
    parse::header(source_name, bytes)
}

/// The port count a file name states: `n` for `.snp`, `.ynp`, `.znp`,
/// `.hnp` or `.gnp`, in either case.
pub fn ports_from_file_name(source_name: &str) -> Result<Option<usize>, Error> {
    parse::ports_from_extension(source_name)
}
