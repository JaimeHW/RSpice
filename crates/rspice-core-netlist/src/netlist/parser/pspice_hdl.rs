//! PSpice CONSTRAINT and PINDLY devices, as Verilog modules RSpice writes
//! and runs on its Verilog host.
//!
//! Each device becomes one module, instanced on the device's own nodes, so
//! its checks and delays are event processes of the host: they run when a
//! node changes and never per analog step. Two devices whose module text is
//! the same share the module, so the cells of a library compile once.
//!
//! Time is counted in integer femtoseconds (`timescale 1fs/1fs`). An XSPICE
//! event reaches the module at its nearest femtosecond.
//!
//! What a module does follows the PSpice Reference Guide's account of the two
//! primitives:
//!
//! - BOOLEAN assignments are evaluated in order, each time the device is.
//!   `CHANGED(n, dt)` is true while `n`'s last change lies no more than `dt`
//!   before now, so `CHANGED(n, 0)` is true at the instant `n` changes;
//!   `CHANGED_LH` and `CHANGED_HL` also ask that the last change was 0 to 1,
//!   or 1 to 0.
//! - SETUP_HOLD starts at the clock's assertion edge, where WHEN decides
//!   whether this clock cycle is checked at all. The setup time and the hold
//!   time are those of the data's level at the edge (`_LO`, `_HI`), and a
//!   zero one checks nothing. A data change at the edge's instant counts
//!   against the hold time when both the setup and the hold time are nonzero;
//!   otherwise the change before it is checked for setup and the next one for
//!   hold. Only the first data change after the edge is checked for hold, and
//!   only until the other clock edge. A release time is a setup time for the
//!   data's edges of its direction, and a change at the edge's instant always
//!   violates it. A clock or data level that is X or Z is never checked.
//! - WIDTH checks each 0-1-0 pulse against MIN_HI and each 1-0-1 pulse
//!   against MIN_LO when it ends.
//! - FREQ checks the period between rising edges against MINFREQ and
//!   MAXFREQ, and after a violation reports none until a period passes.
//! - GENERAL issues its message each time the device is evaluated with its
//!   WHEN true.
//! - Each check stops reporting after ERRORLIMIT violations (default 20;
//!   0 is no limit).
//! - A PINDLY output follows its input each time the input or the output's
//!   enable changes, after the delay its rules choose for that transition.
//!   The delay is inertial: a change that a newer one overtakes before it
//!   lands is dropped, as PSpice suppresses a glitch shorter than the delay.
//!   A TRISTATE output is Z while its enable is not active.
//!
//! RSpice reports a violation at the instant it is found; PSpice prints a
//! clock cycle's violations at the cycle's end. AFFECTS clauses are read and
//! have no effect: RSpice does not trace hazards downstream.

/// A generated module and what instances it.
#[derive(Debug, Clone, PartialEq)]
pub struct GeneratedHdl {
    pub module: String,
    pub source: String,
    /// The device's nodes in the module's port order.
    pub ports: Vec<String>,
    /// How each of `ports` faces the module.
    pub directions: Vec<PortDirection>,
    /// Whether the module has a `MODE` parameter: 1, 2 or 3 picks the
    /// minimum, typical or maximum of each DELAY.
    pub takes_delay_mode: bool,
}

use crate::netlist::PspiceHdlPort as PortDirection;
use rspice_core_base::config::PspiceCheck;

/// The pins of the device being generated, in upper case.
#[derive(Debug, Clone, Copy)]
pub enum Pins<'a> {
    Constraint {
        inputs: &'a [String],
    },
    Pindly {
        inputs: &'a [String],
        enables: &'a [String],
        references: &'a [String],
        outputs: &'a [String],
    },
}

/// A time or number written in the device, evaluated against the deck's
/// parameters: a literal with its unit, or `{expression}`.
pub type Evaluate<'a> = dyn Fn(&str) -> Result<f64, String> + 'a;

/// How one DELAY(min, typ, max) resolves under each delay selection, in
/// seconds; `None` for an unspecified value.
pub type ResolveDelay<'a> = dyn Fn([Option<f64>; 3]) -> [f64; 3] + 'a;

/// The module a CONSTRAINT or PINDLY device's sections describe.
/// `sections` is the text from the first section marker on.
pub fn generate(
    pins: Pins<'_>,
    sections: &str,
    evaluate: &Evaluate<'_>,
    resolve: &ResolveDelay<'_>,
) -> Result<GeneratedHdl, String> {
    let mut device = Device::new(pins)?;
    let tokens = tokenize(sections)?;
    let sections = split_sections(&tokens)?;
    // Every BOOLEAN is read first, in order, so a rule or a WHEN may use a
    // variable whichever section assigns it.
    for &(section, tokens) in &sections {
        if section == Section::Boolean {
            device.read_booleans(tokens, evaluate)?;
        }
    }
    for &(section, tokens) in &sections {
        if section != Section::Boolean {
            device.read_section(section, tokens, evaluate, resolve)?;
        }
    }
    device.finish()
}

//=============================================================================
// Tokens and sections
//=============================================================================

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(String),
    Str(String),
    Brace(String),
    Open,
    Close,
    Comma,
    Eq,
}

impl Tok {
    fn word(&self) -> Option<&str> {
        match self {
            Tok::Word(word) => Some(word),
            _ => None,
        }
    }
}

fn tokenize(text: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        match c {
            c if c.is_whitespace() => index += 1,
            '"' => {
                let end = chars[index + 1..]
                    .iter()
                    .position(|&c| c == '"')
                    .ok_or("a message string is not closed")?;
                tokens.push(Tok::Str(chars[index + 1..index + 1 + end].iter().collect()));
                index += end + 2;
            }
            '{' => {
                let mut depth = 0usize;
                let mut end = None;
                for (offset, &c) in chars[index..].iter().enumerate() {
                    match c {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                end = Some(index + offset);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                let end = end.ok_or("an expression's '{' is not closed")?;
                tokens.push(Tok::Brace(chars[index + 1..end].iter().collect()));
                index = end + 1;
            }
            '(' => {
                tokens.push(Tok::Open);
                index += 1;
            }
            ')' => {
                tokens.push(Tok::Close);
                index += 1;
            }
            ',' => {
                tokens.push(Tok::Comma);
                index += 1;
            }
            '=' => {
                tokens.push(Tok::Eq);
                index += 1;
            }
            '}' => return Err("an expression has a '}' that closes nothing".to_owned()),
            _ => {
                let start = index;
                while index < chars.len()
                    && !chars[index].is_whitespace()
                    && !"\"{}(),=".contains(chars[index])
                {
                    index += 1;
                }
                tokens.push(Tok::Word(chars[start..index].iter().collect()));
            }
        }
    }
    Ok(tokens)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Boolean,
    SetupHold,
    Width,
    Freq,
    General,
    Pindly,
    Tristate,
}

impl Section {
    fn from_marker(word: &str) -> Option<Self> {
        Some(match word.to_ascii_uppercase().as_str() {
            "BOOLEAN:" => Self::Boolean,
            "SETUP_HOLD:" => Self::SetupHold,
            "WIDTH:" => Self::Width,
            "FREQ:" => Self::Freq,
            "GENERAL:" => Self::General,
            "PINDLY:" => Self::Pindly,
            "TRISTATE:" => Self::Tristate,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Boolean => "BOOLEAN",
            Self::SetupHold => "SETUP_HOLD",
            Self::Width => "WIDTH",
            Self::Freq => "FREQ",
            Self::General => "GENERAL",
            Self::Pindly => "PINDLY",
            Self::Tristate => "TRISTATE",
        }
    }
}

fn split_sections(tokens: &[Tok]) -> Result<Vec<(Section, &[Tok])>, String> {
    let mut sections = Vec::new();
    let mut current: Option<(Section, usize)> = None;
    for (index, token) in tokens.iter().enumerate() {
        let Some(section) = token.word().and_then(Section::from_marker) else {
            if current.is_none() {
                return Err(format!("has {} before its first section", describe(token)));
            }
            continue;
        };
        if let Some((open, start)) = current.take() {
            sections.push((open, &tokens[start..index]));
        }
        current = Some((section, index + 1));
    }
    if let Some((open, start)) = current {
        sections.push((open, &tokens[start..]));
    }
    Ok(sections)
}

fn describe(token: &Tok) -> String {
    match token {
        Tok::Word(word) => format!("'{word}'"),
        Tok::Str(text) => format!("the string \"{text}\""),
        Tok::Brace(text) => format!("'{{{text}}}'"),
        Tok::Open => "'('".to_owned(),
        Tok::Close => "')'".to_owned(),
        Tok::Comma => "','".to_owned(),
        Tok::Eq => "'='".to_owned(),
    }
}

/// A cursor over one section's tokens.
struct Cursor<'a> {
    tokens: &'a [Tok],
    at: usize,
    section: Section,
}

impl<'a> Cursor<'a> {
    fn next(&mut self) -> Option<&'a Tok> {
        let token = self.tokens.get(self.at)?;
        self.at += 1;
        Some(token)
    }

    fn peek(&self) -> Option<&'a Tok> {
        self.tokens.get(self.at)
    }

    fn skip_eq(&mut self) {
        if self.peek() == Some(&Tok::Eq) {
            self.at += 1;
        }
    }

    fn word(&mut self, what: &str) -> Result<&'a str, String> {
        match self.next() {
            Some(Tok::Word(word)) => Ok(word),
            Some(token) => Err(format!(
                "has {} in {} where {what} belongs",
                describe(token),
                self.section.name()
            )),
            None => Err(format!("ends its {} before {what}", self.section.name())),
        }
    }

    /// A value token: a literal or `{expression}`, as the evaluator reads it.
    fn value(&mut self, what: &str) -> Result<String, String> {
        self.skip_eq();
        match self.next() {
            Some(Tok::Word(word)) => Ok(word.clone()),
            Some(Tok::Brace(text)) => Ok(format!("{{{text}}}")),
            Some(token) => Err(format!(
                "has {} in {} where {what} belongs",
                describe(token),
                self.section.name()
            )),
            None => Err(format!("ends its {} before {what}", self.section.name())),
        }
    }

    fn brace(&mut self, what: &str) -> Result<&'a str, String> {
        self.skip_eq();
        match self.next() {
            Some(Tok::Brace(text)) => Ok(text),
            Some(token) => Err(format!(
                "has {} in {} where {what}, in braces, belongs",
                describe(token),
                self.section.name()
            )),
            None => Err(format!("ends its {} before {what}", self.section.name())),
        }
    }

    fn message(&mut self) -> Result<String, String> {
        self.skip_eq();
        match self.next() {
            Some(Tok::Str(text)) => Ok(text.clone()),
            Some(Tok::Word(word)) if word.starts_with('|') => Err(format!(
                "has a text expression for {}'s MESSAGE; RSpice reads only a quoted message",
                self.section.name()
            )),
            Some(token) => Err(format!(
                "has {} for {}'s MESSAGE, which must be a quoted text",
                describe(token),
                self.section.name()
            )),
            None => Err(format!(
                "ends its {} before its MESSAGE text",
                self.section.name()
            )),
        }
    }

    /// A count in parentheses, `(n)`.
    fn count(&mut self, what: &str) -> Result<usize, String> {
        if self.next() != Some(&Tok::Open) {
            return Err(format!("has no count in parentheses after {what}"));
        }
        let count = self.word("a count")?;
        let count = count
            .parse::<usize>()
            .map_err(|_| format!("has '{count}' for {what}'s count, which is no whole number"))?;
        if self.next() != Some(&Tok::Close) {
            return Err(format!("has no ')' after {what}'s count"));
        }
        Ok(count)
    }

    /// `AFFECTS_ALL`, `AFFECTS_NONE` or `AFFECTS (n) = nodes`, read and
    /// dropped.
    fn affects(&mut self, word: &str) -> Result<bool, String> {
        match word.to_ascii_uppercase().as_str() {
            "AFFECTS_ALL" | "AFFECTS_NONE" => Ok(true),
            "AFFECTS" => {
                let count = self.count("AFFECTS")?;
                self.skip_eq();
                for _ in 0..count {
                    self.word("an AFFECTS output")?;
                    if self.peek() == Some(&Tok::Comma) {
                        self.at += 1;
                    }
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

//=============================================================================
// Boolean and delay expressions
//=============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edge {
    Any,
    Rise,
    Fall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Low,
    High,
    Z,
    Any,
}

#[derive(Debug, Clone, PartialEq)]
enum Bool {
    Const(bool),
    Var(usize),
    Not(Box<Bool>),
    And(Box<Bool>, Box<Bool>),
    Xor(Box<Bool>, Box<Bool>),
    Or(Box<Bool>, Box<Bool>),
    Eq(Value, Value, bool),
    Changed {
        port: usize,
        within: u64,
        edge: Edge,
    },
    Transition {
        from: State,
        to: State,
    },
}

/// An operand of `==` and `!=`.
#[derive(Debug, Clone, PartialEq)]
enum Value {
    Port(usize),
    Logic(char),
    Bool(Box<Bool>),
}

/// What an operand parses to before an operator says what it must be.
enum Operand {
    Bool(Bool),
    Port(usize),
    Logic(char),
}

/// Where an expression is read, for what it may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Context {
    /// CONSTRAINT: no transition functions.
    Constraint,
    /// A PINDLY rule: transition functions, Z ones only under TRISTATE.
    Pindly { tristate: bool },
}

struct ExprParser<'a, 'd> {
    text: &'a str,
    at: usize,
    device: &'d Device,
    context: Context,
    evaluate: &'d Evaluate<'d>,
}

impl ExprParser<'_, '_> {
    fn skip_space(&mut self) {
        while let Some(c) = self.text[self.at..].chars().next() {
            if !c.is_whitespace() {
                break;
            }
            self.at += c.len_utf8();
        }
    }

    fn eat(&mut self, symbol: &str) -> bool {
        self.skip_space();
        if self.text[self.at..].starts_with(symbol) {
            self.at += symbol.len();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, symbol: &str) -> Result<(), String> {
        if self.eat(symbol) {
            Ok(())
        } else {
            Err(format!(
                "expects '{symbol}' at '{}' in {{{}}}",
                self.text[self.at..].trim(),
                self.text.trim()
            ))
        }
    }

    fn name(&mut self) -> Option<String> {
        self.skip_space();
        let rest = &self.text[self.at..];
        let len = rest
            .find(|c: char| c.is_whitespace() || "~=!&^|(),{}".contains(c))
            .unwrap_or(rest.len());
        if len == 0 {
            return None;
        }
        self.at += len;
        Some(rest[..len].to_ascii_uppercase())
    }

    /// The raw text up to the `)` that closes the current call.
    fn raw_argument(&mut self) -> Result<String, String> {
        let rest = &self.text[self.at..];
        let mut depth = 0i32;
        for (offset, c) in rest.char_indices() {
            match c {
                '(' | '{' => depth += 1,
                ')' | '}' if depth > 0 => depth -= 1,
                ')' => {
                    self.at += offset;
                    return Ok(rest[..offset].trim().to_owned());
                }
                _ => {}
            }
        }
        Err(format!("has an unclosed call in {{{}}}", self.text.trim()))
    }

    fn whole(mut self) -> Result<Bool, String> {
        let expression = self.or()?;
        self.skip_space();
        if self.at < self.text.len() {
            return Err(format!(
                "has '{}' left over in {{{}}}",
                self.text[self.at..].trim(),
                self.text.trim()
            ));
        }
        Ok(expression)
    }

    fn or(&mut self) -> Result<Bool, String> {
        let mut left = self.xor()?;
        while self.eat("|") {
            left = Bool::Or(Box::new(left), Box::new(self.xor()?));
        }
        Ok(left)
    }

    fn xor(&mut self) -> Result<Bool, String> {
        let mut left = self.and()?;
        while self.eat("^") {
            left = Bool::Xor(Box::new(left), Box::new(self.and()?));
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Bool, String> {
        let mut left = self.equality()?;
        while self.eat("&") {
            left = Bool::And(Box::new(left), Box::new(self.equality()?));
        }
        Ok(left)
    }

    fn equality(&mut self) -> Result<Bool, String> {
        let left = self.unary()?;
        let negated = if self.eat("==") {
            false
        } else if self.eat("!=") {
            true
        } else {
            return self.boolean(left);
        };
        let right = self.unary()?;
        Ok(Bool::Eq(value(left), value(right), negated))
    }

    fn boolean(&self, operand: Operand) -> Result<Bool, String> {
        match operand {
            Operand::Bool(expression) => Ok(expression),
            Operand::Port(port) => {
                let node = &self.device.ports[port];
                Err(format!(
                    "uses node {node} as a boolean in {{{}}}; compare it, as {node} == 1",
                    self.text.trim()
                ))
            }
            Operand::Logic(level) => Err(format!(
                "uses the level {level} as a boolean in {{{}}}; write TRUE or FALSE",
                self.text.trim()
            )),
        }
    }

    fn unary(&mut self) -> Result<Operand, String> {
        if self.eat("~") {
            let operand = self.unary()?;
            return Ok(Operand::Bool(Bool::Not(Box::new(self.boolean(operand)?))));
        }
        if self.eat("(") {
            let inner = self.or()?;
            self.expect(")")?;
            return Ok(Operand::Bool(inner));
        }
        let Some(name) = self.name() else {
            return Err(format!(
                "expects an operand at '{}' in {{{}}}",
                self.text[self.at..].trim(),
                self.text.trim()
            ));
        };
        match name.as_str() {
            "TRUE" => return Ok(Operand::Bool(Bool::Const(true))),
            "FALSE" => return Ok(Operand::Bool(Bool::Const(false))),
            "CHANGED" | "CHANGED_LH" | "CHANGED_HL" => {
                let edge = match name.as_str() {
                    "CHANGED" => Edge::Any,
                    "CHANGED_LH" => Edge::Rise,
                    _ => Edge::Fall,
                };
                self.expect("(")?;
                let node = self
                    .name()
                    .ok_or_else(|| format!("{name} names no node in {{{}}}", self.text.trim()))?;
                let port = self.device.port_of(&node).ok_or_else(|| {
                    format!(
                        "{name} reads {node}, which is not one of the device's nodes, in {{{}}}",
                        self.text.trim()
                    )
                })?;
                self.expect(",")?;
                let raw = self.raw_argument()?;
                self.expect(")")?;
                let within = femtoseconds((self.evaluate)(&raw)?, &format!("{name}'s time"))?;
                return Ok(Operand::Bool(Bool::Changed { port, within, edge }));
            }
            _ => {}
        }
        if let Some(states) = name.strip_prefix("TRN_") {
            let Context::Pindly { tristate } = self.context else {
                return Err(format!(
                    "uses the transition function {name}, which has no meaning in a CONSTRAINT"
                ));
            };
            let mut chars = states.chars();
            let (Some(from), Some(to), None) = (chars.next(), chars.next(), chars.next()) else {
                return Err(format!("uses {name}, which is no transition function"));
            };
            let state = |c: char| match c {
                'L' => Some(State::Low),
                'H' => Some(State::High),
                'Z' => Some(State::Z),
                '$' => Some(State::Any),
                _ => None,
            };
            let (Some(from), Some(to)) = (state(from), state(to)) else {
                return Err(format!("uses {name}, which is no transition function"));
            };
            if from == to || (from == State::Any && to == State::Any) {
                return Err(format!("uses {name}, which is no transition function"));
            }
            // A transition to or from Z is true only in a TRISTATE section.
            if !tristate && (from == State::Z || to == State::Z) {
                return Ok(Operand::Bool(Bool::Const(false)));
            }
            return Ok(Operand::Bool(Bool::Transition { from, to }));
        }
        if let Some(variable) = self.device.variable(&name) {
            return Ok(Operand::Bool(Bool::Var(variable)));
        }
        if let Some(port) = self.device.port_of(&name) {
            return Ok(Operand::Port(port));
        }
        // A level is written '0, '1, 'X or 'Z, or without the quote.
        if let ["0" | "1" | "X" | "Z"] = [name.trim_start_matches('\'')] {
            return Ok(Operand::Logic(name.chars().last().unwrap_or('X')));
        }
        Err(format!(
            "reads {name} in {{{}}}, which is no node of the device and no BOOLEAN variable assigned before it",
            self.text.trim()
        ))
    }
}

fn value(operand: Operand) -> Value {
    match operand {
        Operand::Bool(expression) => Value::Bool(Box::new(expression)),
        Operand::Port(port) => Value::Port(port),
        Operand::Logic(level) => Value::Logic(level),
    }
}

/// A delay rule: DELAY(min, typ, max), or CASE over rules.
#[derive(Debug, Clone, PartialEq)]
enum Delay {
    /// Femtoseconds under the minimum, typical and maximum selection.
    Fixed([u64; 3]),
    Case(Vec<(Bool, Delay)>, Box<Delay>),
}

fn femtoseconds(seconds: f64, what: &str) -> Result<u64, String> {
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(format!(
            "has {seconds:e} s for {what}, which must not be negative"
        ));
    }
    let ticks = (seconds * 1.0e15).round();
    if ticks > u64::MAX as f64 / 2.0 {
        return Err(format!("has {seconds:e} s for {what}, which is too long"));
    }
    Ok(ticks as u64)
}

/// The top-level arguments of a call's text, split at its commas.
fn split_arguments(text: &str) -> Vec<&str> {
    let mut arguments = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (offset, c) in text.char_indices() {
        match c {
            '(' | '{' => depth += 1,
            ')' | '}' => depth -= 1,
            ',' if depth == 0 => {
                arguments.push(text[start..offset].trim());
                start = offset + 1;
            }
            _ => {}
        }
    }
    arguments.push(text[start..].trim());
    // A rule list may end with a comma before its ')'.
    if arguments.len() > 1 && arguments.last() == Some(&"") {
        arguments.pop();
    }
    arguments
}

/// The text between a call's parentheses, when `text` is `NAME( ... )`.
fn call<'t>(text: &'t str, name: &str) -> Option<&'t str> {
    let text = text.trim();
    let head = text.get(..name.len())?;
    if !head.eq_ignore_ascii_case(name) {
        return None;
    }
    let rest = text[name.len()..].trim_start();
    let inner = rest.strip_prefix('(')?.strip_suffix(')')?;
    Some(inner)
}

//=============================================================================
// The device
//=============================================================================

#[derive(Debug, Clone)]
struct SetupHold {
    clock: usize,
    rising: bool,
    data: Vec<usize>,
    /// Setup and hold times for a low and a high level, release times for
    /// rising and falling data, in femtoseconds; 0 checks nothing.
    setup: [u64; 2],
    hold: [u64; 2],
    release: [u64; 2],
    when: Option<Bool>,
    message: String,
    limit: u64,
}

#[derive(Debug, Clone)]
struct Width {
    node: usize,
    min_high: u64,
    min_low: u64,
    when: Option<Bool>,
    message: String,
    limit: u64,
}

#[derive(Debug, Clone)]
struct Freq {
    node: usize,
    /// The longest and shortest period allowed, femtoseconds; 0 for none.
    longest: u64,
    shortest: u64,
    /// MINFREQ and MAXFREQ in hertz, for the message; 0 for none.
    hz: [f64; 2],
    when: Option<Bool>,
    message: String,
    limit: u64,
}

#[derive(Debug, Clone)]
struct General {
    when: Bool,
    message: String,
    limit: u64,
}

#[derive(Debug, Clone)]
struct Output {
    input: usize,
    port: usize,
    rule: Option<Delay>,
    /// The enable port and whether it is active high, under TRISTATE.
    enable: Option<(usize, bool)>,
}

#[derive(Debug, Clone)]
enum Check {
    SetupHold(SetupHold),
    Width(Width),
    Freq(Freq),
    General(General),
}

struct Device {
    pindly: bool,
    /// Distinct nodes, in port order; the outputs come last.
    ports: Vec<String>,
    inputs_end: usize,
    variables: Vec<String>,
    assignments: Vec<Bool>,
    checks: Vec<Check>,
    outputs: Vec<Output>,
}

const DEFAULT_ERROR_LIMIT: u64 = 20;

impl Device {
    fn new(pins: Pins<'_>) -> Result<Self, String> {
        let mut device = Device {
            pindly: matches!(pins, Pins::Pindly { .. }),
            ports: Vec::new(),
            inputs_end: 0,
            variables: Vec::new(),
            assignments: Vec::new(),
            checks: Vec::new(),
            outputs: Vec::new(),
        };
        let add = |device: &mut Device, node: &String| match device.port_of(node) {
            Some(port) => port,
            None => {
                device.ports.push(node.clone());
                device.ports.len() - 1
            }
        };
        match pins {
            Pins::Constraint { inputs } => {
                for node in inputs {
                    add(&mut device, node);
                }
                device.inputs_end = device.ports.len();
            }
            Pins::Pindly {
                inputs,
                enables,
                references,
                outputs,
            } => {
                let input_ports: Vec<usize> =
                    inputs.iter().map(|node| add(&mut device, node)).collect();
                for node in enables.iter().chain(references) {
                    add(&mut device, node);
                }
                device.inputs_end = device.ports.len();
                for (index, node) in outputs.iter().enumerate() {
                    if device.port_of(node).is_some() {
                        return Err(format!(
                            "drives {node}, which is also one of its inputs or outputs"
                        ));
                    }
                    device.ports.push(node.clone());
                    device.outputs.push(Output {
                        input: input_ports[index],
                        port: device.ports.len() - 1,
                        rule: None,
                        enable: None,
                    });
                }
            }
        }
        Ok(device)
    }

    fn port_of(&self, node: &str) -> Option<usize> {
        self.ports
            .iter()
            .position(|port| port.eq_ignore_ascii_case(node))
    }

    fn input_port(&self, node: &str, what: &str) -> Result<usize, String> {
        match self.port_of(node) {
            Some(port) if port < self.inputs_end => Ok(port),
            Some(_) => Err(format!(
                "checks {node} for {what}, which is one of its outputs"
            )),
            None => Err(format!(
                "checks {node} for {what}, which is not one of the device's nodes"
            )),
        }
    }

    fn variable(&self, name: &str) -> Option<usize> {
        self.variables.iter().position(|variable| variable == name)
    }

    fn parse_bool(
        &self,
        text: &str,
        context: Context,
        evaluate: &Evaluate<'_>,
    ) -> Result<Bool, String> {
        ExprParser {
            text,
            at: 0,
            device: self,
            context,
            evaluate,
        }
        .whole()
    }

    fn context(&self) -> Context {
        if self.pindly {
            Context::Pindly { tristate: false }
        } else {
            Context::Constraint
        }
    }

    fn parse_delay(
        &self,
        text: &str,
        tristate: bool,
        evaluate: &Evaluate<'_>,
        resolve: &ResolveDelay<'_>,
    ) -> Result<Delay, String> {
        if let Some(inner) = call(text, "DELAY") {
            let arguments = split_arguments(inner);
            if arguments.len() != 3 {
                return Err(format!(
                    "has DELAY({inner}), which needs a minimum, a typical and a maximum"
                ));
            }
            let mut values = [None; 3];
            for (slot, argument) in values.iter_mut().zip(&arguments) {
                let seconds = evaluate(argument)?;
                // -1, or any negative value, leaves the value unspecified.
                *slot = (seconds >= 0.0).then_some(seconds);
            }
            let resolved = resolve(values);
            let mut ticks = [0; 3];
            for (tick, seconds) in ticks.iter_mut().zip(resolved) {
                *tick = femtoseconds(seconds, "a DELAY")?;
            }
            return Ok(Delay::Fixed(ticks));
        }
        if let Some(inner) = call(text, "CASE") {
            let arguments = split_arguments(inner);
            if arguments.len().is_multiple_of(2) {
                return Err(format!(
                    "has CASE({}) without a default delay after its rules",
                    inner.trim()
                ));
            }
            let mut rules = Vec::new();
            for pair in arguments[..arguments.len() - 1].chunks(2) {
                let condition = self.parse_bool(pair[0], Context::Pindly { tristate }, evaluate)?;
                rules.push((
                    condition,
                    self.parse_delay(pair[1], tristate, evaluate, resolve)?,
                ));
            }
            let default =
                self.parse_delay(arguments[arguments.len() - 1], tristate, evaluate, resolve)?;
            return Ok(Delay::Case(rules, Box::new(default)));
        }
        Err(format!(
            "has the delay rule {{{}}}, which is neither DELAY(...) nor CASE(...)",
            text.trim()
        ))
    }

    fn read_booleans(&mut self, tokens: &[Tok], evaluate: &Evaluate<'_>) -> Result<(), String> {
        let mut cursor = Cursor {
            tokens,
            at: 0,
            section: Section::Boolean,
        };
        while cursor.peek().is_some() {
            let name = cursor.word("a BOOLEAN variable")?.to_ascii_uppercase();
            let text = cursor.brace("its expression")?;
            if self.variable(&name).is_some() {
                return Err(format!("assigns the BOOLEAN variable {name} twice"));
            }
            // A variable reads only those assigned before it.
            let expression = self.parse_bool(text, self.context(), evaluate)?;
            self.variables.push(name);
            self.assignments.push(expression);
        }
        Ok(())
    }

    fn read_section(
        &mut self,
        section: Section,
        tokens: &[Tok],
        evaluate: &Evaluate<'_>,
        resolve: &ResolveDelay<'_>,
    ) -> Result<(), String> {
        if !self.pindly && matches!(section, Section::Pindly | Section::Tristate) {
            return Err(format!(
                "has a {} section, which only PINDLY has",
                section.name()
            ));
        }
        let mut cursor = Cursor {
            tokens,
            at: 0,
            section,
        };
        match section {
            Section::Boolean => Ok(()),
            Section::SetupHold => self.read_setup_hold(&mut cursor, evaluate),
            Section::Width => self.read_width(&mut cursor, evaluate),
            Section::Freq => self.read_freq(&mut cursor, evaluate),
            Section::General => self.read_general(&mut cursor, evaluate),
            Section::Pindly | Section::Tristate => {
                self.read_rules(&mut cursor, section == Section::Tristate, evaluate, resolve)
            }
        }
    }

    fn time(
        &self,
        cursor: &mut Cursor<'_>,
        key: &str,
        evaluate: &Evaluate<'_>,
    ) -> Result<u64, String> {
        let raw = cursor.value(key)?;
        femtoseconds(evaluate(&raw)?, key)
    }

    fn limit(cursor: &mut Cursor<'_>, evaluate: &Evaluate<'_>) -> Result<u64, String> {
        let raw = cursor.value("ERRORLIMIT")?;
        let value = evaluate(&raw)?;
        if !value.is_finite() || value < 0.0 {
            return Err(format!("has ERRORLIMIT {raw}, which must not be negative"));
        }
        Ok(value.round() as u64)
    }

    fn read_setup_hold(
        &mut self,
        cursor: &mut Cursor<'_>,
        evaluate: &Evaluate<'_>,
    ) -> Result<(), String> {
        let mut clock = None;
        let mut data = Vec::new();
        let (mut setup, mut hold, mut release) = ([0u64; 2], [0u64; 2], [0u64; 2]);
        let mut when = None;
        let mut message = String::new();
        let mut limit = DEFAULT_ERROR_LIMIT;
        while let Some(token) = cursor.next() {
            let Tok::Word(word) = token else {
                return Err(format!(
                    "has {} in SETUP_HOLD where a field belongs",
                    describe(token)
                ));
            };
            let key = word.to_ascii_uppercase();
            match key.as_str() {
                "CLOCK" => {
                    let edge = cursor
                        .word("the clock's edge, LH or HL")?
                        .to_ascii_uppercase();
                    let rising = match edge.as_str() {
                        "LH" => true,
                        "HL" => false,
                        _ => {
                            return Err(format!(
                                "has CLOCK {edge}; the assertion edge is LH or HL"
                            ));
                        }
                    };
                    cursor.skip_eq();
                    let node = cursor.word("the clock node")?.to_ascii_uppercase();
                    clock = Some((self.input_port(&node, "SETUP_HOLD's CLOCK")?, rising));
                }
                "DATA" => {
                    let count = cursor.count("DATA")?;
                    cursor.skip_eq();
                    for _ in 0..count {
                        if cursor.peek() == Some(&Tok::Comma) {
                            cursor.next();
                        }
                        let node = cursor.word("a DATA node")?.to_ascii_uppercase();
                        data.push(self.input_port(&node, "SETUP_HOLD's DATA")?);
                    }
                }
                "SETUPTIME" => setup = [self.time(cursor, &key, evaluate)?; 2],
                "SETUPTIME_LO" => setup[0] = self.time(cursor, &key, evaluate)?,
                "SETUPTIME_HI" => setup[1] = self.time(cursor, &key, evaluate)?,
                "HOLDTIME" => hold = [self.time(cursor, &key, evaluate)?; 2],
                "HOLDTIME_LO" => hold[0] = self.time(cursor, &key, evaluate)?,
                "HOLDTIME_HI" => hold[1] = self.time(cursor, &key, evaluate)?,
                "RELEASETIME" => release = [self.time(cursor, &key, evaluate)?; 2],
                "RELEASETIME_LH" => release[0] = self.time(cursor, &key, evaluate)?,
                "RELEASETIME_HL" => release[1] = self.time(cursor, &key, evaluate)?,
                "WHEN" => {
                    when = Some(self.parse_bool(
                        cursor.brace("WHEN's expression")?,
                        Context::Constraint,
                        evaluate,
                    )?)
                }
                "MESSAGE" => message = cursor.message()?,
                "ERRORLIMIT" => limit = Self::limit(cursor, evaluate)?,
                _ if cursor.affects(word)? => {}
                _ => {
                    return Err(format!(
                        "has '{word}' in SETUP_HOLD, which is no SETUP_HOLD field"
                    ));
                }
            }
        }
        let Some((clock, rising)) = clock else {
            return Err("has a SETUP_HOLD with no CLOCK".to_owned());
        };
        if data.is_empty() {
            return Err("has a SETUP_HOLD with no DATA node".to_owned());
        }
        self.checks.push(Check::SetupHold(SetupHold {
            clock,
            rising,
            data,
            setup,
            hold,
            release,
            when,
            message,
            limit,
        }));
        Ok(())
    }

    fn read_width(
        &mut self,
        cursor: &mut Cursor<'_>,
        evaluate: &Evaluate<'_>,
    ) -> Result<(), String> {
        let mut node = None;
        let (mut min_high, mut min_low) = (0, 0);
        let mut when = None;
        let mut message = String::new();
        let mut limit = DEFAULT_ERROR_LIMIT;
        while let Some(token) = cursor.next() {
            let Tok::Word(word) = token else {
                return Err(format!(
                    "has {} in WIDTH where a field belongs",
                    describe(token)
                ));
            };
            let key = word.to_ascii_uppercase();
            match key.as_str() {
                "NODE" => {
                    cursor.skip_eq();
                    let name = cursor.word("the node")?.to_ascii_uppercase();
                    node = Some(self.input_port(&name, "WIDTH")?);
                }
                "MIN_HI" => min_high = self.time(cursor, &key, evaluate)?,
                "MIN_LO" => min_low = self.time(cursor, &key, evaluate)?,
                "WHEN" => {
                    when = Some(self.parse_bool(
                        cursor.brace("WHEN's expression")?,
                        Context::Constraint,
                        evaluate,
                    )?)
                }
                "MESSAGE" => message = cursor.message()?,
                "ERRORLIMIT" => limit = Self::limit(cursor, evaluate)?,
                _ if cursor.affects(word)? => {}
                _ => return Err(format!("has '{word}' in WIDTH, which is no WIDTH field")),
            }
        }
        let node = node.ok_or("has a WIDTH with no NODE")?;
        if min_high == 0 && min_low == 0 {
            return Err("has a WIDTH with neither MIN_HI nor MIN_LO".to_owned());
        }
        self.checks.push(Check::Width(Width {
            node,
            min_high,
            min_low,
            when,
            message,
            limit,
        }));
        Ok(())
    }

    fn read_freq(
        &mut self,
        cursor: &mut Cursor<'_>,
        evaluate: &Evaluate<'_>,
    ) -> Result<(), String> {
        let mut node = None;
        let (mut min_hz, mut max_hz) = (0.0f64, 0.0f64);
        let mut when = None;
        let mut message = String::new();
        let mut limit = DEFAULT_ERROR_LIMIT;
        while let Some(token) = cursor.next() {
            let Tok::Word(word) = token else {
                return Err(format!(
                    "has {} in FREQ where a field belongs",
                    describe(token)
                ));
            };
            let key = word.to_ascii_uppercase();
            match key.as_str() {
                "NODE" => {
                    cursor.skip_eq();
                    let name = cursor.word("the node")?.to_ascii_uppercase();
                    node = Some(self.input_port(&name, "FREQ")?);
                }
                "MINFREQ" | "MAXFREQ" => {
                    let raw = cursor.value(&key)?;
                    let hz = evaluate(&raw)?;
                    if !hz.is_finite() || hz < 0.0 {
                        return Err(format!("has {key} {raw}, which must not be negative"));
                    }
                    if key == "MINFREQ" {
                        min_hz = hz;
                    } else {
                        max_hz = hz;
                    }
                }
                "WHEN" => {
                    when = Some(self.parse_bool(
                        cursor.brace("WHEN's expression")?,
                        Context::Constraint,
                        evaluate,
                    )?)
                }
                "MESSAGE" => message = cursor.message()?,
                "ERRORLIMIT" => limit = Self::limit(cursor, evaluate)?,
                _ if cursor.affects(word)? => {}
                _ => return Err(format!("has '{word}' in FREQ, which is no FREQ field")),
            }
        }
        let node = node.ok_or("has a FREQ with no NODE")?;
        if min_hz == 0.0 && max_hz == 0.0 {
            return Err("has a FREQ with neither MINFREQ nor MAXFREQ".to_owned());
        }
        let period = |hz: f64, what: &str| -> Result<u64, String> {
            if hz == 0.0 {
                Ok(0)
            } else {
                femtoseconds(1.0 / hz, what)
            }
        };
        self.checks.push(Check::Freq(Freq {
            node,
            longest: period(min_hz, "MINFREQ's period")?,
            shortest: period(max_hz, "MAXFREQ's period")?,
            hz: [min_hz, max_hz],
            when,
            message,
            limit,
        }));
        Ok(())
    }

    fn read_general(
        &mut self,
        cursor: &mut Cursor<'_>,
        evaluate: &Evaluate<'_>,
    ) -> Result<(), String> {
        let mut when = None;
        let mut message = None;
        let mut limit = DEFAULT_ERROR_LIMIT;
        while let Some(token) = cursor.next() {
            let Tok::Word(word) = token else {
                return Err(format!(
                    "has {} in GENERAL where a field belongs",
                    describe(token)
                ));
            };
            match word.to_ascii_uppercase().as_str() {
                "WHEN" => {
                    when = Some(self.parse_bool(
                        cursor.brace("WHEN's expression")?,
                        Context::Constraint,
                        evaluate,
                    )?)
                }
                "MESSAGE" => message = Some(cursor.message()?),
                "ERRORLIMIT" => limit = Self::limit(cursor, evaluate)?,
                _ if cursor.affects(word)? => {}
                _ => {
                    return Err(format!(
                        "has '{word}' in GENERAL, which is no GENERAL field"
                    ));
                }
            }
        }
        let when = when.ok_or("has a GENERAL with no WHEN")?;
        let message = message.ok_or("has a GENERAL with no MESSAGE")?;
        self.checks.push(Check::General(General {
            when,
            message,
            limit,
        }));
        Ok(())
    }

    fn read_rules(
        &mut self,
        cursor: &mut Cursor<'_>,
        tristate: bool,
        evaluate: &Evaluate<'_>,
        resolve: &ResolveDelay<'_>,
    ) -> Result<(), String> {
        let mut enable = None;
        if tristate {
            let keyword = cursor.word("ENABLE")?;
            if !keyword.eq_ignore_ascii_case("ENABLE") {
                return Err(format!(
                    "has '{keyword}' where TRISTATE's ENABLE HI or ENABLE LO belongs"
                ));
            }
            let polarity = cursor.word("HI or LO")?.to_ascii_uppercase();
            let high = match polarity.as_str() {
                "HI" => true,
                "LO" => false,
                _ => return Err(format!("has ENABLE {polarity}; an enable is HI or LO")),
            };
            cursor.skip_eq();
            let node = cursor.word("the enable node")?.to_ascii_uppercase();
            enable = Some((self.input_port(&node, "TRISTATE's ENABLE")?, high));
        }
        while cursor.peek().is_some() {
            let mut outputs = Vec::new();
            loop {
                match cursor.next() {
                    Some(Tok::Word(word)) => outputs.push(word.to_ascii_uppercase()),
                    Some(Tok::Comma) => {}
                    Some(Tok::Eq) => break,
                    Some(token) => {
                        return Err(format!(
                            "has {} where an output's delay rule belongs",
                            describe(token)
                        ));
                    }
                    None => return Err("ends a delay rule before its '='".to_owned()),
                }
            }
            let text = cursor.brace("the delay rule")?;
            let rule = self.parse_delay(text, tristate, evaluate, resolve)?;
            for name in outputs {
                let output = self
                    .outputs
                    .iter_mut()
                    .find(|output| self_port_name(&self.ports, output.port) == name)
                    .ok_or_else(|| {
                        format!("gives a delay rule to {name}, which is not one of its outputs")
                    })?;
                if output.rule.is_some() {
                    return Err(format!("gives {name} a second delay rule"));
                }
                output.rule = Some(rule.clone());
                output.enable = enable;
            }
        }
        Ok(())
    }
}

fn self_port_name(ports: &[String], port: usize) -> &str {
    &ports[port]
}

//=============================================================================
// The module
//=============================================================================

/// A length of time as a reader writes it: `3 ns`, `500 ps`, `1.5 us`.
fn pretty_time(femtoseconds: u64) -> String {
    pretty(femtoseconds as f64 * 1.0e-15, "s")
}

fn pretty(value: f64, unit: &str) -> String {
    const PREFIXES: [(f64, &str); 9] = [
        (1.0e9, "G"),
        (1.0e6, "M"),
        (1.0e3, "k"),
        (1.0, ""),
        (1.0e-3, "m"),
        (1.0e-6, "u"),
        (1.0e-9, "n"),
        (1.0e-12, "p"),
        (1.0e-15, "f"),
    ];
    if value == 0.0 {
        return format!("0 {unit}");
    }
    let (scale, prefix) = PREFIXES
        .iter()
        .copied()
        .find(|(scale, _)| value.abs() >= *scale * 0.999_999_5)
        .unwrap_or((1.0e-15, "f"));
    let scaled = format!("{:.6}", value / scale);
    let scaled = scaled.trim_end_matches('0').trim_end_matches('.');
    format!("{scaled} {prefix}{unit}")
}

/// `text` inside a Verilog string literal that `$warning` formats. A
/// control character, which no report means, reads as a space, so only
/// [`node_mark`] puts one in a report.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '%' => escaped.push_str("%%"),
            c if c.is_control() => escaped.push(' '),
            c => escaped.push(c),
        }
    }
    escaped
}

/// Where a report names the net on port `port`, inside a Verilog string
/// literal: the module names no net of the deck, so devices with the same
/// specification share it wherever they are wired. The run puts the net's
/// name in its place; see `pspice_report`.
fn node_mark(port: usize) -> String {
    format!("\\001p{port}\\001")
}

fn logic(level: char) -> &'static str {
    match level {
        '0' => "1'b0",
        '1' => "1'b1",
        'Z' => "1'bz",
        _ => "1'bx",
    }
}

fn state_code(variable: &str, state: State) -> String {
    match state {
        State::Low => format!("({variable} === 1'b0)"),
        State::High => format!("({variable} === 1'b1)"),
        State::Z => format!("({variable} === 1'bz)"),
        State::Any => "1'b1".to_owned(),
    }
}

fn bool_code(expression: &Bool) -> String {
    match expression {
        Bool::Const(true) => "1'b1".to_owned(),
        Bool::Const(false) => "1'b0".to_owned(),
        Bool::Var(index) => format!("b{index}"),
        Bool::Not(inner) => format!("!{}", bool_code(inner)),
        Bool::And(left, right) => format!("({} && {})", bool_code(left), bool_code(right)),
        Bool::Xor(left, right) => format!("({} != {})", bool_code(left), bool_code(right)),
        Bool::Or(left, right) => format!("({} || {})", bool_code(left), bool_code(right)),
        Bool::Eq(left, right, negated) => format!(
            "({} {} {})",
            value_code(left),
            if *negated { "!==" } else { "===" },
            value_code(right)
        ),
        Bool::Changed { port, within, edge } => {
            let edge = match edge {
                Edge::Any => String::new(),
                Edge::Rise => format!(" && r{port}"),
                Edge::Fall => format!(" && f{port}"),
            };
            format!("(n{port} != 2'd0 && now - t{port} <= 64'd{within}{edge})")
        }
        Bool::Transition { from, to } => {
            format!("({} && {})", state_code("oc", *from), state_code("on", *to))
        }
    }
}

fn value_code(value: &Value) -> String {
    match value {
        Value::Port(port) => format!("p{port}"),
        Value::Logic(level) => logic(*level).to_owned(),
        Value::Bool(inner) => bool_code(inner),
    }
}

fn uses_transition(expression: &Bool, assignments: &[Bool]) -> bool {
    match expression {
        Bool::Transition { .. } => true,
        Bool::Var(index) => uses_transition(&assignments[*index], assignments),
        Bool::Not(inner) => uses_transition(inner, assignments),
        Bool::And(left, right) | Bool::Xor(left, right) | Bool::Or(left, right) => {
            uses_transition(left, assignments) || uses_transition(right, assignments)
        }
        Bool::Eq(left, right, _) => [left, right].iter().any(|value| match value {
            Value::Bool(inner) => uses_transition(inner, assignments),
            _ => false,
        }),
        _ => false,
    }
}

fn delay_code(delay: &Delay) -> String {
    match delay {
        Delay::Fixed([minimum, typical, maximum]) => {
            if minimum == typical && typical == maximum {
                format!("64'd{typical}")
            } else {
                format!("(MODE == 1 ? 64'd{minimum} : (MODE == 3 ? 64'd{maximum} : 64'd{typical}))")
            }
        }
        Delay::Case(rules, default) => {
            let mut code = delay_code(default);
            for (condition, delay) in rules.iter().rev() {
                code = format!(
                    "({} ? {} : {})",
                    bool_code(condition),
                    delay_code(delay),
                    code
                );
            }
            code
        }
    }
}

fn delay_uses_mode(delay: &Delay) -> bool {
    match delay {
        Delay::Fixed([minimum, typical, maximum]) => !(minimum == typical && typical == maximum),
        Delay::Case(rules, default) => {
            delay_uses_mode(default) || rules.iter().any(|(_, delay)| delay_uses_mode(delay))
        }
    }
}

fn delay_uses_transition(delay: &Delay, assignments: &[Bool]) -> bool {
    match delay {
        Delay::Fixed(_) => false,
        Delay::Case(rules, default) => {
            delay_uses_transition(default, assignments)
                || rules.iter().any(|(condition, delay)| {
                    uses_transition(condition, assignments)
                        || delay_uses_transition(delay, assignments)
                })
        }
    }
}

/// A stable 64-bit FNV-1a hash, for the module's name.
fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Lines of the module's body, indented.
struct Body {
    text: String,
    depth: usize,
}

impl Body {
    fn line(&mut self, line: impl AsRef<str>) {
        for _ in 0..self.depth {
            self.text.push_str("  ");
        }
        self.text.push_str(line.as_ref());
        self.text.push('\n');
    }

    fn open(&mut self, line: impl AsRef<str>) {
        self.line(line);
        self.depth += 1;
    }

    fn close(&mut self, line: impl AsRef<str>) {
        self.depth -= 1;
        self.line(line);
    }

    /// `end else begin`, staying at the same depth.
    fn otherwise(&mut self) {
        self.depth -= 1;
        self.line("end else begin");
        self.depth += 1;
    }

    /// A report of `check` that counts against `counter` and stops at
    /// `limit`. Its head names the check, which the run reads off it; see
    /// `pspice_report`.
    fn report(
        &mut self,
        check: PspiceCheck,
        counter: &str,
        limit: u64,
        format: &str,
        arguments: &str,
    ) {
        self.line(format!("{counter} = {counter} + 1;"));
        let format = format!("\\001k{}\\001{format}", check.letter());
        let call = if arguments.is_empty() {
            format!("$warning(\"{format}\");")
        } else {
            format!("$warning(\"{format}\", {arguments});")
        };
        if limit == 0 {
            self.line(call);
        } else {
            self.line(format!("if ({counter} <= {limit}) {call}"));
        }
    }
}

fn with_message(text: String, message: &str) -> String {
    if message.trim().is_empty() {
        text
    } else {
        format!("{text} {}", escape(message.trim()))
    }
}

/// A time that depends on a level: one value when both levels share it.
fn level_time(times: &[u64; 2], level: &str) -> String {
    if times[0] == times[1] {
        format!("64'd{}", times[0])
    } else {
        format!("({level} === 1'b1 ? 64'd{} : 64'd{})", times[1], times[0])
    }
}

/// The test that a level's time is nonzero, with `extra` after it: `None`
/// when neither level's is, an empty test when both are.
fn nonzero(times: &[u64; 2], level: &str, extra: &str) -> Option<String> {
    match (times[0], times[1]) {
        (0, 0) => None,
        (low, high) if low == high => Some(extra.to_owned()),
        _ => {
            let test = format!("{} != 0", level_time(times, level));
            Some(if extra.is_empty() {
                test
            } else {
                format!("{test} && {extra}")
            })
        }
    }
}

/// Words of one SETUP_HOLD's reports.
struct Words<'a> {
    check: &'a SetupHold,
    counter: String,
    data: String,
    clock: String,
    edge: &'static str,
}

impl Words<'_> {
    fn report(&self, body: &mut Body, check: PspiceCheck, text: String, arguments: &str) {
        body.report(
            check,
            &self.counter,
            self.check.limit,
            &with_message(text, &self.check.message),
            arguments,
        );
    }

    /// One report per distinct level time: `text` takes the time.
    fn by_level(
        &self,
        body: &mut Body,
        check: PspiceCheck,
        times: &[u64; 2],
        level: &str,
        text: impl Fn(&str) -> String,
        arguments: &str,
    ) {
        if times[0] == times[1] {
            self.report(body, check, text(&pretty_time(times[0])), arguments);
            return;
        }
        body.open(format!("if ({level} === 1'b1) begin"));
        self.report(body, check, text(&pretty_time(times[1])), arguments);
        body.otherwise();
        self.report(body, check, text(&pretty_time(times[0])), arguments);
        body.close("end");
    }

    fn setup(&self, body: &mut Body, level: &str, gap: &str) {
        let (data, clock, edge) = (&self.data, &self.clock, self.edge);
        self.by_level(
            body,
            PspiceCheck::Setup,
            &self.check.setup,
            level,
            |time| format!("{data} changed %g ns before {clock} {edge}; the setup time is {time}."),
            &format!("({gap}) / 1.0e6"),
        );
    }

    fn hold(&self, body: &mut Body, level: &str, gap: Option<&str>) {
        let (data, clock, edge) = (&self.data, &self.clock, self.edge);
        match gap {
            Some(gap) => self.by_level(
                body,
                PspiceCheck::Hold,
                &self.check.hold,
                level,
                |time| {
                    format!("{data} changed %g ns after {clock} {edge}; the hold time is {time}.")
                },
                &format!("({gap}) / 1.0e6"),
            ),
            None => self.by_level(
                body,
                PspiceCheck::Hold,
                &self.check.hold,
                level,
                |time| format!("{data} changed as {clock} {edge}; the hold time is {time}."),
                "",
            ),
        }
    }

    /// Release checks of the data's last change: at this instant when `gap`
    /// is `None`, else `gap` before the edge.
    fn release(&self, body: &mut Body, port: usize, gap: Option<&str>) {
        let (data, clock, edge) = (&self.data, &self.clock, self.edge);
        for (direction, flag, time) in [
            ("rose", "r", self.check.release[0]),
            ("fell", "f", self.check.release[1]),
        ] {
            if time == 0 {
                continue;
            }
            let pretty = pretty_time(time);
            match gap {
                None => {
                    body.open(format!("if ({flag}{port}) begin"));
                    self.report(
                        body,
                        PspiceCheck::Release,
                        format!(
                            "{data} {direction} as {clock} {edge}; the release time is {pretty}."
                        ),
                        "",
                    );
                }
                Some(gap) => {
                    body.open(format!("if ({flag}{port} && {gap} < 64'd{time}) begin"));
                    self.report(
                        body,
                        PspiceCheck::Release,
                        format!(
                            "{data} {direction} %g ns before {clock} {edge}; the release time is {pretty}."
                        ),
                        &format!("({gap}) / 1.0e6"),
                    );
                }
            }
            body.close("end");
        }
    }
}

impl Device {
    fn finish(self) -> Result<GeneratedHdl, String> {
        for output in &self.outputs {
            if output.rule.is_none() {
                return Err(format!(
                    "gives its output {} no delay rule in a PINDLY or TRISTATE section",
                    self.ports[output.port]
                ));
            }
        }
        let inputs = 0..self.inputs_end;
        let mut body = Body {
            text: String::new(),
            depth: 1,
        };
        let takes_delay_mode = self
            .outputs
            .iter()
            .any(|output| output.rule.as_ref().is_some_and(delay_uses_mode));
        if takes_delay_mode {
            body.line("parameter integer MODE = 2;");
        }
        for port in inputs.clone() {
            body.line(format!("input p{port};"));
        }
        for output in &self.outputs {
            body.line(format!("output p{};", output.port));
        }
        body.line("time now;");
        if self.pindly {
            body.line("reg oc, on;");
        }
        for port in inputs.clone() {
            body.line(format!(
                "reg l{port} = 1'bx, w{port} = 1'bx, v{port} = 1'bx, c{port} = 1'b0, r{port} = 1'b0, f{port} = 1'b0;"
            ));
            body.line(format!("reg [1:0] n{port} = 2'd0;"));
            body.line(format!("time t{port} = 0, u{port} = 0;"));
        }
        for index in 0..self.assignments.len() {
            body.line(format!("reg b{index};"));
        }
        for (index, check) in self.checks.iter().enumerate() {
            body.line(format!("integer e{index} = 0;"));
            match check {
                Check::SetupHold(check) => {
                    body.line(format!(
                        "reg sa{index} = 1'b0, se{index} = 1'b0, sx{index} = 1'b0;"
                    ));
                    body.line(format!("time st{index} = 0;"));
                    for slot in 0..check.data.len() {
                        body.line(format!(
                            "reg sh{index}_{slot} = 1'b0, sl{index}_{slot} = 1'bx;"
                        ));
                    }
                }
                Check::Freq(_) => {
                    body.line(format!("reg fv{index} = 1'b0, fb{index} = 1'b0;"));
                    body.line(format!("time ft{index} = 0;"));
                }
                Check::Width(_) | Check::General(_) => {}
            }
        }
        if !self.outputs.is_empty() {
            body.line("reg [63:0] dl;");
        }
        for (index, output) in self.outputs.iter().enumerate() {
            body.line(format!("reg o{index} = 1'bx;"));
            body.line(format!("reg [31:0] g{index} = 32'd0;"));
            body.line(format!("reg [33:0] q{index} = 34'h3ffffffff;"));
            // The pending transition: its level, when it was scheduled and
            // when it lands; 0 when none is pending.
            body.line(format!("reg pv{index} = 1'bx;"));
            body.line(format!("time s{index} = 0, m{index} = 0;"));
            body.line(format!("assign p{} = o{index};", output.port));
            body.line(format!(
                "always @(q{index}) if (q{index}[33:2] == g{index}) o{index} = q{index}[1:0] == 2'd0 ? 1'b0 : q{index}[1:0] == 2'd1 ? 1'b1 : q{index}[1:0] == 2'd3 ? 1'bz : 1'bx;"
            ));
        }

        let sensitivity: Vec<String> = inputs.clone().map(|port| format!("p{port}")).collect();
        body.open(format!("always @({}) begin", sensitivity.join(" or ")));
        body.line("now = $time;");
        // What changed, and each node's last two changes: w is the level
        // before the last change and v the one before that, t and u their
        // times, n how many changes have been seen (up to two), r and f
        // whether the last was 0 to 1 or 1 to 0.
        for port in inputs.clone() {
            body.line(format!("c{port} = p{port} !== l{port};"));
            body.open(format!("if (c{port}) begin"));
            body.line(format!(
                "v{port} = w{port}; w{port} = l{port}; l{port} = p{port};"
            ));
            body.line(format!("u{port} = t{port}; t{port} = now;"));
            body.line(format!("if (n{port} != 2'd2) n{port} = n{port} + 2'd1;"));
            body.line(format!(
                "r{port} = w{port} === 1'b0 && p{port} === 1'b1; f{port} = w{port} === 1'b1 && p{port} === 1'b0;"
            ));
            body.close("end");
        }
        if self.pindly {
            body.line("oc = 1'bx; on = 1'bx;");
        }
        for (index, assignment) in self.assignments.iter().enumerate() {
            body.line(format!("b{index} = {};", bool_code(assignment)));
        }
        for (index, check) in self.checks.iter().enumerate() {
            self.check_code(&mut body, index, check);
        }
        for (index, output) in self.outputs.iter().enumerate() {
            self.output_code(&mut body, index, output);
        }
        body.close("end");

        let kind = if self.pindly { "pindly" } else { "constraint" };
        let ports: Vec<String> = (0..self.ports.len())
            .map(|port| format!("p{port}"))
            .collect();
        let text = format!(
            "// RSpice's PSpice {} device, generated.\n`timescale 1fs/1fs\nmodule MODULE({});\n{}endmodule\n",
            kind.to_ascii_uppercase(),
            ports.join(", "),
            body.text
        );
        let module = format!("rspice_pspice_{kind}_{:016x}", fnv(&text));
        let mut directions = vec![PortDirection::Input; self.inputs_end];
        directions.extend(self.outputs.iter().map(|output| match output.enable {
            Some(_) => PortDirection::TristateOutput,
            None => PortDirection::Output,
        }));
        Ok(GeneratedHdl {
            source: text.replacen("module MODULE(", &format!("module {module}("), 1),
            module,
            ports: self.ports,
            directions,
            takes_delay_mode,
        })
    }

    fn check_code(&self, body: &mut Body, index: usize, check: &Check) {
        let counter = format!("e{index}");
        let name = node_mark;
        match check {
            Check::SetupHold(check) => self.setup_hold_code(body, index, check),
            Check::Width(check) => {
                let node = check.node;
                let node_name = name(node);
                let when = check.when.as_ref().map_or("1'b1".to_owned(), bool_code);
                for (time, before, level, after, word) in [
                    (check.min_high, "1'b0", "1'b1", "1'b0", "high"),
                    (check.min_low, "1'b1", "1'b0", "1'b1", "low"),
                ] {
                    if time == 0 {
                        continue;
                    }
                    body.open(format!(
                        "if (c{node} && v{node} === {before} && w{node} === {level} && p{node} === {after} && now - u{node} < 64'd{time} && {when}) begin"
                    ));
                    body.report(
                        PspiceCheck::Width,
                        &counter,
                        check.limit,
                        &with_message(
                            format!(
                                "{node_name} was {word} for %g ns; the minimum {word} width is {}.",
                                pretty_time(time)
                            ),
                            &check.message,
                        ),
                        &format!("(now - u{node}) / 1.0e6"),
                    );
                    body.close("end");
                }
            }
            Check::Freq(check) => {
                let node = check.node;
                let node_name = name(node);
                let when = check.when.as_ref().map_or("1'b1".to_owned(), bool_code);
                let period = format!("now - ft{index}");
                let mut bad = Vec::new();
                if check.longest != 0 {
                    bad.push(format!("{period} > 64'd{}", check.longest));
                }
                if check.shortest != 0 {
                    bad.push(format!("{period} < 64'd{}", check.shortest));
                }
                body.open(format!("if (c{node}) begin"));
                body.open(format!("if (w{node} === 1'b0 && p{node} === 1'b1) begin"));
                body.open(format!("if (fv{index}) begin"));
                body.open(format!("if ({}) begin", bad.join(" || ")));
                body.open(format!("if (!fb{index} && {when}) begin"));
                for (limit, comparison, which, hz, bound) in [
                    (check.longest, ">", "minimum", check.hz[0], "no more"),
                    (check.shortest, "<", "maximum", check.hz[1], "no less"),
                ] {
                    if limit == 0 {
                        continue;
                    }
                    body.open(format!("if ({period} {comparison} 64'd{limit}) begin"));
                    body.report(
                        PspiceCheck::Frequency,
                        &counter,
                        check.limit,
                        &with_message(
                            format!(
                                "{node_name}'s period was %g ns; its {which} frequency, {}, allows {bound} than {}.",
                                pretty(hz, "Hz"),
                                pretty_time(limit)
                            ),
                            &check.message,
                        ),
                        &format!("({period}) / 1.0e6"),
                    );
                    body.close("end");
                }
                body.line(format!("fb{index} = 1'b1;"));
                body.close("end");
                body.close(format!("end else fb{index} = 1'b0;"));
                body.close("end");
                body.line(format!("ft{index} = now; fv{index} = 1'b1;"));
                body.close(format!(
                    "end else if (p{node} !== 1'b0 && p{node} !== 1'b1) fv{index} = 1'b0;"
                ));
                body.close("end");
            }
            Check::General(check) => {
                body.open(format!("if ({}) begin", bool_code(&check.when)));
                body.report(
                    PspiceCheck::General,
                    &counter,
                    check.limit,
                    &escape(check.message.trim()),
                    "",
                );
                body.close("end");
            }
        }
    }

    fn setup_hold_code(&self, body: &mut Body, index: usize, check: &SetupHold) {
        let clock = check.clock;
        let level_edge =
            |from: &str, to: &str| format!("c{clock} && w{clock} === {from} && p{clock} === {to}");
        let (assert, other) = if check.rising {
            (level_edge("1'b0", "1'b1"), level_edge("1'b1", "1'b0"))
        } else {
            (level_edge("1'b1", "1'b0"), level_edge("1'b0", "1'b1"))
        };
        let when = check.when.as_ref().map_or("1'b1".to_owned(), bool_code);
        let words = |data: usize| Words {
            check,
            counter: format!("e{index}"),
            data: node_mark(data),
            clock: node_mark(clock),
            edge: if check.rising { "rose" } else { "fell" },
        };

        body.line(format!("sx{index} = {assert};"));
        body.open(format!("if (sx{index}) begin"));
        body.line(format!(
            "sa{index} = 1'b1; st{index} = now; se{index} = {when};"
        ));
        body.open(format!("if (se{index}) begin"));
        for (slot, &data) in check.data.iter().enumerate() {
            let words = words(data);
            let hold_flag = format!("sh{index}_{slot}");
            // The data changed at this same instant, before the edge's wake:
            // its level before is its level at the edge, and the change
            // before it is the one the setup time measures.
            body.open(format!("if (n{data} != 2'd0 && t{data} == now) begin"));
            body.line(format!("sl{index}_{slot} = w{data};"));
            body.open(format!("if (w{data} === 1'b0 || w{data} === 1'b1) begin"));
            let level = format!("w{data}");
            let setup = level_time(&check.setup, &level);
            if let Some(test) = nonzero(
                &check.setup,
                &level,
                &format!("n{data} == 2'd2 && now - u{data} < {setup}"),
            ) {
                body.open(format!("if ({test}) begin"));
                words.setup(body, &level, &format!("now - u{data}"));
                body.close("end");
            }
            words.release(body, data, None);
            self.simultaneous_hold(body, &words, &format!("w{data}"), &hold_flag);
            body.close(format!("end else {hold_flag} = 1'b0;"));
            body.otherwise();
            body.line(format!("sl{index}_{slot} = p{data};"));
            body.open(format!("if (p{data} === 1'b0 || p{data} === 1'b1) begin"));
            let level = format!("p{data}");
            let setup = level_time(&check.setup, &level);
            if let Some(test) = nonzero(
                &check.setup,
                &level,
                &format!("n{data} != 2'd0 && now - t{data} < {setup}"),
            ) {
                body.open(format!("if ({test}) begin"));
                words.setup(body, &level, &format!("now - t{data}"));
                body.close("end");
            }
            words.release(body, data, Some(&format!("now - t{data}")));
            body.line(format!("{hold_flag} = 1'b1;"));
            body.close(format!("end else {hold_flag} = 1'b0;"));
            body.close("end");
        }
        body.close("end");
        body.close(format!(
            "end else if (({other}) || (c{clock} && p{clock} !== 1'b0 && p{clock} !== 1'b1)) begin"
        ));
        body.depth += 1;
        body.line(format!("sa{index} = 1'b0;"));
        for slot in 0..check.data.len() {
            body.line(format!("sh{index}_{slot} = 1'b0;"));
        }
        body.close("end");

        // A data change in a later wake than the edge's: only the first one
        // after the edge is checked.
        body.open(format!("if (sa{index} && se{index} && !sx{index}) begin"));
        for (slot, &data) in check.data.iter().enumerate() {
            let words = words(data);
            let hold_flag = format!("sh{index}_{slot}");
            let level = format!("sl{index}_{slot}");
            body.open(format!("if (c{data} && {hold_flag}) begin"));
            body.line(format!("{hold_flag} = 1'b0;"));
            body.open(format!(
                "if ((p{data} === 1'b0 || p{data} === 1'b1) && (p{clock} === 1'b0 || p{clock} === 1'b1)) begin"
            ));
            body.open(format!("if (now == st{index}) begin"));
            words.release(body, data, None);
            self.simultaneous_hold(body, &words, &level, &hold_flag);
            body.otherwise();
            let hold = level_time(&check.hold, &level);
            if let Some(test) = nonzero(&check.hold, &level, &format!("now - st{index} < {hold}")) {
                body.open(format!("if ({test}) begin"));
                words.hold(body, &level, Some(&format!("now - st{index}")));
                body.close("end");
            }
            body.close("end");
            body.close("end");
            body.close("end");
        }
        body.close("end");
    }

    /// A data change at the edge's instant violates the hold time when both
    /// the setup and the hold time of its level are nonzero; otherwise it is
    /// allowed, and the next change is checked for hold.
    fn simultaneous_hold(&self, body: &mut Body, words: &Words<'_>, level: &str, hold_flag: &str) {
        let check = words.check;
        if check.setup == [0, 0] || check.hold == [0, 0] {
            body.line(format!("{hold_flag} = 1'b1;"));
            return;
        }
        let hold = nonzero(&check.hold, level, "").unwrap_or_default();
        let setup = nonzero(&check.setup, level, "").unwrap_or_default();
        let test: Vec<&str> = [hold.as_str(), setup.as_str()]
            .into_iter()
            .filter(|test| !test.is_empty())
            .collect();
        if test.is_empty() {
            words.hold(body, level, None);
            body.line(format!("{hold_flag} = 1'b0;"));
            return;
        }
        body.open(format!("if ({}) begin", test.join(" && ")));
        words.hold(body, level, None);
        body.line(format!("{hold_flag} = 1'b0;"));
        body.close(format!("end else {hold_flag} = 1'b1;"));
    }

    fn output_code(&self, body: &mut Body, index: usize, output: &Output) {
        let input = output.input;
        let trigger = match output.enable {
            Some((enable, _)) => format!("c{input} || c{enable}"),
            None => format!("c{input}"),
        };
        body.open(format!("if ({trigger}) begin"));
        // A transition that lands as an input changes has held for its whole
        // delay, so it lands before the change is read: only a pulse shorter
        // than the delay is lost.
        body.line(format!(
            "if (m{index} == now && s{index} < now) o{index} = pv{index};"
        ));
        // A Z input passes as X; a disabled TRISTATE output is Z.
        let data = format!("(p{input} === 1'bz ? 1'bx : p{input})");
        match output.enable {
            Some((enable, high)) => {
                let (active, inactive) = if high {
                    ("1'b1", "1'b0")
                } else {
                    ("1'b0", "1'b1")
                };
                body.line(format!(
                    "on = p{enable} === {active} ? {data} : (p{enable} === {inactive} ? 1'bz : 1'bx);"
                ));
            }
            None => body.line(format!("on = {data};")),
        }
        body.line(format!("g{index} = g{index} + 32'd1;"));
        // The bias point solves every digital device in zero delay, and the
        // run starts from its states (PSpice User's Guide, "Execution order
        // for standard analyses"): at time zero the output takes its level
        // at once, rather than staying unknown for its first delay.
        body.open("if (now == 0) begin");
        body.line(format!("o{index} = on; m{index} = 0;"));
        body.close("end");
        body.open(format!("else if (on !== o{index}) begin"));
        body.line(format!("oc = o{index};"));
        let rule = output
            .rule
            .as_ref()
            .expect("every output has a rule by now");
        if delay_uses_transition(rule, &self.assignments) {
            for (variable, assignment) in self.assignments.iter().enumerate() {
                if uses_transition(assignment, &self.assignments) {
                    body.line(format!("b{variable} = {};", bool_code(assignment)));
                }
            }
        }
        body.line(format!("dl = {};", delay_code(rule)));
        body.line(format!(
            "q{index} <= #(dl) {{g{index}, on === 1'b0 ? 2'd0 : on === 1'b1 ? 2'd1 : on === 1'bz ? 2'd3 : 2'd2}};"
        ));
        body.line(format!(
            "pv{index} = on; s{index} = now; m{index} = now + dl;"
        ));
        body.close(format!("end else m{index} = 0;"));
        body.line("oc = 1'bx; on = 1'bx;");
        body.close("end");
    }
}
