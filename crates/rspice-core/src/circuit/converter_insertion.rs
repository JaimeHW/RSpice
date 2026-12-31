//! The converters the build inserted on mixed boundaries, as data.
//!
//! A boundary is a deck net where an analog node meets a discrete port, and
//! the build bridges each one with a converter: the built-in connect-rule
//! converter, ngspice's stock bridge, an authored connect module or the card
//! an auto-bridge template generates. The build states each in its log; a
//! [`ConverterInsertion`] is the same statement in a shape a reader can act
//! on, kept on the circuit ([`CircuitData::converter_insertions`]). The log
//! line is rendered from the record, so the two never disagree.

use std::collections::HashMap;
use std::fmt;

use super::CircuitData;
use crate::xspice::PortDirection;
use crate::xspice::models::connect_rule_parameter;

/// The rule set whose defaults stand where no declaration states one.
pub(crate) const BUILTIN_RULE_SET: &str = "rspice_builtin";

/// A mixed module port's `supplySensitivity` and `groundSensitivity`
/// attributes: the nets, in its instance's scope, that the converter on the
/// port converts against.
#[cfg(feature = "veriloga")]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PortSensitivity {
    pub(crate) instance: String,
    pub(crate) port: String,
    pub(crate) supply: Option<SensitivityNet>,
    pub(crate) ground: Option<SensitivityNet>,
}

/// A wired HDL terminal has a circuit identity already. Only an attribute
/// with no matching terminal needs a name lookup after the deck is wired.
#[cfg(feature = "veriloga")]
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SensitivityNet {
    Node(crate::NodeId),
    Scoped(String),
}

/// The discipline a mixed module's port declares, and the
/// `` `default_discipline `` in force where its module was declared
/// (Verilog-AMS LRM 2.4 section 3.8): a discrete port that declares none
/// converts as the default, else as `logic`.
#[cfg(feature = "veriloga")]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PortDiscipline {
    /// As the module's port list records it: a discrete port that declares
    /// no discipline carries the analog default there.
    pub(crate) declared: String,
    pub(crate) default: Option<String>,
}

/// One converter the build inserted on a mixed boundary, and where each of
/// its values came from.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[non_exhaustive]
pub struct ConverterInsertion {
    /// The boundary net, as the deck names it.
    pub boundary: String,
    /// The instance and port whose discrete side meets the net, `XCTRL.sda`:
    /// an HDL instance's port, or the first XSPICE port on the net. One bit
    /// of a bus is named by its index, `XCTRL.q[3]`, as the module declares it.
    pub port: Option<String>,
    /// The direction of that discrete port: an input reads the net through
    /// an analog-to-digital converter.
    pub direction: PortDirection,
    pub kind: ConverterKind,
    /// What converts: `a2d`, an authored connect module, `adc_bridge`, or the
    /// model or subcircuit a template's card names.
    pub module: String,
    /// The converter's instance.
    pub instance: String,
    /// What chose the converter: a connect rule, the rule set an HDL port no
    /// connect rule reaches converts with, an auto-bridge template, or
    /// ngspice's auto-bridge.
    pub rules: ConverterSource,
    /// Where the connect statement that selected it is written, `file:line`.
    pub location: Option<String>,
    /// The supply it converts against. `None` for real-valued traffic, which
    /// carries a number rather than a logic level, and for an authored module
    /// whose statement states none.
    pub supply: Option<ConverterSupply>,
    /// An authored connect module's supply ports, each with the net it is
    /// wired to and what bound it. The first is also `supply`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub supply_ports: Vec<ConverterSupply>,
    /// Every parameter, with its value and where the value came from.
    pub parameters: Vec<ConverterParameter>,
}

/// Which converter bridges a boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ConverterKind {
    /// The built-in connect-rule analog-to-digital converter.
    A2d,
    /// The built-in connect-rule digital-to-analog converter.
    D2a,
    /// The built-in connect-rule bidirectional converter.
    Bidir,
    /// ngspice's stock `adc_bridge`, on an XSPICE boundary no connect rule
    /// reaches.
    AdcBridge,
    DacBridge,
    BidiBridge,
    RealToV,
    VToReal,
    /// The built-in real-to-electrical converter a connect rule selecting
    /// `r2e` inserts.
    R2e,
    /// The built-in electrical-to-real converter a connect rule selecting
    /// `e2r` inserts.
    E2r,
    /// The built-in bidirectional real/electrical converter a connect rule
    /// selecting `rbidir` inserts.
    Rbidir,
    /// An authored connect module, executing its own body.
    Authored,
    /// The card an auto-bridge template generates.
    Template,
}

/// Where a value, or a converter, came from.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ConverterSource {
    /// The connect statement's own override (`connect d2a #(.rhi(10));`).
    ConnectStatement,
    /// What chose a converter: a connect statement in the `connectrules`
    /// block named. A module that copies the shipped declaration's earlier
    /// signature declares only some parameters, and the built-in rule set
    /// supplies the rest.
    ConnectRule {
        block: String,
        earlier_signature: bool,
    },
    /// The selected declaration's default.
    ModuleDefault,
    /// The named attribute of the HDL port the converter bridges
    /// (`supplySensitivity`).
    PortAttribute(String),
    /// The named rule set's default.
    RuleSet(String),
    /// The deck's parameter (`.param vcc`).
    Parameter(String),
    /// The one rail that reaches the boundary, at its level in volts.
    Inferred { source: String, level: f64 },
    /// The DPWR pin of the PSpice U-device on the boundary, at its level in
    /// volts.
    DevicePower { device: String, level: f64 },
    /// The `VHIGH` of the functional logic part that drives the boundary, at
    /// its level in volts.
    DrivingPart { part: String, level: f64 },
    /// No supply reaches the boundary; the default level, in volts.
    Default(f64),
    /// ngspice's auto-bridge default.
    AutoBridge,
    /// The named auto-bridge template.
    Template(String),
}

/// The supply a converter converts against.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[non_exhaustive]
pub struct ConverterSupply {
    /// Volts; for a supply bound live, its nominal level.
    pub level: f64,
    /// The net it is bound to live, if it is.
    pub net: Option<String>,
    pub source: ConverterSource,
    /// The authored connect module's supply port wired to `net`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<String>,
}

/// One resolved parameter of a converter.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[non_exhaustive]
pub struct ConverterParameter {
    pub name: String,
    /// The exact integral override, including its width and signedness.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integral_literal: Option<String>,
    /// In `unit`; for a level that tracks a live supply, its value at the
    /// supply's nominal level. Infinite where the parameter allows it (`txdel`,
    /// `rz`), which JSON writes as `null`.
    pub value: f64,
    /// `V`, `s` or `Ω`.
    pub unit: String,
    /// The default's rule, as the declaration writes it (`fthi * vsup`).
    pub rule: Option<String>,
    pub source: ConverterSource,
    /// A default level that follows a live supply as a fraction of it.
    pub tracks: bool,
}

impl ConverterSupply {
    pub(crate) fn new(level: f64, net: Option<String>, source: ConverterSource) -> Self {
        Self {
            level,
            net,
            source,
            port: None,
        }
    }

    /// The same supply, wired to the authored module's supply port `port`.
    #[cfg(feature = "veriloga")]
    pub(crate) fn at_port(mut self, port: &str) -> Self {
        self.port = Some(port.to_owned());
        self
    }
}

impl ConverterParameter {
    pub(crate) fn new(
        name: &str,
        value: f64,
        unit: &str,
        rule: Option<&str>,
        source: ConverterSource,
        tracks: bool,
    ) -> Self {
        Self {
            name: name.to_owned(),
            integral_literal: None,
            value,
            unit: unit.to_owned(),
            rule: rule.map(str::to_owned),
            source,
            tracks,
        }
    }
}

impl ConverterInsertion {
    /// A record with no supply, parameters or location; the build adds what
    /// the converter has.
    pub(crate) fn new(
        boundary: String,
        port: Option<String>,
        direction: PortDirection,
        kind: ConverterKind,
        module: String,
        instance: String,
        rules: ConverterSource,
    ) -> Self {
        Self {
            boundary,
            port,
            direction,
            kind,
            module,
            instance,
            rules,
            location: None,
            supply: None,
            supply_ports: Vec::new(),
            parameters: Vec::new(),
        }
    }

    fn is_built_in(&self) -> bool {
        matches!(
            self.kind,
            ConverterKind::A2d
                | ConverterKind::D2a
                | ConverterKind::Bidir
                | ConverterKind::R2e
                | ConverterKind::E2r
                | ConverterKind::Rbidir
        )
    }

    /// What it converts, as the stock bridges' log line names it.
    fn conversion(&self) -> &'static str {
        let digital = self.supply.is_some();
        match (self.direction, digital) {
            (PortDirection::In, true) => "analog-to-digital",
            (PortDirection::Out, true) => "digital-to-analog",
            (PortDirection::InOut, true) => "bidirectional digital/analog",
            (PortDirection::Out, false) => "real-to-voltage",
            (PortDirection::In, false) => "voltage-to-real",
            (PortDirection::InOut, false) => "bidirectional real/electrical",
        }
    }
}

impl ConverterInsertion {
    /// This converter as one row of a report, the cells in this order:
    ///
    /// 1. the boundary node, as the deck names it;
    /// 2. the discrete port that meets it, or `-`;
    /// 3. what it converts: `A→D`, `D→A` or `A↔D` between an analog node
    ///    and a logic port, `A→R`, `R→A` or `A↔R` with a real one;
    /// 4. the module that converts;
    /// 5. what chose it: the `connectrules` block whose statement selected
    ///    it, the rule set an HDL port no statement reaches converts with,
    ///    `auto-bridge` or the template;
    /// 6. the supply it converts against, or `-`;
    /// 7. the parameters its connect statement set, or `-`.
    ///
    /// The row names the converter as an elaboration report names an
    /// inserted connect instance, by the net, the module and the port it
    /// serves, rather than by [`Self::instance`]: that name is the build's
    /// own (it starts `__rspice_auto_` so no deck can write it, and output
    /// and diagnostics key on the prefix to speak of the author's nets).
    /// `rspice check --converters` prints these rows, and the app's
    /// converter table shows the same cells.
    pub fn report_row(&self) -> [String; 7] {
        let set = self
            .parameters
            .iter()
            .filter(|parameter| parameter.source == ConverterSource::ConnectStatement)
            .map(|parameter| format!("{parameter:#}"))
            .collect::<Vec<_>>();
        [
            self.boundary.clone(),
            self.port.clone().unwrap_or_else(|| "-".into()),
            self.converts().to_owned(),
            self.module.clone(),
            match &self.rules {
                ConverterSource::ConnectRule { block, .. } => block.clone(),
                ConverterSource::RuleSet(name) => format!("{name}, no connect rule"),
                ConverterSource::AutoBridge => "auto-bridge".into(),
                rules => rules.to_string(),
            },
            self.supply
                .as_ref()
                .map_or_else(|| "-".into(), |supply| format!("{supply:#}")),
            if set.is_empty() {
                "-".into()
            } else {
                set.join(" ")
            },
        ]
    }

    /// The name a result row or a message gives this converter: the discrete
    /// port it serves, or its net where no port is known.
    pub fn served_port(&self) -> &str {
        self.port.as_deref().unwrap_or(&self.boundary)
    }

    /// What it converts, between the analog side (`A`) and a logic (`D`) or
    /// real (`R`) port.
    fn converts(&self) -> &'static str {
        use ConverterKind as Kind;
        match self.kind {
            Kind::A2d | Kind::AdcBridge => "A\u{2192}D",
            Kind::D2a | Kind::DacBridge => "D\u{2192}A",
            Kind::Bidir | Kind::BidiBridge => "A\u{2194}D",
            Kind::E2r | Kind::VToReal => "A\u{2192}R",
            Kind::R2e | Kind::RealToV => "R\u{2192}A",
            Kind::Rbidir => "A\u{2194}R",
            Kind::Authored | Kind::Template => match (self.direction, self.supply.is_some()) {
                (PortDirection::In, true) => "A\u{2192}D",
                (PortDirection::Out, true) => "D\u{2192}A",
                (PortDirection::InOut, true) => "A\u{2194}D",
                (PortDirection::In, false) => "A\u{2192}R",
                (PortDirection::Out, false) => "R\u{2192}A",
                (PortDirection::InOut, false) => "A\u{2194}R",
            },
        }
    }
}

impl CircuitData {
    /// Every converter the build inserted on a mixed boundary, in the order
    /// it inserted them.
    pub fn converter_insertions(&self) -> &[ConverterInsertion] {
        &self.converter_insertions
    }

    /// The names results give the converters the build inserted.
    pub(crate) fn converter_names(&self) -> ConverterNames<'_> {
        ConverterNames(
            self.converter_insertions
                .iter()
                .filter(|record| record.kind != ConverterKind::Template)
                .map(|record| (record.instance.as_str(), record))
                .collect(),
        )
    }
}

/// The converters the build inserted, by instance.
///
/// The build makes up their instance names, so a result names each by the
/// port it serves ([`ConverterInsertion::served_port`]). A template's card
/// keeps the name its template gives it, and a converter the deck places
/// keeps the deck's.
pub(crate) struct ConverterNames<'a>(HashMap<&'a str, &'a ConverterInsertion>);

impl<'a> ConverterNames<'a> {
    pub(crate) fn record(&self, instance: &str) -> Option<&'a ConverterInsertion> {
        self.0.get(instance).copied()
    }

    /// The name a result row gives the noise of `instance`.
    pub(crate) fn device<'n>(&self, instance: &'n str) -> &'n str
    where
        'a: 'n,
    {
        self.record(instance)
            .map_or(instance, ConverterInsertion::served_port)
    }
}

fn direction_label(direction: PortDirection) -> &'static str {
    match direction {
        PortDirection::In => "input",
        PortDirection::Out => "output",
        PortDirection::InOut => "inout",
    }
}

/// `value` with an SI prefix and `unit`: `1.65 V`, `2 ns`, `inf`.
pub(crate) fn si(value: f64, unit: &str) -> String {
    if value.is_infinite() {
        return if value > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        };
    }
    // A fraction of the supply has no unit, and a prefix on a bare number
    // reads as one (`300 m`).
    if unit.is_empty() {
        let plain = format!("{value:.6}");
        return plain.trim_end_matches('0').trim_end_matches('.').to_owned();
    }
    if value == 0.0 {
        return format!("0 {unit}");
    }
    const PREFIXES: [(f64, &str); 9] = [
        (1e9, "G"),
        (1e6, "M"),
        (1e3, "k"),
        (1.0, ""),
        (1e-3, "m"),
        (1e-6, "u"),
        (1e-9, "n"),
        (1e-12, "p"),
        (1e-15, "f"),
    ];
    let magnitude = value.abs();
    let (scale, prefix) = PREFIXES
        .iter()
        .copied()
        .find(|(scale, _)| magnitude >= *scale * (1.0 - 1e-12))
        .unwrap_or((1e-15, "f"));
    let scaled = format!("{:.6}", value / scale);
    let scaled = scaled.trim_end_matches('0').trim_end_matches('.');
    format!("{scaled} {prefix}{unit}")
}

impl fmt::Display for ConverterSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConnectStatement => f.write_str("connect statement"),
            Self::ConnectRule {
                earlier_signature: false,
                ..
            } => f.write_str("connect rule"),
            Self::ConnectRule {
                earlier_signature: true,
                ..
            } => write!(
                f,
                "connect rule, earlier signature, defaults from rule set {BUILTIN_RULE_SET}"
            ),
            Self::ModuleDefault => f.write_str("module default"),
            Self::PortAttribute(name) => write!(f, "{name} attribute"),
            Self::RuleSet(name) => write!(f, "rule set {name}"),
            Self::Parameter(name) => write!(f, ".param {name}"),
            Self::Inferred { source, level } => write!(f, "inferred from {source} = {level} V"),
            Self::DevicePower { device, level } => {
                write!(f, "DPWR pin of {device} = {level} V")
            }
            Self::DrivingPart { part, level } => write!(f, "VHIGH of {part} = {level} V"),
            Self::Default(level) => write!(f, "default {level} V"),
            Self::AutoBridge => f.write_str("ngspice auto-bridge default"),
            Self::Template(key) => write!(f, "template {key}"),
        }
    }
}

/// `rhi=10 Ω (connect statement)`; the alternate form is the value alone,
/// `rhi=10 Ω`.
impl fmt::Display for ConverterParameter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(literal) = &self.integral_literal {
            write!(f, "{}={literal}", self.name)?;
        } else {
            write!(f, "{}={}", self.name, si(self.value, &self.unit))?;
        }
        if f.alternate() {
            return Ok(());
        }
        f.write_str(" (")?;
        match (&self.source, &self.rule) {
            (ConverterSource::ConnectStatement, _) | (_, None) => write!(f, "{}", self.source)?,
            (source, Some(rule)) => write!(f, "{source} {rule}")?,
        }
        if self.tracks {
            f.write_str(", tracks")?;
        }
        f.write_str(")")
    }
}

/// `vsup=net vdd, live (connect statement)`; the alternate form is the
/// supply alone, `vdd, live` or `3.3 V`.
impl fmt::Display for ConverterSupply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.net, f.alternate()) {
            (Some(net), true) => write!(f, "{net}, live"),
            (None, true) => f.write_str(&si(self.level, "V")),
            (Some(net), false) => write!(
                f,
                "{}=net {net}, live ({})",
                self.port.as_deref().unwrap_or("vsup"),
                self.source
            ),
            (None, false) => write!(f, "vsup={} ({}, static)", si(self.level, "V"), self.source),
        }
    }
}

/// The log record of one converter.
impl fmt::Display for ConverterInsertion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&record_text(std::slice::from_ref(self)))
    }
}

/// The log record of `group`: one converter, or the one instance a template
/// generates for several boundaries. This is the only place a converter's
/// log text is written.
pub(crate) fn record_text(group: &[ConverterInsertion]) -> String {
    let Some(first) = group.first() else {
        return String::new();
    };
    if first.is_built_in() {
        let port = first
            .port
            .as_deref()
            .map(|port| format!("{port}, "))
            .unwrap_or_default();
        let rules = match &first.rules {
            ConverterSource::RuleSet(name) => format!("no connect rule, rule set {name}"),
            rules => rules.to_string(),
        };
        let mut text = format!(
            "boundary {} ({port}{}): {} as {} [{rules}]\n  ",
            first.boundary,
            direction_label(first.direction),
            first.module,
            first.instance
        );
        let mut items = first
            .supply
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        items.extend(first.parameters.iter().map(ToString::to_string));
        text.push_str(&items.join("; "));
        return text;
    }
    match (&first.kind, &first.rules) {
        (ConverterKind::Authored, _) => {
            let mut text = format!(
                "Node '{}' bridges through connect module '{}' as instance '{}'",
                first.boundary, first.module, first.instance
            );
            for supply in &first.supply_ports {
                text.push_str(&format!("; {supply}"));
            }
            text
        }
        (ConverterKind::Template, ConverterSource::Template(key)) => {
            let nodes = group
                .iter()
                .map(|record| record.boundary.as_str())
                .collect::<Vec<_>>();
            let nodes = format!(
                "{} {}",
                if nodes.len() == 1 { "node" } else { "nodes" },
                nodes.join(" ")
            );
            let subcircuit = first
                .instance
                .chars()
                .next()
                .is_some_and(|initial| initial.eq_ignore_ascii_case(&'x'));
            let mut text = if subcircuit {
                format!(
                    "Inserted {} bridge subcircuit for {nodes} from bridge template '{key}'",
                    first.conversion()
                )
            } else {
                format!(
                    "Inserted {} bridge {} for {nodes} from bridge template '{key}'",
                    first.conversion(),
                    first.instance
                )
            };
            for record in group {
                let level = record.supply.as_ref().map_or(0.0, |supply| supply.level);
                text.push_str(&format!(
                    "\nboundary {}: template {key}, static at {level} V",
                    record.boundary
                ));
            }
            text
        }
        _ => {
            let mut text = format!(
                "Inserted {} bridge {} for node {}",
                first.conversion(),
                first.instance,
                first.boundary
            );
            // A stock bridge's parameters in both vocabularies: its own, and
            // the connect rule's for the same meaning.
            let parameters = first
                .parameters
                .iter()
                .map(|parameter| match connect_rule_parameter(&parameter.name) {
                    Some(rule) => format!("{parameter:#} ({rule})"),
                    None => format!("{parameter:#}"),
                })
                .collect::<Vec<_>>();
            if !parameters.is_empty() {
                text.push_str(&format!("\n  {} {}", first.module, parameters.join("; ")));
            }
            text
        }
    }
}

/// The converters one build inserted that share a conversion, a module, the
/// rule that chose it and the levels it converts at: one line of the run's
/// converter report, as Cadence's interface-element report states its
/// connect modules, with the ports that caused them underneath.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[non_exhaustive]
pub struct ConverterGroup {
    /// What they convert: `digital-to-analog`, `analog-to-digital`, ...
    pub conversion: &'static str,
    /// The module that converts.
    pub module: String,
    /// What chose it: a connect rule and its block, the built-in rule set,
    /// ngspice's auto-bridge or a template.
    pub rule: String,
    /// The levels it converts at, `0 to 1.8 V, 1 ns rise, 1 ns fall`, or the
    /// supply where it states no levels of its own; empty for real-valued
    /// traffic, which carries a number rather than a level.
    pub levels: String,
    /// Whether the built-in rule set chose it because no connect rule of the
    /// design's own reaches the boundary.
    pub built_in_default: bool,
    /// One entry per port that caused a converter, never one per net.
    pub causes: Vec<ConverterCause>,
}

/// A port that caused converters, and every instance where it did.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[non_exhaustive]
pub struct ConverterCause {
    /// The discrete port, as its instance names it, or the boundary net
    /// where no port is known.
    pub port: String,
    /// The instance paths, in the order the build inserted their converters.
    pub instances: Vec<String>,
}

impl ConverterGroup {
    /// How many converters the group is.
    pub fn count(&self) -> usize {
        self.causes.iter().map(|cause| cause.instances.len()).sum()
    }

    /// The group's report line: `2 digital-to-analog converters, d2a (connect
    /// rule in r: 0 to 1.8 V, 1 ns rise, 1 ns fall)`.
    pub fn headline(&self) -> String {
        let count = self.count();
        let mut text = format!(
            "{count} {} converter{}, {} ({}",
            self.conversion,
            if count == 1 { "" } else { "s" },
            self.module,
            self.rule
        );
        if !self.levels.is_empty() {
            text.push_str(": ");
            text.push_str(&self.levels);
        }
        text.push(')');
        text
    }

    /// The warning a group the built-in rule set chose deserves: its levels
    /// are the rule set's, whatever supplies the design runs from.
    pub fn default_warning(&self) -> Option<String> {
        if !self.built_in_default {
            return None;
        }
        let count = self.count();
        let (converters, reaches) = if count == 1 {
            ("converter uses", "reaches it")
        } else {
            ("converters use", "reaches them")
        };
        let levels = if self.levels.is_empty() {
            String::new()
        } else {
            format!(" at {}", self.levels)
        };
        Some(format!(
            "{count} {} {converters} the built-in default `{}`{levels}, because no connect rule \
             of the design's own {reaches} (rule set {BUILTIN_RULE_SET}). Default levels give \
             wrong answers without an error where the design runs from other supplies, so state \
             them: add `.connectrules <name>` with `+ connect {} #(.vsup(<volts>));` to the deck, \
             or a `connectrules` block to the design",
            self.conversion, self.module, self.module
        ))
    }
}

/// The report of `groups`: each group's line, and under it one line per port
/// that caused it, with the instances where it did.
pub fn converter_report_text(groups: &[ConverterGroup]) -> String {
    let total: usize = groups.iter().map(ConverterGroup::count).sum();
    let mut text = format!(
        "Inserted {total} converter{} on mixed-signal boundaries:",
        if total == 1 { "" } else { "s" }
    );
    for group in groups {
        text.push_str("\n  ");
        text.push_str(&group.headline());
        for cause in &group.causes {
            text.push_str(&format!(
                "\n    {} at {}",
                cause.port,
                cause.instances.join(", ")
            ));
        }
    }
    text
}

/// The converters `records` inserted, gathered into groups in the order each
/// group's first converter was inserted.
pub(crate) fn converter_groups(records: &[ConverterInsertion]) -> Vec<ConverterGroup> {
    let mut groups: Vec<ConverterGroup> = Vec::new();
    for record in records {
        let conversion = record.conversion();
        let rule = match &record.rules {
            ConverterSource::ConnectRule { block, .. } => format!("connect rule in {block}"),
            ConverterSource::RuleSet(name) => format!("built-in default, rule set {name}"),
            // The bridge is ngspice's; only a supply nothing stated leaves its
            // levels ngspice's default too.
            ConverterSource::AutoBridge => match record.supply.as_ref().map(|at| &at.source) {
                Some(ConverterSource::Default(_)) | None => record.rules.to_string(),
                Some(ConverterSource::DrivingPart { .. }) => {
                    "ngspice auto-bridge at the driving part's levels".into()
                }
                Some(_) => "ngspice auto-bridge at the supply's levels".into(),
            },
            rules => rules.to_string(),
        };
        let levels = record.levels();
        let built_in_default = matches!(record.rules, ConverterSource::RuleSet(_));
        // A bus port is one cause, not one per bit.
        let (instance, port) = match record.port.as_deref() {
            Some(port) => match port.rsplit_once('.') {
                Some((instance, port)) => (
                    instance.to_owned(),
                    port.split_once('[').map_or(port, |(bus, _)| bus).to_owned(),
                ),
                None => ("-".to_owned(), port.to_owned()),
            },
            None => (record.boundary.clone(), record.boundary.clone()),
        };
        let group = match groups.iter_mut().find(|group| {
            group.conversion == conversion
                && group.module == record.module
                && group.rule == rule
                && group.levels == levels
        }) {
            Some(group) => group,
            None => {
                groups.push(ConverterGroup {
                    conversion,
                    module: record.module.clone(),
                    rule,
                    levels,
                    built_in_default,
                    causes: Vec::new(),
                });
                groups.last_mut().expect("just pushed")
            }
        };
        match group.causes.iter_mut().find(|cause| cause.port == port) {
            Some(cause) => cause.instances.push(instance),
            None => group.causes.push(ConverterCause {
                port,
                instances: vec![instance],
            }),
        }
    }
    groups
}

impl ConverterInsertion {
    /// The parameter a connect rule calls `name`, whichever of the two names
    /// this converter gives it: a stock bridge's `out_high` is a rule's `vhi`.
    fn parameter(&self, name: &str) -> Option<f64> {
        self.parameters
            .iter()
            .find(|parameter| {
                parameter.name == name || connect_rule_parameter(&parameter.name) == Some(name)
            })
            .map(|parameter| parameter.value)
    }

    /// The levels it converts at, as its insertion record states them: the
    /// logic levels it drives and the edges between them, the thresholds it
    /// reads at, or failing those the supply.
    fn levels(&self) -> String {
        let Some(supply) = &self.supply else {
            return String::new();
        };
        let mut items = Vec::new();
        let drives = matches!(self.direction, PortDirection::Out | PortDirection::InOut);
        let reads = matches!(self.direction, PortDirection::In | PortDirection::InOut);
        if drives && let Some(high) = self.parameter("vhi") {
            let low = self.parameter("vlo").unwrap_or(0.0);
            items.push(format!("{} to {}", si(low, ""), si(high, "V")));
            for (name, edge) in [("trise", "rise"), ("tfall", "fall")] {
                if let Some(time) = self.parameter(name) {
                    items.push(format!("{} {edge}", si(time, "s")));
                }
            }
        }
        if reads && let (Some(low), Some(high)) = (self.parameter("vtlo"), self.parameter("vthi")) {
            items.push(if low == high {
                format!("threshold {}", si(high, "V"))
            } else {
                format!("thresholds {} and {}", si(low, "V"), si(high, "V"))
            });
        }
        // A supply bound live is named, since the levels follow it; a static
        // one is in the levels already, unless there are none to show it.
        match &supply.net {
            Some(net) => items.push(format!("live supply {net}")),
            None if items.is_empty() => items.push(format!("supply {}", si(supply.level, "V"))),
            None => {}
        }
        items.join(", ")
    }
}

impl CircuitData {
    /// The converters the build inserted, gathered by conversion, module,
    /// rule and levels, with the ports that caused each group.
    pub fn converter_report(&self) -> Vec<ConverterGroup> {
        converter_groups(&self.converter_insertions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The report gives one line per kind of boundary, naming its count, its
    /// module, the rule that chose it and the levels it converts at, with one
    /// entry per port that caused it beneath, never one per net. Only the
    /// group the built-in rule set chose is warned about.
    #[test]
    fn the_report_names_each_boundary_its_count_and_its_rule() {
        let record = |port: &str, direction, kind, module: &str, rules: ConverterSource| {
            let mut record = ConverterInsertion::new(
                port.replace('.', "_"),
                Some(port.into()),
                direction,
                kind,
                module.into(),
                format!("__auto_{port}"),
                rules.clone(),
            );
            record.supply = Some(ConverterSupply::new(1.8, None, rules.clone()));
            record.parameters = [("vlo", 0.0, "V"), ("vhi", 1.8, "V"), ("trise", 5e-10, "s")]
                .into_iter()
                .chain([("vthi", 0.9, "V"), ("vtlo", 0.9, "V")])
                .map(|(name, value, unit)| {
                    ConverterParameter::new(name, value, unit, None, rules.clone(), false)
                })
                .collect();
            record
        };
        let default = || ConverterSource::RuleSet(BUILTIN_RULE_SET.into());
        let rule = || ConverterSource::ConnectRule {
            block: "io_rules".into(),
            earlier_signature: false,
        };
        let d2a = |port| {
            record(
                port,
                PortDirection::Out,
                ConverterKind::D2a,
                "d2a",
                default(),
            )
        };
        let records = [
            d2a("x1.d"),
            d2a("x2.d"),
            d2a("x2.e"),
            record("x1.q", PortDirection::In, ConverterKind::A2d, "a2d", rule()),
        ];
        let groups = converter_groups(&records);
        assert_eq!(
            converter_report_text(&groups),
            "Inserted 4 converters on mixed-signal boundaries:\n  \
             3 digital-to-analog converters, d2a (built-in default, rule set rspice_builtin: \
             0 to 1.8 V, 500 ps rise)\n    \
             d at x1, x2\n    \
             e at x2\n  \
             1 analog-to-digital converter, a2d (connect rule in io_rules: threshold 900 mV)\n    \
             q at x1"
        );
        let warning = groups[0]
            .default_warning()
            .expect("the default is warned about");
        assert!(
            warning.starts_with("3 digital-to-analog converters use the built-in default `d2a`")
                && warning.contains("connect d2a #(.vsup(<volts>))"),
            "{warning}"
        );
        assert_eq!(groups[1].default_warning(), None);
    }

    /// The built-in converter's record is the multi-line statement of every
    /// value and its source, after the boundary, port and module.
    #[test]
    fn a_built_in_record_states_each_value_with_its_source() {
        let mut record = ConverterInsertion::new(
            "sda".into(),
            Some("XCTRL.sda".into()),
            PortDirection::InOut,
            ConverterKind::Bidir,
            "bidir".into(),
            "__auto_bridge_bidi_7".into(),
            ConverterSource::RuleSet(BUILTIN_RULE_SET.into()),
        );
        record.supply = Some(ConverterSupply::new(
            3.3,
            None,
            ConverterSource::Parameter("vcc".into()),
        ));
        record.parameters = vec![
            ConverterParameter::new(
                "vthi",
                1.65,
                "V",
                Some("vsup/2"),
                ConverterSource::RuleSet(BUILTIN_RULE_SET.into()),
                false,
            ),
            ConverterParameter::new(
                "rz",
                f64::INFINITY,
                "Ω",
                None,
                ConverterSource::RuleSet(BUILTIN_RULE_SET.into()),
                false,
            ),
            ConverterParameter::new(
                "trise",
                2e-9,
                "s",
                None,
                ConverterSource::ConnectStatement,
                false,
            ),
        ];
        assert_eq!(
            record.to_string(),
            "boundary sda (XCTRL.sda, inout): bidir as __auto_bridge_bidi_7 [no connect rule, \
             rule set rspice_builtin]\n  vsup=3.3 V (.param vcc, static); vthi=1.65 V (rule set \
             rspice_builtin vsup/2); rz=inf (rule set rspice_builtin); trise=2 ns (connect \
             statement)"
        );
        assert_eq!(format!("{:#}", record.parameters[2]), "trise=2 ns");
    }

    /// A template's instance bridging two nodes is one sentence naming both,
    /// and each node says it is static at the template's level.
    #[test]
    fn a_template_group_names_every_node_and_says_static() {
        let record = |node: &str| {
            let mut record = ConverterInsertion::new(
                node.into(),
                None,
                PortDirection::Out,
                ConverterKind::Template,
                "tdac".into(),
                "atmpl3".into(),
                ConverterSource::Template("auto_bridge_dac_out".into()),
            );
            record.supply = Some(ConverterSupply::new(
                5.0,
                None,
                ConverterSource::Inferred {
                    source: "V1".into(),
                    level: 5.0,
                },
            ));
            record
        };
        assert_eq!(
            record_text(&[record("a"), record("b")]),
            "Inserted digital-to-analog bridge atmpl3 for nodes a b from bridge template \
             'auto_bridge_dac_out'\nboundary a: template auto_bridge_dac_out, static at 5 V\n\
             boundary b: template auto_bridge_dac_out, static at 5 V"
        );
    }

    /// A stock bridge's record names each parameter in its own vocabulary
    /// and the connect rule's: `in_low` is `vtlo`, `out_high` is `vhi`.
    #[test]
    fn a_stock_record_names_each_parameter_in_both_vocabularies() {
        let record = |kind, direction, module: &str, parameters: &[(&str, f64, &str)]| {
            let mut record = ConverterInsertion::new(
                "din".into(),
                Some("AINV.in".into()),
                direction,
                kind,
                module.into(),
                format!("__auto_bridge_{module}_din"),
                ConverterSource::AutoBridge,
            );
            if !parameters.is_empty() {
                record.supply = Some(ConverterSupply::new(
                    3.3,
                    None,
                    ConverterSource::Default(3.3),
                ));
            }
            record.parameters = parameters
                .iter()
                .map(|(name, value, unit)| {
                    ConverterParameter::new(
                        name,
                        *value,
                        unit,
                        None,
                        ConverterSource::AutoBridge,
                        false,
                    )
                })
                .collect();
            record
        };
        assert_eq!(
            record(
                ConverterKind::AdcBridge,
                PortDirection::In,
                "adc_bridge",
                &[("in_low", 1.65, "V"), ("in_high", 1.65, "V")]
            )
            .to_string(),
            "Inserted analog-to-digital bridge __auto_bridge_adc_bridge_din for node din\n  \
             adc_bridge in_low=1.65 V (vtlo); in_high=1.65 V (vthi)"
        );
        // A parameter only XSPICE has is named once.
        assert_eq!(
            record(
                ConverterKind::BidiBridge,
                PortDirection::InOut,
                "bidi_bridge",
                &[
                    ("out_high", 3.3, "V"),
                    ("in_low", 1.65, "V"),
                    ("input_load", 1e-12, "F")
                ]
            )
            .to_string(),
            "Inserted bidirectional digital/analog bridge __auto_bridge_bidi_bridge_din for node \
             din\n  bidi_bridge out_high=3.3 V (vhi); in_low=1.65 V (vtlo); input_load=1 pF"
        );
        // A record with no parameters is the one sentence.
        assert_eq!(
            record(ConverterKind::RealToV, PortDirection::Out, "real_to_v", &[]).to_string(),
            "Inserted real-to-voltage bridge __auto_bridge_real_to_v_din for node din"
        );
    }
}
