//! The value-returning system functions of analog code: the random and
//! distribution functions (LRM 2.4 section 9.13, IEEE 1364-2005 section
//! 17.9), `$realtobits` (section 17.8), the plusarg queries (section 17.10),
//! `$fopen` and the functions that read a file or a string (LRM 2.4 section
//! 9.5), and the operations on strings only the run knows.
//!
//! Every analog route evaluates a call through [`AnalogSystemState::call`],
//! so the interpreter, the native code and the browser's WebAssembly give
//! the same value for the same call.
//!
//! # Transactions
//!
//! A seed variable is an ordinary transactional variable: every evaluation
//! reads it from the accepted point. What the calls keep for themselves (the
//! internal seed of a parameter or constant seed, the stream of a call with no
//! seed, and the open files) is kept the same way. An evaluation starts from
//! the accepted state and accepting the point keeps its last evaluation's, so
//! a rejected point leaves no draw and no file position behind (LRM 2.4
//! section 9.3). A pass that only observes a point starts from the accepted
//! state on a copy and leaves the candidate as it found it, so it sees the
//! values the evaluation saw.
//!
//! # Streams
//!
//! A call without a seed draws from a stream (LRM 2.4 section 9.13.1 lets
//! the simulator pick the seed). Each instance has its own, started by
//! [`instance_stream_seed`] from the run's seed and the instance's
//! hierarchical name, so two instances of a module draw different values, and
//! the values depend on neither the order the deck lists the instances in nor
//! the order they are evaluated in. A `"global"` type string draws from the
//! design's stream instead, which starts from the run's seed itself in every
//! instance, so every instance sees the same value at the same draw;
//! `"instance"` draws from the instance's stream. A type string on a call
//! with a seed scopes the seed the same way: the call draws the section
//! 17.9.3 sequence that starts from the seed exclusive-ored with the
//! instance's stream seed (`"instance"`) or with the run's seed
//! (`"global"`), and the seed it leaves is that sequence's next seed,
//! exclusive-ored back.

use std::sync::Arc;

use crate::AnalogTaskArgument;
use crate::analog_files::{
    AnalogFileOpen, AnalogFileTable, AnalogScan, AnalogScanValue, AnalogValueType,
};
use crate::analog_strings::{AnalogStrings, substring};
use crate::random;

/// One value-returning system function analog code can call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AnalogSystemFunction {
    Random,
    Arandom,
    DistUniform,
    DistNormal,
    DistExponential,
    DistPoisson,
    DistChiSquare,
    DistT,
    DistErlang,
    RdistUniform,
    RdistNormal,
    RdistExponential,
    RdistPoisson,
    RdistChiSquare,
    RdistT,
    RdistErlang,
    /// The low 32 bits of the IEEE 754 pattern, which is what an analog
    /// integer holds of the 64-bit result.
    RealToBits,
    TestPlusargs,
    ValuePlusargs,
    Fopen,
    Fscanf,
    Fgets,
    Sscanf,
    Feof,
    Ferror,
    Ftell,
    Fseek,
    Rewind,
    /// `{a, {n{b}}}`: each string's index and how often it is repeated.
    JoinStrings,
    /// `s.len()`.
    StringLength,
    /// `s.substr(first, last)`.
    Substring,
    /// `$sformatf` and its kin; the site's `targets` are the arguments' types.
    FormatString,
}

impl AnalogSystemFunction {
    /// The functions a source calls by name. The compiler itself writes the
    /// others, for a string built from one only the run knows.
    pub const ALL: [Self; 28] = [
        Self::Random,
        Self::Arandom,
        Self::DistUniform,
        Self::DistNormal,
        Self::DistExponential,
        Self::DistPoisson,
        Self::DistChiSquare,
        Self::DistT,
        Self::DistErlang,
        Self::RdistUniform,
        Self::RdistNormal,
        Self::RdistExponential,
        Self::RdistPoisson,
        Self::RdistChiSquare,
        Self::RdistT,
        Self::RdistErlang,
        Self::RealToBits,
        Self::TestPlusargs,
        Self::ValuePlusargs,
        Self::Fopen,
        Self::Fscanf,
        Self::Fgets,
        Self::Sscanf,
        Self::Feof,
        Self::Ferror,
        Self::Ftell,
        Self::Fseek,
        Self::Rewind,
    ];

    /// The source spelling.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Random => "$random",
            Self::Arandom => "$arandom",
            Self::DistUniform => "$dist_uniform",
            Self::DistNormal => "$dist_normal",
            Self::DistExponential => "$dist_exponential",
            Self::DistPoisson => "$dist_poisson",
            Self::DistChiSquare => "$dist_chi_square",
            Self::DistT => "$dist_t",
            Self::DistErlang => "$dist_erlang",
            Self::RdistUniform => "$rdist_uniform",
            Self::RdistNormal => "$rdist_normal",
            Self::RdistExponential => "$rdist_exponential",
            Self::RdistPoisson => "$rdist_poisson",
            Self::RdistChiSquare => "$rdist_chi_square",
            Self::RdistT => "$rdist_t",
            Self::RdistErlang => "$rdist_erlang",
            Self::RealToBits => "$realtobits",
            Self::TestPlusargs => "$test$plusargs",
            Self::ValuePlusargs => "$value$plusargs",
            Self::Fopen => "$fopen",
            Self::Fscanf => "$fscanf",
            Self::Fgets => "$fgets",
            Self::Sscanf => "$sscanf",
            Self::Feof => "$feof",
            Self::Ferror => "$ferror",
            Self::Ftell => "$ftell",
            Self::Fseek => "$fseek",
            Self::Rewind => "$rewind",
            Self::JoinStrings => "string concatenation",
            Self::StringLength => "len",
            Self::Substring => "substr",
            Self::FormatString => "$sformatf",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|function| function.name() == name)
    }

    /// A random or distribution function, which takes a seed.
    pub const fn is_random(self) -> bool {
        matches!(
            self,
            Self::Random
                | Self::Arandom
                | Self::DistUniform
                | Self::DistNormal
                | Self::DistExponential
                | Self::DistPoisson
                | Self::DistChiSquare
                | Self::DistT
                | Self::DistErlang
                | Self::RdistUniform
                | Self::RdistNormal
                | Self::RdistExponential
                | Self::RdistPoisson
                | Self::RdistChiSquare
                | Self::RdistT
                | Self::RdistErlang
        )
    }

    /// A real distribution (LRM 2.4 section 9.13.2), which may end with a
    /// Monte Carlo type string.
    pub const fn is_real_distribution(self) -> bool {
        matches!(
            self,
            Self::RdistUniform
                | Self::RdistNormal
                | Self::RdistExponential
                | Self::RdistPoisson
                | Self::RdistChiSquare
                | Self::RdistT
                | Self::RdistErlang
        )
    }

    /// The type of the result.
    pub const fn result(self) -> AnalogValueType {
        match self {
            Self::JoinStrings | Self::Substring | Self::FormatString => AnalogValueType::String,
            _ if self.is_real_distribution() => AnalogValueType::Real,
            _ => AnalogValueType::Integer,
        }
    }

    /// Whether the call reaches the host's file table: it opens, reads or
    /// moves in a file, or reads a string with the host's scanner.
    pub const fn uses_file_table(self) -> bool {
        matches!(
            self,
            Self::Fopen
                | Self::Fscanf
                | Self::Fgets
                | Self::Sscanf
                | Self::Feof
                | Self::Ferror
                | Self::Ftell
                | Self::Fseek
                | Self::Rewind
        )
    }

    /// Whether the call stores a string the run read or built.
    pub const fn stores_string(self) -> bool {
        matches!(self, Self::Fgets | Self::Ferror)
            || matches!(self.result(), AnalogValueType::String)
    }

    /// Whether a source may call the function as a statement of its own,
    /// which discards the value: what it reads into its variables, or where
    /// it moves in the file, is the point of the call.
    pub const fn is_statement(self) -> bool {
        self.uses_file_table() && !matches!(self, Self::Fopen)
    }

    /// How many distribution parameters follow the seed.
    pub const fn distribution_parameters(self) -> usize {
        match self {
            Self::DistUniform
            | Self::DistNormal
            | Self::DistErlang
            | Self::RdistUniform
            | Self::RdistNormal
            | Self::RdistErlang => 2,
            Self::DistExponential
            | Self::DistPoisson
            | Self::DistChiSquare
            | Self::DistT
            | Self::RdistExponential
            | Self::RdistPoisson
            | Self::RdistChiSquare
            | Self::RdistT => 1,
            _ => 0,
        }
    }
}

/// A random call's type string (LRM 2.4 section 9.13): which stream a call
/// without a seed draws from, and how a seed is scoped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AnalogDrawScope {
    /// No type string: the instance's stream, or the seed as given.
    #[default]
    Unscoped,
    /// `"instance"`: the instance's stream, or the seed scoped to the
    /// instance.
    Instance,
    /// `"global"`: the design's stream, or the seed scoped to the design.
    Global,
}

/// The seed an instance's stream starts from: the run's seed exclusive-ored
/// with the 32-bit FNV-1a hash of the instance's hierarchical name, ASCII
/// lower-cased because SPICE names are case-insensitive, then advanced once
/// by IEEE 1364-2005 section 17.9.3's seed update. It is fixed by the run's
/// seed and the name alone, so a rerun draws the same values and reordering
/// the deck changes nothing.
pub fn instance_stream_seed(run_seed: i32, instance: &str) -> i32 {
    let mut hash = 0x811c_9dc5_u32;
    for byte in instance.bytes() {
        hash ^= u32::from(byte.to_ascii_lowercase());
        hash = hash.wrapping_mul(0x0100_0193);
    }
    let mut seed = run_seed ^ hash as i32;
    random::random(&mut seed);
    seed
}

/// Where a random call's seed lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AnalogSeed {
    /// No seed: the instance's stream, which starts from the run's seed.
    Stream,
    /// An integer variable, which is the call's first operand and first
    /// output.
    Variable,
    /// A parameter or a constant: the call's internal seed starts from it and
    /// the call updates only the internal seed (LRM 2.4 section 9.13.1).
    Internal,
}

/// One call site: what it calls and the text its literals hold.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AnalogSystemSite {
    pub function: AnalogSystemFunction,
    pub seed: AnalogSeed,
    /// A random call's type string.
    pub scope: AnalogDrawScope,
    /// `$fopen`'s name and mode, `$fscanf`'s format, `$sscanf`'s input and
    /// format, or the plusarg name or format: a string literal, or a string
    /// parameter's value, which is fixed when the module is elaborated.
    pub text: Vec<String>,
    /// The entries of `text` string variables supply instead, in order: the
    /// call's last operands hold what those variables hold when it runs.
    pub text_variables: Vec<usize>,
    /// The module's string table, by the index a string variable holds;
    /// empty for a call that neither reads nor stores a string variable.
    pub strings: Vec<String>,
    /// The types of the variables `$fscanf`, `$sscanf` and `$value$plusargs`
    /// assign, or of the values `$sformatf` formats.
    pub targets: Vec<AnalogValueType>,
    /// Where the call was written, for messages.
    pub file: String,
    /// One-based.
    pub line: u32,
}

impl AnalogSystemSite {
    /// `file:line: $name`, the way a message names the call.
    pub fn label(&self) -> String {
        format!("{}:{}: {}", self.file, self.line, self.function.name())
    }

    /// Whether the call reads or stores a string variable, so that its site
    /// carries the module's string table.
    pub fn holds_strings(&self) -> bool {
        !self.text_variables.is_empty()
            || self.targets.contains(&AnalogValueType::String)
            || self.function.stores_string()
            || matches!(self.function, AnalogSystemFunction::StringLength)
    }
}

/// Formats a `$sformatf` call's arguments the way the output tasks do.
pub type AnalogStringFormatter = fn(&[AnalogTaskArgument]) -> Result<String, String>;

/// What a call keeps between calls besides seed variables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Seeds {
    /// The instance's stream.
    stream: i32,
    /// The design's stream, as this instance has drawn it.
    global: i32,
    /// Each site's internal seed, once its first call has started it.
    internal: Vec<Option<i32>>,
}

impl Seeds {
    fn new(stream: i32, global: i32, sites: usize) -> Self {
        Self {
            stream,
            global,
            internal: vec![None; sites],
        }
    }
}

/// What a type string exclusive-ors into a seed: the seeds the instance's and
/// the design's streams start from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ScopeKeys {
    instance: i32,
    global: i32,
}

impl ScopeKeys {
    fn key(self, scope: AnalogDrawScope) -> i32 {
        match scope {
            AnalogDrawScope::Unscoped => 0,
            AnalogDrawScope::Instance => self.instance,
            AnalogDrawScope::Global => self.global,
        }
    }
}

/// An observation pass's private state: the accepted seeds and, once a call
/// needs them, the accepted files.
#[derive(Debug, Clone)]
struct Observation {
    seeds: Seeds,
    files: Option<Box<dyn AnalogFileTable>>,
}

/// One instance's system-function state. See the module documentation.
#[derive(Debug, Clone)]
pub struct AnalogSystemState {
    sites: Arc<[AnalogSystemSite]>,
    /// The host's answer for each plusarg site: `Some` when a plusarg
    /// matched, with the converted value for `$value$plusargs`.
    plusargs: Arc<[Option<f64>]>,
    keys: ScopeKeys,
    initial: Seeds,
    accepted: Seeds,
    candidate: Seeds,
    observation: Option<Observation>,
    /// The outputs of the latest call, which the assignments after it read.
    output_site: Option<u32>,
    outputs: Vec<Option<f64>>,
    strings: AnalogStrings,
    formatter: AnalogStringFormatter,
}

/// The checkpoint image's version.
const CHECKPOINT_VERSION: u64 = 3;

impl AnalogSystemState {
    pub fn new(sites: Arc<[AnalogSystemSite]>, formatter: AnalogStringFormatter) -> Self {
        let seeds = Seeds::new(0, 0, sites.len());
        // Every site that holds strings carries the same table.
        let strings: Arc<[String]> = sites
            .iter()
            .find(|site| !site.strings.is_empty())
            .map_or_else(|| Arc::from([]), |site| site.strings.as_slice().into());
        Self {
            strings: AnalogStrings::new(strings),
            formatter,
            plusargs: vec![None; sites.len()].into(),
            keys: ScopeKeys::default(),
            sites,
            initial: seeds.clone(),
            accepted: seeds.clone(),
            candidate: seeds,
            observation: None,
            output_site: None,
            outputs: Vec::new(),
        }
    }

    pub fn sites(&self) -> &[AnalogSystemSite] {
        &self.sites
    }

    /// The index of `text`, which the instance knows before it runs, such as
    /// its own name, so that the same text read from a file equals it. `None`
    /// when no call of the module holds strings.
    pub fn hold_string(&self, text: &str) -> Option<f64> {
        self.sites
            .iter()
            .any(AnalogSystemSite::holds_strings)
            .then(|| self.strings.index(text))
    }

    /// The text a string variable holding `index` names.
    pub fn string(&self, index: f64) -> Option<Arc<str>> {
        self.strings.text(index)
    }

    /// The seeds the streams start from (see the module documentation): the
    /// instance's, from [`instance_stream_seed`], and the design's, the run's
    /// seed itself, as the digital kernel's `$random` starts from it.
    pub fn set_stream_seeds(&mut self, instance: i32, global: i32) {
        self.keys = ScopeKeys { instance, global };
        for seeds in [&mut self.initial, &mut self.accepted, &mut self.candidate] {
            seeds.stream = instance;
            seeds.global = global;
        }
    }

    /// The host's plusarg answers, one per site (`None` for a site that is not
    /// a plusarg query or that no plusarg matched).
    pub fn set_plusargs(&mut self, resolved: Vec<Option<f64>>) -> Result<(), String> {
        if resolved.len() != self.sites.len() {
            return Err(format!(
                "{} plusarg answers for {} system-function sites",
                resolved.len(),
                self.sites.len()
            ));
        }
        self.plusargs = resolved.into();
        Ok(())
    }

    /// An evaluation begins from the accepted state.
    pub fn begin_evaluation(&mut self) {
        self.candidate.clone_from(&self.accepted);
        self.observation = None;
        self.output_site = None;
    }

    /// An observation begins: it runs on a copy of the accepted state and
    /// leaves the candidate alone.
    pub fn begin_observation(&mut self) {
        self.observation = Some(Observation {
            seeds: self.accepted.clone(),
            files: None,
        });
        self.output_site = None;
    }

    /// The point is accepted.
    pub fn accept(&mut self) {
        self.accepted.clone_from(&self.candidate);
        self.observation = None;
    }

    /// The candidate is thrown away.
    pub fn discard(&mut self) {
        self.candidate.clone_from(&self.accepted);
        self.observation = None;
    }

    /// The analysis starts over from the instance's first state.
    pub fn reset_analysis(&mut self) {
        self.accepted.clone_from(&self.initial);
        self.candidate.clone_from(&self.initial);
        self.observation = None;
        self.output_site = None;
    }

    /// Call `site` with its numeric operands. `files` is the instance's open
    /// file table, when the host gave it one.
    pub fn call(
        &mut self,
        files: Option<&mut Box<dyn AnalogFileTable>>,
        site: u32,
        operands: &[f64],
    ) -> Result<f64, String> {
        let index = site as usize;
        let sites = Arc::clone(&self.sites);
        let Some(call) = sites.get(index) else {
            return Err(format!("system-function site {site} is not in the model"));
        };
        self.outputs.clear();
        self.output_site = Some(site);
        let operand = |position: usize| -> Result<f64, String> {
            operands
                .get(position)
                .copied()
                .ok_or_else(|| format!("{} is missing operand {position}", call.label()))
        };
        let function = call.function;
        if function.is_random() {
            return self.draw(index, call, operands);
        }
        match function {
            AnalogSystemFunction::RealToBits => {
                let bits = operand(0)?.to_bits() as u32;
                Ok(f64::from(bits as i32))
            }
            AnalogSystemFunction::TestPlusargs => {
                Ok(if self.plusargs.get(index).copied().flatten().is_some() {
                    1.0
                } else {
                    0.0
                })
            }
            AnalogSystemFunction::ValuePlusargs => {
                let value = self.plusargs.get(index).copied().flatten();
                self.outputs.push(value);
                Ok(if value.is_some() { 1.0 } else { 0.0 })
            }
            AnalogSystemFunction::Fopen => {
                let name = self.text(call, 0, operands)?;
                let Some(table) = self.files(files) else {
                    return Ok(0.0);
                };
                let mode = call.text.get(1).map(String::as_str);
                Ok(match table.open(&name, mode) {
                    AnalogFileOpen::Opened(descriptor) => f64::from(descriptor as i32),
                    AnalogFileOpen::Failed(_) => 0.0,
                })
            }
            AnalogSystemFunction::Fscanf => {
                let descriptor = integer(operand(0)?) as u32;
                let format = self.text(call, 0, operands)?;
                let scan = self
                    .files(files)
                    .map(|table| table.scan(descriptor, &format, &call.targets));
                Ok(self.scanned(call, scan))
            }
            AnalogSystemFunction::Sscanf => {
                let input = self.text(call, 0, operands)?;
                let format = self.text(call, 1, operands)?;
                let scan = self
                    .files(files)
                    .map(|table| table.scan_text(&input, &format, &call.targets));
                Ok(self.scanned(call, scan))
            }
            AnalogSystemFunction::Fgets => {
                let descriptor = integer(operand(0)?) as u32;
                let line = self
                    .files(files)
                    .map(|table| table.read_line(descriptor))
                    .unwrap_or_default();
                // Nothing read leaves the variable as it was.
                self.outputs
                    .push((!line.is_empty()).then(|| self.strings.index(&line)));
                Ok(line.chars().count() as f64)
            }
            AnalogSystemFunction::Feof => {
                let descriptor = integer(operand(0)?) as u32;
                Ok(self
                    .files(files)
                    .map_or(-1.0, |table| f64::from(table.end_of_file(descriptor))))
            }
            AnalogSystemFunction::Ferror => {
                let descriptor = integer(operand(0)?) as u32;
                let (code, message) = self
                    .files(files)
                    .map_or_else(Default::default, |table| table.last_error(descriptor));
                self.outputs.push(Some(self.strings.index(&message)));
                Ok(f64::from(code))
            }
            AnalogSystemFunction::Ftell => {
                let descriptor = integer(operand(0)?) as u32;
                Ok(self
                    .files(files)
                    .map_or(-1.0, |table| f64::from(table.tell(descriptor))))
            }
            AnalogSystemFunction::Fseek | AnalogSystemFunction::Rewind => {
                let descriptor = integer(operand(0)?) as u32;
                let (offset, whence) = if function == AnalogSystemFunction::Rewind {
                    (0, 0)
                } else {
                    (integer(operand(1)?), integer(operand(2)?))
                };
                Ok(self.files(files).map_or(-1.0, |table| {
                    f64::from(table.seek(descriptor, offset, whence))
                }))
            }
            AnalogSystemFunction::JoinStrings => {
                let mut joined = String::new();
                for part in operands.chunks_exact(2) {
                    let text = self.held(call, part[0])?;
                    let count = integer(part[1]).max(0) as usize;
                    if text.is_empty() {
                        continue;
                    }
                    text.len()
                        .checked_mul(count)
                        .and_then(|bytes| joined.try_reserve(bytes).ok())
                        .ok_or_else(|| {
                            format!(
                                "{} is longer than this computer's memory holds",
                                call.label()
                            )
                        })?;
                    joined.extend(std::iter::repeat_n(&*text, count));
                }
                Ok(self.strings.index(&joined))
            }
            AnalogSystemFunction::StringLength => {
                Ok(self.held(call, operand(0)?)?.chars().count() as f64)
            }
            AnalogSystemFunction::Substring => {
                let text = self.held(call, operand(0)?)?;
                let (first, last) = (integer(operand(1)?), integer(operand(2)?));
                let part = substring(&text, f64::from(first), f64::from(last));
                Ok(self.strings.index(&part))
            }
            AnalogSystemFunction::FormatString => {
                let mut arguments = Vec::with_capacity(call.targets.len());
                for (position, kind) in call.targets.iter().enumerate() {
                    let value = operand(position)?;
                    arguments.push(match kind {
                        AnalogValueType::Integer => {
                            AnalogTaskArgument::Integer(i64::from(integer(value)))
                        }
                        AnalogValueType::Real => AnalogTaskArgument::Real(value),
                        AnalogValueType::String => {
                            AnalogTaskArgument::String(self.held(call, value)?.to_string())
                        }
                    });
                }
                let text = (self.formatter)(&arguments)
                    .map_err(|message| format!("{}: {message}", call.label()))?;
                Ok(self.strings.index(&text))
            }
            _ => unreachable!("every function other than a random one is matched"),
        }
    }

    /// Entry `slot` of `call`'s text: the string written there, or the one
    /// the string variable there holds.
    fn text(
        &self,
        call: &AnalogSystemSite,
        slot: usize,
        operands: &[f64],
    ) -> Result<Arc<str>, String> {
        let variables = &call.text_variables;
        let Some(position) = variables.iter().position(|variable| *variable == slot) else {
            return Ok(call.text.get(slot).map_or("", String::as_str).into());
        };
        let index = operands
            .len()
            .checked_sub(variables.len())
            .and_then(|first| operands.get(first + position))
            .ok_or_else(|| format!("{} has no string operand", call.label()))?;
        self.held(call, *index)
    }

    /// The text a string variable `call` reads holds.
    fn held(&self, call: &AnalogSystemSite, index: f64) -> Result<Arc<str>, String> {
        self.strings.text(index).ok_or_else(|| {
            format!(
                "{} reads string {index}, which the module never holds",
                call.label()
            )
        })
    }

    /// The outputs and the value of a `$fscanf` or `$sscanf`; without a host
    /// to scan, the input is at its end.
    fn scanned(&mut self, call: &AnalogSystemSite, scan: Option<AnalogScan>) -> f64 {
        let scan = scan.unwrap_or(AnalogScan {
            count: -1,
            values: Vec::new(),
        });
        let strings = &self.strings;
        self.outputs.extend(scan.values.iter().map(|value| {
            Some(match value {
                AnalogScanValue::Integer(value) => f64::from(*value),
                AnalogScanValue::Real(value) => *value,
                AnalogScanValue::String(text) => strings.index(text),
            })
        }));
        self.outputs.resize(call.targets.len(), None);
        f64::from(scan.count)
    }

    /// Output `index` of the latest call at `site`, or `fallback` (the
    /// target's own value) when the call did not assign it.
    pub fn output(&self, site: u32, index: usize, fallback: f64) -> f64 {
        self.assigned_output(site, index).unwrap_or(fallback)
    }

    /// Output `index` of the latest call at `site`, when it assigned one.
    pub fn assigned_output(&self, site: u32, index: usize) -> Option<f64> {
        if self.output_site != Some(site) {
            return None;
        }
        self.outputs.get(index).copied().flatten()
    }

    /// The table a call reads: the candidate, or an observation's copy of the
    /// accepted one.
    fn files<'a>(
        &'a mut self,
        files: Option<&'a mut Box<dyn AnalogFileTable>>,
    ) -> Option<&'a mut Box<dyn AnalogFileTable>> {
        match &mut self.observation {
            None => files,
            Some(observation) => {
                if observation.files.is_none() {
                    let mut copy = files?.clone_table();
                    copy.begin_evaluation();
                    observation.files = Some(copy);
                }
                observation.files.as_mut()
            }
        }
    }

    fn draw(
        &mut self,
        index: usize,
        call: &AnalogSystemSite,
        operands: &[f64],
    ) -> Result<f64, String> {
        let function = call.function;
        let key = self.keys.key(call.scope);
        let global = call.scope == AnalogDrawScope::Global;
        let seeds = match &mut self.observation {
            Some(observation) => &mut observation.seeds,
            None => &mut self.candidate,
        };
        let (mut seed, parameters) = match call.seed {
            AnalogSeed::Stream if global => (seeds.global, operands),
            AnalogSeed::Stream => (seeds.stream, operands),
            AnalogSeed::Variable => {
                let Some((&seed, parameters)) = operands.split_first() else {
                    return Err(format!("{} has no seed operand", call.label()));
                };
                (integer(seed) ^ key, parameters)
            }
            AnalogSeed::Internal => {
                let Some((&start, parameters)) = operands.split_first() else {
                    return Err(format!("{} has no seed operand", call.label()));
                };
                let internal = seeds.internal.get(index).copied().flatten();
                (internal.unwrap_or_else(|| integer(start)) ^ key, parameters)
            }
        };
        if parameters.len() != function.distribution_parameters() {
            return Err(format!(
                "{} takes {} distribution parameters, not {}",
                call.label(),
                function.distribution_parameters(),
                parameters.len()
            ));
        }
        let real = |position: usize| parameters[position];
        let whole = |position: usize| integer(parameters[position]);
        let integer_draw = |outcome: random::Distribution| match outcome {
            random::Distribution::Value(value) => Ok(f64::from(value)),
            random::Distribution::Invalid(message) => Err(message),
        };
        let value = match function {
            AnalogSystemFunction::Random | AnalogSystemFunction::Arandom => {
                Ok(f64::from(random::random(&mut seed)))
            }
            AnalogSystemFunction::DistUniform => Ok(f64::from(random::dist_uniform(
                &mut seed,
                whole(0),
                whole(1),
            ))),
            AnalogSystemFunction::DistNormal => {
                integer_draw(random::dist_normal(&mut seed, whole(0), whole(1)))
            }
            AnalogSystemFunction::DistExponential => {
                integer_draw(random::dist_exponential(&mut seed, whole(0)))
            }
            AnalogSystemFunction::DistPoisson => {
                integer_draw(random::dist_poisson(&mut seed, whole(0)))
            }
            AnalogSystemFunction::DistChiSquare => {
                integer_draw(random::dist_chi_square(&mut seed, whole(0)))
            }
            AnalogSystemFunction::DistT => integer_draw(random::dist_t(&mut seed, whole(0))),
            AnalogSystemFunction::DistErlang => {
                integer_draw(random::dist_erlang(&mut seed, whole(0), whole(1)))
            }
            AnalogSystemFunction::RdistUniform => {
                Ok(random::rdist_uniform(&mut seed, real(0), real(1)))
            }
            AnalogSystemFunction::RdistNormal => {
                Ok(random::rdist_normal(&mut seed, real(0), real(1)))
            }
            AnalogSystemFunction::RdistExponential => random::rdist_exponential(&mut seed, real(0)),
            AnalogSystemFunction::RdistPoisson => random::rdist_poisson(&mut seed, real(0)),
            AnalogSystemFunction::RdistChiSquare => random::rdist_chi_square(&mut seed, real(0)),
            AnalogSystemFunction::RdistT => random::rdist_t(&mut seed, real(0)),
            AnalogSystemFunction::RdistErlang => random::rdist_erlang(&mut seed, real(0), real(1)),
            _ => unreachable!("draw is called for random functions"),
        }
        .map_err(|message| format!("{}: {message}", call.label()))?;
        match call.seed {
            AnalogSeed::Stream if global => seeds.global = seed,
            AnalogSeed::Stream => seeds.stream = seed,
            AnalogSeed::Variable => self.outputs.push(Some(f64::from(seed ^ key))),
            AnalogSeed::Internal => {
                if let Some(slot) = seeds.internal.get_mut(index) {
                    *slot = Some(seed ^ key);
                }
            }
        }
        Ok(value)
    }

    /// The accepted state, for a checkpoint: the two streams, each started
    /// internal seed and the strings the run read.
    pub fn checkpoint_words(&self) -> Vec<u64> {
        let mut words = vec![
            CHECKPOINT_VERSION,
            u64::from(self.accepted.stream as u32),
            u64::from(self.accepted.global as u32),
            self.accepted.internal.len() as u64,
        ];
        for seed in &self.accepted.internal {
            words.push(match seed {
                Some(seed) => (1 << 32) | u64::from(*seed as u32),
                None => 0,
            });
        }
        self.strings.append_words(&mut words);
        words
    }

    /// Reopen a checkpoint's accepted state; the candidate restarts from it.
    pub fn restore_checkpoint_words(&mut self, words: &[u64]) -> Result<(), String> {
        let [version, stream, global, count, rest @ ..] = words else {
            return Err("system-function checkpoint is truncated".into());
        };
        if *version != CHECKPOINT_VERSION {
            return Err(format!(
                "system-function checkpoint version {version} is not {CHECKPOINT_VERSION}"
            ));
        }
        let Some((internal, strings)) = rest
            .split_at_checked(self.sites.len())
            .filter(|_| *count == self.sites.len() as u64)
        else {
            return Err(format!(
                "system-function checkpoint has {count} sites for a model with {}",
                self.sites.len()
            ));
        };
        let mut seeds = Seeds::new(
            *stream as u32 as i32,
            *global as u32 as i32,
            self.sites.len(),
        );
        for (slot, &word) in seeds.internal.iter_mut().zip(internal) {
            *slot = match word >> 32 {
                0 => None,
                1 => Some(word as u32 as i32),
                _ => return Err("system-function checkpoint seed is malformed".into()),
            };
        }
        self.strings = self.strings.restored(strings)?;
        self.accepted = seeds.clone();
        self.candidate = seeds;
        self.observation = None;
        self.output_site = None;
        Ok(())
    }
}

/// Verilog's real-to-integer conversion: round half away from zero.
fn integer(value: f64) -> i32 {
    if value.is_finite() {
        value.round() as i32
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(function: AnalogSystemFunction, seed: AnalogSeed) -> AnalogSystemSite {
        AnalogSystemSite {
            function,
            seed,
            scope: AnalogDrawScope::Unscoped,
            text: Vec::new(),
            text_variables: Vec::new(),
            strings: Vec::new(),
            targets: Vec::new(),
            file: "t.va".into(),
            line: 1,
        }
    }

    fn fresh(sites: Arc<[AnalogSystemSite]>) -> AnalogSystemState {
        AnalogSystemState::new(sites, |_| Ok(String::new()))
    }

    #[test]
    fn a_seed_variable_draws_the_ieee_stream_and_returns_its_new_seed() {
        let mut state =
            fresh(vec![site(AnalogSystemFunction::Random, AnalogSeed::Variable)].into());
        state.begin_evaluation();
        let mut seed = 42;
        let expected = random::random(&mut seed);
        assert_eq!(state.call(None, 0, &[42.0]), Ok(f64::from(expected)));
        assert_eq!(state.output(0, 0, 0.0), f64::from(seed));
    }

    #[test]
    fn an_internal_seed_advances_per_call_and_a_rejected_point_leaves_no_draw() {
        let mut state = fresh(
            vec![site(
                AnalogSystemFunction::RdistNormal,
                AnalogSeed::Internal,
            )]
            .into(),
        );
        let mut seed = 7;
        let first = random::rdist_normal(&mut seed, 0.0, 1.0);
        let second = random::rdist_normal(&mut seed, 0.0, 1.0);
        state.begin_evaluation();
        assert_eq!(state.call(None, 0, &[7.0, 0.0, 1.0]), Ok(first));
        // Newton evaluates the point again: same draw.
        state.begin_evaluation();
        assert_eq!(state.call(None, 0, &[7.0, 0.0, 1.0]), Ok(first));
        state.accept();
        state.begin_evaluation();
        assert_eq!(state.call(None, 0, &[7.0, 0.0, 1.0]), Ok(second));
        // Rejected: the next point draws the second value again.
        state.discard();
        state.begin_evaluation();
        assert_eq!(state.call(None, 0, &[7.0, 0.0, 1.0]), Ok(second));
        // An observation sees the evaluation's value and changes nothing.
        state.begin_observation();
        assert_eq!(state.call(None, 0, &[7.0, 0.0, 1.0]), Ok(second));
        state.begin_observation();
        assert_eq!(state.call(None, 0, &[7.0, 0.0, 1.0]), Ok(second));
    }

    #[test]
    fn the_stream_restores_from_a_checkpoint() {
        let sites: Arc<[AnalogSystemSite]> = vec![
            site(AnalogSystemFunction::Random, AnalogSeed::Stream),
            site(AnalogSystemFunction::Arandom, AnalogSeed::Internal),
        ]
        .into();
        let mut state = fresh(Arc::clone(&sites));
        state.set_stream_seeds(instance_stream_seed(5, "xa"), 5);
        state.begin_evaluation();
        state.call(None, 0, &[]).unwrap();
        state.call(None, 1, &[3.0]).unwrap();
        state.accept();
        let words = state.checkpoint_words();
        state.begin_evaluation();
        let next = (state.call(None, 0, &[]), state.call(None, 1, &[3.0]));
        let mut restored = fresh(sites);
        restored.restore_checkpoint_words(&words).unwrap();
        restored.begin_evaluation();
        assert_eq!(
            (restored.call(None, 0, &[]), restored.call(None, 1, &[3.0])),
            next
        );
    }

    /// Two instances draw different streams, each fixed by the run's seed and
    /// the instance's name; `"global"` draws the design's stream, the same in
    /// both, and scopes a seed to the design, where `"instance"` scopes it to
    /// the instance.
    #[test]
    fn streams_are_per_instance_and_a_global_type_string_shares_the_designs() {
        let scoped = |function, seed, scope| AnalogSystemSite {
            scope,
            ..site(function, seed)
        };
        let sites: Arc<[AnalogSystemSite]> = vec![
            site(AnalogSystemFunction::Random, AnalogSeed::Stream),
            scoped(
                AnalogSystemFunction::Arandom,
                AnalogSeed::Stream,
                AnalogDrawScope::Global,
            ),
            scoped(
                AnalogSystemFunction::RdistNormal,
                AnalogSeed::Internal,
                AnalogDrawScope::Global,
            ),
            scoped(
                AnalogSystemFunction::RdistNormal,
                AnalogSeed::Internal,
                AnalogDrawScope::Instance,
            ),
        ]
        .into();
        let draws = |name: &str| {
            let mut state = fresh(Arc::clone(&sites));
            state.set_stream_seeds(instance_stream_seed(3, name), 3);
            (0..3)
                .map(|_| {
                    state.begin_evaluation();
                    let drawn = [
                        state.call(None, 0, &[]).unwrap(),
                        state.call(None, 1, &[]).unwrap(),
                        state.call(None, 2, &[7.0, 0.0, 1.0]).unwrap(),
                        state.call(None, 3, &[7.0, 0.0, 1.0]).unwrap(),
                    ];
                    state.accept();
                    drawn
                })
                .collect::<Vec<_>>()
        };
        let (a, b) = (draws("xa"), draws("XB"));
        assert_eq!(draws("xa"), a, "a rerun draws the same values");
        assert_eq!(draws("XA"), a, "names are case-insensitive");
        for (a, b) in a.iter().zip(&b) {
            assert_ne!(a[0], b[0], "each instance has its own stream");
            assert_eq!(a[1], b[1], "\"global\" is the design's stream");
            assert_eq!(a[2], b[2], "a \"global\" seed is the design's");
            assert_ne!(a[3], b[3], "an \"instance\" seed is the instance's");
        }
        // The design's stream starts from the run's seed, as the digital
        // kernel's `$random` does.
        let mut seed = 3;
        assert_eq!(a[0][1], f64::from(random::random(&mut seed)));
    }

    #[test]
    fn a_distribution_parameter_outside_its_domain_is_an_error_naming_the_call() {
        let mut state = fresh(
            vec![site(
                AnalogSystemFunction::RdistExponential,
                AnalogSeed::Internal,
            )]
            .into(),
        );
        state.begin_evaluation();
        let error = state.call(None, 0, &[1.0, -1.0]).unwrap_err();
        assert!(error.starts_with("t.va:1: $rdist_exponential:"), "{error}");
    }

    #[test]
    fn realtobits_keeps_the_low_word_as_icarus_assigns_it_to_an_integer() {
        let mut state =
            fresh(vec![site(AnalogSystemFunction::RealToBits, AnalogSeed::Stream)].into());
        state.begin_evaluation();
        // Icarus 12: `j = $realtobits(-2.75e-3)` displays 34359738.
        assert_eq!(state.call(None, 0, &[-2.75e-3]), Ok(34_359_738.0));
        assert_eq!(state.call(None, 0, &[1.5]), Ok(0.0));
    }
}
