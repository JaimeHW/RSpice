//! The value-returning system functions of analog code: the random and
//! distribution functions (LRM 2.4 section 9.13, IEEE 1364-2005 section
//! 17.9), `$realtobits` (section 17.8), the plusarg queries (section 17.10),
//! `$fopen` and the functions that read a file or a string (LRM 2.4 section
//! 9.5), `$simprobe` (section 9.16), and the operations on strings only the
//! run knows.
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
//! the simulator pick the seed). Each instance has its own, one a module
//! places inside itself included, started by [`instance_stream_seed`] from the
//! run's seed and the instance's hierarchical name, so two instances of a
//! module draw different values, and the values depend on neither the order
//! the deck lists the instances in nor the order they are evaluated in. A
//! `"global"` type string draws from the
//! design's stream instead, which starts from the run's seed itself in every
//! instance, so every instance sees the same value at the same draw;
//! `"instance"` draws from the instance's stream. A type string on a call
//! with a seed scopes the seed the same way: the call draws the section
//! 17.9.3 sequence that starts from the seed exclusive-ored with the
//! instance's stream seed (`"instance"`) or with the run's seed
//! (`"global"`), and the seed it leaves is that sequence's next seed,
//! exclusive-ored back.

use std::collections::HashMap;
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
    /// `$simprobe`: a value another instance reports, as the host set it.
    Simprobe,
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
    pub const ALL: [Self; 29] = [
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
        Self::Simprobe,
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
            Self::Simprobe => "$simprobe",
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
            Self::Simprobe => AnalogValueType::Real,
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

/// A quantity a `$simprobe` call may ask for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AnalogProbe {
    /// The instance's name, as the call gives it.
    pub instance: String,
    pub quantity: String,
}

/// One call site: what it calls and the text its literals hold.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AnalogSystemSite {
    pub function: AnalogSystemFunction,
    pub seed: AnalogSeed,
    /// A random call's type string.
    pub scope: AnalogDrawScope,
    /// The path of the module that makes the call below the instance the deck
    /// places, such as `.stage.amp`; empty for a call of that instance itself.
    pub instance: String,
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
    /// assign, or of the values `$sformatf` formats; one entry for a
    /// `$simprobe` with a default, whose result then says whether the probe
    /// was found.
    pub targets: Vec<AnalogValueType>,
    /// Everything a `$simprobe` can ask for: one entry for each pair of texts
    /// its two arguments can hold.
    pub probes: Vec<AnalogProbe>,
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

/// Formats a `$sformatf` call's arguments the way the output tasks do, given
/// the full name of the module that makes the call.
pub type AnalogStringFormatter = fn(&[AnalogTaskArgument], &str) -> Result<String, String>;

/// The streams one module occurrence draws from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Streams {
    /// The instance's own.
    instance: i32,
    /// The design's, as this instance has drawn it.
    global: i32,
}

/// What a call keeps between calls besides seed variables.
#[derive(Debug, Default, PartialEq, Eq)]
struct Seeds {
    /// Each module occurrence's streams.
    streams: Vec<Streams>,
    /// Each site's internal seed, once its first call has started it.
    internal: Vec<Option<i32>>,
}

impl Clone for Seeds {
    fn clone(&self) -> Self {
        Self {
            streams: self.streams.clone(),
            internal: self.internal.clone(),
        }
    }

    /// Every evaluation starts with one, so it keeps the storage it has.
    fn clone_from(&mut self, source: &Self) {
        self.streams.clone_from(&source.streams);
        self.internal.clone_from(&source.internal);
    }
}

/// What a type string exclusive-ors into a seed: the seed the instance's or
/// the design's stream starts from.
fn scope_key(start: Streams, scope: AnalogDrawScope) -> i32 {
    match scope {
        AnalogDrawScope::Unscoped => 0,
        AnalogDrawScope::Instance => start.instance,
        AnalogDrawScope::Global => start.global,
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
    /// The module occurrence each site belongs to, by its position in
    /// [`Self::instances`].
    owners: Arc<[usize]>,
    /// The full name of every module occurrence that makes a call: the
    /// instance's own and its path below it ([`AnalogSystemSite::instance`]).
    instances: Arc<[String]>,
    /// The host's answer for each plusarg site: `Some` when a plusarg
    /// matched, with the converted value for `$value$plusargs`.
    plusargs: Arc<[Option<f64>]>,
    initial: Seeds,
    accepted: Seeds,
    candidate: Seeds,
    observation: Option<Observation>,
    /// The outputs of the latest call, which the assignments after it read.
    output_site: Option<u32>,
    outputs: Vec<Option<f64>>,
    strings: AnalogStrings,
    formatter: AnalogStringFormatter,
    /// What each probe of each `$simprobe` last read, call after call; `None`
    /// for one that names nothing in the circuit.
    probed: Vec<Option<f64>>,
}

/// The checkpoint image's version.
const CHECKPOINT_VERSION: u64 = 5;

impl AnalogSystemState {
    /// The state of the instance the deck names `name`.
    pub fn new(
        sites: Arc<[AnalogSystemSite]>,
        name: &str,
        formatter: AnalogStringFormatter,
    ) -> Self {
        let mut positions = HashMap::new();
        let mut instances: Vec<String> = Vec::new();
        let mut tables: Vec<Vec<String>> = Vec::new();
        let mut owners = Vec::with_capacity(sites.len());
        for site in sites.iter() {
            let owner = *positions.entry(site.instance.as_str()).or_insert_with(|| {
                instances.push(format!("{name}{}", site.instance));
                tables.push(Vec::new());
                instances.len() - 1
            });
            owners.push(owner);
            // Every site of one occurrence that holds strings carries the same
            // table.
            if tables[owner].is_empty() {
                tables[owner].clone_from(&site.strings);
            }
        }
        let seeds = Seeds {
            streams: vec![Streams::default(); instances.len()],
            internal: vec![None; sites.len()],
        };
        Self {
            strings: AnalogStrings::new(tables),
            formatter,
            plusargs: vec![None; sites.len()].into(),
            owners: owners.into(),
            instances: instances.into(),
            probed: vec![None; sites.iter().map(|site| site.probes.len()).sum()],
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

    /// The index of `text`, which the instance knows before it runs and its
    /// string table does not hold, such as its own name, so that the same text
    /// read from a file equals it. `None` when no call holds strings.
    pub fn hold_string(&self, text: &str) -> Option<f64> {
        self.sites
            .iter()
            .any(AnalogSystemSite::holds_strings)
            .then(|| self.strings.read_index(text))
    }

    /// The text only the run knows that a string variable holding `index`
    /// names.
    pub fn string(&self, index: f64) -> Option<Arc<str>> {
        self.strings.read_text(index)
    }

    /// Start the streams (see the module documentation) of the instance and of
    /// the modules inside it: each one's own from [`instance_stream_seed`], and
    /// the design's from the run's seed itself, as the digital kernel's
    /// `$random` starts from it.
    pub fn set_stream_seeds(&mut self, run_seed: i32) {
        self.initial.streams = self
            .instances
            .iter()
            .map(|instance| Streams {
                instance: instance_stream_seed(run_seed, instance),
                global: run_seed,
            })
            .collect();
        self.accepted.streams.clone_from(&self.initial.streams);
        self.candidate.streams.clone_from(&self.initial.streams);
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

    /// Every quantity a `$simprobe` can ask for, with the call that asks. The
    /// position in this list is the probe's number.
    pub fn probes(&self) -> impl Iterator<Item = (&AnalogSystemSite, &AnalogProbe)> {
        self.sites
            .iter()
            .flat_map(|site| site.probes.iter().map(move |probe| (site, probe)))
    }

    /// Set what probe `number` reads: the value at the last accepted point.
    pub fn set_probed(&mut self, number: usize, value: f64) {
        self.probed[number] = Some(value);
    }

    /// What probe `number` reads, if it names something in the circuit.
    pub fn probed(&self, number: usize) -> Option<f64> {
        self.probed.get(number).copied().flatten()
    }

    /// The value of the `$simprobe` at `site`.
    fn probe(&mut self, site: usize, operands: &[f64]) -> Result<f64, String> {
        let sites = Arc::clone(&self.sites);
        let call = &sites[site];
        let position = if call.text_variables.is_empty() {
            Some(0)
        } else {
            let instance = self.text(site, 0, operands)?;
            let quantity = self.text(site, 1, operands)?;
            call.probes
                .iter()
                .position(|probe| *probe.instance == *instance && *probe.quantity == *quantity)
        };
        let first: usize = sites[..site].iter().map(|site| site.probes.len()).sum();
        let value = position.and_then(|position| self.probed(first + position));
        if !call.targets.is_empty() {
            self.outputs.push(value);
            return Ok(f64::from(u8::from(value.is_some())));
        }
        if let Some(value) = value {
            return Ok(value);
        }
        Err(format!(
            "{} finds no \"{}\" of an instance \"{}\", and the call gives no default value",
            call.label(),
            self.text(site, 1, operands)?,
            self.text(site, 0, operands)?,
        ))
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
        for value in self.probed.iter_mut().flatten() {
            *value = 0.0;
        }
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
        let owner = self.owners[index];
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
                let name = self.text(index, 0, operands)?;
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
                let format = self.text(index, 0, operands)?;
                let scope = self.instances[owner].clone();
                let scan = self
                    .files(files)
                    .map(|table| table.scan(&scope, descriptor, &format, &call.targets));
                Ok(self.scanned(index, scan))
            }
            AnalogSystemFunction::Sscanf => {
                let input = self.text(index, 0, operands)?;
                let format = self.text(index, 1, operands)?;
                let scope = self.instances[owner].clone();
                let scan = self
                    .files(files)
                    .map(|table| table.scan_text(&scope, &input, &format, &call.targets));
                Ok(self.scanned(index, scan))
            }
            AnalogSystemFunction::Fgets => {
                let descriptor = integer(operand(0)?) as u32;
                let line = self
                    .files(files)
                    .map(|table| table.read_line(descriptor))
                    .unwrap_or_default();
                // Nothing read leaves the variable as it was.
                self.outputs
                    .push((!line.is_empty()).then(|| self.strings.index(owner, &line)));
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
                self.outputs.push(Some(self.strings.index(owner, &message)));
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
                    let text = self.held(index, part[0])?;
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
                Ok(self.strings.index(owner, &joined))
            }
            AnalogSystemFunction::Simprobe => self.probe(index, operands),
            AnalogSystemFunction::StringLength => {
                Ok(self.held(index, operand(0)?)?.chars().count() as f64)
            }
            AnalogSystemFunction::Substring => {
                let text = self.held(index, operand(0)?)?;
                let (first, last) = (integer(operand(1)?), integer(operand(2)?));
                let part = substring(&text, f64::from(first), f64::from(last));
                Ok(self.strings.index(owner, &part))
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
                            AnalogTaskArgument::String(self.held(index, value)?.to_string())
                        }
                    });
                }
                let text = (self.formatter)(&arguments, &self.instances[owner])
                    .map_err(|message| format!("{}: {message}", call.label()))?;
                Ok(self.strings.index(owner, &text))
            }
            _ => unreachable!("every function other than a random one is matched"),
        }
    }

    /// Entry `slot` of the text of the call at `site`: the string written
    /// there, or the one the string variable there holds.
    fn text(&self, site: usize, slot: usize, operands: &[f64]) -> Result<Arc<str>, String> {
        let call = &self.sites[site];
        let variables = &call.text_variables;
        let Some(position) = variables.iter().position(|variable| *variable == slot) else {
            return Ok(call.text.get(slot).map_or("", String::as_str).into());
        };
        let index = operands
            .len()
            .checked_sub(variables.len())
            .and_then(|first| operands.get(first + position))
            .ok_or_else(|| format!("{} has no string operand", call.label()))?;
        self.held(site, *index)
    }

    /// The text of a string variable the call at `site` reads, which holds
    /// `index`.
    fn held(&self, site: usize, index: f64) -> Result<Arc<str>, String> {
        self.strings.text(self.owners[site], index).ok_or_else(|| {
            format!(
                "{} reads string {index}, which the module never holds",
                self.sites[site].label()
            )
        })
    }

    /// The outputs and the value of the `$fscanf` or `$sscanf` at `site`;
    /// without a host to scan, the input is at its end.
    fn scanned(&mut self, site: usize, scan: Option<AnalogScan>) -> f64 {
        let scan = scan.unwrap_or(AnalogScan {
            count: -1,
            values: Vec::new(),
        });
        let (strings, owner) = (&self.strings, self.owners[site]);
        self.outputs.extend(scan.values.iter().map(|value| {
            Some(match value {
                AnalogScanValue::Integer(value) => f64::from(*value),
                AnalogScanValue::Real(value) => *value,
                AnalogScanValue::String(text) => strings.index(owner, text),
            })
        }));
        self.outputs.resize(self.sites[site].targets.len(), None);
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
        let owner = self.owners[index];
        let key = scope_key(self.initial.streams[owner], call.scope);
        let global = call.scope == AnalogDrawScope::Global;
        let seeds = match &mut self.observation {
            Some(observation) => &mut observation.seeds,
            None => &mut self.candidate,
        };
        let (mut seed, parameters) = match call.seed {
            AnalogSeed::Stream if global => (seeds.streams[owner].global, operands),
            AnalogSeed::Stream => (seeds.streams[owner].instance, operands),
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
            AnalogSeed::Stream if global => seeds.streams[owner].global = seed,
            AnalogSeed::Stream => seeds.streams[owner].instance = seed,
            AnalogSeed::Variable => self.outputs.push(Some(f64::from(seed ^ key))),
            AnalogSeed::Internal => {
                if let Some(slot) = seeds.internal.get_mut(index) {
                    *slot = Some(seed ^ key);
                }
            }
        }
        Ok(value)
    }

    /// The accepted state, for a checkpoint: each module occurrence's two
    /// streams, each started internal seed, what each probe found last read,
    /// and the strings the run read.
    pub fn checkpoint_words(&self) -> Vec<u64> {
        let mut words = vec![CHECKPOINT_VERSION, self.accepted.streams.len() as u64];
        for streams in &self.accepted.streams {
            words.push(u64::from(streams.instance as u32));
            words.push(u64::from(streams.global as u32));
        }
        words.push(self.accepted.internal.len() as u64);
        for seed in &self.accepted.internal {
            words.push(match seed {
                Some(seed) => (1 << 32) | u64::from(*seed as u32),
                None => 0,
            });
        }
        words.push(self.probed.len() as u64);
        for value in &self.probed {
            words.push(value.unwrap_or_default().to_bits());
        }
        self.strings.append_words(&mut words);
        words
    }

    /// Reopen a checkpoint's accepted state; the candidate restarts from it.
    pub fn restore_checkpoint_words(&mut self, words: &[u64]) -> Result<(), String> {
        let truncated = || "system-function checkpoint is truncated".to_owned();
        let [version, instances, rest @ ..] = words else {
            return Err(truncated());
        };
        if *version != CHECKPOINT_VERSION {
            return Err(format!(
                "system-function checkpoint version {version} is not {CHECKPOINT_VERSION}"
            ));
        }
        if *instances != self.instances.len() as u64 {
            return Err(format!(
                "system-function checkpoint has the streams of {instances} modules for a model \
                 with {}",
                self.instances.len()
            ));
        }
        let (streams, rest) = rest
            .split_at_checked(2 * self.instances.len())
            .ok_or_else(truncated)?;
        let (count, rest) = rest.split_first().ok_or_else(truncated)?;
        let Some((internal, rest)) = rest
            .split_at_checked(self.sites.len())
            .filter(|_| *count == self.sites.len() as u64)
        else {
            return Err(format!(
                "system-function checkpoint has {count} sites for a model with {}",
                self.sites.len()
            ));
        };
        let (count, rest) = rest.split_first().ok_or_else(truncated)?;
        let Some((probed, strings)) = rest
            .split_at_checked(self.probed.len())
            .filter(|_| *count == self.probed.len() as u64)
        else {
            return Err(format!(
                "system-function checkpoint has {count} probed values for a model with {}",
                self.probed.len()
            ));
        };
        let mut seeds = Seeds {
            streams: streams
                .chunks_exact(2)
                .map(|words| Streams {
                    instance: words[0] as u32 as i32,
                    global: words[1] as u32 as i32,
                })
                .collect(),
            internal: vec![None; self.sites.len()],
        };
        for (slot, &word) in seeds.internal.iter_mut().zip(internal) {
            *slot = match word >> 32 {
                0 => None,
                1 => Some(word as u32 as i32),
                _ => return Err("system-function checkpoint seed is malformed".into()),
            };
        }
        self.strings = self.strings.restored(strings)?;
        // A probe is found by its name, in the circuit that resumes.
        for (value, &word) in self.probed.iter_mut().zip(probed) {
            *value = value.map(|_| f64::from_bits(word));
        }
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
            instance: String::new(),
            text: Vec::new(),
            text_variables: Vec::new(),
            strings: Vec::new(),
            targets: Vec::new(),
            probes: Vec::new(),
            file: "t.va".into(),
            line: 1,
        }
    }

    fn fresh(sites: Arc<[AnalogSystemSite]>) -> AnalogSystemState {
        named(sites, "xa")
    }

    fn named(sites: Arc<[AnalogSystemSite]>, name: &str) -> AnalogSystemState {
        AnalogSystemState::new(sites, name, |_, _| Ok(String::new()))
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
        state.set_stream_seeds(5);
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
            let mut state = named(Arc::clone(&sites), name);
            state.set_stream_seeds(3);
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

    /// A module inside another draws the stream its own name starts, as if the
    /// deck had placed it, and holds its own strings.
    #[test]
    fn a_module_inside_another_keeps_its_own_streams_and_strings() {
        let inside = |instance: &str, strings: &[&str]| {
            [
                AnalogSystemFunction::Random,
                AnalogSystemFunction::StringLength,
            ]
            .map(|function| AnalogSystemSite {
                instance: instance.into(),
                strings: strings.iter().map(ToString::to_string).collect(),
                ..site(function, AnalogSeed::Stream)
            })
        };
        let sites: Arc<[AnalogSystemSite]> = [
            inside("", &["", "four"]),
            inside(".a", &["", "to"]),
            inside(".b", &["", "to"]),
        ]
        .concat()
        .into();
        let mut state = fresh(Arc::clone(&sites));
        state.set_stream_seeds(5);
        let alone = |name: &str| {
            let sites = vec![site(AnalogSystemFunction::Random, AnalogSeed::Stream)];
            let mut state = named(sites.into(), name);
            state.set_stream_seeds(5);
            state.call(None, 0, &[])
        };
        assert_eq!(state.call(None, 4, &[]), alone("xa.b"));
        assert_eq!(state.call(None, 0, &[]), alone("xa"));
        assert_eq!(state.call(None, 2, &[]), alone("xa.a"));
        assert_eq!(state.call(None, 1, &[1.0]), Ok(4.0));
        assert_eq!(state.call(None, 3, &[1.0]), Ok(2.0));
        state.accept();
        let words = state.checkpoint_words();
        let next = [0, 2, 4].map(|site| state.call(None, site, &[]));
        let mut restored = fresh(sites);
        restored.restore_checkpoint_words(&words).unwrap();
        assert_eq!([0, 2, 4].map(|site| restored.call(None, site, &[])), next);
        assert!(
            fresh(vec![site(AnalogSystemFunction::Random, AnalogSeed::Stream)].into())
                .restore_checkpoint_words(&words)
                .is_err()
        );
    }

    /// A probe returns what the host set, its default's flag, or an error that
    /// names the call; a checkpoint keeps the values.
    #[test]
    fn a_probe_reads_what_the_host_set() {
        let probe = |instance: &str| AnalogProbe {
            instance: instance.into(),
            quantity: "i".into(),
        };
        let call = |targets: Vec<AnalogValueType>, instance: &str| AnalogSystemSite {
            text: vec![instance.into(), "i".into()],
            targets,
            probes: vec![probe(instance)],
            ..site(AnalogSystemFunction::Simprobe, AnalogSeed::Stream)
        };
        let sites: Arc<[AnalogSystemSite]> = vec![
            call(Vec::new(), "r1"),
            call(vec![AnalogValueType::Real], "r1"),
            call(vec![AnalogValueType::Real], "r9"),
            call(Vec::new(), "r9"),
            AnalogSystemSite {
                text_variables: vec![0],
                strings: vec![String::new(), "r1".into(), "r9".into()],
                probes: vec![probe("r1"), probe("r9")],
                ..call(Vec::new(), "")
            },
        ]
        .into();
        let mut state = fresh(Arc::clone(&sites));
        for (number, found) in [0, 1, 4].into_iter().zip([2.0, 3.0, 5.0]) {
            state.set_probed(number, found);
        }
        assert_eq!(state.call(None, 0, &[]), Ok(2.0));
        assert_eq!(state.call(None, 1, &[]), Ok(1.0));
        assert_eq!(state.output(1, 0, -7.0), 3.0);
        assert_eq!(state.call(None, 2, &[]), Ok(0.0));
        assert_eq!(state.output(2, 0, -7.0), -7.0);
        let missing = state.call(None, 3, &[]).unwrap_err();
        assert!(missing.contains("t.va:1: $simprobe finds no \"i\" of an instance \"r9\""));
        assert_eq!(state.call(None, 4, &[1.0]), Ok(5.0));
        assert!(state.call(None, 4, &[2.0]).unwrap_err().contains("\"r9\""));
        let words = state.checkpoint_words();
        let mut resumed = fresh(sites);
        resumed.set_probed(0, 0.0);
        resumed.restore_checkpoint_words(&words).unwrap();
        assert_eq!(resumed.probed(0), Some(2.0));
        assert_eq!(resumed.probed(1), None);
        state.reset_analysis();
        assert_eq!(state.call(None, 0, &[]), Ok(0.0));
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
