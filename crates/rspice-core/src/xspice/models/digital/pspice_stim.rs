//! Playback substrate for the PSpice `U<name> STIM(...)` digital stimulus.
//!
//! The netlist front end compiles a `STIM` command list into a canonical
//! *stimulus program* string and attaches it to a `pspice_d_stim` code-model
//! instance. This module owns the other half of that contract: it decodes the
//! program, expands it into a transition table bounded by the transient stop
//! time, and replays the table onto an event-driven digital output vector.
//!
//! Keeping the loop expansion here rather than in the parser is what makes
//! `GOTO <label> -1 TIMES` (repeat forever) representable at all: the parser
//! cannot know `tstop`, so a forever loop has no finite table until run time.
//!
//! # Program grammar
//!
//! ```text
//! program := "W" width ( " " instruction )*
//! instruction := "V" ":" origin ":" time ":" bits      -- drive a bus value
//!              | "G" ":" origin ":" time ":" target ":" count  -- goto
//!              | "I" ":" origin ":" time ":" step      -- increment value
//!              | "D" ":" origin ":" time ":" step      -- decrement value
//!              | "P" ":" count                          -- repeat block start
//!              | "E"                                    -- repeat block end
//! origin := "A" (absolute time) | "R" (relative to the previous command)
//! time := seconds, Rust `{:?}` float formatting
//! bits := exactly `width` characters drawn from `0`, `1`, `X`, `Z`, MSB first
//! target := instruction index, already resolved from the source `LABEL=`
//! count := iteration count; `-1` means forever
//! ```
//!
//! A U-device supplies the compiled program. Direct code-model cards can
//! also supply it, so the decoder checks its shape before playback.

use super::sources::{
    D_SOURCE_EMITTED_ROW, D_SOURCE_NO_ROW, D_SOURCE_SCHEDULED_ROW, DSourceRow, DSourceRows,
    d_source_play_rows,
};
use super::*;
use crate::Value;
use crate::xspice::{CmError, EvaluationPhase, InputDataFileParameter, data_file};
use std::sync::{Arc, OnceLock};

/// PSpice `STIM` digital stimulus playback.
#[derive(Debug, Default)]
pub(crate) struct PspiceDigitalStimulus;

/// Instance parameter carrying the compiled stimulus program.
///
/// The netlist front end spells this name literally: `netlist` sits below
/// `xspice` in the layer order and may not read a constant from it.
const STIM_PROGRAM_PARAM: &str = "stim_program";

const STIM_ROWS_RESOURCE: &str = "xspice.pspice_d_stim.rows";
/// How far past the horizon a transition still counts as at it, when the
/// program is expanded. Not a test of the clock: a row a little past the stop
/// time is expanded and never reached, which costs one row.
const STIM_TIME_EPSILON: Value = 1e-18;

/// Extra jumps allowed in loops that emit no transitions.
const STIM_CONTROL_SLACK: usize = 4096;

//=============================================================================
// Program representation
//=============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StimOrigin {
    /// Absolute time in seconds, from the start of the current REPEAT iteration.
    Absolute,
    /// An absolute time inside a GOTO loop, converted on its first pass.
    GotoAbsolute,
    /// A converted absolute time. On a taken jump the targeted transition
    /// runs at the GOTO's instant. An explicit +delay is still a delay.
    GotoDelay,
    /// Offset from the previously executed command's time.
    Relative,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct StimTime {
    origin: StimOrigin,
    seconds: Value,
}

impl StimTime {
    fn resolve(&mut self, previous: Option<Value>, start: Value, jumped: bool) -> CmResult<Value> {
        let current = previous.unwrap_or_default();
        let mut next = match self.origin {
            StimOrigin::Absolute | StimOrigin::GotoAbsolute => start + self.seconds,
            StimOrigin::GotoDelay if jumped => current,
            StimOrigin::GotoDelay | StimOrigin::Relative => current + self.seconds,
        };
        if !next.is_finite() {
            return Err(stim_program_error("stimulus time overflows"));
        }
        if previous.is_some() && next < current {
            // A relative sum and the same absolute instant can round apart.
            if next.next_up() < current {
                return Err(stim_program_error(format!(
                    "stimulus goes back in time, to {next:e} s after {current:e} s"
                )));
            }
            next = current;
        }
        if self.origin == StimOrigin::GotoAbsolute {
            self.origin = StimOrigin::GotoDelay;
            self.seconds = next - current;
        }
        Ok(next)
    }
}

#[derive(Debug, Clone, PartialEq)]
enum StimInstruction {
    /// Drive the output bus with an explicit per-bit pattern.
    Drive { time: StimTime, bits: Vec<StimBit> },
    /// Jump to `target`, at most `count` times (`-1` meaning forever).
    Goto {
        time: StimTime,
        target: usize,
        count: i64,
    },
    /// Add `step` to the bus interpreted as an unsigned integer.
    Increment { time: StimTime, step: u64 },
    /// Subtract `step` from the bus interpreted as an unsigned integer.
    Decrement { time: StimTime, step: u64 },
    /// Open a repeat block iterating `count` times (`-1` meaning forever).
    Repeat { count: i64 },
    /// Close the innermost repeat block.
    EndRepeat,
}

impl StimInstruction {
    fn time_mut(&mut self) -> Option<&mut StimTime> {
        match self {
            Self::Drive { time, .. }
            | Self::Goto { time, .. }
            | Self::Increment { time, .. }
            | Self::Decrement { time, .. } => Some(time),
            Self::Repeat { .. } | Self::EndRepeat => None,
        }
    }
}

/// One decoded value character position of the output bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StimBit {
    Zero,
    One,
    Unknown,
    HighZ,
}

impl StimBit {
    fn from_program_char(character: char) -> Option<Self> {
        match character {
            '0' => Some(Self::Zero),
            '1' => Some(Self::One),
            'X' => Some(Self::Unknown),
            'Z' => Some(Self::HighZ),
            _ => None,
        }
    }

    fn digital_value(self) -> DigitalValue {
        match self {
            Self::Zero => DigitalValue::zero(),
            Self::One => DigitalValue::one(),
            Self::Unknown => DigitalValue::unknown(),
            Self::HighZ => DigitalValue::high_z(),
        }
    }

    /// Numeric weight for `INCR BY` / `DECR BY`, absent for non-numeric bits.
    fn numeric_bit(self) -> Option<u64> {
        match self {
            Self::Zero => Some(0),
            Self::One => Some(1),
            Self::Unknown | Self::HighZ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct StimProgram {
    width: usize,
    instructions: Vec<StimInstruction>,
}

//=============================================================================
// Program decoding
//=============================================================================

fn stim_program_error(message: impl Into<String>) -> CmError {
    CmError::EvaluationError(format!("pspice_d_stim: {}", message.into()))
}

fn decode_program(program: &str) -> CmResult<StimProgram> {
    let mut tokens = program.split_ascii_whitespace();
    let header = tokens
        .next()
        .ok_or_else(|| stim_program_error("stimulus program is empty"))?;
    let width = header
        .strip_prefix('W')
        .and_then(|digits| digits.parse::<usize>().ok())
        .ok_or_else(|| {
            stim_program_error(format!(
                "stimulus program must start with a 'W<width>' header, found '{header}'"
            ))
        })?;
    if width == 0 {
        return Err(stim_program_error("stimulus program declares zero outputs"));
    }

    let mut instructions = Vec::new();
    // Each target must have the same enclosing REPEAT as the jump to it.
    // Record the opening instruction plus one (zero outside any repeat).
    // A jump across an entire block is fine. A jump through one end of a
    // block would leak a frame or pop the wrong one.
    let mut scopes = Vec::new();
    let mut scope = 0;
    for token in tokens {
        let instruction = decode_instruction(token, width)?;
        scopes.push(scope);
        match instruction {
            StimInstruction::Repeat { .. } => scope = scopes.len(),
            StimInstruction::EndRepeat => {
                if scope == 0 {
                    return Err(stim_program_error("ENDREPEAT has no matching REPEAT"));
                }
                scope = scopes[scope - 1];
            }
            StimInstruction::Goto { target, .. } => {
                let target_scope = scopes.get(target).ok_or_else(|| {
                    stim_program_error(format!("GOTO target {target} must name a previous label"))
                })?;
                if *target_scope != scope {
                    return Err(stim_program_error(
                        "GOTO cannot enter or leave a REPEAT block",
                    ));
                }
            }
            _ => {}
        }
        instructions.push(instruction);
    }
    if scope != 0 {
        return Err(stim_program_error("REPEAT has no matching ENDREPEAT"));
    }
    // On a GOTO's first pass PSpice converts absolute times in the loop
    // into delays from the previous command. Mark the union of the loop
    // bodies in one backwards pass, including the jumps themselves.
    let mut first = instructions.len();
    for (pc, instruction) in instructions.iter_mut().enumerate().rev() {
        if let StimInstruction::Goto { target, .. } = instruction {
            first = first.min(*target);
        }
        if pc >= first
            && let Some(time) = instruction.time_mut()
            && time.origin == StimOrigin::Absolute
        {
            time.origin = StimOrigin::GotoAbsolute;
        }
    }
    Ok(StimProgram {
        width,
        instructions,
    })
}

fn decode_instruction(token: &str, width: usize) -> CmResult<StimInstruction> {
    let mut fields = token.split(':');
    let opcode = fields
        .next()
        .ok_or_else(|| stim_program_error(format!("empty stimulus instruction '{token}'")))?;
    let malformed = || stim_program_error(format!("malformed stimulus instruction '{token}'"));

    let instruction = match opcode {
        "V" => {
            let time = decode_time(fields.next().ok_or_else(malformed)?, fields.next())?;
            let bits = decode_bits(fields.next().ok_or_else(malformed)?, width)?;
            StimInstruction::Drive { time, bits }
        }
        "G" => {
            let time = decode_time(fields.next().ok_or_else(malformed)?, fields.next())?;
            let target = fields
                .next()
                .and_then(|value| value.parse::<usize>().ok())
                .ok_or_else(malformed)?;
            let count = fields
                .next()
                .and_then(|value| value.parse::<i64>().ok())
                .filter(|&count| count >= -1)
                .ok_or_else(malformed)?;
            StimInstruction::Goto {
                time,
                target,
                count,
            }
        }
        "I" | "D" => {
            // A direct code-model card can bypass the U-device parser's
            // width check. Only numeric steps are limited to a u64.
            if width > u64::BITS as usize {
                return Err(stim_program_error(format!(
                    "cannot step a {width}-bit bus; INCR and DECR support at most 64 bits"
                )));
            }
            let time = decode_time(fields.next().ok_or_else(malformed)?, fields.next())?;
            let step = fields
                .next()
                .and_then(|value| value.parse::<u64>().ok())
                .ok_or_else(malformed)?;
            if opcode == "I" {
                StimInstruction::Increment { time, step }
            } else {
                StimInstruction::Decrement { time, step }
            }
        }
        "P" => {
            let count = fields
                .next()
                .and_then(|value| value.parse::<i64>().ok())
                .filter(|&count| count == -1 || count > 0)
                .ok_or_else(malformed)?;
            StimInstruction::Repeat { count }
        }
        "E" => StimInstruction::EndRepeat,
        other => {
            return Err(stim_program_error(format!(
                "unknown stimulus opcode '{other}' in '{token}'"
            )));
        }
    };
    if fields.next().is_some() {
        return Err(malformed());
    }
    Ok(instruction)
}

fn decode_time(origin: &str, seconds: Option<&str>) -> CmResult<StimTime> {
    let origin = match origin {
        "A" => StimOrigin::Absolute,
        "R" => StimOrigin::Relative,
        other => {
            return Err(stim_program_error(format!(
                "stimulus time origin must be 'A' or 'R', found '{other}'"
            )));
        }
    };
    let seconds = seconds
        .and_then(|value| value.parse::<Value>().ok())
        .filter(|value| value.is_finite())
        .ok_or_else(|| stim_program_error("stimulus time must be a finite number of seconds"))?;
    Ok(StimTime { origin, seconds })
}

fn decode_bits(bits: &str, width: usize) -> CmResult<Vec<StimBit>> {
    let decoded = bits
        .chars()
        .map(StimBit::from_program_char)
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| {
            stim_program_error(format!(
                "stimulus value '{bits}' contains a character outside 0/1/X/Z"
            ))
        })?;
    if decoded.len() != width {
        return Err(stim_program_error(format!(
            "stimulus value '{bits}' has {} bits but the bus is {width} wide",
            decoded.len()
        )));
    }
    Ok(decoded)
}

//=============================================================================
// FSTIM: a PSpice stimulus file
//=============================================================================

/// Instance parameter naming the PSpice stimulus file an FSTIM replays.
///
/// Spelled literally by the netlist front end, as `stim_program` is.
const STIM_FILE_PARAM: &str = "stim_file";

/// Instance parameter naming, in output order, the file's signal each output
/// replays, separated by spaces.
const STIM_SIGNALS_PARAM: &str = "stim_signals";

/// A stimulus file the deck wrote wrong: unlike a program, which the front
/// end generates, a file is the user's own.
fn stim_file_error(message: impl Into<String>) -> CmError {
    CmError::InvalidParameter {
        name: STIM_FILE_PARAM.to_string(),
        message: message.into(),
    }
}

/// The program a PSpice stimulus file drives `signals` with, in order.
///
/// The file's header names its signals, binary ones alone and `OCT(...)` or
/// `HEX(...)` groups of three or four, msb first, with an optional
/// `TIMESCALE=` line; a blank line ends it. Each transition after it is a
/// time, absolute or `+` relative to the one before and scaled by the
/// timescale, then one value character per column, spaces between them
/// ignored. `*` starts a comment line and `;` a comment.
fn decode_stimulus_file(
    text: &str,
    path: &str,
    signals: &[&str],
    value_limit: usize,
) -> CmResult<StimProgram> {
    let error =
        |line: usize, message: String| stim_file_error(format!("'{path}' line {line}: {message}"));
    let mut lines = text
        .lines()
        .enumerate()
        .map(|(index, line)| (index + 1, stimulus_line(line)));

    let mut timescale = 1.0;
    let mut columns: Vec<Vec<String>> = Vec::new();
    let mut header_started = false;
    for (number, line) in lines.by_ref() {
        let Some(line) = line else {
            continue;
        };
        if line.is_empty() {
            if header_started {
                break;
            }
            continue;
        }
        header_started = true;
        if let Some(value) = line
            .split_once('=')
            .filter(|(name, _)| name.trim().eq_ignore_ascii_case("TIMESCALE"))
            .map(|(_, value)| value.trim())
        {
            timescale = stimulus_time(value)
                .filter(|scale| *scale > 0.0)
                .ok_or_else(|| {
                    error(
                        number,
                        format!("TIMESCALE '{value}' is not a positive time"),
                    )
                })?;
            continue;
        }
        stimulus_header(line, &mut columns).map_err(|message| error(number, message))?;
    }
    if columns.is_empty() {
        return Err(stim_file_error(format!("'{path}' names no signals")));
    }

    let mut picks = Vec::with_capacity(signals.len());
    for signal in signals {
        let pick = columns.iter().enumerate().find_map(|(column, names)| {
            names
                .iter()
                .position(|name| name.eq_ignore_ascii_case(signal))
                .map(|bit| (column, bit))
        });
        picks.push(
            pick.ok_or_else(|| stim_file_error(format!("'{path}' has no signal named {signal}")))?,
        );
    }

    let mut instructions = Vec::new();
    let mut previous = 0.0;
    for (number, line) in lines {
        let Some(line) = line.filter(|line| !line.is_empty()) else {
            continue;
        };
        // Like d_source, retain one timestamp and the selected outputs per
        // row. Even rows past the transient horizon are decoded here.
        let requested = instructions
            .len()
            .saturating_add(1)
            .saturating_mul(signals.len().saturating_add(1));
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::ExternalDataValues,
            requested,
            value_limit,
        )
        .map_err(|limit| error(number, limit.to_string()))?;
        let (relative, rest) = match line.strip_prefix('+') {
            Some(rest) => (true, rest.trim_start()),
            None => (false, line),
        };
        let (time_text, values) = rest
            .split_once(char::is_whitespace)
            .ok_or_else(|| error(number, "has a time but no values".to_string()))?;
        let offset = stimulus_time(time_text)
            .ok_or_else(|| error(number, format!("'{time_text}' is not a time")))?
            * timescale;
        let time = if relative { previous + offset } else { offset };
        if !time.is_finite() {
            return Err(error(
                number,
                format!("stimulus time '{time_text}' overflows"),
            ));
        }
        if time < previous {
            return Err(error(
                number,
                format!("goes back in time, to {time:e} s after {previous:e} s"),
            ));
        }
        previous = time;
        let values: Vec<char> = values.chars().filter(|ch| !ch.is_whitespace()).collect();
        if values.len() != columns.len() {
            return Err(error(
                number,
                format!(
                    "has {} values for the {} columns the header names",
                    values.len(),
                    columns.len()
                ),
            ));
        }
        let bits = picks
            .iter()
            .map(|&(column, bit)| stimulus_bit(values[column], columns[column].len(), bit))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|message| error(number, message))?;
        instructions.push(StimInstruction::Drive {
            time: StimTime {
                origin: StimOrigin::Absolute,
                seconds: time,
            },
            bits,
        });
    }
    Ok(StimProgram {
        width: signals.len(),
        instructions,
    })
}

/// A stimulus file line without its comment, trimmed; `None` for a comment
/// line.
fn stimulus_line(line: &str) -> Option<&str> {
    if line.trim_start().starts_with('*') {
        return None;
    }
    Some(line.split(';').next().unwrap_or_default().trim())
}

/// A time in seconds, with SPICE's scale suffixes: `45ns`, `1.2e-8`, `10`.
fn stimulus_time(text: &str) -> Option<Value> {
    let unsigned = text.strip_prefix('+').unwrap_or(text);
    data_file::parse_numeric_prefix_len(unsigned)?;
    let value = data_file::parse_ngspice_spice_value(unsigned);
    value.is_finite().then_some(value)
}

/// Add the columns one header line names to `columns`.
fn stimulus_header(line: &str, columns: &mut Vec<Vec<String>>) -> Result<(), String> {
    let mut rest = line;
    loop {
        rest = rest.trim_start_matches(|ch: char| ch.is_whitespace() || ch == ',');
        if rest.is_empty() {
            return Ok(());
        }
        let upper = rest.get(..4).map(str::to_ascii_uppercase);
        let radix = match upper.as_deref() {
            Some("OCT(") => Some(("OCT", 3)),
            Some("HEX(") => Some(("HEX", 4)),
            _ => None,
        };
        if let Some((function, width)) = radix {
            let body = &rest[4..];
            let close = body
                .find(')')
                .ok_or_else(|| format!("{function}( has no closing parenthesis"))?;
            let names: Vec<String> = body[..close]
                .split(|ch: char| ch.is_whitespace() || ch == ',')
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect();
            if names.len() != width {
                return Err(format!(
                    "{function}(...) groups {} signals; it takes exactly {width}",
                    names.len()
                ));
            }
            columns.push(names);
            rest = &body[close + 1..];
        } else {
            let end = rest
                .find(|ch: char| ch.is_whitespace() || ch == ',')
                .unwrap_or(rest.len());
            columns.push(vec![rest[..end].to_string()]);
            rest = &rest[end..];
        }
    }
}

/// Bit `bit`, msb first, of a column `width` signals wide holding `value`.
fn stimulus_bit(value: char, width: usize, bit: usize) -> Result<StimBit, String> {
    let upper = value.to_ascii_uppercase();
    match upper {
        'X' => Ok(StimBit::Unknown),
        'Z' => Ok(StimBit::HighZ),
        // RSpice's digital states are levels and strengths, without the
        // rising and falling states PSpice's ambiguity timing adds; STIM
        // refuses them the same way. F is fifteen in a HEX column.
        'R' => Err(transition_state(upper)),
        'F' if width != 4 => Err(transition_state(upper)),
        _ => {
            let digit = upper
                .to_digit(16)
                .filter(|digit| (*digit as usize) < (1 << width))
                .ok_or_else(|| format!("'{value}' is not a value of a {width}-signal column"))?;
            Ok(if (digit >> (width - 1 - bit)) & 1 == 1 {
                StimBit::One
            } else {
                StimBit::Zero
            })
        }
    }
}

fn transition_state(state: char) -> String {
    format!(
        "has the transition state '{state}'; RSpice's digital states are 0, 1, X and Z, so \
         write the settled level instead"
    )
}

//=============================================================================
// Expansion
//=============================================================================

#[derive(Debug)]
struct StimRowsResource {
    key: StimRowsKey,
    rows: Arc<DSourceRows>,
}

#[derive(Debug, PartialEq)]
struct StimRowsKey {
    source: StimSource,
    width: usize,
    horizon: Value,
    max_values: usize,
    max_bytes: usize,
}

#[derive(Debug, PartialEq, Eq)]
enum StimSource {
    Program(u64),
    File {
        path: u64,
        signals: u64,
        stamp: Option<data_file::DataFileStamp>,
    },
}

struct RepeatFrame {
    first: usize,
    remaining: i64,
    start: Value,
}

/// Expand `program` into every transition at or before `horizon`.
///
/// `max_rows` bounds the table; a program that would emit more is a resource
/// refusal, not a truncation, so a deck never silently loses stimulus.
fn expand_program(
    mut program: StimProgram,
    horizon: Value,
    max_rows: usize,
) -> CmResult<DSourceRows> {
    let width = program.width;
    let mut rows = DSourceRows {
        width,
        rows: Vec::new(),
        values: Vec::new(),
    };
    let mut bits = vec![StimBit::Unknown; width];
    let mut previous = None;
    let mut pc = 0usize;
    let mut repeat_stack: Vec<RepeatFrame> = Vec::new();
    let mut silent_jumps = max_rows.saturating_add(STIM_CONTROL_SLACK);
    let mut last_drive = None;
    let mut forever_jump = None;
    let mut jumped = false;
    while let Some(instruction) = program.instructions.get_mut(pc) {
        let current_pc = pc;
        let emitted = rows.rows.len();
        if let Some(at) = instruction.time_mut() {
            let start = repeat_stack.last().map_or(0.0, |frame| frame.start);
            let next = at.resolve(previous, start, jumped)?;
            if next > horizon + STIM_TIME_EPSILON {
                break;
            }
            previous = Some(next);
        }
        jumped = false;
        let time = previous.unwrap_or_default();
        match instruction {
            StimInstruction::Drive { bits: pattern, .. } => {
                bits.clone_from(pattern);
                push_row(&mut rows, time, &bits, max_rows)?;
                pc += 1;
            }
            StimInstruction::Increment { step, .. } => {
                bits = stepped_bits(&bits, *step, true);
                push_row(&mut rows, time, &bits, max_rows)?;
                pc += 1;
            }
            StimInstruction::Decrement { step, .. } => {
                bits = stepped_bits(&bits, *step, false);
                push_row(&mut rows, time, &bits, max_rows)?;
                pc += 1;
            }
            StimInstruction::Goto { target, count, .. } => {
                if *count != 0 {
                    if *count > 0 {
                        *count -= 1;
                    } else if forever_jump.replace((pc, time)) == Some((pc, time)) {
                        return Err(stim_program_error(
                            "infinite GOTO loop does not advance time",
                        ));
                    }
                    pc = *target;
                    jumped = true;
                } else {
                    pc += 1;
                }
            }
            StimInstruction::Repeat { count } => {
                pc += 1;
                repeat_stack.push(RepeatFrame {
                    first: pc,
                    remaining: *count,
                    start: time,
                });
            }
            StimInstruction::EndRepeat => {
                let frame = repeat_stack.last_mut().ok_or_else(|| {
                    stim_program_error("stimulus ENDREPEAT has no matching REPEAT")
                })?;
                if frame.remaining < 0 || frame.remaining > 1 {
                    if frame.remaining > 1 {
                        frame.remaining -= 1;
                    } else if frame.start == time {
                        return Err(stim_program_error("REPEAT FOREVER does not advance time"));
                    }
                    frame.start = time;
                    pc = frame.first;
                } else {
                    repeat_stack.pop();
                    pc += 1;
                }
            }
        }
        if rows.rows.len() != emitted {
            last_drive = Some(current_pc);
        } else if pc <= current_pc
            && !last_drive.is_some_and(|drive| (pc..=current_pc).contains(&drive))
        {
            // A productive loop already consumes its row allowance. Bound
            // backwards jumps in silent loops separately, including waits.
            silent_jumps = silent_jumps.checked_sub(1).ok_or_else(|| {
                stim_program_error(
                    "stimulus exceeded its interpreter budget in a loop without transitions",
                )
            })?;
        }
    }
    Ok(rows)
}

fn push_row(
    rows: &mut DSourceRows,
    time: Value,
    bits: &[StimBit],
    max_rows: usize,
) -> CmResult<()> {
    if rows.rows.len() >= max_rows {
        return Err(stim_program_error(format!(
            "stimulus program expands past the {max_rows}-transition resource limit"
        )));
    }
    rows.rows.try_reserve(1).map_err(|error| {
        stim_program_error(format!("unable to reserve a stimulus transition: {error}"))
    })?;
    rows.values.try_reserve(bits.len()).map_err(|error| {
        stim_program_error(format!(
            "unable to reserve stimulus transition values: {error}"
        ))
    })?;
    rows.rows.push(DSourceRow { time });
    rows.values
        .extend(bits.iter().map(|bit| bit.digital_value()));
    Ok(())
}

/// Apply `INCR BY` / `DECR BY` to the bus read as an MSB-first unsigned integer.
///
/// PSpice defines the stepping only over numeric bus values. A bus carrying any
/// `X` or `Z` bit has no integer to step, so the whole bus becomes unknown —
/// the same fail-visible choice the digital primitives make when an operand is
/// unknown, rather than inventing a value for the undefined bits.
fn stepped_bits(bits: &[StimBit], step: u64, increment: bool) -> Vec<StimBit> {
    let width = bits.len();
    let Some(current) = bits.iter().try_fold(0u64, |accumulator, bit| {
        bit.numeric_bit().map(|value| (accumulator << 1) | value)
    }) else {
        return vec![StimBit::Unknown; width];
    };
    let modulus = if width >= 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    };
    let next = if increment {
        current.wrapping_add(step)
    } else {
        current.wrapping_sub(step)
    } & modulus;
    (0..width)
        .map(|index| {
            let shift = width - 1 - index;
            if (next >> shift) & 1 == 1 {
                StimBit::One
            } else {
                StimBit::Zero
            }
        })
        .collect()
}

//=============================================================================
// Run-time playback
//=============================================================================

fn stim_program_param(ctx: &CmContext) -> &str {
    ctx.string_param(STIM_PROGRAM_PARAM).unwrap_or("")
}

/// Expansion horizon.
///
/// Outside `.tran` there is no future to expand into: only the transitions at
/// or before time zero can affect an operating point or a DC sweep.
fn stim_horizon(ctx: &CmContext) -> Value {
    ctx.transient_stop_time().unwrap_or(0.0)
}

fn stim_file_param(ctx: &CmContext) -> &str {
    ctx.string_param(STIM_FILE_PARAM).unwrap_or("").trim()
}

/// Parameter revisions travel with the context and its resources. Checking
/// them avoids copying and comparing the whole program on every evaluation.
fn stim_rows_key(ctx: &CmContext) -> StimRowsKey {
    let limits = ctx.resource_limits();
    let revision = |name| ctx.string_param_revision(name).unwrap_or(0);
    let source = match stim_file_param(ctx) {
        "" => StimSource::Program(revision(STIM_PROGRAM_PARAM)),
        file => StimSource::File {
            path: revision(STIM_FILE_PARAM),
            signals: revision(STIM_SIGNALS_PARAM),
            stamp: data_file::virtual_data_file_stamp(file),
        },
    };
    StimRowsKey {
        source,
        width: ctx.port_width("out"),
        horizon: stim_horizon(ctx),
        max_values: limits.max_external_data_values,
        max_bytes: limits.max_external_data_bytes,
    }
}

/// The program the instance replays: its stimulus file's, when it names
/// one, else its compiled `stim_program`.
fn decode_source(ctx: &CmContext) -> CmResult<(StimProgram, Option<data_file::DataFileStamp>)> {
    let check_width = |width: usize| {
        let connected = ctx.port_width("out");
        if width != connected {
            return Err(stim_program_error(format!(
                "stimulus declares {width} signals but 'out' has {connected} connected outputs"
            )));
        }
        Ok(())
    };
    let file = stim_file_param(ctx);
    if file.is_empty() {
        let program = decode_program(stim_program_param(ctx))?;
        check_width(program.width)?;
        return Ok((program, None));
    }
    let signals: Vec<&str> = ctx
        .string_param(STIM_SIGNALS_PARAM)
        .unwrap_or("")
        .split_whitespace()
        .collect();
    check_width(signals.len())?;
    let (text, stamp) = data_file::read_to_string_with_stamp_limited(
        file,
        ctx.resource_limits().max_external_data_bytes,
    )
    .map_err(|error| stim_file_error(format!("cannot read '{file}': {error}")))?;
    let program = decode_stimulus_file(
        &text,
        file,
        &signals,
        ctx.resource_limits().max_external_data_values,
    )?;
    Ok((program, data_file::loaded_virtual_data_file_stamp(stamp)))
}

fn load_rows(ctx: &mut CmContext) -> CmResult<(Arc<DSourceRows>, bool)> {
    let mut key = stim_rows_key(ctx);
    let cached = ctx.resource::<StimRowsResource>(STIM_ROWS_RESOURCE);
    if let Some(resource) = &cached
        && resource.key == key
    {
        return Ok((resource.rows.clone(), false));
    }

    let (program, loaded_stamp) = decode_source(ctx)?;
    if let StimSource::File { stamp, .. } = &mut key.source {
        // The registered file may have changed between lookup and read.
        *stamp = loaded_stamp;
    }
    let rows = Arc::new(expand_program(program, key.horizon, key.max_values)?);
    let replaced =
        cached.is_some_and(|old| old.key.source != key.source || old.key.width != key.width);
    // A probe leaves the accepted cursors in place. Keep their source
    // identity until the evaluation that actually replaces them.
    if !replaced || ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe {
        ctx.set_resource(
            STIM_ROWS_RESOURCE,
            Arc::new(StimRowsResource {
                key,
                rows: rows.clone(),
            }),
        );
    }
    Ok((rows, replaced))
}

impl CodeModel for PspiceDigitalStimulus {
    fn name(&self) -> &str {
        "pspice_d_stim"
    }

    fn description(&self) -> &str {
        "PSpice STIM digital stimulus"
    }

    fn ports(&self) -> &[PortSpec] {
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| vec![PortSpec::vector_output("out", PortType::Digital)])
    }

    fn parameters(&self) -> &[ParamSpec] {
        static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
        PARAMS.get_or_init(|| {
            vec![
                ParamSpec::string(STIM_PROGRAM_PARAM, ""),
                ParamSpec::string(STIM_FILE_PARAM, ""),
                ParamSpec::string(STIM_SIGNALS_PARAM, ""),
            ]
        })
    }

    fn input_data_file_parameters(&self) -> &[InputDataFileParameter] {
        &[InputDataFileParameter {
            name: STIM_FILE_PARAM,
            trim: true,
            empty_uses_default: false,
        }]
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        ctx.allocate_int_states(2);
        ctx.set_int_state(D_SOURCE_EMITTED_ROW, D_SOURCE_NO_ROW);
        ctx.set_int_state(D_SOURCE_SCHEDULED_ROW, D_SOURCE_NO_ROW);
        Ok(())
    }

    /// The rows play as d_source's do; `transient_breakpoints` publishes
    /// their times.
    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let (rows, replaced) = load_rows(ctx)?;
        let scheduled = d_source_play_rows(ctx, &rows, replaced)?;
        // Asking for the breakpoint as well as publishing it through
        // `transient_breakpoints` keeps the stimulus correct even if the
        // breakpoint pass ever runs without a known stop time. Doing it here
        // rather than on every evaluation makes it one request per row, and a
        // rewind that resets the cursor re-requests.
        if let Some(index) = scheduled
            && ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe
        {
            ctx.request_breakpoint(rows.rows[index].time);
        }
        Ok(())
    }

    fn transient_breakpoints(&self, ctx: &CmContext) -> CmResult<Vec<Value>> {
        let key = stim_rows_key(ctx);
        if let Some(resource) = ctx.resource::<StimRowsResource>(STIM_ROWS_RESOURCE)
            && resource.key == key
        {
            return Ok(resource.rows.rows.iter().map(|row| row.time).collect());
        }
        let rows = expand_program(decode_source(ctx)?.0, key.horizon, key.max_values)?;
        Ok(rows.rows.iter().map(|row| row.time).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand(program: &str, horizon: Value) -> DSourceRows {
        expand_program(
            decode_program(program).expect("program decodes"),
            horizon,
            4096,
        )
        .expect("program expands")
    }

    /// Compare a transition table by time and bit pattern.
    ///
    /// Times are compared with a tolerance because a chain of `+` increments
    /// accumulates in floating point exactly as PSpice's does: three 10 ns
    /// steps land one ULP off 30 ns. That drift is the arithmetic, not a
    /// defect, and it is orders of magnitude below the scheduler's own epsilon.
    fn assert_rows(rows: &DSourceRows, expected: &[(Value, &str)]) {
        let actual = tokens(rows);
        assert_eq!(actual.len(), expected.len(), "row count: {actual:?}");
        for (index, ((time, bits), (expected_time, expected_bits))) in
            actual.iter().zip(expected).enumerate()
        {
            assert!(
                (time - expected_time).abs() <= 1.0e-18,
                "row {index} time {time:e} should be {expected_time:e}: {actual:?}"
            );
            assert_eq!(bits, expected_bits, "row {index} bits: {actual:?}");
        }
    }

    fn tokens(rows: &DSourceRows) -> Vec<(Value, String)> {
        rows.rows
            .iter()
            .map(|row| &row.time)
            .enumerate()
            .map(|(index, time)| {
                let bits = rows
                    .row_values(index)
                    .iter()
                    .map(|value| match (value.state, value.strength) {
                        (DigitalState::Zero, _) => '0',
                        (DigitalState::One, _) => '1',
                        (DigitalState::HighZ, _) => 'Z',
                        _ => 'X',
                    })
                    .collect::<String>();
                (*time, bits)
            })
            .collect()
    }

    #[test]
    fn absolute_and_relative_times_build_one_transition_table() {
        let rows = expand("W1 V:A:0.0:0 V:R:1e-8:1 V:R:1e-8:0", 1.0e-7);
        assert_rows(&rows, &[(0.0, "0"), (1.0e-8, "1"), (2.0e-8, "0")]);
    }

    #[test]
    fn absolute_commands_advance_with_the_repeat_and_goto_iterations() {
        let expected = [(2.0, "0"), (3.0, "1"), (5.0, "0"), (6.0, "1"), (8.0, "0")];
        for program in [
            "W1 V:A:2:0 P:2 V:A:1:1 V:A:3:0 E",
            "W1 V:A:2:0 V:A:3:1 V:A:5:0 G:R:1:1:1",
            "W1 V:A:2:0 P:2 V:A:1:1 P:1 V:A:2:0 E E",
        ] {
            assert_rows(&expand(program, 8.0), &expected);
        }
        let rows = expand("W1 V:A:0:0 V:A:1:1 V:R:1:0 G:A:3:1:1", 6.0);
        assert_rows(
            &rows,
            &[(0.0, "0"), (1.0, "1"), (2.0, "0"), (3.0, "1"), (4.0, "0")],
        );
        // Explicit delays on both the jump and its target are additive.
        let rows = expand("W1 V:A:0:0 V:R:1:1 V:R:1:0 G:R:1:1:1", 6.0);
        assert_rows(
            &rows,
            &[(0.0, "0"), (1.0, "1"), (2.0, "0"), (4.0, "1"), (5.0, "0")],
        );
    }

    #[test]
    fn invalid_command_times_are_refused_before_playback() {
        for (program, reason) in [
            ("W1 V:A:3:1 V:A:1:0", "back in time"),
            ("W1 V:A:3:1 G:A:2:0:1", "back in time"),
            ("W1 V:A:1e308:1 V:R:1e308:0", "overflows"),
        ] {
            let error =
                expand_program(decode_program(program).unwrap(), Value::MAX, 8).unwrap_err();
            assert!(error.to_string().contains(reason), "{error}");
        }
        let rows = expand("W1 V:A:-1:0 V:A:0.1:1 V:R:0.2:0 V:A:0.3:1", 1.0);
        assert_eq!(rows.rows[2].time, rows.rows[3].time);
        let error = decode_stimulus_file(
            "TIMESCALE=10\nout\n\n0 0\n1e308 1\n",
            "clock.stim",
            &["out"],
            4,
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("'clock.stim' line 5") && error.contains("overflows"),
            "{error}"
        );
    }

    #[test]
    fn finite_goto_repeats_its_body_the_requested_number_of_times() {
        // Body runs once, then the GOTO takes the jump twice: three passes.
        let rows = expand("W1 V:A:0.0:0 V:R:1e-8:1 V:R:1e-8:0 G:R:0.0:1:2", 1.0e-6);
        assert_eq!(rows.rows.len(), 7);
        let last = rows
            .rows
            .last()
            .map(|row| row.time)
            .expect("a final transition");
        assert!(
            (last - 6.0e-8).abs() <= 1.0e-18,
            "final transition at {last:e}"
        );
    }

    #[test]
    fn forever_goto_stops_at_the_expansion_horizon() {
        let rows = expand("W1 V:A:0.0:0 V:R:1e-8:1 V:R:1e-8:0 G:R:0.0:1:-1", 5.5e-8);
        assert_rows(
            &rows,
            &[
                (0.0, "0"),
                (1.0e-8, "1"),
                (2.0e-8, "0"),
                (3.0e-8, "1"),
                (4.0e-8, "0"),
                (5.0e-8, "1"),
            ],
        );
    }

    #[test]
    fn repeat_block_iterates_its_body() {
        let rows = expand("W1 P:2 V:R:1e-8:1 V:R:1e-8:0 E", 1.0e-6);
        assert_rows(
            &rows,
            &[(1.0e-8, "1"), (2.0e-8, "0"), (3.0e-8, "1"), (4.0e-8, "0")],
        );
    }

    #[test]
    fn increment_and_decrement_wrap_within_the_bus_width() {
        let rows = expand("W2 V:A:0.0:10 I:R:1e-8:1 I:R:1e-8:1 D:R:1e-8:3", 1.0e-6);
        assert_rows(
            &rows,
            &[(0.0, "10"), (1.0e-8, "11"), (2.0e-8, "00"), (3.0e-8, "01")],
        );
    }

    #[test]
    fn stepping_an_unknown_bus_yields_an_unknown_bus() {
        let rows = expand("W2 V:A:0.0:1X I:R:1e-8:1", 1.0e-6);
        assert_rows(&rows, &[(0.0, "1X"), (1.0e-8, "XX")]);
    }

    #[test]
    fn high_impedance_values_survive_expansion() {
        let rows = expand("W2 V:A:0.0:ZZ V:R:1e-8:01", 1.0e-6);
        assert_rows(&rows, &[(0.0, "ZZ"), (1.0e-8, "01")]);
    }

    #[test]
    fn a_loop_that_never_advances_time_is_refused_not_hung() {
        for program in [
            "W1 V:A:0.0:0 G:R:0.0:0:-1",
            "W1 P:-1 V:R:0:1 E",
            "W1 V:A:0:0 V:R:0:1 G:R:0:0:-1",
            "W1 V:A:1:0 P:-1 V:R:1e-30:1 E",
        ] {
            let error = expand_program(decode_program(program).unwrap(), 2.0, 8).unwrap_err();
            assert!(
                matches!(&error, CmError::EvaluationError(text) if text.contains("does not advance time")),
                "{error}"
            );
        }
        // A finite sequence at a single tick terminates.
        let rows = expand("W1 P:3 V:R:0:0 E V:R:0:1 G:R:0:3:2", 0.0);
        assert_eq!(rows.rows.len(), 6);
    }

    #[test]
    fn row_budget_refuses_rather_than_truncates() {
        let error = expand_program(
            decode_program("W1 V:A:0.0:0 V:R:1e-9:1 G:R:0.0:1:-1").expect("program decodes"),
            1.0,
            4,
        )
        .expect_err("an over-long expansion is refused");
        let CmError::EvaluationError(message) = error else {
            panic!("expected an evaluation error");
        };
        assert!(
            message.contains("4-transition resource limit"),
            "unexpected diagnostic: {message}"
        );
    }

    #[test]
    fn control_instructions_do_not_consume_transition_slots() {
        for body in ["P:5000 I:R:1:1 E", "I:R:1:1 G:R:0:1:4999"] {
            let program = decode_program(&format!("W1 V:A:0:0 {body}")).unwrap();
            let rows = expand_program(program, 5000.0, 5001).unwrap();
            assert_eq!(rows.rows.len(), 5001);
            assert_eq!(rows.rows.last().unwrap().time, 5000.0);
        }
        let silent = decode_program("W1 G:R:0:0:10000").unwrap();
        let error = expand_program(silent, 1.0, 1).unwrap_err();
        assert!(error.to_string().contains("interpreter budget"), "{error}");
        let waiting = decode_program("W1 V:A:0:0 G:R:1:1:4999 V:R:0:1").unwrap();
        assert_rows(
            &expand_program(waiting, 5000.0, 5000).unwrap(),
            &[(0.0, "0"), (5000.0, "1")],
        );
        let mut ctx = CmContext::new();
        let mut limits = ctx.resource_limits();
        limits.max_external_data_values = 0;
        ctx.set_resource_limits(limits);
        assert_eq!(stim_rows_key(&ctx).max_values, 0);
        assert!(expand_program(decode_program("W1 V:A:0:0").unwrap(), 1.0, 0).is_err());
    }

    #[test]
    fn jumps_and_repeat_counts_are_checked_before_expansion() {
        for program in [
            "W1 P:0 E",
            "W1 P:-2 E",
            "W1 G:R:1:0:-2",
            "W1 P:1",
            "W1 E",
            "W1 G:R:1:9:2",
            "W1 G:R:1:1:2 V:A:1:0",
            "W1 P:2 V:R:1:0 E G:R:1:1:1",
            "W1 P:2 G:R:1:0:1 E",
            "W1 P:2 V:R:1:0 E P:2 G:R:1:1:1 E",
        ] {
            assert!(decode_program(program).is_err(), "{program}");
        }
        for program in ["W1 P:1 V:R:1:0 G:R:0:1:1 E", "W1 P:1 V:R:1:0 E G:R:0:0:1"] {
            assert_eq!(expand(program, 10.0).rows.len(), 2);
        }
    }

    #[test]
    fn stimulus_file_budgets_include_times_and_selected_values() {
        let file = "a b c\n\n0 001\n1 110\n";
        let decode = |limit| decode_stimulus_file(file, "bus.stim", &["a", "b"], limit);
        assert_eq!(decode(6).unwrap().instructions.len(), 2);
        for (limit, line) in [(5, 4), (0, 3)] {
            let error = decode(limit).unwrap_err().to_string();
            assert!(
                error.contains(&format!("line {line}")) && error.contains("external_data_values"),
                "{error}"
            );
        }
    }

    #[test]
    fn malformed_programs_report_the_offending_token() {
        let error = decode_program("W1 Q:A:0.0:0").expect_err("unknown opcode is refused");
        let CmError::EvaluationError(message) = error else {
            panic!("expected an evaluation error");
        };
        assert!(
            message.contains("unknown stimulus opcode 'Q'"),
            "unexpected diagnostic: {message}"
        );
    }

    #[test]
    fn value_width_must_match_the_declared_bus() {
        let error = decode_program("W2 V:A:0.0:1").expect_err("a short value is refused");
        let CmError::EvaluationError(message) = error else {
            panic!("expected an evaluation error");
        };
        assert!(
            message.contains("has 1 bits but the bus is 2 wide"),
            "unexpected diagnostic: {message}"
        );
    }

    #[test]
    fn stimulus_cache_follows_cloned_parameters_and_committed_cursors() {
        let model = PspiceDigitalStimulus;
        let mut ctx = CmContext::new();
        ctx.set_port_width("out", 1);
        ctx.set_string_param(STIM_PROGRAM_PARAM, "W1 V:A:0:0");
        model.init(&mut ctx).unwrap();
        model.evaluate(&mut ctx).unwrap();
        assert_eq!(ctx.take_pending_events()[0].values, [DigitalValue::zero()]);

        let mut changed = ctx.clone();
        changed.time = 2.0;
        changed.set_string_param(STIM_PROGRAM_PARAM, "W1 V:A:0:1");
        for phase in [
            EvaluationPhase::RollbackableProbe,
            EvaluationPhase::AcceptedStep,
        ] {
            changed.set_evaluation_phase(phase);
            model.evaluate(&mut changed).unwrap();
            let events = changed.take_pending_events();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].values, [DigitalValue::one()]);
            assert_eq!(events[0].delay, 0.0);
        }
        for context in [&mut ctx, &mut changed] {
            model.evaluate(context).unwrap();
            assert!(context.take_pending_events().is_empty());
        }
        ctx.set_port_width("out", 2);
        let mut limits = changed.resource_limits();
        limits.max_external_data_values = 0;
        changed.set_resource_limits(limits);
        for context in [&mut ctx, &mut changed] {
            assert!(model.transient_breakpoints(context).is_err());
            assert!(model.evaluate(context).is_err());
        }
    }

    #[test]
    fn cached_file_rows_follow_registered_replacements_and_byte_limits() {
        let _guard = data_file::test_registry_guard();
        let file = "virtual://pspice/fstim-reload";
        let model = PspiceDigitalStimulus;
        let mut ctx = CmContext::new();
        ctx.set_port_width("out", 1);
        ctx.set_string_param(STIM_FILE_PARAM, file);
        ctx.set_string_param(STIM_SIGNALS_PARAM, "clk");
        model.init(&mut ctx).unwrap();
        for (bit, expected) in [("0", DigitalValue::zero()), ("1", DigitalValue::one())] {
            data_file::register_data_file(file, format!("clk\n\n0 {bit}\n")).unwrap();
            model.evaluate(&mut ctx).unwrap();
            assert_eq!(ctx.take_pending_events()[0].values, [expected]);
        }
        let mut limits = ctx.resource_limits();
        limits.max_external_data_bytes = 1;
        ctx.set_resource_limits(limits);
        assert!(model.transient_breakpoints(&ctx).is_err());
        assert!(model.evaluate(&mut ctx).is_err());
        data_file::unregister_data_file(file).unwrap();
    }

    #[test]
    fn direct_stimulus_cards_must_match_the_output_connections() {
        let mut ctx = CmContext::new();
        ctx.set_string_param(STIM_PROGRAM_PARAM, "W2 V:A:0:10");
        for width in [1, 3] {
            ctx.set_port_width("out", width);
            let error = decode_source(&ctx).unwrap_err().to_string();
            assert!(
                error.contains(&format!("'out' has {width} connected")),
                "{error}"
            );
        }
        ctx.set_port_width("out", 2);
        assert_eq!(decode_source(&ctx).unwrap().0.width, 2);
        ctx.set_string_param(STIM_FILE_PARAM, "unused.stim");
        ctx.set_string_param(STIM_SIGNALS_PARAM, "clk");
        let error = decode_source(&ctx).unwrap_err().to_string();
        assert!(error.contains("'out' has 2 connected"), "{error}");
    }

    #[test]
    fn wide_stimulus_buses_support_drives_but_only_step_through_64_bits() {
        let wide = format!("W65 V:A:0:{}", "1".repeat(65));
        assert_eq!(expand(&wide, 1.0).width, 65);
        for op in ["I", "D"] {
            let error = decode_program(&format!("{wide} {op}:A:1:1")).unwrap_err();
            assert!(error.to_string().contains("at most 64 bits"), "{error}");
        }
        let rows = expand(&format!("W64 V:A:0:{} I:A:1:1", "1".repeat(64)), 1.0);
        assert_eq!(tokens(&rows)[1].1, "0".repeat(64));
    }

    #[test]
    fn row_lookup_rewinds_when_the_clock_goes_backwards() {
        let times = [0.0, 1.0e-8, 2.0e-8].map(|time| DSourceRow { time });
        let at = |time: Value| {
            let mut ctx = CmContext::new();
            ctx.time = time;
            ctx
        };
        assert_eq!(
            super::super::sources::d_source_row_indices(&times, &at(2.0e-8), 1),
            (Some(2), None)
        );
        // A rejected step rewound the clock: the cursor must not stay ahead.
        assert_eq!(
            super::super::sources::d_source_row_indices(&times, &at(0.5e-8), 2),
            (Some(0), Some(1))
        );
    }
}
