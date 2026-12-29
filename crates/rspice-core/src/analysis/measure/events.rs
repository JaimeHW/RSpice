//! `.MEASURE TRAN` on event operands.
//!
//! `D(n)` reads the digital event trace of net `n`, or the word of a declared
//! bus `n` as an unsigned integer, declared MSB first; `E(n)` reads a real
//! event trace. Both are right-continuous step functions on the instants the
//! run accepted their events at. Nothing is resampled onto the analog grid
//! and nothing is interpolated: a crossing is dated at the step that makes it,
//! and an integral is a sum of rectangles.
//!
//! X and Z are undefined values, not numbers, and a bus with any X or Z bit is
//! undefined. A crossing looks through an undefined stretch: it compares the
//! last known value before the stretch with the first known value after it,
//! and is dated at the step that leaves it, so 0→X→1 is one rise at the X→1
//! step and 0→X→0 is none. An HDL counts 0→X as a posedge (IEEE 1364-2005
//! §9.7.2); a measurement counts only a move to a known value, because it asks
//! when a net became 1. A value read inside an undefined stretch, and an
//! aggregate over a window that holds one, fails and names it.

use std::collections::HashMap;
use std::sync::Arc;

use super::{
    Accumulation, EdgeType, MeasureData, MeasureEngine, MeasureOperand, MeasureResult,
    MeasureStatement, MeasureType, MeasureWindow, ScaledValue, TrigSpec, TriggerEvent,
    WhenCondition, WindowedIntegral, condition_edge_samples, delay_at_is_reached,
    delay_clause_event, delay_td_accepts_modern_event, find_at_accepted_points,
    first_measure_condition_event, lookup_signal, measure_condition_crossing,
    point_event_axis_in_window, select_measure_condition_occurrence,
};
use crate::Netlist;
use crate::Value;
use crate::analysis::transient::{RealTrace, TransientResult, real_state_trace_name};
use crate::netlist::measure::ExtremaOutput;
use crate::xspice::{DigitalState, DigitalValue};

/// The widest bus whose word an `f64` holds exactly.
const MAX_EXACT_BUS_BITS: usize = 53;

/// Which event domain an operand reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Domain {
    /// `D(..)`: a digital net or a declared bus.
    Digital,
    /// `E(..)`: a real event net.
    Real,
}

/// The domain and the net or bus name of an operand spelled `D(name)` or
/// `E(name)`, or `None` for any other spelling.
fn event_operand(text: &str) -> Option<(Domain, &str)> {
    let text = text.trim();
    let domain = match text.as_bytes().first()? {
        b'D' | b'd' => Domain::Digital,
        b'E' | b'e' => Domain::Real,
        _ => return None,
    };
    let inner = text[1..]
        .trim_start()
        .strip_prefix('(')?
        .strip_suffix(')')?
        .trim();
    let simple = !inner.is_empty()
        && !inner.contains(|character: char| {
            character.is_whitespace() || "(),'\"{}".contains(character)
        });
    simple.then_some((domain, inner))
}

fn operand_key(domain: Domain, name: &str) -> String {
    let accessor = match domain {
        Domain::Digital => 'D',
        Domain::Real => 'E',
    };
    // A measurement cache entry belongs to this HDL spelling.
    format!("{accessor}({name})")
}

fn is_transient(statement: &MeasureStatement) -> bool {
    statement.analysis.eq_ignore_ascii_case("TRAN")
}

/// Whether `statement` reads solved points, which carry no event values.
fn reads_solved_points(statement: &MeasureStatement) -> bool {
    !statement.analysis.to_ascii_uppercase().starts_with("TRAN")
}

/// Every waveform operand a statement names, in card order.
fn waveform_operands(statement: &MeasureStatement) -> Vec<&str> {
    fn condition<'a>(condition: &'a WhenCondition, operands: &mut Vec<&'a str>) {
        operands.push(&condition.left);
        if let MeasureOperand::Waveform(right) = &condition.right {
            operands.push(right);
        }
    }
    let mut operands = Vec::new();
    match &statement.measure_type {
        MeasureType::Delay { trig, targ, .. } => {
            for clause in [trig, targ] {
                if let TriggerEvent::When(when) = &clause.event {
                    condition(when, &mut operands);
                }
            }
        }
        MeasureType::Find { signal, when, .. } | MeasureType::Derivative { signal, when, .. } => {
            operands.push(signal);
            if let Some(when) = when {
                condition(when, &mut operands);
            }
        }
        MeasureType::When {
            condition: when, ..
        } => condition(when, &mut operands),
        MeasureType::ErrorFunction {
            measured,
            comparison,
            ..
        } => {
            operands.push(measured);
            operands.push(comparison);
        }
        MeasureType::FileError { signal, .. }
        | MeasureType::Min { signal, .. }
        | MeasureType::Max { signal, .. }
        | MeasureType::PeakToPeak { signal, .. }
        | MeasureType::Avg { signal, .. }
        | MeasureType::Rms { signal, .. }
        | MeasureType::Integ { signal, .. }
        | MeasureType::OnOff { signal, .. }
        | MeasureType::Fourier { signal, .. }
        | MeasureType::FftMetric { signal, .. } => operands.push(signal),
        MeasureType::Param { .. } | MeasureType::Equation { .. } => {}
    }
    operands
}

//=============================================================================
// Step functions
//=============================================================================

/// One value of a step function.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Level {
    Known(Value),
    /// X (`'x'`) or Z (`'z'`).
    Undefined(char),
}

fn digital_level(value: DigitalValue) -> Level {
    match value.state {
        DigitalState::Zero | DigitalState::ZeroR | DigitalState::ZeroZ => Level::Known(0.0),
        DigitalState::One | DigitalState::OneR | DigitalState::OneZ => Level::Known(1.0),
        DigitalState::Unknown | DigitalState::UnknownR | DigitalState::UnknownZ => {
            Level::Undefined('x')
        }
        DigitalState::HighZ => Level::Undefined('z'),
    }
}

/// A right-continuous step function over the analysis span.
///
/// `levels[i]` holds on `[instants[i], instants[i + 1])`, and the last level
/// holds through `end`. `instants[0]` is the start of the analysis; a trace
/// that states no value until later is undefined (X) until it does.
#[derive(Debug)]
pub(crate) struct Steps {
    instants: Vec<Value>,
    levels: Vec<Level>,
    end: Value,
}

impl Steps {
    /// The step function of time-ordered `(instant, level)` points, over
    /// `[start, end]`.
    ///
    /// A run settles one value per instant, so a second point at the same
    /// instant replaces the first; a point that repeats the level is no step.
    fn new(points: impl IntoIterator<Item = (Value, Level)>, start: Value, end: Value) -> Self {
        let mut instants = vec![start];
        let mut levels = vec![Level::Undefined('x')];
        for (time, level) in points {
            if time <= start {
                levels[0] = level;
                continue;
            }
            if time > end {
                break;
            }
            if instants.last() == Some(&time) {
                // The later update supersedes this instant. Compare with
                // its predecessor again so a return cancels the step.
                instants.pop();
                levels.pop();
            }
            if levels.last() != Some(&level) {
                instants.push(time);
                levels.push(level);
            }
        }
        Self {
            instants,
            levels,
            end,
        }
    }

    fn start(&self) -> Value {
        self.instants[0]
    }

    /// The instants the function steps at, the start of the span first.
    pub(crate) fn instants(&self) -> &[Value] {
        &self.instants
    }

    /// The level at `time`: at a step instant, the new one.
    pub(crate) fn level_at(&self, time: Value) -> Level {
        let index = self
            .instants
            .partition_point(|instant| *instant <= time)
            .saturating_sub(1);
        self.levels[index]
    }

    /// Each step's level with the part of `[lower, upper)` it holds over, for
    /// the steps that hold over a nonempty part.
    fn pieces(&self, lower: Value, upper: Value) -> impl Iterator<Item = (Value, Value, Level)> {
        let first = self
            .instants
            .partition_point(|&at| at <= lower)
            .saturating_sub(1);
        let end = self.instants.partition_point(|&at| at < upper);
        (first..end).filter_map(move |index| {
            let next = self.instants.get(index + 1).copied().unwrap_or(self.end);
            let from = self.instants[index].max(lower);
            let to = next.min(upper);
            (to > from).then_some((from, to, self.levels[index]))
        })
    }
}

/// A four-state HDL real retains numbers and validity on separate clocks.
/// The same number can resume after X or Z with no new numeric sample.
fn real_steps(trace: &RealTrace, result: &TransientResult, start: Value, end: Value) -> Steps {
    let state = || {
        let authored = |name: &str| result.hdl_sources.iter().any(|source| source.trace == name);
        if result.digital_traces.is_empty() || !authored(&trace.node_name) {
            return None;
        }
        let name = real_state_trace_name(&trace.node_name, |n| {
            result.node_names.iter().any(|node| node == n) || authored(n)
        });
        result
            .digital_traces
            .iter()
            .find(|state| state.node_name == name)
    };
    let numbers = trace
        .points
        .iter()
        .map(|point| (point.time, Level::Known(point.value)));
    let Some(state) = state() else {
        return Steps::new(numbers, start, end);
    };
    let mut states = state.points.iter().peekable();
    let mut numbers = numbers.peekable();
    let mut valid = Level::Undefined('x');
    let mut held = Level::Undefined('x');
    let points = std::iter::from_fn(|| {
        let time = if states
            .peek()
            .is_some_and(|s| numbers.peek().is_none_or(|n| s.time <= n.0))
        {
            let state = states.next()?;
            valid = digital_level(state.value);
            state.time
        } else {
            let (time, number) = numbers.next()?;
            held = number;
            time
        };
        let level = match valid {
            Level::Known(_) => held,
            Level::Undefined(_) => valid,
        };
        Some((time, level))
    });
    Steps::new(points, start, end)
}

/// The word of a bus whose members are `members`, declared MSB first.
fn bus_steps(members: &[Steps], start: Value, end: Value) -> Steps {
    // Follow every member's already sorted clock. All bits at an instant
    // settle before publishing the word, and no merged time array is needed.
    debug_assert!(members.len() <= MAX_EXACT_BUS_BITS);
    let mut positions = [0; MAX_EXACT_BUS_BITS];
    let mut next = (!members.is_empty()).then_some(start);
    let words = std::iter::from_fn(|| {
        let instant = next.take()?;
        let mut word = 0u64;
        let mut undefined = None;
        for (member, position) in members.iter().zip(&mut positions) {
            while let Some(&at) = member.instants.get(*position + 1) {
                if at > instant {
                    next = Some(next.map_or(at, |time| time.min(at)));
                    break;
                }
                *position += 1;
            }
            word <<= 1;
            match member.levels[*position] {
                Level::Known(bit) => word |= u64::from(bit != 0.0),
                // One X bit makes the word X; Z is named only when no bit is X.
                Level::Undefined(state) => {
                    undefined = Some(if undefined == Some('x') { 'x' } else { state });
                }
            }
        }
        // At most 53 bits, so the conversion is exact.
        let level = undefined.map_or(Level::Known(word as Value), Level::Undefined);
        Some((instant, level))
    });
    Steps::new(words, start, end)
}

//=============================================================================
// The operand table
//=============================================================================

/// The event operands a run's `.MEASURE TRAN` cards name, each resolved to
/// its step function or to the sentence that refuses it.
///
/// Built from the statements, so a run whose cards name no `D()` or `E()`
/// operand builds nothing.
#[derive(Debug)]
pub(crate) struct EventOperands {
    series: HashMap<String, Result<Steps, String>>,
}

impl EventOperands {
    /// The table for `statements` over `result`, or `None` when no
    /// transient statement names an event operand.
    pub(crate) fn new(
        netlist: &Netlist,
        statements: &[&MeasureStatement],
        result: &TransientResult,
    ) -> Option<Arc<Self>> {
        let (&start, &end) = result.time.first().zip(result.time.last())?;
        let mut series = HashMap::new();
        for statement in statements
            .iter()
            .filter(|statement| is_transient(statement))
        {
            for text in waveform_operands(statement) {
                let Some((domain, name)) = event_operand(text) else {
                    continue;
                };
                series.entry(operand_key(domain, name)).or_insert_with(|| {
                    resolve(domain, name, text.trim(), netlist, result, start, end)
                });
            }
        }
        (!series.is_empty()).then(|| Arc::new(Self { series }))
    }

    fn get(&self, text: &str) -> Option<&Result<Steps, String>> {
        let (domain, name) = event_operand(text)?;
        self.series.get(&operand_key(domain, name))
    }
}

/// Read a net over the run's accepted span. A streamed result holds only
/// the first rows and supplies its complete span separately.
pub(crate) fn event_steps(
    digital: bool,
    name: &str,
    netlist: &Netlist,
    result: &TransientResult,
    span: Option<(Value, Value)>,
) -> Result<Steps, String> {
    let Some((start, end)) = span.or_else(|| Some((*result.time.first()?, *result.time.last()?)))
    else {
        let accessor = if digital { 'D' } else { 'E' };
        return Err(format!(
            "{accessor}({name}) has no accepted time span to read"
        ));
    };
    let (domain, accessor) = if digital {
        (Domain::Digital, 'D')
    } else {
        (Domain::Real, 'E')
    };
    resolve(
        domain,
        name,
        &format!("{accessor}({name})"),
        netlist,
        result,
        start,
        end,
    )
}

/// Preserve the case of HDL identifiers and any ambiguity at the named
/// endpoint. Only a miss can fall through to a connected subcircuit port.
fn named_event<'a, T>(
    netlist: &Netlist,
    result: &TransientResult,
    name: &str,
    candidates: impl Iterator<Item = (&'a str, T)> + Clone,
) -> Result<Option<T>, String> {
    let direct = result.named_event(name, candidates.clone())?;
    if direct.is_some() || !name.contains(['.', ':']) {
        return Ok(direct);
    }
    if name.contains(':')
        && let Some(found) = result.named_event(&name.replace(':', "."), candidates.clone())?
    {
        return Ok(Some(found));
    }
    let Some(alias) = crate::engine::Engine::resolve_hierarchical_node_name(netlist, name) else {
        return Ok(None);
    };
    result.named_event(&alias, candidates)
}

fn resolve(
    domain: Domain,
    name: &str,
    text: &str,
    netlist: &Netlist,
    result: &TransientResult,
    start: Value,
    end: Value,
) -> Result<Steps, String> {
    let digital = |node: &str| {
        named_event(
            netlist,
            result,
            node,
            result
                .digital_traces
                .iter()
                .map(|trace| (trace.node_name.as_str(), trace)),
        )
    };
    let real = || {
        named_event(
            netlist,
            result,
            name,
            result
                .real_traces
                .iter()
                .map(|trace| (trace.node_name.as_str(), trace)),
        )
    };
    match domain {
        Domain::Digital => {
            // A vector and a scalar may themselves differ only by case.
            let signals = result
                .digital_traces
                .iter()
                .map(|trace| (trace.node_name.as_str(), (Some(trace), None)));
            let buses = result
                .digital_buses
                .iter()
                .map(|bus| (bus.name.as_str(), (None, Some(bus))));
            let selected = named_event(netlist, result, name, signals.chain(buses))?;
            if let Some((Some(trace), _)) = selected {
                let points = trace
                    .points
                    .iter()
                    .map(|point| (point.time, digital_level(point.value)));
                return Ok(Steps::new(points, start, end));
            }
            if let Some((_, Some(bus))) = selected {
                if bus.members.len() > MAX_EXACT_BUS_BITS {
                    return Err(format!(
                        "{text} is a {}-bit bus; a measured value is a double, which holds a word \
                         of at most {MAX_EXACT_BUS_BITS} bits exactly",
                        bus.members.len()
                    ));
                }
                let members = bus
                    .members
                    .iter()
                    .map(|member| {
                        let trace = digital(member)?.ok_or_else(|| {
                            format!(
                                "{text} is a bus whose member '{member}' has no digital event \
                                 trace"
                            )
                        })?;
                        let points = trace
                            .points
                            .iter()
                            .map(|point| (point.time, digital_level(point.value)));
                        Ok(Steps::new(points, start, end))
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                return Ok(bus_steps(&members, start, end));
            }
            if real()?.is_some() {
                return Err(format!(
                    "{text} names '{name}', a real event net: its values are E({name})"
                ));
            }
        }
        Domain::Real => {
            if let Some(trace) = real()? {
                return Ok(real_steps(trace, result, start, end));
            }
            if digital(name)?.is_some() {
                return Err(format!(
                    "{text} names '{name}', a digital event net: its values are D({name})"
                ));
            }
        }
    }
    Err(unrecorded(domain, name, text, result))
}

/// The digital trace a transient output card's `D(name)` reads, or the
/// sentence that refuses the operand. A port of a subcircuit instance is the
/// net it is connected to.
pub(crate) fn digital_output_trace<'r>(
    name: &str,
    netlist: &Netlist,
    result: &'r TransientResult,
) -> Result<&'r crate::analysis::transient::DigitalTrace, String> {
    let nets = result
        .digital_traces
        .iter()
        .map(|trace| (trace.node_name.as_str(), Ok(trace)));
    let buses = result
        .digital_buses
        .iter()
        .map(|bus| (bus.name.as_str(), Err(bus)));
    match named_event(netlist, result, name, nets.chain(buses))? {
        Some(Ok(trace)) => Ok(trace),
        Some(Err(bus)) => {
            let bits = match bus.members.as_slice() {
                [first, .., last] => format!("D({first}) to D({last})"),
                [only] => format!("D({only})"),
                [] => "of which it has none".to_string(),
            };
            Err(format!(
                "'{name}' is a bus of {} bits, and an output card's D() reads one digital \
                     node: name its bits, {bits}",
                bus.members.len()
            ))
        }
        None => Err(unrecorded(
            Domain::Digital,
            name,
            &format!("D({name})"),
            result,
        )),
    }
}

/// Why `result` holds no value for the event operand `text`, which names
/// `name` in `domain`.
fn unrecorded(domain: Domain, name: &str, text: &str, result: &TransientResult) -> String {
    if let Some(refusal) = private_endpoint_refusal(name, result) {
        return refusal;
    }
    let analog = result
        .node_index_named(name)
        .and_then(|node| node.checked_sub(1))
        .is_some_and(|node| {
            matches!(result.event_only_nodes.get(node), Some(None))
                || result
                    .voltages
                    .get(node)
                    .is_some_and(|waveform| !waveform.is_empty())
        });
    if analog {
        format!(
            "{text} names '{name}', an analog net with no event trace: its values are V({name})"
        )
    } else {
        match domain {
            Domain::Digital => {
                format!("{text} names no digital event net or bus that this run recorded")
            }
            Domain::Real => format!("{text} names no real event net that this run recorded"),
        }
    }
}

/// The refusal for a converter's private event endpoint (`x1.q__event_0`),
/// when `name` is one this run kept no column or trace for.
///
/// The builder names the digital side of each converted port bit
/// `<instance>.<port>__event_<bit>`. Its bit is the deck net's own event
/// trace, so the run records the endpoint only when `.ESAVE` lists it, and a
/// card that names it is sent to the deck net, which carries both the bit
/// (`D()`) and the converted voltage (`V()`).
pub(crate) fn private_endpoint_refusal(name: &str, result: &TransientResult) -> Option<String> {
    let name = name.trim();
    let marker = name.to_ascii_lowercase().rfind("__event")?;
    let (path, suffix) = (&name[..marker], &name[marker + "__event".len()..]);
    let bit = suffix.strip_prefix('_').unwrap_or(suffix);
    if !bit.chars().all(|character| character.is_ascii_digit()) {
        return None;
    }
    let (instance, port) = path.rsplit_once(['.', ':'])?;
    let node = result.node_index_named(name).filter(|node| *node > 0)?;
    if result
        .voltages
        .get(node - 1)
        .is_some_and(|waveform| !waveform.is_empty())
        || result.digital_trace_named(name).is_some()
        || result.real_trace_named(name).is_some()
    {
        return None;
    }
    let bit = if bit.is_empty() {
        String::new()
    } else {
        format!(", bit {bit}")
    };
    Some(format!(
        "'{name}' is the private event endpoint of instance {instance}'s converter on port \
         {port}{bit}, which the run records only when .ESAVE lists it. The deck net on port \
         {port} of {instance} carries the same bit: measure it as D() for the bit or V() for \
         the converted voltage."
    ))
}

/// The refusal for a transient `EQN` or `PARAM` statement whose expression
/// reads an event net of `result` through `D()` or `E()`.
///
/// An expression is evaluated on the sampled points of the analysis, and an
/// event net has no sampled column there; the step function belongs on a card
/// of its own, whose result the expression may then name.
pub(crate) fn expression_refusal(
    netlist: &Netlist,
    statement: &MeasureStatement,
    result: &TransientResult,
) -> Option<String> {
    let (measure, expression) = match &statement.measure_type {
        MeasureType::Equation { expression, .. } => ("EQN", expression),
        MeasureType::Param { expression } => ("PARAM", expression),
        _ => return None,
    };
    if !is_transient(statement) {
        return None;
    }
    let text = expression.text.trim();
    let body = text
        .strip_prefix('{')
        .and_then(|body| body.strip_suffix('}'))
        .or_else(|| {
            text.strip_prefix('\'')
                .and_then(|body| body.strip_suffix('\''))
        })
        .unwrap_or(text);
    let parsed = crate::netlist::expr::parse_expression(body).ok()?;
    let operand = expression_event_operand(&parsed, netlist, result)?;
    Some(format!(
        "{measure} cannot read {operand}, an event step function: an expression is evaluated \
         on the sampled points of the analysis, where an event net has no column. Measure \
         {operand} with a card of its own and name that result in the expression."
    ))
}

/// The first `D(name)` or `E(name)` call in `expression` that names an event
/// net or bus of `result`.
fn expression_event_operand(
    expression: &crate::netlist::expr::Expr,
    netlist: &Netlist,
    result: &TransientResult,
) -> Option<String> {
    use crate::netlist::expr::Expr;
    match expression {
        Expr::FnCall { name, args } => {
            if let [Expr::Param(net) | Expr::StringLiteral(net)] = args.as_slice()
                && matches!(name.as_str(), "D" | "E")
                && !netlist.params.has_function(name)
            {
                let present = if name == "D" {
                    let nodes = result
                        .digital_traces
                        .iter()
                        .map(|trace| (trace.node_name.as_str(), ()));
                    let buses = result
                        .digital_buses
                        .iter()
                        .map(|bus| (bus.name.as_str(), ()));
                    named_event(netlist, result, net, nodes.chain(buses))
                } else {
                    let nodes = result
                        .real_traces
                        .iter()
                        .map(|trace| (trace.node_name.as_str(), ()));
                    named_event(netlist, result, net, nodes)
                };
                if !matches!(present, Ok(None)) {
                    return Some(format!("{name}({net})"));
                }
            }
            args.iter()
                .find_map(|argument| expression_event_operand(argument, netlist, result))
        }
        Expr::UnaryOp { operand, .. } => expression_event_operand(operand, netlist, result),
        Expr::BinOp { left, right, .. } => expression_event_operand(left, netlist, result)
            .or_else(|| expression_event_operand(right, netlist, result)),
        Expr::Number(_) | Expr::ComplexNumber(_) | Expr::StringLiteral(_) | Expr::Param(_) => None,
    }
}

/// The refusal for an event operand on a solved-point analysis.
fn solved_point_refusal(operand: &str, analysis: &str) -> String {
    format!(
        "{operand} reads an event trace, and a .MEASURE {} point has none: a solved point \
         publishes one value per analog unknown. Event traces are measured by .MEASURE TRAN.",
        analysis.to_ascii_uppercase()
    )
}

//=============================================================================
// Evaluation
//=============================================================================

/// Evaluate `statement` in the event domain, or return `None` to leave it to
/// the sampled-waveform evaluator.
///
/// A statement is evaluated here when it names an event operand that the
/// signal table does not also hold. A transient run resolves those through
/// `events`; any other analysis refuses them, since a solved point has no
/// event values. A statement whose operands are all sampled waveforms, or
/// that has no event table to read (a remeasured file), stays with the
/// sampled evaluator, which reads an exported `D(n)` column like any other.
///
/// A statement may mix the two domains: each `TRIG`/`TARG` clause, and a
/// `FIND` operand and its `WHEN` condition, resolve in their own domain, the
/// event side exactly and the sampled side interpolated as it always is.
pub(super) fn evaluate(
    statement: &MeasureStatement,
    data: MeasureData<'_, '_>,
    events: Option<&EventOperands>,
    legacy: bool,
) -> Option<MeasureResult> {
    let operands = waveform_operands(statement);
    let unsampled =
        |text: &str| event_operand(text).is_some() && lookup_signal(data.signals, text).is_none();
    if reads_solved_points(statement) {
        let operand = operands.iter().copied().find(|text| unsampled(text))?;
        return Some(MeasureResult::failed(
            &statement.name,
            &solved_point_refusal(operand.trim(), &statement.analysis),
        ));
    }
    if !is_transient(statement) {
        return None;
    }
    let events = events?;
    let mut any_event = false;
    for &text in &operands {
        match events.get(text) {
            Some(Ok(_)) => any_event = true,
            Some(Err(refusal)) if unsampled(text) => {
                return Some(MeasureResult::failed(&statement.name, refusal));
            }
            // A sampled waveform.
            _ => {}
        }
    }
    if !any_event {
        return None;
    }
    let evaluation = Evaluation {
        statement,
        data,
        events,
    };
    evaluation.evaluate(legacy)
}

/// Whether every waveform `statement` reads is one of `events`' step functions, so that it
/// reads of the sampled run only what its axis's ends and first step give.
pub(super) fn reads_only_events(
    statement: &MeasureStatement,
    events: Option<&EventOperands>,
) -> bool {
    let operands = waveform_operands(statement);
    events.is_some_and(|events| {
        !operands.is_empty()
            && operands
                .iter()
                .all(|text| matches!(events.get(text), Some(Ok(_))))
    })
}

/// The window start of a Xyce `TD` on an event operand: `TD` itself, there
/// being no analog steps to open the window on.
fn delayed(from: Option<crate::Value>, td: Option<crate::Value>) -> Option<crate::Value> {
    super::delayed_window_start(from, td, &[])
}

/// One statement with at least one event operand.
struct Evaluation<'a, 'd, 'b> {
    statement: &'a MeasureStatement,
    data: MeasureData<'d, 'b>,
    events: &'a EventOperands,
}

/// One known-to-known change of either operand, dated at the
/// step that makes it, with both operands' last known values before it.
#[derive(Clone, Copy)]
struct Change {
    at: Value,
    left_previous: Value,
    left: Value,
    right_previous: Value,
    right: Value,
}

/// The two clocks are already sorted. Keep the left and right indices
/// of both ends of their merged timeline, so FIRST and LAST can stop as
/// soon as they find an occurrence. A constant has no clock of its own.
struct Changes<'a> {
    left: &'a Steps,
    right: Option<&'a Steps>,
    constant: Value,
    front: (usize, usize),
    back: (usize, usize),
}

impl<'a> Changes<'a> {
    fn new(left: &'a Steps, right: Option<&'a Steps>, constant: Value) -> Self {
        Self {
            left,
            right,
            constant,
            front: (0, 0),
            back: (
                left.instants.len() - 1,
                right.map_or(0, |r| r.instants.len() - 1),
            ),
        }
    }

    fn advance(&mut self, reverse: bool) -> Option<Change> {
        use std::cmp::Ordering;
        let (cursor, stop) = if reverse {
            (&mut self.back, self.front)
        } else {
            (&mut self.front, self.back)
        };
        let sample = |(i, j): (usize, usize)| {
            let at = self.left.instants[i];
            let (at, right) = match self.right {
                Some(r) => (at.max(r.instants[j]), r.levels[j]),
                None => (at, Level::Known(self.constant)),
            };
            match (self.left.levels[i], right) {
                (Level::Known(l), Level::Known(r)) => Some((at, l, r)),
                _ => None,
            }
        };
        let mut previous = sample(*cursor);
        while *cursor != stop {
            let (i, j) = *cursor;
            // Forward, enter the earlier next step. Backward, leave the
            // later current step. A tie moves both indices atomically.
            let order = if i == stop.0 {
                Ordering::Greater
            } else if j == stop.1 {
                Ordering::Less
            } else {
                let right = self.right?;
                if reverse {
                    right.instants[j].partial_cmp(&self.left.instants[i])?
                } else {
                    self.left.instants[i + 1].partial_cmp(&right.instants[j + 1])?
                }
            };
            let step = |n| if reverse { n - 1 } else { n + 1 };
            if order != Ordering::Greater {
                cursor.0 = step(i);
            }
            if order != Ordering::Less {
                cursor.1 = step(j);
            }
            // Ignore unknown stretches in either direction. The event is
            // dated at the *later known* sample, even when walking back.
            let Some(current) = sample(*cursor) else {
                continue;
            };
            let Some(prior) = previous.replace(current) else {
                continue;
            };
            let ((_, left_previous, right_previous), (at, left, right)) = if reverse {
                (current, prior)
            } else {
                (prior, current)
            };
            if left != left_previous || right != right_previous {
                return Some(Change {
                    at,
                    left_previous,
                    left,
                    right_previous,
                    right,
                });
            }
        }
        None
    }
}

impl Iterator for Changes<'_> {
    type Item = Change;
    fn next(&mut self) -> Option<Change> {
        self.advance(false)
    }
}

impl DoubleEndedIterator for Changes<'_> {
    fn next_back(&mut self) -> Option<Change> {
        self.advance(true)
    }
}

impl Evaluation<'_, '_, '_> {
    fn name(&self) -> &str {
        &self.statement.name
    }

    fn failed(&self, error: &str) -> MeasureResult {
        MeasureResult::failed(self.name(), error)
    }

    fn steps(&self, text: &str) -> Result<&Steps, String> {
        match self.events.get(text) {
            Some(Ok(steps)) => Ok(steps),
            Some(Err(refusal)) => Err(refusal.clone()),
            None => Err(format!("{} is not an event operand", text.trim())),
        }
    }

    /// The value `text` reads at `time`.
    fn value_at(&self, text: &str, time: Value) -> Result<Value, String> {
        match self.steps(text)?.level_at(time) {
            Level::Known(value) => Ok(value),
            Level::Undefined(state) => Err(format!("{} is {state} at {time:e} s", text.trim())),
        }
    }

    /// Whether `text` reads an event trace rather than a sampled waveform.
    fn is_event(&self, text: &str) -> bool {
        matches!(self.events.get(text), Some(Ok(_)))
    }

    /// The first event operand the statement names.
    fn first_event_operand(&self) -> &str {
        waveform_operands(self.statement)
            .into_iter()
            .find(|text| self.is_event(text))
            .map_or("", str::trim)
    }

    /// The refusal for a measure type that has no meaning on a step function.
    fn shapeless(&self, measure: &str, reason: &str) -> MeasureResult {
        self.failed(&format!(
            "{measure} cannot read {}, an event step function: {reason}",
            self.first_event_operand()
        ))
    }

    /// The refusal for a condition that compares a sampled waveform with an
    /// event step function, or `None` when both sides are in one domain.
    fn mixed_condition(&self, condition: &WhenCondition) -> Option<String> {
        let MeasureOperand::Waveform(right) = &condition.right else {
            return None;
        };
        (self.is_event(&condition.left) != self.is_event(right)).then(|| {
            format!(
                "{} = {} compares a sampled waveform with an event step function, and no rule \
                 dates a crossing between a slope and a step. Compare each with a constant \
                 value, and take the delay between the two crossings with TRIG/TARG.",
                condition.left.trim(),
                right.trim()
            )
        })
    }

    fn evaluate(&self, legacy: bool) -> Option<MeasureResult> {
        Some(match &self.statement.measure_type {
            MeasureType::Delay {
                trig,
                targ,
                from,
                to,
                minval,
            } => self.delay(trig, targ, (*from, *to, *minval), legacy),
            MeasureType::When {
                condition,
                from,
                to,
                td,
                minval,
            } => {
                let (lower, upper) = self.point_window(*from, *to, *td);
                match self.when_instant(condition, lower, upper, *minval) {
                    Ok(Some(instant)) => {
                        MeasureResult::success(self.name(), instant).with_event_axis(instant)
                    }
                    Ok(None) => self.failed("WHEN condition not found in the measurement window"),
                    Err(error) => self.failed(&error),
                }
            }
            MeasureType::Find {
                signal,
                at,
                when,
                from,
                to,
                td,
                minval,
            } => self.find(signal, *at, when.as_ref(), (*from, *to, *td), *minval),
            // An event trace has no accepted analog steps of its own, so a
            // Xyce `TD` opens the window at `TD` itself.
            MeasureType::Avg {
                signal,
                from,
                to,
                td,
            } => self.aggregate(signal, delayed(*from, *td), *to, Accumulation::Average),
            MeasureType::Rms {
                signal,
                from,
                to,
                td,
            } => self.aggregate(signal, delayed(*from, *td), *to, Accumulation::RootMeanSquare),
            MeasureType::Integ {
                signal,
                from,
                to,
                td,
            } => self.aggregate(signal, delayed(*from, *td), *to, Accumulation::Integral),
            MeasureType::Min {
                crossing: Some(_), ..
            }
            | MeasureType::Max {
                crossing: Some(_), ..
            }
            | MeasureType::PeakToPeak {
                crossing: Some(_), ..
            } => self.shapeless(
                "RISE, FALL or CROSS",
                "its window counts turns between accepted analog steps, and an event trace has none",
            ),
            MeasureType::Min {
                signal,
                from,
                to,
                td,
                output,
                ..
            } => self.extremum(signal, delayed(*from, *td), *to, *output, false),
            MeasureType::Max {
                signal,
                from,
                to,
                td,
                output,
                ..
            } => self.extremum(signal, delayed(*from, *td), *to, *output, true),
            MeasureType::PeakToPeak {
                signal,
                from,
                to,
                td,
                ..
            } => self.peak_to_peak(signal, delayed(*from, *td), *to),
            MeasureType::Derivative { .. } => self.shapeless("DERIV", "a step has no derivative"),
            MeasureType::FftMetric { .. } => self.shapeless(
                "FFT",
                "a spectrum reads sampled analog values, and an event trace has none",
            ),
            MeasureType::Fourier { .. } => self.shapeless(
                "FOUR",
                "a Fourier series reads accepted analog steps, and an event trace has none",
            ),
            MeasureType::OnOff { .. } => self.shapeless(
                "DUTY",
                "the on/off statistics read accepted analog steps, and an event trace has none",
            ),
            MeasureType::ErrorFunction { .. } | MeasureType::FileError { .. } => self.shapeless(
                "ERR",
                "the error compares sampled values point by point, and a step function has no \
                 samples",
            ),
            MeasureType::Param { .. } | MeasureType::Equation { .. } => return None,
        })
    }

    fn point_window(
        &self,
        from: Option<Value>,
        to: Option<Value>,
        td: Option<Value>,
    ) -> (Value, Value) {
        MeasureEngine::point_measurement_window_bounds(
            self.data.axis,
            &self.statement.analysis,
            from,
            to,
            td,
        )
    }

    /// Every known-to-known change of either operand of `condition`.
    ///
    /// Both operands are step functions or a constant, so the condition can
    /// change only at their step instants. An instant at which either side is
    /// undefined is skipped: the next known instant compares with the last
    /// known one.
    fn changes(&self, condition: &WhenCondition) -> Result<Changes<'_>, String> {
        let left = self.steps(&condition.left)?;
        let (right, constant) = match &condition.right {
            MeasureOperand::Constant(value) => (None, *value),
            MeasureOperand::Waveform(text) => (Some(self.steps(text)?), Value::NAN),
            MeasureOperand::Result(name) => return Err(super::unresolved_result_operand(name)),
        };
        Ok(Changes::new(left, right, constant))
    }

    /// The instant of a `WHEN` condition's requested occurrence inside
    /// `[lower, upper]`, counted as the sampled evaluator counts it: exact on
    /// an event condition, interpolated on a sampled one.
    fn when_instant(
        &self,
        condition: &WhenCondition,
        lower: Value,
        upper: Value,
        minval: Value,
    ) -> Result<Option<Value>, String> {
        if let Some(refusal) = self.mixed_condition(condition) {
            return Err(refusal);
        }
        if !self.is_event(&condition.left) {
            return Ok(first_measure_condition_event(
                condition,
                minval,
                self.data,
                lower,
                upper,
                self.data.segment_starts,
            )?
            .map(|(_, _, instant, _)| instant));
        }
        let changes = self.changes(condition)?;
        let candidates = changes.filter_map(|change| {
            let crossing = measure_condition_crossing(
                change.left_previous,
                change.left,
                change.right_previous,
                change.right,
                minval,
            )?;
            point_event_axis_in_window(change.at, lower, upper, minval).then_some((
                0,
                0.0,
                change.at,
                crossing.current_within_minval,
                crossing.direction,
            ))
        });
        Ok(select_measure_condition_occurrence(
            candidates,
            condition.occurrence.edge,
            condition.occurrence.number,
        )
        .map(|(_, _, instant, _)| instant))
    }

    /// The instant one `TRIG` or `TARG` clause resolves to, counted as the
    /// sampled TrigTarg reading counts it, each clause from its own `TD`: an
    /// event clause at the step that crosses, a sampled clause interpolated
    /// as it always is.
    fn clause_instant(
        &self,
        clause: &TrigSpec,
        td: Option<Value>,
        (from, to, minval): (Option<Value>, Option<Value>, Value),
    ) -> Result<Option<Value>, String> {
        let condition = match &clause.event {
            TriggerEvent::At(target) => {
                let reached = target.is_finite()
                    && delay_at_is_reached(
                        self.data.axis,
                        *target,
                        self.data.segment_starts,
                        minval,
                    );
                return Ok(reached.then_some(*target));
            }
            TriggerEvent::When(condition) => condition,
        };
        if let Some(refusal) = self.mixed_condition(condition) {
            return Err(refusal);
        }
        if !self.is_event(&condition.left) {
            let window = MeasureWindow {
                from,
                to,
                td,
                minval,
            };
            return delay_clause_event(clause, window, self.data, false, None);
        }
        let crossings = self.changes(condition)?;
        let mut crossings = crossings.filter_map(|change| {
            let (edge_previous, edge_current) = condition_edge_samples(
                change.left_previous,
                change.left,
                change.right_previous,
                change.right,
            );
            if edge_current == edge_previous {
                return None;
            }
            let previous = change.left_previous - change.right_previous;
            let current = change.left - change.right;
            let found = current.abs() < minval
                || previous < 0.0 && current > 0.0
                || previous > 0.0 && current < 0.0;
            if !found || !delay_td_accepts_modern_event(change.at, td, minval) {
                return None;
            }
            let requested = !clause.occurrence_explicit
                || match condition.occurrence.edge {
                    EdgeType::Rise => edge_current > edge_previous,
                    EdgeType::Fall => edge_current < edge_previous,
                    EdgeType::Cross => true,
                };
            requested.then_some(change.at)
        });
        let number = condition.occurrence.number;
        Ok(if number < 0 {
            crossings.rev().nth(number.unsigned_abs() - 1)
        } else {
            crossings.nth(number.max(1).unsigned_abs() - 1)
        })
    }

    fn delay(
        &self,
        trig: &TrigSpec,
        targ: &TrigSpec,
        window: (Option<Value>, Option<Value>, Value),
        legacy: bool,
    ) -> MeasureResult {
        if legacy || trig.frac_max.is_some() || targ.frac_max.is_some() {
            return self.failed(
                "the legacy TRIG/TARG reading (FRAC_MAX, or .OPTIONS MEASURE USE_LTTM) reads \
                 sampled waveforms only; an event operand is measured by the standard reading",
            );
        }
        let trigger = match self.clause_instant(trig, trig.td, window) {
            Ok(Some(instant)) => instant,
            Ok(None) => return self.failed("Trigger condition not found"),
            Err(error) => return self.failed(&error),
        };
        let target = match self.clause_instant(targ, targ.td.or(trig.td), window) {
            Ok(Some(instant)) => instant,
            Ok(None) => return self.failed("Target condition not found"),
            Err(error) => return self.failed(&error),
        };
        MeasureResult::success(self.name(), target - trigger)
    }

    fn find(
        &self,
        signal: &str,
        at: Option<Value>,
        when: Option<&WhenCondition>,
        (from, to, td): (Option<Value>, Option<Value>, Option<Value>),
        minval: Value,
    ) -> MeasureResult {
        let (lower, upper) = self.point_window(from, to, td);
        let instant = if let Some(at) = at {
            if !MeasureEngine::axis_in_measurement_window_with_minval(at, lower, upper, minval) {
                return self
                    .failed("AT point is outside the measurement window")
                    .with_event_axis(at);
            }
            let steps = match self.steps(signal) {
                Ok(steps) => steps,
                Err(error) => return self.failed(&error).with_event_axis(at),
            };
            if !(steps.start()..=steps.end).contains(&at) {
                return self
                    .failed("Time point not in simulation range")
                    .with_event_axis(at);
            }
            at
        } else if let Some(condition) = when {
            match self.when_instant(condition, lower, upper, minval) {
                Ok(Some(instant)) => instant,
                Ok(None) => {
                    return self.failed("WHEN condition not found in the measurement window");
                }
                Err(error) => return self.failed(&error),
            }
        } else {
            return self.failed("FIND requires AT= or WHEN condition");
        };
        let value = if self.is_event(signal) {
            self.value_at(signal, instant)
        } else {
            self.sampled_value_at(signal, instant, minval)
        };
        let result = match value {
            Ok(value) => MeasureResult::success(self.name(), value),
            Err(error) => self.failed(&error),
        };
        result.with_event_axis(instant)
    }

    /// A sampled waveform's value at `time`, interpolated between the
    /// accepted points around it as `FIND … AT` interpolates it.
    fn sampled_value_at(&self, signal: &str, time: Value, minval: Value) -> Result<Value, String> {
        let values = lookup_signal(self.data.signals, signal)
            .ok_or_else(|| format!("Signal '{signal}' not found"))?;
        find_at_accepted_points(
            self.data.axis,
            values,
            time,
            minval,
            self.data.segment_starts,
        )?
        .ok_or_else(|| "Time point not in simulation range".to_string())
    }

    /// The part of the analysis inside `FROM`/`TO`, or `None` when the two
    /// do not overlap.
    fn window(
        &self,
        steps: &Steps,
        from: Option<Value>,
        to: Option<Value>,
    ) -> Option<(Value, Value)> {
        let (lower, upper) = MeasureEngine::measurement_window_bounds(self.data.axis, from, to);
        let (lower, upper) = (lower.max(steps.start()), upper.min(steps.end));
        (lower <= upper).then_some((lower, upper))
    }

    /// Visit each level held for a nonempty part of `[lower, upper)`, or
    /// just the value at a one-instant window for extrema. An unknown
    /// level fails the reading at the first stretch it occupies.
    fn visit_window(
        &self,
        signal: &str,
        from: Option<Value>,
        to: Option<Value>,
        include_single_point: bool,
        mut visit: impl FnMut(Value, Value, Value),
    ) -> Result<(), String> {
        let steps = self.steps(signal)?;
        let Some((lower, upper)) = self.window(steps, from, to) else {
            return Err("Empty range".into());
        };
        if include_single_point && lower == upper {
            visit(lower, upper, self.value_at(signal, lower)?);
            return Ok(());
        }
        for (from, to, level) in steps.pieces(lower, upper) {
            match level {
                Level::Known(value) => visit(from, to, value),
                Level::Undefined(state) => {
                    return Err(format!(
                        "{} is {state} over [{from:e} s, {to:e} s), inside the measurement window",
                        signal.trim()
                    ));
                }
            }
        }
        Ok(())
    }

    fn aggregate(
        &self,
        signal: &str,
        from: Option<Value>,
        to: Option<Value>,
        aggregate: Accumulation,
    ) -> MeasureResult {
        if matches!((from, to), (Some(from), Some(to)) if from > to) {
            return self.failed("Empty range");
        }
        let mut window = WindowedIntegral::default();
        if let Err(error) = self.visit_window(signal, from, to, false, |from, to, value| {
            window.add(
                aggregate,
                value,
                value,
                ScaledValue::new(to).plus(ScaledValue::new(-from)),
            );
        }) {
            return self.failed(&error);
        }
        match window.value(aggregate, 1.0) {
            Some(value) => MeasureResult::success(self.name(), value),
            None => self.failed("Empty range"),
        }
    }

    fn extremum(
        &self,
        signal: &str,
        from: Option<Value>,
        to: Option<Value>,
        output: ExtremaOutput,
        is_max: bool,
    ) -> MeasureResult {
        let mut selected: Option<(Value, Value)> = None;
        if let Err(error) = self.visit_window(signal, from, to, true, |instant, _, value| {
            let replaces = selected.is_none_or(|(_, extreme)| {
                if is_max {
                    value > extreme
                } else {
                    value < extreme
                }
            });
            if replaces {
                selected = Some((instant, value));
            }
        }) {
            return self.failed(&error);
        }
        let Some((instant, value)) = selected else {
            return self.failed("Empty range");
        };
        let mut result = MeasureResult::success(self.name(), value);
        if output == ExtremaOutput::IndependentAxis {
            result = result.with_output_projection(instant);
        }
        result.with_event_axis(instant)
    }

    fn peak_to_peak(&self, signal: &str, from: Option<Value>, to: Option<Value>) -> MeasureResult {
        let (mut minimum, mut maximum) = (Value::INFINITY, Value::NEG_INFINITY);
        if let Err(error) = self.visit_window(signal, from, to, true, |_, _, value| {
            minimum = minimum.min(value);
            maximum = maximum.max(value);
        }) {
            return self.failed(&error);
        }
        MeasureResult::success(self.name(), maximum - minimum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(points: &[(Value, Level)], end: Value) -> Steps {
        Steps::new(points.iter().copied(), 0.0, end)
    }

    #[test]
    fn an_operand_is_an_accessor_around_one_name() {
        assert_eq!(event_operand("D(q)"), Some((Domain::Digital, "q")));
        assert_eq!(event_operand(" e( x1.w ) "), Some((Domain::Real, "x1.w")));
        assert_eq!(event_operand("V(q)"), None);
        assert_eq!(event_operand("D(a,b)"), None);
        assert_eq!(event_operand("D()"), None);
        assert_eq!(event_operand("DERIV"), None);
    }

    #[test]
    fn a_step_function_is_right_continuous_and_collapses_repeats() {
        let one = Level::Known(1.0);
        let zero = Level::Known(0.0);
        let series = steps(
            &[
                (0.0, zero),
                (2.0, one),
                (2.0, zero),
                (3.0, zero),
                (5.0, zero),
                (5.0, Level::Undefined('z')),
                (5.0, one),
                (8.0, Level::Undefined('x')),
                (8.0, one),
            ],
            10.0,
        );
        assert_eq!(series.instants, vec![0.0, 5.0]);
        assert_eq!(series.level_at(4.999), zero);
        assert_eq!(series.level_at(5.0), one);
        assert_eq!(series.level_at(10.0), one);
    }

    #[test]
    fn pieces_clip_the_held_step_and_exclude_a_change_at_the_upper_bound() {
        let high = Level::Known(1.0);
        let low = Level::Known(0.0);
        let series = steps(
            &[(2.0, high), (5.0, low), (7.0, Level::Undefined('z'))],
            10.0,
        );
        let before = 5.0_f64.next_down();
        assert_eq!(
            series.pieces(before, 7.0).collect::<Vec<_>>(),
            [(before, 5.0, high), (5.0, 7.0, low)]
        );
        assert_eq!(
            series.pieces(5.0, 6.0).collect::<Vec<_>>(),
            [(5.0, 6.0, low)]
        );
        assert!(series.pieces(5.0, 5.0).next().is_none());
    }

    #[test]
    fn changes_merge_simultaneous_steps_and_skip_unknown_gaps_from_either_end() {
        use Level::{Known, Undefined};
        let left = steps(
            &[
                (0.0, Known(0.0)),
                (1.0, Known(1.0)),
                (2.0, Known(0.0)),
                (2.0, Known(1.0)),
                (3.0, Undefined('x')),
                (4.0, Known(1.0)),
                (5.0, Undefined('z')),
                (7.0, Known(0.0)),
            ],
            8.0,
        );
        let right = steps(
            &[
                (0.0, Known(0.0)),
                (1.0, Known(1.0)),
                (3.0, Known(0.0)),
                (6.0, Known(1.0)),
                (8.0, Known(0.0)),
            ],
            8.0,
        );
        let mut both = Changes::new(&left, Some(&right), 0.0).map(|change| change.at);
        assert_eq!(both.next(), Some(1.0));
        assert_eq!(both.next_back(), Some(8.0));
        assert_eq!(both.next_back(), Some(7.0));
        assert_eq!(both.next(), Some(4.0));
        assert_eq!(both.next_back(), None);
        assert_eq!(both.next(), None);
        let mut one = Changes::new(&left, None, 0.5).map(|change| change.at);
        assert_eq!(one.next_back(), Some(7.0));
        assert_eq!(one.next(), Some(1.0));
        assert_eq!(one.next(), None);
    }

    #[test]
    fn a_trace_that_starts_late_is_undefined_until_it_starts() {
        let series = steps(&[(2.0, Level::Known(1.0))], 4.0);
        assert_eq!(series.level_at(1.0), Level::Undefined('x'));
        assert_eq!(
            series.pieces(0.0, 4.0).collect::<Vec<_>>(),
            vec![
                (0.0, 2.0, Level::Undefined('x')),
                (2.0, 4.0, Level::Known(1.0))
            ]
        );
    }

    #[test]
    fn a_full_width_bus_changes_once_for_a_shared_step() {
        let members = (0..MAX_EXACT_BUS_BITS)
            .map(|bit| {
                steps(
                    &[
                        (0.0, Level::Known(1.0)),
                        (1.0, Level::Known(0.0)),
                        (bit as Value + 2.0, Level::Known(1.0)),
                    ],
                    55.0,
                )
            })
            .collect::<Vec<_>>();
        let word = bus_steps(&members, 0.0, 55.0);
        let full = Level::Known(9_007_199_254_740_991.0);
        assert_eq!(word.instants.len(), 55);
        assert_eq!(word.level_at(0.0), full);
        assert_eq!(word.level_at(1.0), Level::Known(0.0));
        assert_eq!(word.level_at(2.0), Level::Known(4_503_599_627_370_496.0));
        assert_eq!(word.level_at(54.0), full);
    }

    #[test]
    fn a_bus_word_is_msb_first_and_x_beats_z() {
        let bit = Level::Known;
        let msb = steps(&[(0.0, bit(1.0))], 3.0);
        let lsb = steps(
            &[
                (0.0, bit(0.0)),
                (1.0, bit(1.0)),
                (2.0, Level::Undefined('z')),
            ],
            3.0,
        );
        let word = bus_steps(&[msb, lsb], 0.0, 3.0);
        assert_eq!(word.level_at(0.5), bit(2.0));
        assert_eq!(word.level_at(1.0), bit(3.0));
        assert_eq!(word.level_at(2.5), Level::Undefined('z'));
        let x = steps(&[(0.0, Level::Undefined('x'))], 3.0);
        let z = steps(&[(0.0, Level::Undefined('z'))], 3.0);
        assert_eq!(
            bus_steps(&[z, x], 0.0, 3.0).level_at(1.0),
            Level::Undefined('x')
        );
    }
}
