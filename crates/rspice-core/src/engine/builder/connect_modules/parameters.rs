//! The built-in connect-rule converters' parameters: which ones a boundary
//! accepts, what each resolves to, and where each value came from.
//!
//! One precedence, highest first:
//!
//! 1. the connect statement's override (`connect d2a #(.rhi(10));`);
//! 2. the default the shipped declaration states, read from
//!    [`rspice_veriloga::connect::library`]: the selected declaration's for a
//!    full shipped signature, recorded as the module's default, and the full
//!    declaration's for everything else (a legacy copy, and an HDL port no
//!    connect rule reaches), recorded as the built-in rule set's.
//!
//! No default is stated here. The declarations are the one statement of
//! them, so the converter converts at what the library says and its record
//! quotes the declaration's own rule (`fthi * vsup`).
//!
//! The supply is the one exception: it comes from the statement, else from the
//! deck (`.param vcc`, the rail that reaches the net, or 3.3 V), and the caller
//! resolves it.
//!
//! Every value is checked here, before any converter exists, and a refusal
//! names the parameter.

use rspice_veriloga::connect::library::{
    BuiltinSignature, declared_parameter_names, resolve_declared_parameters,
};

use super::super::XspiceAutoBridgeKind as Kind;
use crate::circuit::{ConverterParameter, ConverterSource as Source, ConverterSupply as Supply};

/// The rule set whose defaults stand where no declaration is selected.
pub(in crate::engine::builder) const RULE_SET: &str = crate::circuit::BUILTIN_RULE_SET;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Volt,
    Second,
    Ohm,
    /// A fraction of the supply.
    Fraction,
}

impl Unit {
    /// The unit the library's naming gives a parameter: `f` fractions of the
    /// supply, `v` volts, `t` times and `r` resistances.
    fn of(name: &str) -> Self {
        match name.as_bytes().first() {
            Some(b'f') => Self::Fraction,
            Some(b't') => Self::Second,
            Some(b'r') => Self::Ohm,
            _ => Self::Volt,
        }
    }

    fn symbol(self) -> &'static str {
        match self {
            Self::Volt => "V",
            Self::Second => "s",
            Self::Ohm => "Ω",
            Self::Fraction => "",
        }
    }
}

/// One resolved parameter.
#[derive(Debug, Clone)]
pub(in crate::engine::builder) struct Parameter {
    pub(in crate::engine::builder) name: String,
    /// Volts, seconds or ohms; for a level that tracks a live supply, its
    /// value at the supply's nominal level.
    pub(in crate::engine::builder) value: f64,
    unit: Unit,
    /// A default level that follows a live supply as a fraction of it.
    pub(in crate::engine::builder) tracks: bool,
    /// Whether the converter instance is given it. A static supply stamps
    /// the thresholds in volts, so only a live one needs the fractions.
    stamped: bool,
    /// The default's rule, as the declaration writes it (`fthi * vsup`).
    rule: Option<String>,
    pub(in crate::engine::builder) source: Source,
}

impl Parameter {
    /// The parameter as the insertion record keeps it.
    fn record(&self) -> ConverterParameter {
        ConverterParameter::new(
            &self.name,
            self.value,
            self.unit.symbol(),
            self.rule.as_deref(),
            self.source.clone(),
            self.tracks,
        )
    }
}

/// Everything one built-in converter is instantiated from.
#[derive(Debug, Clone)]
pub(in crate::engine::builder) struct ConverterLaw {
    pub(in crate::engine::builder) supply: Supply,
    pub(in crate::engine::builder) parameters: Vec<Parameter>,
}

/// A delegating module: its name, its signature, and its connect statement's
/// folded parameters.
pub(in crate::engine::builder) type Selected<'a> = (&'a str, BuiltinSignature, &'a [(String, f64)]);

/// Accepted alias spellings, each with the parameters it sets.
type Aliases = &'static [(&'static str, &'static [&'static str])];

/// The shipped module whose declaration states a converter of `kind`.
fn library_module(kind: Kind) -> &'static str {
    match kind {
        Kind::RealToV => "r2e",
        Kind::VToReal => "e2r",
        Kind::RealBidi => "rbidir",
        _ => module_name(kind),
    }
}

/// The signature whose declaration states the defaults of a converter of
/// `kind` selected under `signature`. A legacy copy states only a supply and
/// edge times, whose defaults never applied, so the full declaration's stand
/// for it; a module the first-shipped signatures leave out has only its full
/// declaration.
fn declaring_signature(kind: Kind, signature: BuiltinSignature) -> BuiltinSignature {
    match signature {
        BuiltinSignature::Absolute
            if declared_parameter_names(library_module(kind), signature).is_some() =>
        {
            BuiltinSignature::Absolute
        }
        _ => BuiltinSignature::Full,
    }
}

/// The parameters a converter of `kind` accepts under `signature`, as its
/// declaration names them, and the aliases it accepts for them: Cadence's
/// `tr`/`tf`, and `tdelay` for both A/D delays.
fn accepted(kind: Kind, signature: BuiltinSignature) -> (Vec<String>, Aliases) {
    const A2D_ALIASES: &[(&str, &[&str])] = &[("tdelay", &["tdrise", "tdfall"])];
    const D2A_ALIASES: &[(&str, &[&str])] = &[("tr", &["trise"]), ("tf", &["tfall"])];
    let module = library_module(kind);
    let names = declared_parameter_names(module, signature)
        .or_else(|| declared_parameter_names(module, BuiltinSignature::Full))
        .unwrap_or_default()
        .into_iter()
        .map(|name| name.to_string())
        .collect();
    let aliases = match (signature, kind) {
        (BuiltinSignature::Legacy, _) | (_, Kind::VToReal) => &[][..],
        (_, Kind::Adc) => A2D_ALIASES,
        _ => D2A_ALIASES,
    };
    (names, aliases)
}

/// Refuse a parameter the shipped module `module` does not take, or one
/// given twice, before any boundary selects its statement. A deck's own
/// `.CONNECTRULES` statements are checked this way whether or not a boundary
/// uses them, so a misspelt knob is never left unheard. `None` for a module
/// the library does not ship.
pub(in crate::engine::builder) fn check_statement_names(
    module: &str,
    signature: BuiltinSignature,
    statement: &[(String, f64)],
) -> Option<Result<(), String>> {
    let kind = match module {
        "a2d" => Kind::Adc,
        "d2a" => Kind::Dac,
        "bidir" => Kind::Bidi,
        "r2e" => Kind::RealToV,
        "e2r" => Kind::VToReal,
        "rbidir" => Kind::RealBidi,
        _ => return None,
    };
    Some(read_statement(kind, signature, module, statement).map(|_| ()))
}

/// The parameters given by a connect statement, aliases resolved.
#[derive(Default)]
struct Given(Vec<(String, f64)>);

impl Given {
    fn get(&self, name: &str) -> Option<f64> {
        self.0
            .iter()
            .find(|(given, _)| given == name)
            .map(|(_, value)| *value)
    }

    fn pairs(&self) -> Vec<(&str, f64)> {
        self.0
            .iter()
            .map(|(name, value)| (name.as_str(), *value))
            .collect()
    }
}

fn read_statement(
    kind: Kind,
    signature: BuiltinSignature,
    module: &str,
    statement: &[(String, f64)],
) -> Result<Given, String> {
    let (names, aliases) = accepted(kind, signature);
    let mut given = Given::default();
    let mut spelled: Vec<(String, &str)> = Vec::new();
    for (written, value) in statement {
        let lower = written.to_ascii_lowercase();
        if lower == "vsup" {
            continue;
        }
        let targets: Vec<String> = if let Some(name) = names.iter().find(|n| **n == lower) {
            vec![name.clone()]
        } else if let Some((_, targets)) = aliases.iter().find(|(alias, _)| *alias == lower) {
            targets.iter().map(|target| target.to_string()).collect()
        } else {
            let mut list: Vec<&str> = names.iter().map(String::as_str).collect();
            list.extend(aliases.iter().map(|(alias, _)| *alias));
            return Err(format!(
                "the connect statement for '{module}' passes parameter '{written}', which the \
                 built-in {module}{} does not take; it takes {}",
                if signature == BuiltinSignature::Legacy {
                    " (its earlier signature)"
                } else {
                    ""
                },
                list.join(", ")
            ));
        };
        for target in targets {
            if let Some((_, first)) = spelled.iter().find(|(name, _)| *name == target) {
                return Err(format!(
                    "the connect statement for '{module}' sets '{target}' twice, as '{first}' \
                     and as '{written}'; give it once"
                ));
            }
            spelled.push((target.clone(), written.as_str()));
            given.0.push((target, *value));
        }
    }
    Ok(given)
}

/// Every parameter of the declaration that states a converter of `kind`
/// under `signature`, resolved: the statement's value, recorded as the
/// statement's, else the declaration's default, recorded as `default_source`.
fn declared(
    kind: Kind,
    signature: BuiltinSignature,
    vsup: f64,
    given: &Given,
    default_source: &Source,
    live: bool,
) -> Result<Vec<Parameter>, String> {
    let resolved = resolve_declared_parameters(
        library_module(kind),
        declaring_signature(kind, signature),
        vsup,
        &given.pairs(),
    )?;
    Ok(resolved
        .into_iter()
        .filter(|parameter| parameter.name != "vsup")
        .map(|parameter| {
            let unit = Unit::of(&parameter.name);
            Parameter {
                name: parameter.name.to_string(),
                value: parameter.value,
                unit,
                tracks: live && parameter.follows_supply,
                stamped: live || unit != Unit::Fraction,
                rule: parameter.rule.filter(|_| !parameter.given),
                source: if parameter.given {
                    Source::ConnectStatement
                } else {
                    default_source.clone()
                },
            }
        })
        .collect())
}

fn is_time(name: &str) -> bool {
    matches!(
        name,
        "txdel" | "tdrise" | "tdfall" | "trise" | "tfall" | "tdelay"
    )
}

fn is_resistance(name: &str) -> bool {
    name.starts_with('r')
}

/// The value of the parameter `name`, where the converter has one.
fn value_of(parameters: &[Parameter], name: &str) -> Option<f64> {
    parameters
        .iter()
        .find(|parameter| parameter.name == name)
        .map(|parameter| parameter.value)
}

impl ConverterLaw {
    /// Resolve and check every parameter of one converter.
    ///
    /// `selected` is the delegating module's name, signature and statement
    /// parameters; `None` is an HDL port no connect rule reaches, which takes
    /// the rule set's defaults.
    pub(in crate::engine::builder) fn resolve(
        kind: Kind,
        selected: Option<Selected<'_>>,
        supply: Supply,
    ) -> Result<Self, String> {
        let (module, signature, statement) =
            selected.unwrap_or((module_name(kind), BuiltinSignature::Full, &[]));
        let given = read_statement(kind, signature, module, statement)?;
        let live = supply.net.is_some();
        let vsup = supply.level;
        if !vsup.is_finite() {
            return Err(format!(
                "the connect statement for '{module}' gives vsup = {vsup}; a supply is a finite \
                 level or a net"
            ));
        }
        let refuse = |name: &str, value: f64, why: &str| -> Result<Self, String> {
            Err(format!(
                "the connect statement for '{module}' gives {name} = {value}; {why}"
            ))
        };
        // The thresholds as fractions of the supply, which a live supply
        // carries with it. A threshold in volts beside its fraction would be
        // two answers to one question.
        for (fraction, volts) in [("fthi", "vthi"), ("ftlo", "vtlo")] {
            if let (Some(value), Some(_)) = (given.get(fraction), given.get(volts)) {
                return refuse(
                    fraction,
                    value,
                    &format!(
                        "{volts} is given too, and a threshold is either volts or a fraction of \
                         the supply; give one of them"
                    ),
                );
            }
        }
        let default_source = if selected.is_some() && signature != BuiltinSignature::Legacy {
            Source::ModuleDefault
        } else {
            Source::RuleSet(RULE_SET.into())
        };
        let parameters = declared(kind, signature, vsup, &given, &default_source, live)?;
        let value = |name: &str| value_of(&parameters, name);

        if let (Some(fthi), Some(ftlo)) = (value("fthi"), value("ftlo")) {
            for (name, value) in [("fthi", fthi), ("ftlo", ftlo)] {
                if !(0.0..=1.0).contains(&value) {
                    return refuse(name, value, "a threshold fraction lies in [0, 1]");
                }
            }
            if ftlo > fthi {
                return refuse(
                    "ftlo",
                    ftlo,
                    &format!(
                        "it exceeds fthi = {fthi}; the falling threshold may not lie above the \
                         rising one"
                    ),
                );
            }
        }
        for parameter in &parameters {
            let (name, value) = (parameter.name.as_str(), parameter.value);
            let infinite_allowed = matches!(name, "txdel" | "rz");
            if value.is_nan() || (value.is_infinite() && !infinite_allowed) {
                return refuse(name, value, "it must be finite");
            }
            if is_time(name) && value < 0.0 {
                return refuse(name, value, "a time or delay must be nonnegative");
            }
            if is_resistance(name) && value <= 0.0 {
                return refuse(name, value, "a resistance must be positive");
            }
        }
        let vsupmin = value("vsupmin").unwrap_or(0.0);
        if vsupmin < 0.0 {
            return refuse(
                "vsupmin",
                vsupmin,
                "it must be nonnegative; zero turns it off",
            );
        }
        if !live && vsupmin > vsup {
            return refuse(
                "vsupmin",
                vsupmin,
                &format!(
                    "it exceeds the supply vsup = {vsup} V, so the converter is never powered"
                ),
            );
        }
        if let (Some(vtlo), Some(vthi)) = (value("vtlo"), value("vthi"))
            && vtlo > vthi
        {
            return refuse(
                "vtlo",
                vtlo,
                &format!("the falling threshold must not exceed the rising one, vthi = {vthi}"),
            );
        }
        if let (Some(rlo), Some(rhi), Some(rz), Some(rsup), Some(rpull), Some(rweak)) = (
            value("rlo"),
            value("rhi"),
            value("rz"),
            value("rsup"),
            value("rpull"),
            value("rweak"),
        ) {
            let given_or = |preferred: &'static str, otherwise: &'static str| {
                if given.get(preferred).is_some() {
                    preferred
                } else {
                    otherwise
                }
            };
            let stiffest = if rlo <= rhi { "rlo" } else { "rhi" };
            let softest = if rlo >= rhi { "rlo" } else { "rhi" };
            let broken = if rsup > rlo.min(rhi) {
                Some(given_or("rsup", stiffest))
            } else if rlo.max(rhi) > rpull {
                Some(given_or("rpull", softest))
            } else if rpull > rweak {
                Some(given_or("rweak", "rpull"))
            } else if rweak > rz {
                Some(given_or("rz", "rweak"))
            } else {
                None
            };
            if let Some(name) = broken {
                return refuse(
                    name,
                    value(name).unwrap_or(f64::NAN),
                    "the drive strengths must order rsup <= min(rlo, rhi) and max(rlo, rhi) <= \
                     rpull <= rweak <= rz, or a weaker IEEE 1364 strength would drive stiffer \
                     than a stronger one",
                );
            }
        }

        Ok(Self { supply, parameters })
    }

    /// One parameter's resolved value.
    #[cfg(test)]
    pub(in crate::engine::builder) fn get(&self, name: &str) -> Option<&Parameter> {
        self.parameters
            .iter()
            .find(|parameter| parameter.name == name)
    }

    /// The law moved onto the swing a functional logic part drives on the
    /// boundary, from `low` up to the supply, which is that part's `VHIGH`.
    ///
    /// The built-in converters convert against one supply from ground. Each
    /// threshold the connect statement left to its default sits at the same
    /// fraction of the part's swing as it did of the supply, so the default
    /// halves meet at the swing's midpoint; the low level a D/A drives is
    /// `low` unless the statement gave one, and the levels the declaration
    /// derives from it follow. A value the statement gave is kept.
    pub(in crate::engine::builder) fn onto_swing(mut self, low: f64) -> Self {
        let vsup = self.supply.level;
        let source = self.supply.source.clone();
        let stated = |name: &str| {
            self.parameters.iter().any(|parameter| {
                parameter.name == name && parameter.source == Source::ConnectStatement
            })
        };
        let vlo = if stated("vlo") {
            value_of(&self.parameters, "vlo").unwrap_or(0.0)
        } else {
            low
        };
        let vhi = value_of(&self.parameters, "vhi").unwrap_or(vsup);
        let vx = if stated("vx") {
            value_of(&self.parameters, "vx").unwrap_or((vlo + vhi) / 2.0)
        } else {
            (vlo + vhi) / 2.0
        };
        for parameter in &mut self.parameters {
            if parameter.source == Source::ConnectStatement {
                continue;
            }
            parameter.value = match parameter.name.as_str() {
                "vthi" | "vtlo" if vsup != 0.0 => low + parameter.value * (vsup - low) / vsup,
                "vlo" => vlo,
                "vx" | "vz" => vx,
                _ => continue,
            };
            parameter.rule = None;
            parameter.source = source.clone();
        }
        self
    }

    /// The converter instance's parameters. A level that tracks a live
    /// supply is left to the converter, which reads it as a fraction of the
    /// supply. An infinite `txdel` or `rz` is the converter's own default,
    /// and an instance parameter is finite, so it is left to the default.
    pub(in crate::engine::builder) fn model_parameters(&self) -> Vec<(String, f64)> {
        self.parameters
            .iter()
            .filter(|parameter| {
                !parameter.tracks && parameter.stamped && parameter.value.is_finite()
            })
            .map(|parameter| (parameter.name.clone(), parameter.value))
            .collect()
    }

    /// Every parameter with its value and source, as the insertion record
    /// keeps them.
    pub(in crate::engine::builder) fn record(&self) -> Vec<ConverterParameter> {
        self.parameters.iter().map(Parameter::record).collect()
    }
}

/// Everything one real-valued converter (`r2e`, `e2r`, `rbidir`) is
/// instantiated from. A real boundary carries a number, so there is no supply.
#[derive(Debug, Clone)]
pub(in crate::engine::builder) struct RealConverterLaw {
    parameters: Vec<Parameter>,
}

impl RealConverterLaw {
    /// Resolve and check every parameter of the real converter `module`
    /// delegates to: the statement's value, else the declaration's default.
    pub(in crate::engine::builder) fn resolve(
        kind: Kind,
        module: &str,
        statement: &[(String, f64)],
    ) -> Result<Self, String> {
        let given = read_statement(kind, BuiltinSignature::Full, module, statement)?;
        let parameters = declared(
            kind,
            BuiltinSignature::Full,
            0.0,
            &given,
            &Source::ModuleDefault,
            false,
        )?;
        for parameter in &parameters {
            let (name, value) = (parameter.name.as_str(), parameter.value);
            let why = if !value.is_finite() {
                "it must be finite"
            } else if value < 0.0 {
                "it must be nonnegative"
            } else if name == "rout" && value == 0.0 && kind != Kind::RealToV {
                "the port receives from the node it drives, so the node has other sources and \
                 an ideal drive would short them; give rout a positive resistance"
            } else {
                continue;
            };
            return Err(format!(
                "the connect statement for '{module}' gives {name} = {value}; {why}"
            ));
        }
        Ok(Self { parameters })
    }

    /// One parameter's resolved value; every name the kind takes resolves.
    pub(in crate::engine::builder) fn value(&self, name: &str) -> f64 {
        value_of(&self.parameters, name).unwrap_or(f64::NAN)
    }

    /// Every parameter with its value and source, as the insertion record
    /// keeps them.
    pub(in crate::engine::builder) fn record(&self) -> Vec<ConverterParameter> {
        self.parameters.iter().map(Parameter::record).collect()
    }
}

/// The shipped module that bridges a boundary of `kind`.
pub(in crate::engine::builder) fn module_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Adc => "a2d",
        Kind::Dac => "d2a",
        _ => "bidir",
    }
}
