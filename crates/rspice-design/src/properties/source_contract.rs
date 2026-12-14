//! What the engine actually does with an independent source's waveform fields.
//!
//! A source property sheet can be filled in perfectly legally and still not
//! produce the waveform its labels describe, because the engine substitutes a
//! value for a field left at zero, clamps one to a range derived from another,
//! or reads a field the sheet never mentions. Stating that at edit time is the
//! whole point of this module.
//!
//! The rules are split by how firmly the engine speaks, because conflating the
//! two strengths is how a sheet ends up refusing a card the engine would have
//! run. Two rules that shipped as refusals are advisories here, and both were
//! verified against the evaluator rather than against SPICE folklore:
//!
//! - `TR + PW + TF > PER` was refused as "must fit within one period". The
//!   evaluator wraps `t_rel` modulo the authored period and returns V1 past
//!   `TR + PW + TF` (`circuit/storage/sources.rs` `evaluate_source_at_time_*`,
//!   the non-Xyce arm); an over-long pulse truncates, it is not rejected.
//! - `TD2 < TD1` was refused as "cannot precede the first". `resolve_exp_timing`
//!   keeps both as authored and the EXP arm subtracts the second term
//!   regardless, so the card runs.
//!
//! A rule the two dialects a project can run under read differently reads the
//! dialect the fields were given ([`SourceFields::with_dialect`]): RSpice's own
//! rules (`SpiceDialect::BestAvailable`, the default) or the ngspice dialect.
//! Every netlist flavour the project offers maps to one of those two
//! (`state/workspace.rs`, `spice_dialect`); nothing selects `SpiceDialect::Xyce`,
//! so the Xyce timing branches cannot be reached from a project and stating
//! their rules here would describe a run that cannot happen.
//!
//! One thing the rules deliberately do not do is quote a resolved number. An
//! omitted field resolves against the *active transient's* TSTEP/TSTOP, which
//! is a property of the analysis rather than of the source, and a source can be
//! read by several analyses with different stop times. The messages name the
//! substitution instead of predicting its value, so this module needs no plan
//! state and cannot disagree with the plan.
//!
//! A refusal here mirrors something the deck would refuse, and nothing else.
//! Some rule sets have to be read with the netlist generator open beside them,
//! because the generator normalizes fields before the parser ever sees them: an
//! omitted `PAT` edge time takes the sheet's default rather than reaching the
//! parser as a zero, a bit pattern typed without its leading `B` is given one,
//! and a `TRRANDOM` card is written with all five fields whether or not anyone
//! set them. A rule for any of those would refuse a card the generator was
//! about to fix.
//!
//! These rules audit a stimulus *definition* as well as a placed instance. A
//! definition is the same `(component type, value, params)` triple, so it is
//! audited through the transient component it realizes to and there is only one
//! rule set for both.

use crate::properties::{PropertySheet, PropertyValue};
use crate::schematic::component_type::ComponentType;
use rspice_core_base::config::SpiceDialect;
use rspice_core_netlist::netlist::{SourceRules, SourceSimulator};
use std::collections::HashMap;

/// How firmly the engine speaks about a field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContractStrength {
    /// The card is refused, or the run aborts on it. Editing cannot commit.
    Refusal,
    /// The card runs, but the engine puts another value in place of the one
    /// written, or the value is very likely a mistake. An editor shows it
    /// under the field without being asked.
    Advisory,
    /// The card runs as written; this only says what the field does that its
    /// label does not. An editor keeps it behind an information mark.
    Note,
}

/// One thing the engine will do with the fields as they currently stand.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceContractFinding {
    pub strength: ContractStrength,
    /// The property this is about, so the editor can put it beside the field.
    pub field: &'static str,
    pub message: String,
}

impl SourceContractFinding {
    fn refusal(field: &'static str, message: impl Into<String>) -> Self {
        Self {
            strength: ContractStrength::Refusal,
            field,
            message: message.into(),
        }
    }

    fn advisory(field: &'static str, message: impl Into<String>) -> Self {
        Self {
            strength: ContractStrength::Advisory,
            field,
            message: message.into(),
        }
    }

    fn note(field: &'static str, message: impl Into<String>) -> Self {
        Self {
            strength: ContractStrength::Note,
            field,
            message: message.into(),
        }
    }
}

/// The waveform fields of one source, resolved the way the editor resolves them.
///
/// Resolution lives here rather than in the caller so that the rules and the
/// editor can never read a different number for the same field: an edited value
/// wins, then the sheet's default, then whatever the component already carries
/// in its parameter string.
pub struct SourceFields<'a> {
    values: &'a HashMap<String, PropertyValue>,
    sheet: &'a PropertySheet,
    params: &'a HashMap<String, String>,
    /// The component's primary value, which is where the first positional
    /// argument of a waveform is stored rather than in the parameter string.
    primary: Option<(&'a str, &'a str)>,
    /// The rules the run reads the card by.
    dialect: SpiceDialect,
    /// The project says its decks were written for LTspice, so a repeating
    /// EXP is read as LTspice reads it (`.options rspice_exp_repeat=ltspice`).
    ltspice_exp_repeat: bool,
}

impl<'a> SourceFields<'a> {
    pub fn new(
        values: &'a HashMap<String, PropertyValue>,
        sheet: &'a PropertySheet,
        params: &'a HashMap<String, String>,
    ) -> Self {
        Self {
            values,
            sheet,
            params,
            primary: None,
            dialect: SpiceDialect::BestAvailable,
            ltspice_exp_repeat: false,
        }
    }

    /// Name the field whose value is stored in `Component::value`.
    pub fn with_primary(mut self, field: &'a str, value: &'a str) -> Self {
        self.primary = Some((field, value));
        self
    }

    /// Read the card by the rules a run of the project reads it by, rather
    /// than by RSpice's own.
    pub fn with_rules(mut self, rules: SourceRules) -> Self {
        self.dialect = rules.dialect;
        self.ltspice_exp_repeat = rules.defaults == Some(SourceSimulator::Ltspice);
        self
    }

    fn ngspice(&self) -> bool {
        self.dialect == SpiceDialect::Ngspice
    }

    /// The field as a number, or `None` when it is absent or not a literal.
    ///
    /// An expression that does not reduce to a literal here is not a contract
    /// question: it is either a design variable the engine resolves later, or a
    /// parse error the expression validator already reports against the field.
    pub fn number(&self, name: &str) -> Option<f64> {
        self.values
            .get(name)
            .or_else(|| self.sheet.get(name).map(|def| &def.default_value))
            .and_then(property_value_as_number)
            .or_else(|| {
                self.params.get(name).and_then(|value| {
                    rspice_vocabulary::quantity::parse_engineering_value(value).ok()
                })
            })
            .or_else(|| {
                self.primary
                    .filter(|(field, _)| *field == name)
                    .and_then(|(_, value)| {
                        rspice_vocabulary::quantity::parse_engineering_value(value).ok()
                    })
            })
    }

    /// The field as text, for the two waveform fields that are not numbers:
    /// a bit pattern and a file reference.
    ///
    /// Resolved in the same order as [`Self::number`], so a rule and the editor
    /// beside it cannot read a different string for the same field.
    pub fn text(&self, name: &str) -> Option<String> {
        self.values
            .get(name)
            .or_else(|| self.sheet.get(name).map(|def| &def.default_value))
            .map(PropertyValue::display_string)
            .filter(|value| !value.trim().is_empty())
            .or_else(|| self.params.get(name).cloned())
            .or_else(|| {
                self.primary
                    .filter(|(field, _)| *field == name)
                    .map(|(_, value)| value.to_owned())
            })
            .filter(|value| !value.trim().is_empty())
    }
}

/// Read a property as a number, seeing through a braced literal.
///
/// A field the user typed `{2u}` into is still the number 2e-6 to the engine;
/// only a brace holding a *name* is a deferred reference, and that fails to
/// parse here and is correctly left alone.
fn property_value_as_number(value: &PropertyValue) -> Option<f64> {
    value.as_number().or_else(|| {
        let displayed = value.display_string();
        let literal = displayed
            .strip_prefix('{')
            .and_then(|displayed| displayed.strip_suffix('}'))
            .unwrap_or(&displayed);
        rspice_vocabulary::quantity::parse_engineering_value(literal).ok()
    })
}

/// Why `text`, typed into a numeric source field, cannot be that field's
/// value, if it cannot.
///
/// Text that starts like a number (a sign, then a digit or a point) has to be
/// one number whole, with at most one scale letter (`1n`, `2.5meg`, `1e-6`),
/// or that number followed by the field's own unit (`1ns`, `10kHz`, `5V`).
/// The engine reads `1nn` as `1n` and drops the rest; the editor refuses it,
/// because a second scale letter is a slip of the finger, not a unit, and a
/// run that silently read something else would be worse than one that asks.
/// Text that starts with a letter or a brace is a name or an expression, which
/// is resolved where the test's variables are known, not here.
///
/// A number the text does hold is then held to the sheet's own range.
#[must_use]
pub fn field_text_problem(
    definition: &crate::properties::PropertyDefinition,
    text: &str,
) -> Option<String> {
    use crate::properties::PropertyType;

    if !matches!(
        definition.prop_type,
        PropertyType::Number | PropertyType::Expression
    ) {
        return None;
    }
    let text = text.trim();
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    if !unsigned.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        // An expression is one value only inside braces: a space or a comma
        // outside them would split it into two of the card's values, and
        // every value after it would move along by one.
        return (super::tones::tone_words(text).len() > 1).then(|| {
            format!(
                "'{text}' would be read as more than one value. Put an expression in braces, \
                 such as {{a * 2}}."
            )
        });
    }
    let complete = rspice_core_netlist::netlist::lexer::parse_spice_value_complete;
    let unit = definition
        .unit
        .as_deref()
        .map(str::trim)
        .filter(|unit| !unit.is_empty());
    // A space would split the text into two of the card's arguments.
    let one_word = !text.contains(char::is_whitespace);
    let value = complete(text).ok().filter(|_| one_word).or_else(|| {
        let unit = unit.filter(|_| one_word)?;
        let split = text.len().checked_sub(unit.len())?;
        let (number, written_unit) = (text.get(..split)?, text.get(split..)?);
        written_unit
            .eq_ignore_ascii_case(unit)
            .then(|| complete(number).ok())
            .flatten()
    });
    let Some(value) = value else {
        let example = match unit {
            Some(unit) => format!("1.5, 2u or 2u{unit}"),
            None => "1.5, 2u or 1e-6".to_owned(),
        };
        return Some(format!(
            "'{text}' is not a number. Write digits with at most one scale letter after \
             them, such as {example}."
        ));
    };
    definition
        .validate(&PropertyValue::number(value))
        .err()
        .map(|reason| format!("{reason}."))
}

/// Everything the engine will do with this source that its labels do not say.
///
/// Returns an empty list for any component that is not an independent source.
pub fn source_contract_findings(
    kind: ComponentType,
    fields: &SourceFields<'_>,
) -> Vec<SourceContractFinding> {
    let mut findings = Vec::new();
    match kind {
        ComponentType::VoltageSourcePulse | ComponentType::CurrentSourcePulse => {
            pulse_findings(kind, fields, &mut findings);
        }
        ComponentType::VoltageSourceSin | ComponentType::CurrentSourceSin => {
            sin_findings(kind, fields, &mut findings);
        }
        ComponentType::VoltageSourceExp | ComponentType::CurrentSourceExp => {
            exp_findings(fields, &mut findings);
        }
        ComponentType::VoltageSourcePwl | ComponentType::CurrentSourcePwl => {
            pwl_findings(fields, &mut findings);
        }
        ComponentType::VoltageSourcePwlFile | ComponentType::CurrentSourcePwlFile => {
            pwl_file_findings(fields, &mut findings);
        }
        ComponentType::VoltageSourcePat | ComponentType::CurrentSourcePat => {
            pat_findings(fields, &mut findings);
        }
        ComponentType::VoltageSourceSffm | ComponentType::CurrentSourceSffm => {
            sffm_findings(kind, fields, &mut findings);
        }
        ComponentType::VoltageSourceAm | ComponentType::CurrentSourceAm => {
            am_findings(kind, fields, &mut findings);
        }
        ComponentType::VoltageSourceNoise | ComponentType::CurrentSourceNoise => {
            trnoise_findings(fields, &mut findings);
        }
        ComponentType::VoltageSourceRandom | ComponentType::CurrentSourceRandom => {
            trrandom_findings(fields, &mut findings);
        }
        ComponentType::VoltageSourcePrbs | ComponentType::CurrentSourcePrbs => {
            prbs_findings(kind, fields, &mut findings);
        }
        ComponentType::VoltageSourceMultiTone | ComponentType::CurrentSourceMultiTone => {
            multi_tone_findings(kind, fields, &mut findings);
        }
        ComponentType::ElectronicLoad => {
            // An expression field reads braced; an empty one, `{}`, is unset.
            let text = |field: &str| {
                fields
                    .text(field)
                    .map(|text| {
                        let bare = text.trim();
                        bare.strip_prefix('{')
                            .and_then(|inner| inner.strip_suffix('}'))
                            .unwrap_or(bare)
                            .trim()
                            .to_owned()
                    })
                    .filter(|text| !text.is_empty())
            };
            load_findings(&text, &|field| fields.number(field), &mut findings);
        }
        _ => {}
    }
    findings
}

/// `LFSR(VLOW VHIGH TDELAY TRISE TFALL RATE SEED [TAPS])` and its jitter.
///
/// The refusals are the parser's (`parser/source_specs/lfsr.rs`) and the
/// source's own (`netlist/prbs.rs` `Prbs::new`, `prbs/lfsr.rs`
/// `Register::new`): a bit rate or an edge time that is not positive, a seed
/// or a tap that is not a whole number, taps whose largest is not a register
/// of 2 to 32 stages, a seed that loads an all-zero register, and periodic
/// jitter given half its pair.
fn prbs_findings(
    kind: ComponentType,
    fields: &SourceFields<'_>,
    findings: &mut Vec<SourceContractFinding>,
) {
    if fields.number("rate").is_some_and(|rate| rate <= 0.0) {
        findings.push(SourceContractFinding::refusal(
            "rate",
            "RATE is the bit rate and must be greater than 0.",
        ));
    }
    for (field, label) in [("tr", "TRISE"), ("tf", "TFALL")] {
        if fields.number(field).is_some_and(|value| value <= 0.0) {
            findings.push(SourceContractFinding::refusal(
                field,
                format!("{label} must be greater than 0."),
            ));
        }
    }
    let seed = fields.number("seed");
    let whole_seed = seed.filter(|seed| *seed >= 0.0 && seed.fract() == 0.0);
    if seed.is_some() && whole_seed.is_none() {
        findings.push(SourceContractFinding::refusal(
            "seed",
            "SEED must be a whole number, 0 or more.",
        ));
    }
    let explicit = fields.text("taps");
    let taps = match explicit.as_deref() {
        Some(text) => {
            let taps = prbs_taps(text);
            if taps.is_none() {
                findings.push(SourceContractFinding::refusal(
                    "taps",
                    "Write the taps as whole numbers from 1 to 32, such as 7 6.",
                ));
            }
            taps
        }
        None => {
            let text = fields
                .text("length")
                .or_else(|| {
                    crate::stimulus_library::defaults::field_default(kind, "length")
                        .map(str::to_owned)
                })
                .unwrap_or_default();
            if let Some(length) = prbs_length(&text) {
                rspice_core_netlist::netlist::prbs_standard_taps(length).map(<[u32]>::to_vec)
            } else {
                findings.push(SourceContractFinding::refusal(
                    "length",
                    format!(
                        "The register length must be a whole number of stages from {} to {}, \
                         unless the feedback taps are given.",
                        rspice_core_netlist::netlist::PRBS_MIN_LENGTH,
                        rspice_core_netlist::netlist::PRBS_MAX_LENGTH
                    ),
                ));
                None
            }
        }
    };
    if let Some(taps) = taps {
        let length = taps.iter().copied().max().unwrap_or(0);
        let lengths = rspice_core_netlist::netlist::PRBS_MIN_LENGTH
            ..=rspice_core_netlist::netlist::PRBS_MAX_LENGTH;
        if !lengths.contains(&length) {
            findings.push(SourceContractFinding::refusal(
                "taps",
                format!(
                    "The largest tap is the register length, which must be from {} to {}.",
                    lengths.start(),
                    lengths.end()
                ),
            ));
        } else {
            if let Some(seed) = whole_seed
                && (seed as u64) & ((1_u64 << length) - 1) == 0
            {
                findings.push(SourceContractFinding::refusal(
                    "seed",
                    format!(
                        "SEED loads an all-zero {length}-stage register, which never changes: \
                         its low {length} bits must not all be 0."
                    ),
                ));
            }
            if explicit.is_none() {
                findings.push(SourceContractFinding::note(
                    "length",
                    format!("The sequence repeats every {} bits.", (1_u64 << length) - 1),
                ));
            }
        }
    }
    match (fields.text("pjamp"), fields.text("pjfreq")) {
        (Some(_), None) => findings.push(SourceContractFinding::refusal(
            "pjfreq",
            "Periodic jitter needs its frequency, PJFREQ, as well as its size, PJAMP.",
        )),
        (None, Some(_)) => findings.push(SourceContractFinding::refusal(
            "pjamp",
            "Periodic jitter needs its size, PJAMP, as well as its frequency, PJFREQ.",
        )),
        _ => {}
    }
    if fields.number("td").is_some_and(|delay| delay > 0.0) {
        findings.push(SourceContractFinding::note(
            "td",
            "Before TDELAY the output holds the first bit's level.",
        ));
    }
}

/// Explicit feedback taps as the editor takes them, `7 6`, `7, 6` or
/// `[7, 6]`: whole numbers from 1 to 32, each once. `None` when they are not.
#[must_use]
pub fn prbs_taps(text: &str) -> Option<Vec<u32>> {
    let mut taps = Vec::new();
    for word in text
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '[' | ']'))
        .filter(|word| !word.is_empty())
    {
        let tap = word
            .parse::<u32>()
            .ok()
            .filter(|tap| (1..=32).contains(tap))?;
        if taps.contains(&tap) {
            return None;
        }
        taps.push(tap);
    }
    (!taps.is_empty()).then_some(taps)
}

/// The register length `text` states: a whole number of stages from 2 to 32,
/// optionally followed by the field's unit. `None` for anything else, such as
/// `7.5` or a design variable, from which no standard taps can be chosen.
#[must_use]
pub fn prbs_length(text: &str) -> Option<u32> {
    const UNIT: &str = "stages";
    let text = text.trim();
    let number = text
        .len()
        .checked_sub(UNIT.len())
        .filter(|split| {
            text.get(*split..)
                .is_some_and(|unit| unit.eq_ignore_ascii_case(UNIT))
        })
        .and_then(|split| text.get(..split))
        .unwrap_or(text)
        .trim();
    let length = rspice_vocabulary::quantity::parse_engineering_value(number).ok()?;
    let lengths = f64::from(rspice_core_netlist::netlist::PRBS_MIN_LENGTH)
        ..=f64::from(rspice_core_netlist::netlist::PRBS_MAX_LENGTH);
    (length.fract() == 0.0 && lengths.contains(&length)).then_some(length as u32)
}

/// Whether the parser refuses `word` as an added tone's frequency: a number
/// that is not greater than 0. A word that is not a number is the field's own
/// problem ([`field_text_problem`]), not this one. The editor outlines the
/// cell by the same rule the contract states the refusal by.
#[must_use]
pub fn tone_frequency_refused(word: &str) -> bool {
    rspice_vocabulary::quantity::parse_engineering_value(word)
        .is_ok_and(|frequency| frequency <= 0.0)
}

/// `SIN(VO VA FREQ TD THETA PHASE) TONE(VA FREQ PHASE) …`.
///
/// The parser refuses a tone it cannot play (`parser/source_specs/multi_tone.rs`
/// and `netlist/multi_tone.rs` `MultiTone::new`): a frequency that is not
/// positive, and an added tone without its amplitude and frequency.
fn multi_tone_findings(
    kind: ComponentType,
    fields: &SourceFields<'_>,
    findings: &mut Vec<SourceContractFinding>,
) {
    if fields
        .number("freq")
        .is_some_and(|frequency| frequency <= 0.0)
    {
        findings.push(SourceContractFinding::refusal(
            "freq",
            "The first tone's frequency must be greater than 0.",
        ));
    }
    if let Some(text) = fields.text("tones") {
        for (index, row) in super::tones::tone_rows(&text).iter().enumerate() {
            let number = index + 1;
            if row.len() < 2 {
                findings.push(SourceContractFinding::refusal(
                    "tones",
                    format!("Added tone {number} needs an amplitude and a frequency."),
                ));
                continue;
            }
            if row.len() > 3 {
                findings.push(SourceContractFinding::refusal(
                    "tones",
                    format!(
                        "Added tone {number} has {} values; a tone has an amplitude, a frequency \
                         and a phase.",
                        row.len()
                    ),
                ));
                continue;
            }
            if tone_frequency_refused(row[1]) {
                findings.push(SourceContractFinding::refusal(
                    "tones",
                    format!(
                        "Added tone {number} has a frequency of {}; a tone's frequency must be \
                         greater than 0.",
                        row[1]
                    ),
                ));
            }
        }
    }
    if fields.number("theta").is_some_and(|damping| damping != 0.0) {
        findings.push(SourceContractFinding::note(
            "theta",
            "A damped multi-tone sine is not periodic, so harmonic balance refuses it.",
        ));
    }
    if fields.number("td").is_some_and(|delay| delay > 0.0) {
        let offset = if is_current(kind) { "IO" } else { "VO" };
        findings.push(SourceContractFinding::note(
            "td",
            format!(
                "Before TD the output holds its value at TD: {offset} plus each tone's amplitude \
                 times the sine of its phase."
            ),
        ));
    }
}

/// The four TRRANDOM distributions, in the order the engine numbers them.
///
/// The card carries `TYPE` as an integer from 1 through 4
/// (`netlist/parser/source_specs.rs` `parse_trrandom_spec`); this is the
/// spelling the sheet offers and the generator translates. One table, so the
/// editor's chips, the rules and the emitted card cannot disagree about which
/// distribution number 3 is.
pub const TRRANDOM_DISTRIBUTIONS: [&str; 4] = ["uniform", "gaussian", "exponential", "poisson"];

/// The engine's `TYPE` for a distribution as the sheet spells it, or for a
/// bare integer someone authored directly.
///
/// `None` is a value the netlist parser will refuse, and this module reports it
/// as such rather than substituting one — a card that named `normal` and ran as
/// `uniform` would be worse than a card that did not run.
#[must_use]
pub fn trrandom_distribution_number(authored: &str) -> Option<u8> {
    let authored = authored.trim();
    if let Some(index) = TRRANDOM_DISTRIBUTIONS
        .iter()
        .position(|name| authored.eq_ignore_ascii_case(name))
    {
        return u8::try_from(index + 1).ok();
    }
    match authored.parse::<u8>() {
        Ok(number @ 1..=4) => Some(number),
        _ => None,
    }
}

/// The initial-level field, which is `V1`/`VO` on a voltage source and
/// `I1`/`IO` on a current one.
fn is_current(kind: ComponentType) -> bool {
    matches!(
        kind,
        ComponentType::CurrentSourcePulse
            | ComponentType::CurrentSourceSin
            | ComponentType::CurrentSourceExp
            | ComponentType::CurrentSourcePwl
            | ComponentType::CurrentSourcePwlFile
            | ComponentType::CurrentSourcePat
            | ComponentType::CurrentSourceSffm
            | ComponentType::CurrentSourceAm
            | ComponentType::CurrentSourceNoise
            | ComponentType::CurrentSourceRandom
            | ComponentType::CurrentSourcePrbs
            | ComponentType::CurrentSourceMultiTone
    )
}

/// `PULSE(V1 V2 TD TR TF PW PER NP)`.
///
/// The engine refuses nothing here beyond a value that is not a finite number,
/// which the schema and expression validators already reject field by field.
/// Every other departure is a substitution, so every rule below is an advisory.
/// Cites are to `resolve_pulse_timing_with_defaults` and the `SourceSpec::Pulse`
/// arm of the evaluator in `circuit/storage/sources.rs`.
fn pulse_findings(
    kind: ComponentType,
    fields: &SourceFields<'_>,
    findings: &mut Vec<SourceContractFinding>,
) {
    let initial = if is_current(kind) { "I1" } else { "V1" };
    // `rise`/`fall` keep an authored value only when it is finite and > 0;
    // anything else takes the analysis step, under either dialect.
    for (field, label) in [("tr", "TR"), ("tf", "TF")] {
        if fields.number(field).is_some_and(|edge| edge <= 0.0) {
            findings.push(SourceContractFinding::advisory(
                field,
                format!(
                    "A {label} of 0 or less is not an ideal edge: the engine uses the \
                     transient's time step (TSTEP) in its place."
                ),
            ));
        }
    }
    // A negative PW is neither kept nor defaulted: it falls through to zero.
    if fields.number("pw").is_some_and(|width| width < 0.0) {
        findings.push(SourceContractFinding::advisory(
            "pw",
            "A negative PW is read as 0, so the pulse is a triangle with no flat top.",
        ));
    }
    // A non-positive authored PER is replaced: by the edge-to-edge time under
    // RSpice's own rules (as LTspice runs it), by TSTOP under the ngspice
    // dialect (the ngspice manual, §4.1.1).
    if fields.number("per").is_some_and(|period| period <= 0.0) {
        findings.push(SourceContractFinding::advisory(
            "per",
            if fields.ngspice() {
                "A PER of 0 or less is not a period: the ngspice dialect uses the transient's \
                 stop time (TSTOP), so the pulse fires once."
            } else {
                "A PER of 0 or less is not a period: the engine repeats the pulse every \
                 TR + PW + TF instead."
            },
        ));
    }
    if let (Some(rise), Some(width), Some(fall), Some(period)) = (
        fields.number("tr"),
        fields.number("pw"),
        fields.number("tf"),
        fields.number("per"),
    ) && period > 0.0
        && rise + width + fall > period
    {
        findings.push(SourceContractFinding::advisory(
            "per",
            "TR + PW + TF is longer than PER, so each pulse is cut short where the next \
             period starts.",
        ));
    }
    if fields.number("td").is_some_and(|delay| delay < 0.0) {
        findings.push(SourceContractFinding::advisory(
            "td",
            "A negative TD is kept as written: at time 0 the pulse train is already that far \
             into its cycle.",
        ));
    }
    if fields.number("td").is_some_and(|delay| delay > 0.0) {
        findings.push(SourceContractFinding::note(
            "td",
            format!("Before TD the output holds {initial}."),
        ));
    }
    // A blank PER leaves the period off the card, and the count, which is
    // written after it, with it.
    if fields.number("np").is_some_and(|count| count > 0.0) {
        findings.push(if fields.text("per").is_none() {
            SourceContractFinding::refusal(
                "np",
                "A pulse count needs a period. Set PER, or clear the count.",
            )
        } else {
            SourceContractFinding::note(
                "np",
                format!(
                    "After NP periods the pulse train stops and holds {initial} for the rest \
                     of the run."
                ),
            )
        });
    }
}

/// `SIN(VO VA FREQ TD THETA PHASE)`.
///
/// No refusals: `resolve_sin_frequency` substitutes for a zero frequency under
/// the ngspice dialect alone and keeps a negative one, and the damping term is
/// evaluated as authored.
fn sin_findings(
    kind: ComponentType,
    fields: &SourceFields<'_>,
    findings: &mut Vec<SourceContractFinding>,
) {
    let offset = if is_current(kind) { "IO" } else { "VO" };
    let amplitude = if is_current(kind) { "IA" } else { "VA" };
    if fields
        .number("freq")
        .is_some_and(|frequency| frequency == 0.0)
    {
        findings.push(SourceContractFinding::advisory(
            "freq",
            if fields.ngspice() {
                "A FREQ of 0 is read as omitted under the ngspice dialect: the engine uses \
                 1 / TSTOP, one cycle over the run."
                    .to_owned()
            } else {
                format!(
                    "A FREQ of 0 is no sine: the output holds {offset} + {amplitude}·sin(PHASE) \
                     for the whole run."
                )
            },
        ));
    }
    if fields
        .number("freq")
        .is_some_and(|frequency| frequency < 0.0)
    {
        findings.push(SourceContractFinding::advisory(
            "freq",
            "A negative FREQ is kept as written and runs the sine backwards; give a positive \
             FREQ and set PHASE instead.",
        ));
    }
    if fields.number("theta").is_some_and(|damping| damping < 0.0) {
        findings.push(SourceContractFinding::advisory(
            "theta",
            "A negative THETA makes the amplitude grow without limit rather than decay.",
        ));
    }
    if fields.number("td").is_some_and(|delay| delay > 0.0) {
        findings.push(SourceContractFinding::note(
            "td",
            format!("Before TD the output holds {offset} + {amplitude}·sin(PHASE)."),
        ));
    }
    if fields.number("ncycles").is_some_and(|cycles| cycles > 0.0) {
        findings.push(SourceContractFinding::note(
            "ncycles",
            "After this many cycles the sine stops where its last cycle ends and the output \
             holds that level; a damped sine's envelope keeps decaying.",
        ));
    }
}

/// `EXP(V1 V2 TD1 TAU1 TD2 TAU2)`.
///
/// `resolve_exp_timing` reads an authored zero TAU1, TD2 or TAU2 by the
/// dialect: RSpice's own rules run a zero time constant as an ideal step and a
/// zero TD2 as a fall that starts with the rise, as QSPICE and LTspice do; the
/// ngspice dialect reads each zero as omitted, as its manual says. A zero TD1
/// is its default everywhere and stands. No refusals: an out-of-order pair
/// runs.
fn exp_findings(fields: &SourceFields<'_>, findings: &mut Vec<SourceContractFinding>) {
    // A blank TD2 leaves the fall off the card, and the repeat period, which
    // is written after it, with it.
    if fields.text("period").is_some() && fields.text("td2").is_none() {
        findings.push(SourceContractFinding::refusal(
            "td2",
            "A repeating exponential needs a fall. Set TD2, or clear the repeat period.",
        ));
    }
    // A repeat period makes the card the repeating EXP, which the parser
    // settles by QSPICE's reading unless the project's decks are LTspice's
    // (`netlist/exp_train.rs` `ExpTrain::settle_qspice`): both time constants
    // positive, a period positive and no shorter than TD2, and TD2 counted
    // from TD1. LTspice's reading refuses nothing and keeps TD2 absolute.
    if let Some(period) = fields.number("period")
        && !fields.ltspice_exp_repeat
    {
        exp_train_findings(fields, period, findings);
        return;
    }
    // The count is the eighth argument, after the period: without a period
    // there is nowhere to write it.
    if fields.text("period").is_none() && fields.text("count").is_some() {
        findings.push(SourceContractFinding::refusal(
            "count",
            "A pulse count needs a repeat period. Set the period, or clear the count.",
        ));
    }
    for (field, label) in [("tau1", "TAU1"), ("tau2", "TAU2")] {
        if fields.number(field).is_some_and(|value| value == 0.0) {
            findings.push(if fields.ngspice() {
                SourceContractFinding::advisory(
                    field,
                    format!(
                        "A {label} of 0 is read as omitted under the ngspice dialect: the \
                         engine uses the transient's time step (TSTEP) in its place."
                    ),
                )
            } else {
                SourceContractFinding::note(field, format!("A {label} of 0 is an ideal step."))
            });
        }
    }
    if fields.number("td2").is_some_and(|delay| delay == 0.0) {
        findings.push(SourceContractFinding::advisory(
            "td2",
            if fields.ngspice() {
                "A TD2 of 0 is read as omitted under the ngspice dialect: the fall starts at \
                 TD1 plus the transient's time step (TSTEP)."
            } else {
                "A TD2 of 0 is read as TD1: the fall starts with the rise."
            },
        ));
    }
    for (field, label) in [("tau1", "TAU1"), ("tau2", "TAU2")] {
        if fields.number(field).is_some_and(|tau| tau < 0.0) {
            findings.push(SourceContractFinding::advisory(
                field,
                format!(
                    "A negative {label} is kept as written, so the exponential grows without limit."
                ),
            ));
        }
    }
    if let (Some(first), Some(second)) = (fields.number("td1"), fields.number("td2"))
        && second != 0.0
        && second < first
    {
        findings.push(SourceContractFinding::advisory(
            "td2",
            "TD2 is earlier than TD1, so the fall starts before the rise; the engine runs it \
             as written.",
        ));
    }
}

/// `EXP(V1 V2 TD1 TAU1 TD2 TAU2 PERIOD [N])`, the repeating exponential.
fn exp_train_findings(
    fields: &SourceFields<'_>,
    period: f64,
    findings: &mut Vec<SourceContractFinding>,
) {
    for (field, label) in [("tau1", "TAU1"), ("tau2", "TAU2")] {
        if fields.number(field).is_some_and(|tau| tau <= 0.0) {
            findings.push(SourceContractFinding::refusal(
                field,
                format!("A repeating exponential needs a {label} greater than 0."),
            ));
        }
    }
    let fall_delay = fields.number("td2").unwrap_or(0.0);
    if period <= 0.0 || period < fall_delay {
        findings.push(SourceContractFinding::refusal(
            "period",
            "The repeat period must be greater than 0 and no shorter than TD2.",
        ));
    }
    findings.push(SourceContractFinding::note(
        "td2",
        "With a repeat period, TD2 counts from TD1 rather than from time 0, as QSPICE reads a \
         repeating exponential.",
    ));
    match fields.number("count") {
        Some(count) if count >= 1.0 && count.fract() != 0.0 => {
            findings.push(SourceContractFinding::advisory(
                "count",
                "The pulse count is a whole number: the engine drops the fraction.",
            ));
        }
        Some(count) if count >= 1.0 => {}
        _ => findings.push(SourceContractFinding::note(
            "count",
            "Without a pulse count of 1 or more, the pulses repeat for the rest of the run.",
        )),
    }
}

/// `PWL(t1 v1 t2 v2 ...) [TD=] [R=]`.
///
/// The point list itself is the PWL editor's contract and stays there; this
/// covers the two fields beside it. `validate_pwl_delay` in the netlist parser
/// is the one genuine refusal in the family.
fn pwl_findings(fields: &SourceFields<'_>, findings: &mut Vec<SourceContractFinding>) {
    match fields.number("td") {
        Some(delay) if delay < 0.0 => findings.push(SourceContractFinding::refusal(
            "td",
            "TD cannot be negative.",
        )),
        Some(delay) if delay > 0.0 => findings.push(SourceContractFinding::note(
            "td",
            "Before TD the output holds the first point's level.",
        )),
        _ => {}
    }
    // `validate_pwl_repeat_from` and `validate_pwl_repeat_before_last`.
    if let Some(repeat) = fields.number("r") {
        let last = fields
            .text("pwl_data")
            .and_then(|points| last_point_time(&points));
        if repeat < 0.0 || last.is_some_and(|last| repeat >= last) {
            findings.push(SourceContractFinding::refusal(
                "r",
                "R must be at least 0 and earlier than the last point's time.",
            ));
        } else {
            findings.push(SourceContractFinding::note(
                "r",
                "After the last point the waveform goes back to time R and repeats from there \
                 for the rest of the run.",
            ));
        }
    }
}

/// The time of the last point of a PWL point list (`t1 v1 t2 v2 ...`), when
/// every time in it is a number.
fn last_point_time(points: &str) -> Option<f64> {
    let values: Vec<&str> = points
        .split(|c: char| c.is_whitespace() || c == ',' || c == '(' || c == ')')
        .filter(|token| !token.is_empty())
        .collect();
    if values.len() < 2 || !values.len().is_multiple_of(2) {
        return None;
    }
    values
        .get(values.len() - 2)
        .and_then(|time| rspice_vocabulary::quantity::parse_engineering_value(time).ok())
}

/// `PWL FILE="path" [TD=] [R=] [TSCALE=] [VSCALE=] [TOFFSET=] [VOFFSET=]`.
///
/// The table itself is the file's business and cannot be judged from a property
/// sheet — whether it parses, whether its times increase — so the refusals here
/// are only the ones a card can carry on its own face. Two of them are the
/// parser's (`validate_pwl_file_scaling`, `validate_pwl_delay` and
/// `validate_pwl_repeat_from` in `netlist/parser/source_specs.rs`) and one is
/// the netlist generator's own, which refuses a file-backed source with nothing
/// selected rather than dispatching a run that fails inside the engine.
fn pwl_file_findings(fields: &SourceFields<'_>, findings: &mut Vec<SourceContractFinding>) {
    if fields.text("file").is_none() {
        findings.push(SourceContractFinding::refusal(
            "file",
            "A file-backed PWL source has no waveform until a data file is selected.",
        ));
    }
    match fields.number("tscale") {
        Some(scale) if scale <= 0.0 => findings.push(SourceContractFinding::refusal(
            "tscale",
            "TSCALE must be greater than 0.",
        )),
        Some(scale) if scale != 1.0 => findings.push(SourceContractFinding::note(
            "tscale",
            "Times in the file are multiplied by TSCALE, so a scale above 1 stretches the \
             waveform and one below 1 compresses it.",
        )),
        _ => {}
    }
    match fields.number("td") {
        Some(delay) if delay < 0.0 => findings.push(SourceContractFinding::refusal(
            "td",
            "TD cannot be negative.",
        )),
        Some(delay) if delay > 0.0 => findings.push(SourceContractFinding::note(
            "td",
            "Before TD the output holds the file's first value.",
        )),
        _ => {}
    }
    if let Some(repeat) = fields
        .text("r")
        .and_then(|value| rspice_vocabulary::quantity::parse_engineering_value(&value).ok())
    {
        if repeat < 0.0 {
            findings.push(SourceContractFinding::refusal("r", "R cannot be negative."));
        } else {
            findings.push(SourceContractFinding::note(
                "r",
                "After the file's last point the waveform goes back to time R and repeats from \
                 there for the rest of the run.",
            ));
        }
    }
    if fields
        .number("vscale")
        .is_some_and(|scale| scale != 1.0 && scale.is_finite())
        || fields
            .number("voffset")
            .is_some_and(|offset| offset != 0.0 && offset.is_finite())
    {
        findings.push(SourceContractFinding::note(
            "vscale",
            "Each value in the file is read as VALUE × VSCALE + VOFFSET: the scale is applied \
             first, then the offset is added.",
        ));
    }
}

/// `PAT(VHI VLO TD TR TF TSAMPLE DATA [R=n])`.
///
/// The netlist generator normalizes two things before emission, so the rules
/// here deliberately do not repeat them: an omitted TR/TF/TSAMPLE takes the
/// sheet's default rather than reaching the parser as a zero, and a bit string
/// typed without its leading `B` is given one. What is left is what the parser
/// really refuses (`validate_pat_spec`, `parse_pat_repeat_count`).
fn pat_findings(fields: &SourceFields<'_>, findings: &mut Vec<SourceContractFinding>) {
    for (field, label) in [("tr", "TR"), ("tf", "TF"), ("tsample", "TSAMPLE")] {
        if fields.number(field).is_some_and(|value| value <= 0.0) {
            findings.push(SourceContractFinding::refusal(
                field,
                format!("{label} must be greater than 0."),
            ));
        }
    }
    // A blank pattern is not a refusal: the generator emits the sheet's own
    // default for it, exactly as it does for an omitted TR. Only a pattern
    // someone actually wrote, and wrote something other than bits into, reaches
    // the parser as an error.
    if let Some(data) = fields.text("data") {
        let bits = data.trim();
        let bits = bits.strip_prefix(['b', 'B']).unwrap_or(bits);
        if bits.is_empty() || !bits.chars().all(|bit| matches!(bit, '0' | '1')) {
            findings.push(SourceContractFinding::refusal(
                "data",
                "The bit pattern may hold only 0s and 1s.",
            ));
        }
    }
    match fields.number("repeat_count") {
        Some(repeat) if repeat.fract() != 0.0 => findings.push(SourceContractFinding::refusal(
            "repeat_count",
            "The repeat count must be a whole number.",
        )),
        Some(repeat) if repeat < -1.0 => findings.push(SourceContractFinding::advisory(
            "repeat_count",
            "A repeat count below -1 is read as 0: the pattern plays once and then holds its \
             last bit.",
        )),
        _ => {}
    }
    if fields.number("td").is_some_and(|delay| delay > 0.0) {
        findings.push(SourceContractFinding::note(
            "td",
            "Before TD the output holds the first bit's level.",
        ));
    }
}

/// `SFFM(VO VA FC MDI FM TD PHASEM PHASEC)`.
///
/// No refusals. RSpice's own rules read the card as QSPICE does
/// (`sffm_parameters`, `sffm_reads_delay` in `circuit/storage/sources`): an FC
/// or FM of 0 is one cycle over the run, every other value stands as written,
/// and TD, PHASEM and PHASEC are not read at all. The ngspice dialect gives a
/// zero FC (or a negative one) 500 / TSTOP and a zero FM 5 / TSTOP, limits
/// MDI to FC / FM, and holds the output at exactly 0 before TD.
fn sffm_findings(
    kind: ComponentType,
    fields: &SourceFields<'_>,
    findings: &mut Vec<SourceContractFinding>,
) {
    let offset = if is_current(kind) { "IO" } else { "VO" };
    let carrier = fields.number("fc");
    let signal = fields.number("fm");
    if fields.ngspice() {
        if carrier.is_some_and(|carrier| carrier <= 0.0) {
            findings.push(SourceContractFinding::advisory(
                "fc",
                "An FC of 0 or less is read as omitted under the ngspice dialect: the engine \
                 uses 500 / TSTOP.",
            ));
        }
        if signal.is_some_and(|signal| signal == 0.0) {
            findings.push(SourceContractFinding::advisory(
                "fm",
                "An FM of 0 is read as omitted under the ngspice dialect: the engine uses \
                 5 / TSTOP.",
            ));
        }
        if let (Some(carrier), Some(signal), Some(index)) = (carrier, signal, fields.number("mdi"))
            && carrier > 0.0
            && signal != 0.0
            && index > carrier / signal
        {
            findings.push(SourceContractFinding::advisory(
                "mdi",
                "The ngspice dialect limits MDI to FC / FM, so this index is lowered to that \
                 ratio.",
            ));
        }
        if fields.number("td").is_some_and(|delay| delay > 0.0) {
            findings.push(SourceContractFinding::note(
                "td",
                format!("Before TD the output is exactly 0, not {offset}."),
            ));
        }
        return;
    }
    if carrier.is_some_and(|carrier| carrier == 0.0) {
        findings.push(SourceContractFinding::advisory(
            "fc",
            "An FC of 0 is read as omitted: the engine uses 1 / TSTOP, one cycle over the run.",
        ));
    }
    if signal.is_some_and(|signal| signal == 0.0) {
        findings.push(SourceContractFinding::advisory(
            "fm",
            "An FM of 0 is read as omitted: the engine uses 1 / TSTOP, one cycle over the run.",
        ));
    }
    for (field, label) in [("td", "TD"), ("phasem", "PHASEM"), ("phasec", "PHASEC")] {
        if fields.number(field).is_some_and(|value| value != 0.0) {
            findings.push(SourceContractFinding::advisory(
                field,
                format!(
                    "RSpice's own rules do not read {label}, as QSPICE does not; it takes \
                     effect only under the ngspice dialect."
                ),
            ));
        }
    }
}

/// `AM(VO VMO VMA FM FC TD PHASEM PHASEC)`.
///
/// The sheet already exposes the engine's eight parameters under the engine's
/// names. No refusals: both frequencies substitute when non-positive.
fn am_findings(
    kind: ComponentType,
    fields: &SourceFields<'_>,
    findings: &mut Vec<SourceContractFinding>,
) {
    let offset = if is_current(kind) { "IO" } else { "VO" };
    if fields
        .number("fm")
        .is_some_and(|modulating| modulating <= 0.0)
    {
        findings.push(SourceContractFinding::advisory(
            "fm",
            "An FM of 0 or less is read as omitted: the engine uses 5 / TSTOP.",
        ));
    }
    if fields.number("fc").is_some_and(|carrier| carrier <= 0.0) {
        findings.push(SourceContractFinding::advisory(
            "fc",
            "An FC of 0 or less is read as omitted: the engine uses 500 / TSTOP.",
        ));
    }
    if let (Some(modulating), Some(carrier)) = (fields.number("fm"), fields.number("fc"))
        && modulating > 0.0
        && carrier > 0.0
        && carrier < modulating
    {
        findings.push(SourceContractFinding::advisory(
            "fc",
            "The carrier is slower than the envelope: the engine multiplies them as written, \
             and the result is not an AM envelope.",
        ));
    }
    if fields.number("td").is_some_and(|delay| delay > 0.0) {
        findings.push(SourceContractFinding::note(
            "td",
            format!("Before TD the output is exactly 0, not {offset}."),
        ));
    }
}

/// `TRNOISE(NA NT NALPHA NAMP RTSAM RTSCAPT RTSEMT)`.
///
/// Every refusal here is the netlist parser's own, and each is conditional on
/// an amplitude actually being set — a fully zeroed noise source parses.
///
/// The random-telegraph tail is a group, and the engine treats it as one
/// (`netlist/parser/source_specs.rs:606-615`, mirrored by the evaluator at
/// `engine/transient/noise.rs:221-226`):
///
/// - `RTSAM` at zero disables the telegraph outright; the two mean times are
///   then read and ignored.
/// - Both mean times at zero *also* disable it, silently. That is the parser's
///   own "incomplete group" allowance, so it is advised, never refused.
/// - Exactly one mean time at zero, or either of them negative, with an
///   amplitude set, is a hard parse error. The deck does not run.
fn trnoise_findings(fields: &SourceFields<'_>, findings: &mut Vec<SourceContractFinding>) {
    let white = fields.number("na").unwrap_or(0.0);
    let flicker = fields.number("namp").unwrap_or(0.0);
    let telegraph = fields.number("rtsam").unwrap_or(0.0);
    let capture = fields.number("rtscapt").unwrap_or(0.0);
    let emission = fields.number("rtsemt").unwrap_or(0.0);
    let exponent = fields.number("nalpha").unwrap_or(0.0);
    // `parse_trnoise_spec`: NT is needed by white noise, and by 1/f noise
    // only when NALPHA switches it on.
    if (white != 0.0 || flicker != 0.0 && exponent > 0.0)
        && fields.number("nt").is_some_and(|step| step <= 0.0)
    {
        findings.push(SourceContractFinding::refusal(
            "nt",
            "NT must be greater than 0 when NA is set, or when NAMP and NALPHA are both set.",
        ));
    }
    if flicker != 0.0
        && fields
            .number("nalpha")
            .is_some_and(|alpha| !(0.0..2.0).contains(&alpha))
    {
        findings.push(SourceContractFinding::refusal(
            "nalpha",
            "NALPHA must be at least 0 and less than 2 when NAMP is set.",
        ));
    }
    // `generate_noise_points`: 1/f noise is on only for NAMP != 0 and
    // NALPHA > 0.
    if flicker != 0.0 && exponent == 0.0 {
        findings.push(SourceContractFinding::advisory(
            "nalpha",
            "An NALPHA of 0 turns the 1/f noise off, so NAMP does nothing.",
        ));
    }
    // The engine's own all-quiet shortcut is the three amplitudes together
    // (`engine/transient/noise.rs:161-163`), so the RTS step height counts as
    // an amplitude here exactly as it does there.
    if white == 0.0 && flicker == 0.0 && telegraph == 0.0 {
        findings.push(SourceContractFinding::advisory(
            "na",
            "Every noise amplitude is 0, so the source gives only its DC level.",
        ));
    }
    let telegraph_is_disabled_by_its_times = capture == 0.0 && emission == 0.0;
    if telegraph != 0.0 {
        if telegraph_is_disabled_by_its_times {
            findings.push(SourceContractFinding::advisory(
                "rtscapt",
                "Both RTS mean times are 0, so the engine drops the telegraph and RTSAM does \
                 nothing.",
            ));
        } else if !(capture > 0.0 && emission > 0.0) {
            findings.push(SourceContractFinding::refusal(
                if capture > 0.0 { "rtsemt" } else { "rtscapt" },
                "Once RTSAM is set, both RTS mean times must be greater than 0 (or both 0 to \
                 turn the telegraph off).",
            ));
        }
    } else if capture != 0.0 || emission != 0.0 {
        findings.push(SourceContractFinding::advisory(
            "rtsam",
            "RTSAM is 0, so the RTS mean times do nothing.",
        ));
    }
    // The card is written `DC <level> TRNOISE(...)`, and the engine's
    // operating point reads that DC level (`engine/source_values.rs`).
    findings.push(SourceContractFinding::note(
        "dc",
        "The operating point sees only the DC level: the noise is zero-mean and runs only in \
         a transient.",
    ));
}

/// `TRRANDOM(TYPE TS TD PARAM1 PARAM2)`.
///
/// The refusals are the parser's own, in the order it makes them
/// (`netlist/parser/source_specs.rs` `parse_trrandom_spec`, lines 663-728): a
/// TYPE that is not an integer from 1 through 4, a TS that is not positive, and
/// a negative TD or PARAM1. Omission is not among them — the parser refuses a
/// card with no TYPE or TS, but the generator substitutes the sheet's default
/// for every omitted field before the parser sees one, so a rule for an unset
/// field would refuse a card that was about to be written correctly. That is
/// the same reason `pat_findings` does not refuse a blank pattern.
///
/// The advisories are what TYPE does to the other two fields. PARAM1 and PARAM2
/// keep one label across four distributions that read them differently
/// (`engine/transient/noise.rs` `generate_trrandom_points`), and that is exactly
/// the class of thing this module exists to state.
fn trrandom_findings(fields: &SourceFields<'_>, findings: &mut Vec<SourceContractFinding>) {
    let authored_type = fields.text("type");
    let distribution = authored_type
        .as_deref()
        .and_then(trrandom_distribution_number);
    if authored_type.is_some() && distribution.is_none() {
        findings.push(SourceContractFinding::refusal(
            "type",
            "The distribution must be uniform, gaussian, exponential or poisson.",
        ));
    }
    if fields.number("ts").is_some_and(|interval| interval <= 0.0) {
        findings.push(SourceContractFinding::refusal(
            "ts",
            "TS must be greater than 0.",
        ));
    }
    if fields.number("td").is_some_and(|delay| delay < 0.0) {
        findings.push(SourceContractFinding::refusal(
            "td",
            "TD cannot be negative.",
        ));
    }
    if fields.number("param1").is_some_and(|spread| spread < 0.0) {
        findings.push(SourceContractFinding::refusal(
            "param1",
            "PARAM1 cannot be negative. PARAM2 moves the \
             level.",
        ));
    }
    match distribution {
        Some(1) => findings.push(SourceContractFinding::note(
            "param1",
            "For a uniform draw PARAM1 is a half-range: every sample lies between PARAM2 - \
             PARAM1 and PARAM2 + PARAM1.",
        )),
        Some(3) => findings.push(SourceContractFinding::note(
            "param1",
            "The exponential draw is one-sided: PARAM1 is its mean, and no sample falls below \
             PARAM2.",
        )),
        Some(4) => findings.push(SourceContractFinding::note(
            "param1",
            "A poisson draw reads PARAM1 as a mean count, not an amplitude, and adds the whole \
             number it draws to PARAM2.",
        )),
        _ => {}
    }
    if fields.number("param1") == Some(0.0) {
        findings.push(SourceContractFinding::advisory(
            "param1",
            "A PARAM1 of 0 leaves nothing to draw: every sample is exactly PARAM2.",
        ));
    }
    if fields.number("td").is_some_and(|delay| delay > 0.0) {
        findings.push(SourceContractFinding::note(
            "td",
            "Before TD the output holds PARAM2.",
        ));
    }
    findings.push(SourceContractFinding::note(
        "ts",
        "The operating point sees PARAM2: the samples are drawn, one every TS, only when a \
         transient runs.",
    ));
}

/// What a load's fields say that its sheet must refuse, or say beside them:
/// the fields its mode and function read, through `text` and `number`, which
/// resolve a field as the caller holds it.
///
/// A resistance, knee, slope or limit at or below zero is refused: the card
/// would read a resistance as a load that sinks nothing, and the engine
/// refuses the others. A negative current or power runs, and sinks nothing.
pub fn load_findings(
    text: &dyn Fn(&str) -> Option<String>,
    number: &dyn Fn(&str) -> Option<f64>,
    findings: &mut Vec<SourceContractFinding>,
) {
    use crate::schematic::electronic_load::{
        FUNCTION, LoadFunction, LoadMode, MODE, field_default,
    };
    let read = |field: &str| text(field).unwrap_or_else(|| field_default(field).to_owned());
    let Some(mode) = LoadMode::from_token(&read(MODE)) else {
        return;
    };
    let levels: Vec<&'static str> = match LoadFunction::from_token(&read(FUNCTION)) {
        Some(LoadFunction::Dc) => vec![mode.dc_field()],
        Some(LoadFunction::Pulse) => mode.pulse_fields().to_vec(),
        _ => Vec::new(),
    };
    let not_positive = |field: &str| number(field).is_some_and(|value| value <= 0.0);
    if mode == LoadMode::Resistance {
        for &field in &levels {
            if not_positive(field) {
                findings.push(SourceContractFinding::refusal(
                    field,
                    "The resistance must be more than zero.",
                ));
            }
        }
    }
    if let Some(field) = mode.knee_field()
        && not_positive(field)
    {
        findings.push(SourceContractFinding::refusal(
            field,
            "The knee voltage must be more than zero.",
        ));
    }
    if mode == LoadMode::Voltage && not_positive("rslope") {
        findings.push(SourceContractFinding::refusal(
            "rslope",
            "The slope resistance must be more than zero.",
        ));
    }
    if let Some(field) = mode.limit_field()
        && not_positive(field)
    {
        findings.push(SourceContractFinding::refusal(
            field,
            "The current limit must be more than zero.",
        ));
    }
    let sinks = match mode {
        LoadMode::Current => Some("current"),
        LoadMode::Power => Some("power"),
        LoadMode::Resistance | LoadMode::Voltage => None,
    };
    if let Some(quantity) = sinks {
        for &field in &levels {
            if number(field).is_some_and(|value| value < 0.0) {
                findings.push(SourceContractFinding::advisory(
                    field,
                    format!("A negative {quantity} sinks nothing: a load never gives out power."),
                ));
            }
        }
    }
    if mode == LoadMode::Power && text("von").is_none() {
        findings.push(SourceContractFinding::advisory(
            "von",
            "A constant-power load can hold a supply that starts from 0 V near zero; a turn-on \
             voltage lets it start.",
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sheet() -> PropertySheet {
        PropertySheet::new()
    }

    fn fields<'a>(
        values: &'a HashMap<String, PropertyValue>,
        sheet: &'a PropertySheet,
        params: &'a HashMap<String, String>,
    ) -> SourceFields<'a> {
        SourceFields::new(values, sheet, params)
    }

    fn params(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn findings_for(kind: ComponentType, pairs: &[(&str, &str)]) -> Vec<SourceContractFinding> {
        let values = HashMap::new();
        let sheet = sheet();
        let params = params(pairs);
        source_contract_findings(kind, &fields(&values, &sheet, &params))
    }

    fn refusals(findings: &[SourceContractFinding]) -> Vec<&SourceContractFinding> {
        findings
            .iter()
            .filter(|finding| finding.strength == ContractStrength::Refusal)
            .collect()
    }

    fn advisories(findings: &[SourceContractFinding]) -> Vec<&SourceContractFinding> {
        findings
            .iter()
            .filter(|finding| finding.strength == ContractStrength::Advisory)
            .collect()
    }

    fn notes(findings: &[SourceContractFinding]) -> Vec<&SourceContractFinding> {
        findings
            .iter()
            .filter(|finding| finding.strength == ContractStrength::Note)
            .collect()
    }

    fn ngspice_findings_for(
        kind: ComponentType,
        pairs: &[(&str, &str)],
    ) -> Vec<SourceContractFinding> {
        let values = HashMap::new();
        let sheet = sheet();
        let params = params(pairs);
        source_contract_findings(
            kind,
            &fields(&values, &sheet, &params).with_rules(SpiceDialect::Ngspice.into()),
        )
    }

    /// The rule this replaced refused the card outright. The engine runs it, so
    /// a lane that "restores" the old strength has to delete this test first.
    #[test]
    fn an_over_long_pulse_is_advised_and_never_refused() {
        let findings = findings_for(
            ComponentType::VoltageSourcePulse,
            &[
                ("tr", "1u"),
                ("tf", "1u"),
                ("pw", "10u"),
                ("per", "2u"),
                ("td", "0"),
            ],
        );
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        assert!(
            advisories(&findings)
                .iter()
                .any(|finding| finding.field == "per" && finding.message.contains("cut short")),
            "{findings:?}"
        );
    }

    #[test]
    fn a_zero_pulse_edge_is_advised_as_a_tstep_substitution() {
        let findings = findings_for(
            ComponentType::VoltageSourcePulse,
            &[("tr", "0"), ("tf", "0")],
        );
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        let edges = advisories(&findings)
            .iter()
            .filter(|finding| finding.message.contains("TSTEP"))
            .count();
        assert_eq!(edges, 2, "{findings:?}");
    }

    #[test]
    fn a_bounded_pulse_train_states_what_it_holds_afterwards() {
        let findings = findings_for(
            ComponentType::CurrentSourcePulse,
            &[("per", "2u"), ("np", "8")],
        );
        assert!(
            notes(&findings)
                .iter()
                .any(|finding| finding.field == "np" && finding.message.contains("I1")),
            "{findings:?}"
        );
    }

    /// A blank PER leaves the period and the count off the card, so a count
    /// with no period is refused rather than dropped; so is a repeat period
    /// with no fall to repeat.
    #[test]
    fn a_count_needs_a_period_and_a_repeat_needs_a_fall() {
        let refused = |kind, pairs: &[(&str, &str)], field: &str| {
            refusals(&findings_for(kind, pairs))
                .iter()
                .any(|finding| finding.field == field)
        };
        assert!(refused(
            ComponentType::VoltageSourcePulse,
            &[("np", "8")],
            "np"
        ));
        assert!(!refused(
            ComponentType::VoltageSourcePulse,
            &[("per", "2u"), ("np", "8")],
            "np"
        ));
        let repeat = [("tau1", "1u"), ("tau2", "1u"), ("period", "20u")];
        assert!(refused(ComponentType::VoltageSourceExp, &repeat, "td2"));
        let mut falling = repeat.to_vec();
        falling.push(("td2", "5u"));
        assert!(!refused(ComponentType::VoltageSourceExp, &falling, "td2"));
    }

    /// The old rule refused this pair. `resolve_exp_timing` keeps both.
    #[test]
    fn an_out_of_order_exp_pair_is_advised_and_never_refused() {
        let findings = findings_for(
            ComponentType::VoltageSourceExp,
            &[("td1", "5u"), ("tau1", "1u"), ("td2", "1u"), ("tau2", "1u")],
        );
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        assert!(
            advisories(&findings)
                .iter()
                .any(|finding| finding.field == "td2"
                    && finding.message.contains("earlier than TD1")),
            "{findings:?}"
        );
    }

    /// The sheet's own TD1 default is zero, and a zero TD1 starts the rise at
    /// time zero as its label says: TD1's default is 0 in the ngspice manual
    /// (§4.1.3), the Xyce Reference Guide and LTspice alike, so a freshly placed
    /// EXP source earns no advisory about its delay.
    #[test]
    fn a_zero_exp_delay_starts_the_rise_at_time_zero() {
        let findings = findings_for(
            ComponentType::VoltageSourceExp,
            &[("td1", "0"), ("tau1", "1u"), ("td2", "5u"), ("tau2", "1u")],
        );
        assert!(
            !findings.iter().any(|finding| finding.field == "td1"),
            "{findings:?}"
        );
    }

    /// RSpice's own rules keep a zero FREQ, so the output holds its value at
    /// time 0 (`resolve_sin_frequency`); the ngspice dialect reads it as
    /// omitted and runs one cycle over the stop time.
    #[test]
    fn a_zero_sin_frequency_is_advised_by_the_dialect() {
        let findings = findings_for(ComponentType::VoltageSourceSin, &[("freq", "0")]);
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        assert!(
            advisories(&findings)
                .iter()
                .any(|finding| finding.field == "freq"
                    && finding.message.contains("holds VO + VA·sin(PHASE)")),
            "{findings:?}"
        );
        let findings = ngspice_findings_for(ComponentType::VoltageSourceSin, &[("freq", "0")]);
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        assert!(
            advisories(&findings)
                .iter()
                .any(|finding| finding.field == "freq" && finding.message.contains("1 / TSTOP")),
            "{findings:?}"
        );
    }

    #[test]
    fn a_delayed_sin_states_the_level_it_holds_before_the_delay() {
        let findings = findings_for(
            ComponentType::CurrentSourceSin,
            &[("freq", "1k"), ("td", "1m")],
        );
        assert!(
            notes(&findings)
                .iter()
                .any(|finding| finding.field == "td" && finding.message.contains("IO")),
            "{findings:?}"
        );
    }

    /// The engine takes a negative FM and an MDI above FC/FM as written, as
    /// QSPICE does, so neither has anything to advise.
    #[test]
    fn a_negative_sffm_signal_frequency_and_a_large_index_stand_as_written() {
        for fields in [
            [("fc", "1Meg"), ("fm", "-1k"), ("mdi", "1")],
            [("fc", "1k"), ("fm", "1k"), ("mdi", "50")],
        ] {
            let findings = findings_for(ComponentType::VoltageSourceSffm, &fields);
            assert!(findings.is_empty(), "{fields:?}: {findings:?}");
        }
    }

    #[test]
    fn a_zero_sffm_frequency_is_advised_as_one_cycle_over_tstop() {
        let findings = findings_for(
            ComponentType::VoltageSourceSffm,
            &[("fc", "0"), ("fm", "0"), ("mdi", "1")],
        );
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        for field in ["fc", "fm"] {
            assert!(
                advisories(&findings)
                    .iter()
                    .any(|finding| finding.field == field && finding.message.contains("1 / TSTOP")),
                "{field}: {findings:?}"
            );
        }
    }

    #[test]
    fn a_zero_am_frequency_is_advised_as_omitted() {
        let findings = findings_for(
            ComponentType::VoltageSourceAm,
            &[("fm", "0"), ("fc", "1Meg")],
        );
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        assert!(
            advisories(&findings)
                .iter()
                .any(|finding| finding.field == "fm" && finding.message.contains("5 / TSTOP")),
            "{findings:?}"
        );
    }

    #[test]
    fn an_inverted_am_pair_is_advised_and_never_refused() {
        let findings = findings_for(
            ComponentType::CurrentSourceAm,
            &[("fm", "1Meg"), ("fc", "1k")],
        );
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        assert!(
            advisories(&findings)
                .iter()
                .any(|finding| finding.field == "fc"),
            "{findings:?}"
        );
    }

    #[test]
    fn a_negative_pwl_delay_is_refused() {
        let findings = findings_for(ComponentType::VoltageSourcePwl, &[("td", "-1n")]);
        assert_eq!(refusals(&findings).len(), 1, "{findings:?}");
        assert_eq!(refusals(&findings)[0].field, "td");
    }

    /// QSPICE and ngspice hold a delayed PWL at its first level, operating
    /// point included; every dialect a project can pick runs it that way.
    #[test]
    fn a_delayed_pwl_states_that_it_holds_its_first_level() {
        for (kind, field) in [
            (ComponentType::CurrentSourcePwl, "first point's level"),
            (ComponentType::VoltageSourcePwlFile, "file's first value"),
        ] {
            let findings = findings_for(kind, &[("td", "1u"), ("file", "wave.csv")]);
            assert!(refusals(&findings).is_empty(), "{findings:?}");
            assert!(advisories(&findings).is_empty(), "{findings:?}");
            assert!(
                notes(&findings).iter().any(|finding| finding.field == "td"
                    && finding.message == format!("Before TD the output holds the {field}.")),
                "{findings:?}"
            );
        }
    }

    #[test]
    fn trnoise_without_a_sample_interval_is_refused_on_either_quantity() {
        for kind in [
            ComponentType::VoltageSourceNoise,
            ComponentType::CurrentSourceNoise,
        ] {
            let findings = findings_for(kind, &[("na", "1n"), ("nt", "0")]);
            assert_eq!(refusals(&findings).len(), 1, "{kind:?} {findings:?}");
            assert_eq!(refusals(&findings)[0].field, "nt", "{kind:?}");
        }
    }

    /// The engine accepts NALPHA = 0 as the unshaped endpoint of the generator,
    /// so the refusal is the range check, not a "greater than zero" one.
    #[test]
    fn a_zero_flicker_exponent_is_accepted_and_two_is_refused() {
        let accepted = findings_for(
            ComponentType::VoltageSourceNoise,
            &[("na", "1n"), ("nt", "1u"), ("namp", "1n"), ("nalpha", "0")],
        );
        assert!(refusals(&accepted).is_empty(), "{accepted:?}");
        let refused = findings_for(
            ComponentType::VoltageSourceNoise,
            &[("na", "1n"), ("nt", "1u"), ("namp", "1n"), ("nalpha", "2")],
        );
        assert_eq!(refusals(&refused).len(), 1, "{refused:?}");
        assert_eq!(refusals(&refused)[0].field, "nalpha");
    }

    #[test]
    fn a_silent_noise_source_says_so() {
        let findings = findings_for(
            ComponentType::VoltageSourceNoise,
            &[("na", "0"), ("nt", "1u"), ("namp", "0")],
        );
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        assert!(
            advisories(&findings)
                .iter()
                .any(|finding| finding.field == "na"),
            "{findings:?}"
        );
    }

    /// An RTS step height is an amplitude: a source carrying one is not
    /// silent, and the engine's own all-quiet shortcut agrees
    /// (`engine/transient/noise.rs:161-163`).
    #[test]
    fn a_telegraph_only_noise_source_is_not_called_silent() {
        let findings = findings_for(
            ComponentType::VoltageSourceNoise,
            &[
                ("na", "0"),
                ("nt", "1u"),
                ("namp", "0"),
                ("rtsam", "5m"),
                ("rtscapt", "2u"),
                ("rtsemt", "3u"),
            ],
        );
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        assert!(
            !advisories(&findings)
                .iter()
                .any(|finding| finding.message.contains("Every noise amplitude is 0")),
            "{findings:?}"
        );
    }

    /// The parser refuses exactly one half of the dwell pair
    /// (`netlist/parser/source_specs.rs:606-615`); the evaluator refuses the
    /// same shape (`engine/transient/noise.rs:224-226`). Refusal, therefore,
    /// not advice.
    #[test]
    fn half_an_rts_dwell_pair_is_refused_and_neither_half_is_guessed() {
        for (capture, emission, field) in [("2u", "0", "rtsemt"), ("0", "3u", "rtscapt")] {
            let findings = findings_for(
                ComponentType::VoltageSourceNoise,
                &[
                    ("na", "1n"),
                    ("nt", "1u"),
                    ("rtsam", "5m"),
                    ("rtscapt", capture),
                    ("rtsemt", emission),
                ],
            );
            assert_eq!(refusals(&findings).len(), 1, "{findings:?}");
            assert_eq!(refusals(&findings)[0].field, field, "{findings:?}");
        }
        // A negative mean time fails the same `> 0` test the parser applies.
        let findings = findings_for(
            ComponentType::CurrentSourceNoise,
            &[
                ("na", "1n"),
                ("nt", "1u"),
                ("rtsam", "5m"),
                ("rtscapt", "-2u"),
                ("rtsemt", "3u"),
            ],
        );
        assert_eq!(refusals(&findings).len(), 1, "{findings:?}");
        assert_eq!(refusals(&findings)[0].field, "rtscapt");
    }

    /// Both mean times at zero is the parser's own "incomplete group is
    /// disabled" allowance (`source_specs.rs:606-607`). The card runs, so this
    /// is advice; what it has to say is that the amplitude does nothing.
    #[test]
    fn an_rts_amplitude_with_no_dwell_times_is_advised_never_refused() {
        let findings = findings_for(
            ComponentType::VoltageSourceNoise,
            &[("na", "1n"), ("nt", "1u"), ("rtsam", "5m")],
        );
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        assert!(
            advisories(&findings)
                .iter()
                .any(|finding| finding.field == "rtscapt"
                    && finding.message.contains("does nothing")),
            "{findings:?}"
        );
    }

    /// Dwell times with no amplitude are read and thrown away
    /// (`source_specs.rs:607`, `noise.rs:221`), which the sheet has no other
    /// way of saying.
    #[test]
    fn rts_dwell_times_without_an_amplitude_are_advised_as_ignored() {
        let findings = findings_for(
            ComponentType::VoltageSourceNoise,
            &[
                ("na", "1n"),
                ("nt", "1u"),
                ("rtsam", "0"),
                ("rtscapt", "2u"),
                ("rtsemt", "3u"),
            ],
        );
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        assert!(
            advisories(&findings)
                .iter()
                .any(|finding| finding.field == "rtsam" && finding.message.contains("do nothing")),
            "{findings:?}"
        );
    }

    #[test]
    fn a_pat_edge_or_bit_interval_of_zero_is_refused_as_the_parser_refuses_it() {
        for field in ["tr", "tf", "tsample"] {
            let findings = findings_for(ComponentType::VoltageSourcePat, &[(field, "0")]);
            assert!(
                refusals(&findings)
                    .iter()
                    .any(|finding| finding.field == field),
                "{field}: {findings:?}"
            );
        }
    }

    /// The generator supplies its own default for an omitted edge time and
    /// prefixes a bare bit string, so neither may be refused here.
    #[test]
    fn an_omitted_pat_field_and_an_unprefixed_pattern_are_left_alone() {
        assert!(findings_for(ComponentType::CurrentSourcePat, &[]).is_empty());
        assert!(
            findings_for(ComponentType::VoltageSourcePat, &[("data", "0101")])
                .iter()
                .all(|finding| finding.field != "data")
        );
    }

    #[test]
    fn a_pat_pattern_that_is_not_bits_is_refused() {
        let findings = findings_for(ComponentType::VoltageSourcePat, &[("data", "b01x1")]);
        assert!(
            refusals(&findings)
                .iter()
                .any(|finding| finding.field == "data"),
            "{findings:?}"
        );
    }

    #[test]
    fn a_fractional_pat_repeat_count_is_refused_and_a_deep_negative_one_is_advised() {
        assert!(
            refusals(&findings_for(
                ComponentType::VoltageSourcePat,
                &[("repeat_count", "2.5")]
            ))
            .iter()
            .any(|finding| finding.field == "repeat_count")
        );
        let findings = findings_for(ComponentType::VoltageSourcePat, &[("repeat_count", "-4")]);
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        assert!(
            advisories(&findings)
                .iter()
                .any(|finding| finding.field == "repeat_count"),
            "{findings:?}"
        );
    }

    #[test]
    fn a_file_backed_pwl_source_with_no_file_is_refused() {
        let findings = findings_for(ComponentType::VoltageSourcePwlFile, &[]);
        assert!(
            refusals(&findings)
                .iter()
                .any(|finding| finding.field == "file"),
            "{findings:?}"
        );
        assert!(
            findings_for(
                ComponentType::CurrentSourcePwlFile,
                &[("file", "bridge_step.csv")]
            )
            .iter()
            .all(|finding| finding.field != "file")
        );
    }

    #[test]
    fn a_non_positive_pwl_file_time_scale_is_refused_and_any_other_scale_is_advised() {
        for scale in ["0", "-1"] {
            let findings = findings_for(
                ComponentType::VoltageSourcePwlFile,
                &[("file", "step.csv"), ("tscale", scale)],
            );
            assert!(
                refusals(&findings)
                    .iter()
                    .any(|finding| finding.field == "tscale"),
                "{scale}: {findings:?}"
            );
        }
        let findings = findings_for(
            ComponentType::VoltageSourcePwlFile,
            &[("file", "step.csv"), ("tscale", "1m")],
        );
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        assert!(
            notes(&findings)
                .iter()
                .any(|finding| finding.field == "tscale"
                    && finding.message.contains("multiplied by TSCALE")),
            "{findings:?}"
        );
    }

    #[test]
    fn a_negative_pwl_file_delay_or_repeat_time_is_refused() {
        for (field, value) in [("td", "-1n"), ("r", "-1")] {
            let findings = findings_for(
                ComponentType::VoltageSourcePwlFile,
                &[("file", "step.csv"), (field, value)],
            );
            assert!(
                refusals(&findings)
                    .iter()
                    .any(|finding| finding.field == field),
                "{field}: {findings:?}"
            );
        }
    }

    #[test]
    fn pwl_file_value_scaling_states_the_order_the_engine_applies_it_in() {
        let findings = findings_for(
            ComponentType::VoltageSourcePwlFile,
            &[("file", "step.csv"), ("vscale", "2"), ("voffset", "1")],
        );
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        assert!(
            notes(&findings)
                .iter()
                .any(|finding| finding.field == "vscale"
                    && finding.message.contains("VALUE × VSCALE + VOFFSET")),
            "{findings:?}"
        );
    }

    /// Every TRRANDOM refusal is one the netlist parser makes, and nothing else
    /// is a refusal (`netlist/parser/source_specs.rs:693-719`).
    #[test]
    fn the_trrandom_refusals_are_exactly_the_parsers_own() {
        for (pairs, field) in [
            (vec![("type", "normal"), ("ts", "1u")], "type"),
            (vec![("type", "5"), ("ts", "1u")], "type"),
            (vec![("type", "uniform"), ("ts", "0")], "ts"),
            (vec![("type", "uniform"), ("ts", "-1u")], "ts"),
            (vec![("type", "uniform"), ("ts", "1u"), ("td", "-1u")], "td"),
            (
                vec![("type", "uniform"), ("ts", "1u"), ("param1", "-1")],
                "param1",
            ),
        ] {
            let findings = findings_for(ComponentType::VoltageSourceRandom, &pairs);
            assert_eq!(refusals(&findings).len(), 1, "{pairs:?} {findings:?}");
            assert_eq!(refusals(&findings)[0].field, field, "{findings:?}");
        }

        // The sheet's own defaults, and the four spellings it offers, are clean.
        for distribution in TRRANDOM_DISTRIBUTIONS {
            let findings = findings_for(
                ComponentType::CurrentSourceRandom,
                &[("type", distribution), ("ts", "1u"), ("param1", "1")],
            );
            assert!(refusals(&findings).is_empty(), "{findings:?}");
        }
    }

    /// A field nobody has set is not a refusal even though the parser would
    /// refuse the card without it: the generator writes the sheet's default
    /// first. The same doctrine as `pat_findings`.
    #[test]
    fn an_unset_trrandom_type_is_left_to_the_generator() {
        let findings = findings_for(ComponentType::VoltageSourceRandom, &[("ts", "1u")]);
        assert!(refusals(&findings).is_empty(), "{findings:?}");
    }

    /// PARAM1 keeps one label across four distributions that read it
    /// differently (`engine/transient/noise.rs` `generate_trrandom_points`), so
    /// each one says what it will do with the number.
    #[test]
    fn each_trrandom_distribution_states_what_it_makes_of_param1() {
        for (distribution, fragment) in [
            ("uniform", "half-range"),
            ("exponential", "one-sided"),
            ("poisson", "mean count"),
        ] {
            let findings = findings_for(
                ComponentType::VoltageSourceRandom,
                &[("type", distribution), ("ts", "1u"), ("param1", "1")],
            );
            assert!(
                notes(&findings)
                    .iter()
                    .any(|finding| finding.field == "param1"
                        && finding.message.to_lowercase().contains(fragment)),
                "{distribution}: {findings:?}"
            );
        }
        // Gaussian reads PARAM1 as its label already says, so it says nothing.
        let gaussian = findings_for(
            ComponentType::VoltageSourceRandom,
            &[("type", "gaussian"), ("ts", "1u"), ("param1", "1")],
        );
        assert!(
            !gaussian.iter().any(|finding| finding.field == "param1"),
            "{gaussian:?}"
        );
    }

    /// The operating point sees PARAM2, not zero and not a draw — the same
    /// class of statement TRNOISE's closing advisory makes, with the offset the
    /// engine actually returns (`circuit/storage/sources.rs:1385`).
    #[test]
    fn a_random_source_always_states_that_the_draw_waits_for_a_transient() {
        let findings = findings_for(
            ComponentType::CurrentSourceRandom,
            &[("type", "gaussian"), ("ts", "1u"), ("param1", "1")],
        );
        assert!(
            notes(&findings).iter().any(|finding| finding.field == "ts"
                && finding
                    .message
                    .starts_with("The operating point sees PARAM2")),
            "{findings:?}"
        );
    }

    /// A delay is an ordinary thing to give a pulse: the engine runs it as
    /// written, so it is a note behind the field, never a warning.
    #[test]
    fn a_pulse_with_only_a_delay_has_a_note_and_no_warning() {
        let findings = findings_for(
            ComponentType::VoltageSourcePulse,
            &[
                ("td", "100u"),
                ("tr", "1u"),
                ("tf", "1u"),
                ("pw", "500u"),
                ("per", "1m"),
            ],
        );
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        assert!(advisories(&findings).is_empty(), "{findings:?}");
        assert_eq!(
            notes(&findings)
                .iter()
                .map(|finding| finding.message.as_str())
                .collect::<Vec<_>>(),
            ["Before TD the output holds V1."]
        );
    }

    /// A PER of 0 is replaced by the edge-to-edge time under RSpice's own
    /// rules and by TSTOP under the ngspice dialect.
    #[test]
    fn a_zero_pulse_period_is_advised_by_the_dialect() {
        let own = findings_for(ComponentType::VoltageSourcePulse, &[("per", "0")]);
        assert!(
            advisories(&own)
                .iter()
                .any(|finding| finding.field == "per"
                    && finding.message.contains("every TR + PW + TF")),
            "{own:?}"
        );
        let ngspice = ngspice_findings_for(ComponentType::VoltageSourcePulse, &[("per", "0")]);
        assert!(
            advisories(&ngspice)
                .iter()
                .any(|finding| finding.field == "per" && finding.message.contains("fires once")),
            "{ngspice:?}"
        );
    }

    /// `evaluate_pat_source` holds the first bit through the delay, as a
    /// Spectre `bit` source and an HSPICE `PAT` source do.
    #[test]
    fn a_delayed_bit_pattern_holds_its_first_bit() {
        let findings = findings_for(
            ComponentType::VoltageSourcePat,
            &[("td", "1u"), ("data", "b0110")],
        );
        assert_eq!(
            notes(&findings)
                .iter()
                .map(|finding| (finding.field, finding.message.as_str()))
                .collect::<Vec<_>>(),
            [("td", "Before TD the output holds the first bit's level.")]
        );
    }

    /// QSPICE, and RSpice's own rules with it, do not read SFFM's TD or
    /// phases; the ngspice dialect holds the output at exactly 0 before TD.
    #[test]
    fn an_fm_delay_and_phases_are_read_by_the_dialect() {
        let pairs = [
            ("fc", "1Meg"),
            ("fm", "1k"),
            ("mdi", "1"),
            ("td", "1u"),
            ("phasem", "90"),
            ("phasec", "45"),
        ];
        let own = findings_for(ComponentType::CurrentSourceSffm, &pairs);
        for field in ["td", "phasem", "phasec"] {
            assert!(
                advisories(&own).iter().any(|finding| finding.field == field
                    && finding
                        .message
                        .starts_with("RSpice's own rules do not read")),
                "{field}: {own:?}"
            );
        }
        let ngspice = ngspice_findings_for(ComponentType::CurrentSourceSffm, &pairs);
        assert!(advisories(&ngspice).is_empty(), "{ngspice:?}");
        assert_eq!(
            notes(&ngspice)
                .iter()
                .map(|finding| (finding.field, finding.message.as_str()))
                .collect::<Vec<_>>(),
            [("td", "Before TD the output is exactly 0, not IO.")]
        );
    }

    /// ngspice gives a zero FC 500 / TSTOP and a zero FM 5 / TSTOP, and
    /// lowers an MDI above FC / FM to that ratio.
    #[test]
    fn the_ngspice_dialect_reads_a_zero_fm_frequency_and_a_large_index_its_own_way() {
        let zero = ngspice_findings_for(
            ComponentType::VoltageSourceSffm,
            &[("fc", "0"), ("fm", "0"), ("mdi", "1")],
        );
        for (field, fragment) in [("fc", "500 / TSTOP"), ("fm", "5 / TSTOP")] {
            assert!(
                advisories(&zero)
                    .iter()
                    .any(|finding| finding.field == field && finding.message.contains(fragment)),
                "{field}: {zero:?}"
            );
        }
        let large = ngspice_findings_for(
            ComponentType::VoltageSourceSffm,
            &[("fc", "1k"), ("fm", "1k"), ("mdi", "50")],
        );
        assert!(
            advisories(&large)
                .iter()
                .any(|finding| finding.field == "mdi"),
            "{large:?}"
        );
    }

    /// `parse_trnoise_spec` needs NT for white noise, and for 1/f noise only
    /// when NALPHA turns it on; an NAMP with NALPHA 0 runs, and does nothing.
    #[test]
    fn a_noise_sample_interval_is_needed_only_by_the_noise_that_runs() {
        let quiet_flicker = findings_for(
            ComponentType::VoltageSourceNoise,
            &[("na", "0"), ("nt", "0"), ("namp", "1n"), ("nalpha", "0")],
        );
        assert!(refusals(&quiet_flicker).is_empty(), "{quiet_flicker:?}");
        assert!(
            advisories(&quiet_flicker)
                .iter()
                .any(|finding| finding.field == "nalpha"
                    && finding.message.contains("NAMP does nothing")),
            "{quiet_flicker:?}"
        );
        let flicker = findings_for(
            ComponentType::VoltageSourceNoise,
            &[("na", "0"), ("nt", "0"), ("namp", "1n"), ("nalpha", "1")],
        );
        assert_eq!(refusals(&flicker).len(), 1, "{flicker:?}");
        assert_eq!(refusals(&flicker)[0].field, "nt");
    }

    /// The card is written `DC <level> TRNOISE(...)` and the operating point
    /// reads that level (`engine/source_values.rs`), not 0.
    #[test]
    fn a_noise_source_states_that_the_operating_point_sees_its_dc_level() {
        let findings = findings_for(
            ComponentType::VoltageSourceNoise,
            &[("dc", "2m"), ("na", "1n"), ("nt", "1u")],
        );
        assert!(
            notes(&findings).iter().any(|finding| finding.field == "dc"
                && finding
                    .message
                    .starts_with("The operating point sees only the DC level")),
            "{findings:?}"
        );
    }

    /// `validate_pwl_repeat_from` and `validate_pwl_repeat_before_last`: R
    /// is at least 0 and earlier than the last point.
    #[test]
    fn a_pwl_repeat_time_must_lie_inside_the_point_list() {
        let points = ("pwl_data", "0 0 1u 1 2u 0");
        for repeat in ["-1u", "2u", "3u"] {
            let findings = findings_for(ComponentType::VoltageSourcePwl, &[points, ("r", repeat)]);
            assert_eq!(refusals(&findings).len(), 1, "{repeat}: {findings:?}");
            assert_eq!(refusals(&findings)[0].field, "r");
        }
        let findings = findings_for(ComponentType::CurrentSourcePwl, &[points, ("r", "1u")]);
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        assert!(
            notes(&findings)
                .iter()
                .any(|finding| finding.field == "r" && finding.message.contains("time R")),
            "{findings:?}"
        );
    }

    /// A repeating EXP is settled by QSPICE's reading
    /// (`ExpTrain::settle_qspice`), which refuses a time constant of 0 and a
    /// period shorter than TD2; LTspice's reading refuses neither.
    #[test]
    fn a_repeating_exponential_is_refused_where_qspice_refuses_it() {
        let base = [("td1", "0"), ("tau1", "1u"), ("td2", "5u"), ("tau2", "1u")];
        let mut zero_tau = base.to_vec();
        zero_tau[1] = ("tau1", "0");
        zero_tau.push(("period", "20u"));
        let findings = findings_for(ComponentType::VoltageSourceExp, &zero_tau);
        assert_eq!(refusals(&findings).len(), 1, "{findings:?}");
        assert_eq!(refusals(&findings)[0].field, "tau1");

        let mut short = base.to_vec();
        short.push(("period", "2u"));
        let findings = findings_for(ComponentType::VoltageSourceExp, &short);
        assert_eq!(refusals(&findings).len(), 1, "{findings:?}");
        assert_eq!(refusals(&findings)[0].field, "period");

        let values = HashMap::new();
        let sheet = sheet();
        let params = params(&short);
        let ltspice = source_contract_findings(
            ComponentType::VoltageSourceExp,
            &fields(&values, &sheet, &params).with_rules(SourceRules::new(
                SpiceDialect::BestAvailable,
                Some(SourceSimulator::Ltspice),
            )),
        );
        assert!(refusals(&ltspice).is_empty(), "{ltspice:?}");

        let mut good = base.to_vec();
        good.extend([("period", "20u"), ("count", "3")]);
        let findings = findings_for(ComponentType::VoltageSourceExp, &good);
        assert!(refusals(&findings).is_empty(), "{findings:?}");
        assert!(
            notes(&findings)
                .iter()
                .any(|finding| finding.field == "td2" && finding.message.contains("from TD1")),
            "{findings:?}"
        );
    }

    /// `sin_burst_end`: a positive NCYCLES stops the sine.
    #[test]
    fn a_sine_burst_states_where_it_stops() {
        let findings = findings_for(
            ComponentType::VoltageSourceSin,
            &[("freq", "1k"), ("ncycles", "3")],
        );
        assert!(
            notes(&findings)
                .iter()
                .any(|finding| finding.field == "ncycles"),
            "{findings:?}"
        );
    }

    /// `1nn` is read by the engine as 1n; the editor asks instead. A unit
    /// after the number is the field's own and is allowed, and a name or an
    /// expression is left to the test's variables.
    #[test]
    fn a_number_with_a_stray_letter_is_not_read_as_another_number() {
        use crate::properties::{PropertyDefinition, PropertyType};

        let rise = PropertyDefinition::new("tr")
            .with_display_name("Rise time (TR)")
            .with_type(PropertyType::Expression)
            .with_unit("s");
        for readable in [
            "1n", "1ns", "1NS", "2.5u", "-1e-6", ".5", " 2u ", "rise", "{2*t}",
        ] {
            assert_eq!(field_text_problem(&rise, readable), None, "{readable}");
        }
        for unreadable in ["1nn", "1,5", "1us2", "2 volts", "1 ns"] {
            let problem = field_text_problem(&rise, unreadable).expect(unreadable);
            assert!(
                problem.starts_with(&format!("'{unreadable}' is not a number.")),
                "{problem}"
            );
        }

        let count = PropertyDefinition::new("np")
            .with_display_name("Pulse count (NP)")
            .with_type(PropertyType::Number)
            .with_range(0.0, 1e9);
        assert_eq!(
            field_text_problem(&count, "-2").as_deref(),
            Some("Pulse count (NP) must be at least 0.")
        );
    }

    #[test]
    fn a_component_that_is_not_an_independent_source_has_no_contract() {
        let findings = findings_for(ComponentType::Resistor, &[("tr", "0")]);
        assert!(findings.is_empty(), "{findings:?}");
    }

    /// An expression naming a design variable is not a contract question: it
    /// reduces to nothing here and the rules stay silent rather than guessing.
    #[test]
    fn a_deferred_expression_produces_no_finding() {
        let findings = findings_for(ComponentType::VoltageSourceSffm, &[("fm", "{fsig}")]);
        assert!(findings.is_empty(), "{findings:?}");
    }

    /// A register length is a whole number of stages from 2 to 32, its unit
    /// allowed. Anything else is refused on the length, since no standard
    /// taps can be chosen for it, unless the feedback taps are given.
    #[test]
    fn a_register_length_is_a_whole_number_of_stages_unless_taps_are_given() {
        let length_refused = |findings: &[SourceContractFinding]| {
            refusals(findings)
                .iter()
                .any(|finding| finding.field == "length")
        };
        for length in ["7", "7stages", "32"] {
            let findings = findings_for(ComponentType::VoltageSourcePrbs, &[("length", length)]);
            assert!(!length_refused(&findings), "{length}: {findings:?}");
        }
        for length in ["7.5", "{n}", "1", "33"] {
            let findings = findings_for(ComponentType::VoltageSourcePrbs, &[("length", length)]);
            assert!(length_refused(&findings), "{length}: {findings:?}");
            let tapped = findings_for(
                ComponentType::VoltageSourcePrbs,
                &[("length", length), ("taps", "7 6")],
            );
            assert!(!length_refused(&tapped), "{length} with taps: {tapped:?}");
        }
    }

    /// Added tones are separated by semicolons and a braced value is one
    /// value, so a tone with no phase keeps the next tone whole; a tone with
    /// more values than a tone has is refused, and no field is no tone.
    #[test]
    fn added_tones_are_read_tone_by_tone() {
        let tone_refusals = |tones: &str| {
            let findings = findings_for(ComponentType::VoltageSourceMultiTone, &[("tones", tones)]);
            refusals(&findings)
                .into_iter()
                .filter(|finding| finding.field == "tones")
                .count()
        };
        assert_eq!(tone_refusals("500m 2Meg; 250m 3Meg 90"), 0);
        assert_eq!(tone_refusals("{a * 2} {max(f0, 1Meg)} 0"), 0);
        assert_eq!(tone_refusals("500m 2Meg 0 250m 3Meg 90"), 1);
        assert_eq!(tone_refusals("500m -2Meg"), 1);
        let none = findings_for(ComponentType::VoltageSourceMultiTone, &[]);
        assert!(
            none.iter().all(|finding| finding.field != "tones"),
            "{none:?}"
        );
    }

    /// A pulse count says how many times the pulse repeats, so it needs a
    /// period to repeat at; with none the count is refused, not dropped.
    #[test]
    fn an_exponential_pulse_count_needs_a_period() {
        let count_refused = |pairs: &[(&str, &str)]| {
            refusals(&findings_for(ComponentType::VoltageSourceExp, pairs))
                .iter()
                .any(|finding| finding.field == "count")
        };
        assert!(count_refused(&[("count", "3")]));
        assert!(!count_refused(&[("count", "3"), ("period", "10u")]));
        assert!(!count_refused(&[]));
    }

    /// Text in a numeric field that would be read as more than one value is
    /// refused, unless it is in braces.
    #[test]
    fn text_that_reads_as_two_values_is_refused_unless_braced() {
        let definition = crate::properties::PropertyDefinition::new("tones.0")
            .with_type(crate::properties::PropertyType::Number);
        assert!(field_text_problem(&definition, "a b").is_some());
        assert!(field_text_problem(&definition, "a, b").is_some());
        assert_eq!(field_text_problem(&definition, "{a, b}"), None);
        assert_eq!(field_text_problem(&definition, "fclk"), None);
    }
}
