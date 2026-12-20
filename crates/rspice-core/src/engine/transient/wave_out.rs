//! `.WAVE`: a transient's signals sampled into PCM `.wav` files as the run accepts its points.
//!
//! LTspice 26.1.1 writes its first sample at the card's `.TRAN` start time and one every
//! 1/rate seconds after it, the time accumulated by repeated addition, for as long as the time is
//! no later than the run's end: its stop time, or the end of the window a `.TRAN ... STEADY` run
//! keeps, however much of the run that window discards. Each sample here is read off the linear
//! interpolant of the accepted step around it, as the steady-state search reads a clock edge, and
//! from the solution itself: what the run saves, compresses or stores does not change a sample,
//! and sampling solves nothing. The codec clips each sample at full scale, 1 V or 1 A.

use std::collections::{HashMap, HashSet};

use super::{DerivedTransientBranchCurrent, DiodeTransientHistory, interpolant};
use crate::Value;
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::circuit::{CircuitData, DeviceOpReport, SourceTimeSide};
use crate::engine::{Engine, SimulationError, TransientWaveFile};
use crate::io::deck_file::DeckFile;
use crate::io::wav::{WavEncoder, WavFormat};
use crate::netlist::expr::{
    ComplexValue, Expr as NetExpr, ExprError, ExpressionEvaluationError, OutputExpression,
    OutputExpressionError, PreparedExpression,
};
use crate::netlist::{AnalysisCommand, Netlist, ParamContext};

/// One value a channel reads at an accepted point.
#[derive(Debug, Clone, PartialEq)]
enum WaveRead {
    /// Ground.
    Zero,
    /// A node's voltage, by its index in the solution.
    Node(usize),
    /// A solved branch's current, by its index among the solved branches.
    Branch(usize),
    /// A lead current the circuit works out from the solution.
    Derived(DerivedTransientBranchCurrent),
    /// A value a device reports, such as a BJT's base current `ib`.
    DeviceOp { device: String, parameter: String },
}

/// What one probe of a channel's expression reads: a read, less another for `V(a,b)`.
#[derive(Debug, Clone, Copy)]
struct Probe {
    read: usize,
    less: Option<usize>,
}

/// How a channel's value is formed from its probes.
enum Formula {
    /// The channel is one probe.
    Probe(usize),
    /// An expression over its probes, each bound under its own key.
    Expression {
        program: Box<PreparedExpression>,
        keys: HashMap<String, usize>,
    },
}

/// One file being written.
struct WaveWriter {
    file: DeckFile,
    encoder: WavEncoder,
    /// The file's channels, as a range of the run's channel values.
    channels: std::ops::Range<usize>,
    /// The time of the next sample.
    next: Value,
    /// Seconds between samples.
    period: Value,
}

/// Every `.WAVE` file of a run, written as the run accepts its points.
pub(super) struct WaveOutputs {
    params: ParamContext,
    reads: Vec<WaveRead>,
    read_values: Vec<Value>,
    probes: Vec<Probe>,
    formulas: Vec<Formula>,
    files: Vec<WaveWriter>,
    /// Every channel's value at the last accepted point, and at the one before it.
    now: Vec<Value>,
    last: Vec<Value>,
    last_time: Option<Value>,
    frame: Vec<Value>,
}

/// The names a channel's probes are resolved against.
pub(super) struct WaveNames<'a> {
    /// The circuit's nodes, by index in the solution.
    pub(super) nodes: &'a [String],
    /// The circuit's solved branches, by index after the nodes in the solution.
    pub(super) solved_branches: &'a [String],
    pub(super) circuit: &'a CircuitData,
}

impl WaveOutputs {
    /// The deck's `.WAVE` files for a run that ends no later than `stop`, each channel resolved
    /// against the circuit; `None` without a card. A channel that names nothing the circuit has,
    /// or a file larger than a WAV file or the run's result budget can hold, is refused here,
    /// before the run solves anything.
    pub(super) fn new(
        engine: &Engine,
        netlist: &Netlist,
        names: WaveNames<'_>,
        stop: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Self>, SimulationError> {
        if netlist.wave_files.is_empty() {
            return Ok(None);
        }
        let start = netlist
            .analyses
            .iter()
            .find_map(|analysis| match analysis {
                AnalysisCommand::Tran { start, .. } => Some(start.unwrap_or(0.0)),
                _ => None,
            })
            .unwrap_or(0.0);
        let mut outputs = Self {
            params: netlist.params.clone(),
            reads: Vec::new(),
            read_values: Vec::new(),
            probes: Vec::new(),
            formulas: Vec::new(),
            files: Vec::new(),
            now: Vec::new(),
            last: Vec::new(),
            last_time: None,
            frame: Vec::new(),
        };
        let mut budget = 0usize;
        for card in &netlist.wave_files {
            let refuse = |reason: String| {
                SimulationError::Circuit(format!(
                    ".WAVE {} at {} cannot be written: {reason}",
                    card.file, card.origin
                ))
            };
            let first = outputs.formulas.len();
            for channel in &card.channels {
                let formula = outputs
                    .compile(netlist, &names, channel, abort)
                    .map_err(|reason| refuse(format!("its signal {channel} {reason}")))?;
                outputs.formulas.push(formula);
            }
            let format = u16::try_from(card.channels.len())
                .map_err(|_| refuse("a WAV file holds at most 65535 channels".to_owned()))
                .and_then(|channels| {
                    WavFormat::new(channels, card.sample_rate, card.bits)
                        .map_err(|error| refuse(error.to_string()))
                })?;
            let frames = sample_count(start, stop, card.sample_rate);
            if frames as u64 > format.max_frames() {
                return Err(refuse(format!(
                    "{frames} samples of {} channels at {} Hz from {start} s to {stop} s are \
                     more than a WAV file holds",
                    card.channels.len(),
                    card.sample_rate,
                )));
            }
            budget = budget.saturating_add(frames.saturating_mul(card.channels.len()));
            outputs.files.push(WaveWriter {
                file: card.file.clone(),
                encoder: WavEncoder::new(format),
                channels: first..outputs.formulas.len(),
                next: start,
                period: 1.0 / f64::from(card.sample_rate),
            });
        }
        engine.ensure_result_values(budget)?;
        let channels = outputs.formulas.len();
        outputs.read_values = vec![0.0; outputs.reads.len()];
        outputs.now = vec![0.0; channels];
        outputs.last = vec![0.0; channels];
        outputs.frame = vec![0.0; channels];
        Ok(Some(outputs))
    }

    /// Compile one channel, or say why it cannot be one.
    fn compile(
        &mut self,
        netlist: &Netlist,
        names: &WaveNames<'_>,
        channel: &str,
        abort: &dyn AbortSignal,
    ) -> Result<Formula, String> {
        let output =
            OutputExpression::parse(channel, &netlist.params, abort).map_err(
                |error| match error {
                    OutputExpressionError::Aborted => {
                        "was not read: the run was stopped".to_owned()
                    }
                    OutputExpressionError::Parse(detail)
                    | OutputExpressionError::Semantic(detail) => {
                        format!("is not an expression: {detail}")
                    }
                },
            )?;
        if let Some(probe) = self.probe(netlist, names, output.root())? {
            return Ok(Formula::Probe(probe));
        }
        let mut keys = HashMap::new();
        let mut refusal = None;
        let program = PreparedExpression::compile_output(
            output.root(),
            &output,
            &netlist.params,
            &HashSet::new(),
            &mut |node| match self.probe(netlist, names, node) {
                Ok(Some(probe)) => {
                    let key = format!("\0WAVE_{probe}");
                    keys.insert(key.clone(), probe);
                    Ok(Some(key))
                }
                Ok(None) => Ok(None),
                Err(reason) => {
                    refusal = Some(reason.clone());
                    Err(ExprError::InvalidArgument(reason))
                }
            },
        );
        if let Some(reason) = refusal {
            return Err(reason);
        }
        let program = program.map_err(|error| format!("is not an expression: {error}"))?;
        Ok(Formula::Expression {
            program: Box::new(program),
            keys,
        })
    }

    /// The probe `node` reads when it is one, resolved against the circuit; `None` for any
    /// other node of an expression.
    fn probe(
        &mut self,
        netlist: &Netlist,
        names: &WaveNames<'_>,
        node: &NetExpr,
    ) -> Result<Option<usize>, String> {
        let NetExpr::FnCall { name, args } = node else {
            return Ok(None);
        };
        if netlist.params.has_function(name) {
            return Ok(None);
        }
        let accessor = name.to_ascii_uppercase();
        let is_lead = accessor.len() == 2 && accessor.starts_with('I');
        if accessor != "V" && accessor != "I" && !is_lead {
            return if crate::netlist::is_current_output_accessor(&accessor)
                || matches!(
                    accessor.as_str(),
                    "P" | "W" | "N" | "VM" | "VR" | "VI" | "VP"
                ) {
                Err(format!(
                    "reads {accessor}(), and a WAV channel carries a voltage or a current only"
                ))
            } else {
                Ok(None)
            };
        }
        let arguments = args
            .iter()
            .map(|argument| match argument {
                NetExpr::Param(name) => Some(name.clone()),
                NetExpr::Number(value) if value.is_finite() && value.fract() == 0.0 => {
                    Some(format!("{value:.0}"))
                }
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| format!("names no node or device in {name}()"))?;
        let probe = match (accessor.as_str(), arguments.as_slice()) {
            ("V", [node]) => Probe {
                read: self.node(netlist, names, node)?,
                less: None,
            },
            ("V", [node, reference]) => Probe {
                read: self.node(netlist, names, node)?,
                less: Some(self.node(netlist, names, reference)?),
            },
            ("I", [device]) => Probe {
                read: self.current(names, device)?,
                less: None,
            },
            (_, [device]) => Probe {
                read: self.read(WaveRead::DeviceOp {
                    device: device.clone(),
                    parameter: accessor.to_ascii_lowercase(),
                }),
                less: None,
            },
            _ => return Err(format!("gives {name}() {} names", arguments.len())),
        };
        self.probes.push(probe);
        Ok(Some(self.probes.len() - 1))
    }

    fn read(&mut self, read: WaveRead) -> usize {
        match self.reads.iter().position(|known| *known == read) {
            Some(index) => index,
            None => {
                self.reads.push(read);
                self.reads.len() - 1
            }
        }
    }

    fn node(
        &mut self,
        netlist: &Netlist,
        names: &WaveNames<'_>,
        node: &str,
    ) -> Result<usize, String> {
        if crate::naming::is_spice_ground_name(node) {
            return Ok(self.read(WaveRead::Zero));
        }
        let position = |name: &str| {
            names
                .nodes
                .iter()
                .position(|candidate| candidate.eq_ignore_ascii_case(name))
        };
        let index = position(node)
            .or_else(|| {
                Engine::resolve_hierarchical_node_name(netlist, node)
                    .and_then(|resolved| position(&resolved))
            })
            .ok_or_else(|| format!("reads the node {node}, which the circuit does not have"))?;
        Ok(self.read(WaveRead::Node(index)))
    }

    fn current(&mut self, names: &WaveNames<'_>, device: &str) -> Result<usize, String> {
        if let Some(branch) = names
            .solved_branches
            .iter()
            .position(|candidate| candidate.eq_ignore_ascii_case(device))
        {
            return Ok(self.read(WaveRead::Branch(branch)));
        }
        let derived = Engine::derived_transient_branch_candidates(
            names.circuit,
            names.solved_branches,
            &mut |name| name.eq_ignore_ascii_case(device),
        );
        match derived.first() {
            Some(&branch) => Ok(self.read(WaveRead::Derived(branch))),
            None => Err(format!(
                "reads the current of {device}, which the circuit does not have"
            )),
        }
    }

    /// Take the accepted point at `time` and write every sample due by it. `device_report` is
    /// the report of every device's values at the point, worked out only when a channel reads
    /// one.
    pub(super) fn accept(
        &mut self,
        (time, side): (Value, SourceTimeSide),
        circuit: &mut CircuitData,
        solution: &[Value],
        num_nodes: usize,
        diode_history: Option<&DiodeTransientHistory>,
        device_report: &dyn Fn(&CircuitData) -> Result<DeviceOpReport, String>,
    ) -> Result<(), SimulationError> {
        let mut report = None;
        for (value, read) in self.read_values.iter_mut().zip(&self.reads) {
            *value = match read {
                WaveRead::Zero => 0.0,
                WaveRead::Node(index) => solution.get(*index).copied().unwrap_or(0.0),
                WaveRead::Branch(branch) => {
                    solution.get(num_nodes + branch).copied().unwrap_or(0.0)
                }
                WaveRead::Derived(branch) => Engine::derived_transient_branch_current(
                    circuit,
                    solution,
                    (time, side),
                    diode_history,
                    *branch,
                )?,
                WaveRead::DeviceOp { device, parameter } => {
                    if report.is_none() {
                        report = Some(device_report(circuit).map_err(SimulationError::Circuit)?);
                    }
                    report
                        .as_ref()
                        .and_then(|report| device_value(report, device, parameter))
                        .ok_or_else(|| {
                            SimulationError::Circuit(format!(
                                ".WAVE reads {}({device}), which the circuit does not report",
                                parameter.to_ascii_uppercase()
                            ))
                        })?
                }
            };
        }
        std::mem::swap(&mut self.last, &mut self.now);
        for (channel, formula) in self.formulas.iter_mut().enumerate() {
            self.now[channel] = match formula {
                Formula::Probe(probe) => probe_value(&self.probes[*probe], &self.read_values),
                Formula::Expression { program, keys } => {
                    let (probes, values) = (&self.probes, &self.read_values);
                    program
                        .evaluate_with_abort(
                            &self.params,
                            &mut |name| {
                                if let Some(&probe) = keys.get(name) {
                                    return Ok(Some(ComplexValue::from(probe_value(
                                        &probes[probe],
                                        values,
                                    ))));
                                }
                                Ok(name
                                    .eq_ignore_ascii_case("time")
                                    .then(|| ComplexValue::from(time)))
                            },
                            &NoAbort,
                        )
                        .map_err(|error| match error {
                            ExpressionEvaluationError::Aborted => SimulationError::Aborted,
                            ExpressionEvaluationError::Expression(error) => {
                                SimulationError::Circuit(format!(
                                    ".WAVE could not evaluate a signal at {time} s: {error}"
                                ))
                            }
                        })?
                        .re
                }
            };
        }
        let last_time = *self.last_time.get_or_insert(time);
        for writer in &mut self.files {
            while writer.next <= time {
                let channels = writer.channels.clone();
                interpolant::read_between(
                    (last_time, time),
                    writer.next,
                    &self.last[channels.clone()],
                    &self.now[channels.clone()],
                    &mut self.frame[channels.clone()],
                );
                writer
                    .encoder
                    .push_frame(self.frame[channels].iter().copied());
                writer.next += writer.period;
            }
        }
        self.last_time = Some(time);
        Ok(())
    }

    /// The finished files of a run that ended at `end`. A sample due at the end itself, which a
    /// last point rounded short of it left unwritten, holds the last point's values.
    pub(super) fn finish(mut self, end: Value) -> Result<Vec<TransientWaveFile>, SimulationError> {
        let mut files = Vec::with_capacity(self.files.len());
        // Only rounding may part the last point from the end.
        let held = self
            .last_time
            .filter(|&last| end - last <= 16.0 * f64::EPSILON * end.abs())
            .map(|_| end);
        for mut writer in self.files.drain(..) {
            if let Some(end) = held {
                while writer.next <= end {
                    writer
                        .encoder
                        .push_frame(self.now[writer.channels.clone()].iter().copied());
                    writer.next += writer.period;
                }
            }
            files.push(TransientWaveFile {
                file: writer.file,
                bytes: writer
                    .encoder
                    .finish()
                    .map_err(|error| SimulationError::Circuit(error.to_string()))?,
            });
        }
        Ok(files)
    }
}

fn probe_value(probe: &Probe, values: &[Value]) -> Value {
    let value = values[probe.read];
    probe.less.map_or(value, |less| value - values[less])
}

fn device_value(report: &DeviceOpReport, device: &str, parameter: &str) -> Option<Value> {
    report
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case(device))?
        .quantities()
        .find(|(name, _, _)| name.eq_ignore_ascii_case(parameter))
        .map(|(_, value, _)| value)
}

/// How many samples a file from `start` to `stop` at `rate` holds at most: one at `start` and
/// one each 1/rate after it, and one more for the rounding of the accumulated time.
fn sample_count(start: Value, stop: Value, rate: u32) -> usize {
    let span = (stop - start).max(0.0) * f64::from(rate);
    if span.is_finite() {
        (span.floor() as usize).saturating_add(2)
    } else {
        usize::MAX
    }
}
