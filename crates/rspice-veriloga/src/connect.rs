//! Discipline resolution and connect-module insertion planning.
//!
//! This is Verilog-AMS LRM 2.4 clause 7's net-boundary machinery: which
//! discipline a net segment has, which connect module a mixed-discipline
//! connection needs, and where an instance of it goes. It answers those three
//! questions and nothing else — a connect module's *behaviour* is a module's
//! and is compiled like any other.
//!
//! # What is implemented, and under which clause
//!
//! | Clause | What |
//! |---|---|
//! | 3.11.1 | discipline and nature compatibility |
//! | 7.4.4.1 / Annex F.2.1 | the basic (default) discipline resolution algorithm |
//! | 7.4.4.2 / Annex F.2.2 | detail resolution, including top-down continuous propagation |
//! | 7.7.1 / Syntax 7-6 | the connect module auto-insertion statement, its `connect_mode`, its parameters, and its port overrides |
//! | 7.7.2 / Syntax 7-7 | the `resolveto` statement, including `exclude` |
//! | 7.7.2.1 | exact-then-subset rule matching, first match with a warning |
//! | 7.6 / Table 7-2 | the three admissible connect module direction combinations |
//! | 7.8.4 | connect module selection, and the four insertion rules |
//! | 7.8.3 | `merged` and `split` segmentation |
//! | 7.8.5 | generated instance names |
//!
//! # What is refused by name
//!
//! * **Section 10.2's `` `default_discipline `` qualifiers.** The unqualified
//!   directive is applied; a qualified one (`` `default_discipline d reg ``)
//!   would need a per-net-type default and is refused with its clause.
//! * **Resolution among several user *continuous* disciplines.** Section 7.4.3
//!   makes connecting incompatible continuous disciplines an error, and
//!   section 7.4.1's `resolveto` form settles compatible ones; both of those
//!   are implemented. What is not is section 7.2.4's rule that a mixed signal
//!   spanning several compatible continuous disciplines takes the *smallest*
//!   `abstol` of them, because [`crate::disciplines::Discipline`] carries no
//!   per-discipline tolerance to take the smallest of.
//!
//! # Why the port directions in a `connect` statement are the connect
//! module's own
//!
//! Section 7.7.1 says the override "specified directions are used to define
//! the type of connect module", which makes them the *module's* port
//! directions. Figures 7-9 and 7-10 write example blocks that only make sense
//! if the directions were the bridged design port's instead, and they
//! contradict each other on which — Figure 7-10 gives `d2a` the same
//! `input ttl, output electrical` that Figure 7-9 does while drawing it on the
//! opposite ports. The normative sentence is followed here and the figures are
//! not.

pub mod library;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use smol_str::SmolStr;

use crate::ast::{
    ConnectInsertion, ConnectMode, ConnectResolution, ConnectResolveTarget, ConnectRulesDecl,
    ConnectRulesItem, Item, Module, ParameterOverride, PortDirection, SourceFile,
};
use crate::disciplines::{DisciplineDb, Domain};
use crate::source::Span;

/// Table 7-2's three admissible combinations of a connect module's port
/// directions, named for what the module does rather than for the row it sits
/// on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectDirection {
    /// Continuous `input`, discrete `output`: the module reads the analog side
    /// and drives the discrete one.
    AnalogToDiscrete,
    /// Continuous `output`, discrete `input`.
    DiscreteToAnalog,
    /// Both `inout`. Section 7.6 Example 3: such a module "can bridge any
    /// mixed port".
    Bidirectional,
}

impl ConnectDirection {
    fn from_ports(continuous: PortDirection, discrete: PortDirection) -> Option<Self> {
        match (continuous, discrete) {
            (PortDirection::Input, PortDirection::Output) => Some(Self::AnalogToDiscrete),
            (PortDirection::Output, PortDirection::Input) => Some(Self::DiscreteToAnalog),
            (PortDirection::Inout, PortDirection::Inout) => Some(Self::Bidirectional),
            _ => None,
        }
    }

    /// Whether a module of this kind may bridge a port that needs `required`.
    ///
    /// Section 7.6's three examples: a unidirectional module bridges exactly
    /// its own direction, a bidirectional one bridges any.
    fn admits(self, required: Self) -> bool {
        self == required || self == Self::Bidirectional
    }

    /// How exactly this kind matches `required`, for the tie-break in
    /// [`ConnectRuleTable::select`].
    fn specificity(self, required: Self) -> u8 {
        if self == required { 1 } else { 0 }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::AnalogToDiscrete => "analog-to-discrete",
            Self::DiscreteToAnalog => "discrete-to-analog",
            Self::Bidirectional => "bidirectional",
        }
    }
}

/// The discrete value carried across a connection, independent of discipline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectValueKind {
    FourState,
    Real,
}

/// One side of a connect module, as section 7.6 reads its declaration.
#[derive(Debug, Clone)]
pub struct ConnectModulePort {
    /// Continuous ports have no discrete value representation.
    pub value_kind: Option<ConnectValueKind>,
    pub name: SmolStr,
    pub discipline: SmolStr,
    pub direction: PortDirection,
    /// The port's `inh_conn_prop_name` attribute: the inherited-connection
    /// property Cadence's netSet would name its net by. It marks the port as
    /// a supply whatever its position.
    pub inherited_property: Option<SmolStr>,
    /// The port's `inh_conn_def_value` attribute, reduced to the net it
    /// names: the net the port binds to when nothing more specific does.
    pub inherited_default: Option<SmolStr>,
}

/// A connect module declaration reduced to what selection needs.
#[derive(Debug, Clone)]
pub struct ConnectModuleDecl {
    pub name: SmolStr,
    pub continuous: ConnectModulePort,
    pub discrete: ConnectModulePort,
    /// Further `electrical` ports, in port-list order: the supplies the
    /// module converts against. Each is bound to a deck net where the module
    /// is inserted.
    pub supplies: Vec<ConnectModulePort>,
    /// A case-distinct parameter must never be mistaken for a supply port.
    pub parameter_names: Vec<SmolStr>,
    pub direction: ConnectDirection,
    pub span: Span,
}

/// One `connect <cm> …;` statement, validated against the declarations.
#[derive(Debug, Clone)]
pub struct InsertionRule {
    pub connect_module: SmolStr,
    /// Section 7.8.3: `merged` is the default.
    pub mode: ConnectMode,
    /// Section 7.7.3's parameter values, retained as written. Folding them is
    /// the instantiating pass's job, not selection's.
    pub parameters: Vec<ParameterOverride>,
    /// The connect module's continuous-side port: the discipline it bridges
    /// after any override, and the port's own name, which is what an
    /// instantiating pass binds the analog side to.
    pub continuous: ConnectModulePort,
    /// The discrete-side port, the same way.
    pub discrete: ConnectModulePort,
    /// The connect module's supply ports, as its declaration gives them.
    pub supplies: Vec<ConnectModulePort>,
    pub direction: ConnectDirection,
    pub span: Span,
}

impl InsertionRule {
    /// Two direction overrides of the same module may describe one
    /// merged instance only if they give it the same supplies and values.
    fn same_configuration(&self, other: &Self) -> Result<bool, ConnectError> {
        let parameters = |rule: &Self| -> Result<_, ConnectError> {
            let mut values = rule.numeric_parameters()?;
            values.sort_by(|a, b| a.0.cmp(&b.0));
            Ok(values)
        };
        // A supply actual is a SPICE node. Only the formal is an HDL name.
        let same_net = |a: Option<&str>, b: Option<&str>| match (a, b) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            (None, None) => true,
            _ => false,
        };
        Ok(same_net(
            self.supply_net().map(SmolStr::as_str),
            other.supply_net().map(SmolStr::as_str),
        ) && self.supplies.iter().all(|port| {
            same_net(
                self.supply_port_net(&port.name).as_deref(),
                other.supply_port_net(&port.name).as_deref(),
            )
        }) && parameters(self)? == parameters(other)?)
    }

    /// Whether `parameter` binds one of the module's supply ports rather than
    /// setting a parameter: `connect d2a_sup #(.vsup(vdd));` names the port
    /// `vsup` when the module has one.
    fn binds_supply_port(&self, parameter: &ParameterOverride) -> bool {
        parameter
            .name
            .as_ref()
            .is_some_and(|name| self.supplies.iter().any(|port| &port.name == name))
    }

    /// The net this statement binds the supply port `port` to: a deck net's
    /// name, or `0` for ground. `None` when the statement does not bind it.
    pub fn supply_port_net(&self, port: &str) -> Option<SmolStr> {
        self.parameters
            .iter()
            .filter(|parameter| parameter.name.as_deref() == Some(port))
            .find_map(|parameter| supply_port_value(&parameter.value))
    }

    /// Section 7.7.3's parameter values, folded to numbers and named.
    ///
    /// The rule keeps them as written because folding is the instantiating
    /// pass's job, and this is that pass's half of it — here rather than in
    /// the engine because [`crate::ast::Expression`] is this crate's and a
    /// second walker over it in another crate is a second answer waiting to
    /// happen.
    ///
    /// A literal, optionally signed, is the whole of what folds. Anything else
    /// — an identifier, a call, an arithmetic expression — is refused by name
    /// rather than guessed at, because a connect statement's parameter is
    /// written at the top of a design where nothing is in scope to evaluate it
    /// against.
    ///
    /// Section 7.7.3's positional form has no name to bind to, and a connect
    /// module's parameter order is not part of what selection reads, so a
    /// positional override is refused too.
    pub fn numeric_parameters(&self) -> Result<Vec<(SmolStr, f64)>, ConnectError> {
        self.parameters
            .iter()
            .filter(|parameter| {
                supply_net_of(parameter).is_none() && !self.binds_supply_port(parameter)
            })
            .map(|parameter| {
                let name = parameter.name.clone().ok_or_else(|| {
                    ConnectError::PositionalConnectParameter {
                        module: self.connect_module.clone(),
                        span: parameter.span,
                    }
                })?;
                let value = fold_literal(&parameter.value).ok_or_else(|| {
                    ConnectError::NonLiteralConnectParameter {
                        module: self.connect_module.clone(),
                        parameter: name.clone(),
                        span: parameter.span,
                    }
                })?;
                Ok((name, value))
            })
            .collect()
    }

    /// The net a `vsup` override names instead of a level: `#(.vsup(vdd))`.
    ///
    /// A bare identifier is the one non-literal the supply parameter takes,
    /// because a supply is a property of a net and the deck's nets are the
    /// one scope a connect statement does have. The engine binds the
    /// boundary to that net's solved voltage; every other parameter, and a
    /// numeric `vsup`, still folds through [`Self::numeric_parameters`].
    pub fn supply_net(&self) -> Option<&SmolStr> {
        self.parameters
            .iter()
            .filter(|parameter| !self.binds_supply_port(parameter))
            .find_map(supply_net_of)
    }
}

/// A supply port's net as a connect statement writes it: a bare identifier,
/// or `0` or `gnd` for ground.
fn supply_port_value(value: &crate::ast::Expression) -> Option<SmolStr> {
    match value {
        crate::ast::Expression::Identifier(net) if net.name.eq_ignore_ascii_case("gnd") => {
            Some("0".into())
        }
        crate::ast::Expression::Identifier(net) if net.name != "inf" => Some(net.name.clone()),
        crate::ast::Expression::Number(number) if number.value == 0.0 => Some("0".into()),
        _ => None,
    }
}

/// The net a `vsup` override names, when it names one.
fn supply_net_of(parameter: &ParameterOverride) -> Option<&SmolStr> {
    match (&parameter.name, &parameter.value) {
        (Some(name), crate::ast::Expression::Identifier(net))
            if name.eq_ignore_ascii_case("vsup") && net.name != "inf" =>
        {
            Some(&net.name)
        }
        _ => None,
    }
}

/// The deck net an attribute names: `vdd`, or Cadence's global spelling of it,
/// `cds_globals.\vdd `, with the hierarchical prefix and the Verilog escape
/// (a backslash, and the space that ends it) taken off.
pub(crate) fn inherited_net_name(value: &str) -> SmolStr {
    let value = value.trim();
    let value = value.strip_prefix("cds_globals.").unwrap_or(value);
    let value = value.strip_prefix('\\').unwrap_or(value);
    value.trim_end().into()
}

/// A signed numeric literal or `inf`, and nothing else. `inf` is the value
/// of a timeout that never expires and of a resistance that conducts nothing.
fn fold_literal(expression: &crate::ast::Expression) -> Option<f64> {
    use crate::ast::{Expression, UnaryOp};
    match expression {
        Expression::Number(number) => Some(number.value),
        Expression::Identifier(identifier) if identifier.name == "inf" => Some(f64::INFINITY),
        Expression::Unary(unary) => {
            let operand = fold_literal(&unary.operand)?;
            match unary.op {
                UnaryOp::Neg => Some(-operand),
                UnaryOp::Pos | UnaryOp::ToReal => Some(operand),
                UnaryOp::Not
                | UnaryOp::BitNot
                | UnaryOp::ToInteger
                | UnaryOp::ArrayIndex { .. } => None,
            }
        }
        _ => None,
    }
}

/// One `connect … resolveto …;` statement.
#[derive(Debug, Clone)]
pub struct ResolutionRule {
    /// The discipline list as written, deduplicated. Section 7.7.2.1 matches
    /// on the *set*, so the order is kept only for diagnostics.
    pub disciplines: BTreeSet<SmolStr>,
    pub target: ConnectResolveTarget,
    pub span: Span,
}

/// A named configuration in a source closure. Rule order within the block is
/// retained for discipline resolution; alternative blocks remain independent.
#[derive(Debug, Clone)]
pub struct ConnectRuleBlock {
    pub name: SmolStr,
    pub span: Span,
    insertions: std::ops::Range<usize>,
    resolutions: std::ops::Range<usize>,
}

/// Validated connect declarations and named rule blocks from one source closure.
///
/// The complete table exposes all rules for inspection. A design with multiple
/// blocks must choose its configuration with [`Self::select_block`] before
/// performing boundary selection; alternative blocks are not an implicit union.
#[derive(Debug, Clone, Default)]
pub struct ConnectRuleTable {
    modules: BTreeMap<SmolStr, ConnectModuleDecl>,
    /// The shipped modules a block names without the source declaring them;
    /// they take the shipped declarations.
    implicit: BTreeSet<SmolStr>,
    insertions: Vec<InsertionRule>,
    resolutions: Vec<ResolutionRule>,
    blocks: Vec<ConnectRuleBlock>,
}

impl ConnectRuleTable {
    pub fn has_declarations(&self) -> bool {
        !self.modules.is_empty() || !self.blocks.is_empty()
    }

    /// Whether the source declares a `connectmodule` of this name.
    pub fn declares_connect_module(&self, name: &str) -> bool {
        self.modules.contains_key(name)
    }

    /// The shipped modules a block names without the source declaring them.
    pub(crate) fn implicit_modules(&self) -> impl Iterator<Item = &SmolStr> {
        self.implicit.iter()
    }

    pub fn blocks(&self) -> &[ConnectRuleBlock] {
        &self.blocks
    }

    /// Select one case-sensitive Verilog-AMS `connectrules` identifier.
    /// Module declarations stay available, but only the selected block's
    /// insertion and resolution statements can affect the resulting table.
    pub fn select_block(&self, name: &str) -> Result<Self, ConnectError> {
        let block = self
            .blocks
            .iter()
            .find(|block| block.name == name)
            .ok_or_else(|| ConnectError::UnknownConnectRules {
                name: name.into(),
                available: self.blocks.iter().map(|block| block.name.clone()).collect(),
            })?;
        let insertions = self.insertions[block.insertions.clone()].to_vec();
        let resolutions = self.resolutions[block.resolutions.clone()].to_vec();
        Ok(Self {
            modules: self.modules.clone(),
            implicit: self.implicit.clone(),
            blocks: vec![ConnectRuleBlock {
                name: block.name.clone(),
                span: block.span,
                insertions: 0..insertions.len(),
                resolutions: 0..resolutions.len(),
            }],
            insertions,
            resolutions,
        })
    }

    pub fn insertions(&self) -> &[InsertionRule] {
        &self.insertions
    }

    pub fn resolutions(&self) -> &[ResolutionRule] {
        &self.resolutions
    }

    /// Validate a same-domain connection without replacing either declaration.
    /// A resolution exclusion also applies when both segments are explicitly typed.
    pub(crate) fn check_net_compatibility(
        &self,
        db: &DisciplineDb,
        left: &str,
        right: &str,
        net: &str,
    ) -> Result<(), ConnectError> {
        if !db.are_compatible(left, right) {
            return Err(ConnectError::IncompatibleNetDisciplines {
                net: net.into(),
                left: left.into(),
                right: right.into(),
            });
        }
        if left != right {
            // Keep the same exact/subset precedence as discipline resolution.
            // An ordinary result does not override an explicit declaration.
            let found = BTreeSet::from([left.into(), right.into()]);
            self.resolve_list(&found, net, &mut Vec::new())?;
        }
        Ok(())
    }

    /// Section 7.8.4 rule 3: select the one connect statement a mixed port
    /// matches.
    ///
    /// Rule 3 says the port "shall match one (and only one) connect
    /// statement". Taken alone that makes a design carrying both a
    /// bidirectional rule and a unidirectional one for the same discipline
    /// pair an error, which is not what section 7.8.3.1's Figure 7-9
    /// describes: there a `bidir` rule and a `d2a` rule coexist and each takes
    /// the ports it fits. The two are reconciled by ranking an exact direction
    /// match above a bidirectional module's catch-all, and applying rule 3
    /// *within* a rank — so a tie is still an error, and it names both rules.
    pub fn select(
        &self,
        continuous: &str,
        discrete: &str,
        required: ConnectDirection,
    ) -> Result<&InsertionRule, ConnectError> {
        self.select_typed(continuous, discrete, required, None)
    }

    /// Select only bodies whose discrete port can carry the actual net value.
    /// `None` retains discipline-only selection for an untyped source graph.
    ///
    /// A statement applies to the disciplines it declares — the ones its
    /// port overrides name, else its module's port disciplines — and to no
    /// other. Section 7.7.1 lets a statement reuse a module "for different,
    /// but compatible disciplines" by naming them, which is only needed if
    /// naming them is what makes a statement apply; section 7.7.2's own
    /// example keeps `logic18` and `logic32` apart as two supply families.
    /// Section 3.11's compatibility decides whether two disciplines may meet
    /// on a net at all, and every natureless discrete discipline is
    /// compatible with every other, so selecting by it gave a `logic32` port
    /// the `logic18` converter.
    pub fn select_typed(
        &self,
        continuous: &str,
        discrete: &str,
        required: ConnectDirection,
        value_kind: Option<ConnectValueKind>,
    ) -> Result<&InsertionRule, ConnectError> {
        self.select_index(continuous, discrete, required, value_kind)
            .map(|index| &self.insertions[index])
    }

    fn select_index(
        &self,
        continuous: &str,
        discrete: &str,
        required: ConnectDirection,
        value_kind: Option<ConnectValueKind>,
    ) -> Result<usize, ConnectError> {
        let mut best: Option<usize> = None;
        let mut best_rank = 0u8;
        let mut tied: Option<usize> = None;

        for (index, rule) in self.insertions.iter().enumerate() {
            if value_kind.is_some_and(|kind| rule.discrete.value_kind != Some(kind))
                || !rule.direction.admits(required)
                || rule.continuous.discipline != continuous
                || rule.discrete.discipline != discrete
            {
                continue;
            }
            let rank = rule.direction.specificity(required) + 1;
            match best {
                Some(_) if rank < best_rank => {}
                Some(previous) if rank == best_rank => {
                    tied = Some(previous);
                    best = Some(index);
                }
                _ => {
                    best = Some(index);
                    best_rank = rank;
                    tied = None;
                }
            }
        }

        match (best, tied) {
            (Some(rule), None) => Ok(rule),
            (Some(rule), Some(other)) => Err(ConnectError::AmbiguousConnectRule {
                continuous: continuous.into(),
                discrete: discrete.into(),
                direction: required,
                first: self.insertions[other].connect_module.clone(),
                second: self.insertions[rule].connect_module.clone(),
            }),
            (None, _) => Err(ConnectError::NoConnectRule {
                net: SmolStr::default(),
                continuous: continuous.into(),
                discrete: discrete.into(),
                direction: required,
            }),
        }
    }

    /// Section 7.7.2.1's connect rule resolution mechanism.
    ///
    /// "When there is an exact match for the set of disciplines specified as
    /// part of the discipline_list, the resolved discipline would be as per
    /// the rule specified in the exact match. […] When there is no exact fit,
    /// then the resolved discipline would be based on the subset of the rules
    /// specified." Both cases warn and take the first rule when more than one
    /// applies.
    fn resolve_list(
        &self,
        found: &BTreeSet<SmolStr>,
        net: &str,
        warnings: &mut Vec<String>,
    ) -> Result<Option<SmolStr>, ConnectError> {
        let exact: Vec<&ResolutionRule> = self
            .resolutions
            .iter()
            .filter(|rule| rule.disciplines == *found)
            .collect();
        let candidates: Vec<&ResolutionRule> = if exact.is_empty() {
            // "When there is no exact fit, then the resolved discipline would
            // be based on the subset of the rules specified." The subset is
            // the *net's* list inside the rule's, which is the reading the
            // standard's Example 1 forces: a net carrying only `y` and `a`
            // resolves to `a` through the rule written `connect x,y,a
            // resolveto a`, and `{x,y,a}` is not contained in `{y,a}`.
            //
            // Nothing ranks the survivors by how much of the rule they used.
            // Example 2's net carrying `x` and `y` matches all three rules and
            // is stated to take the first, which a size preference would break
            // — `{x,y,b}` and `{x,y,a}` are the same size.
            self.resolutions
                .iter()
                .filter(|rule| found.is_subset(&rule.disciplines))
                .collect()
        } else {
            exact
        };

        let Some(first) = candidates.first() else {
            return Ok(None);
        };
        if candidates.len() > 1 {
            warnings.push(format!(
                "net '{net}' matches {} connect resolution rules; \
                 Verilog-AMS LRM 2.4 section 7.7.2.1 takes the first",
                candidates.len()
            ));
        }
        match &first.target {
            ConnectResolveTarget::Exclude => Err(ConnectError::ExcludedDisciplines {
                net: net.into(),
                disciplines: first.disciplines.iter().cloned().collect(),
            }),
            ConnectResolveTarget::Discipline(target) => Ok(Some(target.clone())),
        }
    }
}

/// Section 3.11.1's discipline compatibility rules.
///
/// * Self Rule: a discipline is compatible with itself.
/// * Natureless Discipline Rule: a natureless discipline is compatible with
///   all other disciplines of the same domain.
/// * Domain Incompatibility Rule: disciplines with different domain attributes
///   are incompatible.
/// * Potential / Flow Incompatibility Rules: incompatible natures make the
///   disciplines incompatible.
///
/// Nature compatibility is the Self Rule plus the Non-Existent Binding Rule —
/// "a nature is compatible with a non-existent discipline binding" — which is
/// what makes a discipline that declares only a potential compatible with one
/// that declares both. Base, derived, and equal-unit nature relationships are
/// resolved by the same database used for semantic analysis.
pub fn disciplines_compatible(db: &DisciplineDb, left: &str, right: &str) -> bool {
    db.are_compatible(left, right)
}

fn discipline_domain(db: &DisciplineDb, name: &str) -> Option<Domain> {
    db.get_discipline(name).map(|discipline| discipline.domain)
}

pub use rspice_veriloga_runtime::DisciplineResolution as ResolutionMode;

/// One net segment of a signal — section 7.2.3's "the appearance of a signal
/// in a particular context".
#[derive(Debug, Clone)]
pub struct NetSegment {
    /// A typed discrete segment restricts insertion to compatible value ports.
    pub value_kind: Option<ConnectValueKind>,
    /// Section 7.8.5's `SigName`.
    pub name: SmolStr,
    /// The discipline declared on the net in this context, in or out of it.
    /// Section 3.10 gives out-of-context declarations precedence over local
    /// ones; both arrive here already reduced to one name, because that is a
    /// conflict the declaring pass can see and this one cannot.
    pub declared: Option<SmolStr>,
    /// The default in the module that owns this segment. It applies only when
    /// bottom-up resolution finds no child discipline in the segment's domain.
    pub default_discipline: Option<SmolStr>,
    /// Annex F.2.1 step 4a: "Any net which is used in digital behavioral code
    /// shall be considered digital."
    pub digital_behavioral: bool,
    /// Ports for which this segment is the upper (actual) connection.
    pub children: Vec<PortLink>,
}

impl NetSegment {
    pub fn new(name: impl Into<SmolStr>) -> Self {
        Self {
            name: name.into(),
            declared: None,
            default_discipline: None,
            value_kind: None,
            digital_behavioral: false,
            children: Vec::new(),
        }
    }

    pub fn declared(mut self, discipline: impl Into<SmolStr>) -> Self {
        self.declared = Some(discipline.into());
        self
    }

    pub fn with_default_discipline(mut self, discipline: impl Into<SmolStr>) -> Self {
        self.default_discipline = Some(discipline.into());
        self
    }

    pub fn with_value_kind(mut self, kind: ConnectValueKind) -> Self {
        self.value_kind = Some(kind);
        self
    }

    pub fn digital_behavioral(mut self) -> Self {
        self.digital_behavioral = true;
        self
    }

    pub fn with_child(mut self, link: PortLink) -> Self {
        self.children.push(link);
        self
    }
}

/// One port, which section 7.8.4 defines as "a connection between two net
/// segments of a signal".
#[derive(Debug, Clone)]
pub struct PortLink {
    /// The lower (formal) connection: the segment inside the instantiated
    /// module.
    pub lower: usize,
    /// The direction the instantiated module declares for the port.
    pub direction: PortDirection,
    /// Section 7.8.5's `InstName`.
    pub instance: SmolStr,
    /// Section 7.8.5's `PortName`.
    pub port: SmolStr,
}

impl PortLink {
    pub fn new(
        lower: usize,
        direction: PortDirection,
        instance: impl Into<SmolStr>,
        port: impl Into<SmolStr>,
    ) -> Self {
        Self {
            lower,
            direction,
            instance: instance.into(),
            port: port.into(),
        }
    }
}

/// One signal: a contiguous collection of net segments joined by ports.
///
/// Segments are addressed by their index in [`Signal::segments`], and a
/// segment's [`PortLink`]s name its children by the same index. A segment with
/// no parent is a root.
#[derive(Debug, Clone, Default)]
pub struct Signal {
    pub segments: Vec<NetSegment>,
}

impl Signal {
    pub fn push(&mut self, segment: NetSegment) -> usize {
        self.segments.push(segment);
        self.segments.len() - 1
    }

    fn roots(&self) -> Vec<usize> {
        let mut has_parent = vec![false; self.segments.len()];
        for segment in &self.segments {
            for link in &segment.children {
                if let Some(slot) = has_parent.get_mut(link.lower) {
                    *slot = true;
                }
            }
        }
        (0..self.segments.len())
            .filter(|index| !has_parent[*index])
            .collect()
    }

    /// Segment indices in post-order depth-first order, which is the traversal
    /// Annex F.2 defines: "all the children net segments of a parent net
    /// segment shall be traversed before that parent net segment is traversed".
    fn post_order(&self) -> Result<Vec<usize>, ConnectError> {
        let mut order = Vec::with_capacity(self.segments.len());
        let mut state = vec![0u8; self.segments.len()];
        for root in self.roots() {
            self.visit(root, &mut state, &mut order)?;
        }
        if order.len() != self.segments.len() {
            // Every segment not reached from a root is inside a cycle, which a
            // port hierarchy cannot have.
            return Err(ConnectError::CyclicSignal);
        }
        Ok(order)
    }

    fn visit(
        &self,
        index: usize,
        state: &mut [u8],
        order: &mut Vec<usize>,
    ) -> Result<(), ConnectError> {
        match state.get(index) {
            None => return Err(ConnectError::UnknownSegment { index }),
            Some(2) => return Ok(()),
            Some(1) => return Err(ConnectError::CyclicSignal),
            _ => {}
        }
        state[index] = 1;
        for link in &self.segments[index].children {
            self.visit(link.lower, state, order)?;
        }
        state[index] = 2;
        order.push(index);
        Ok(())
    }
}

/// What resolution produced.
#[derive(Debug, Clone)]
pub struct ResolvedSignal {
    /// Segment that produced each entry of `warnings`, in the same order.
    pub warning_segments: Vec<usize>,
    /// One entry per segment, in segment order. `None` is section 7.4.4's
    /// legal unknown: a net with no mixed-port connection needs no discipline.
    pub disciplines: Vec<Option<SmolStr>>,
    pub domains: Vec<Option<Domain>>,
    pub warnings: Vec<String>,
}

impl ResolvedSignal {
    pub fn discipline(&self, segment: usize) -> Option<&str> {
        self.disciplines.get(segment)?.as_deref()
    }

    pub fn domain(&self, segment: usize) -> Option<Domain> {
        *self.domains.get(segment)?
    }
}

/// Section 7.4 discipline resolution over concrete hierarchical segments.
///
/// `default_discipline` is section 3.8's directive, applied by Annex F.2.1
/// step 4b's first bullet: "If there are no disciplines in the list apply any
/// `default_discipline` directives to the net, provided their domain is the
/// same as the domain of the net."
pub fn resolve_disciplines(
    signal: &Signal,
    table: &ConnectRuleTable,
    db: &DisciplineDb,
    default_discipline: Option<&str>,
    mode: ResolutionMode,
) -> Result<ResolvedSignal, ConnectError> {
    let mut warning_segments = Vec::new();
    let mut disciplines: Vec<Option<SmolStr>> = vec![None; signal.segments.len()];
    let mut domains: Vec<Option<Domain>> = vec![None; signal.segments.len()];
    let mut warnings = Vec::new();

    // Annex F.2.1 steps 2 and 3: apply every declaration first, so a declared
    // segment is never overwritten by what its children carry. Section
    // 7.4.4.3 calls this coercion.
    for (index, segment) in signal.segments.iter().enumerate() {
        let Some(declared) = segment.declared.as_deref() else {
            continue;
        };
        let Some(domain) = discipline_domain(db, declared) else {
            return Err(ConnectError::UnknownDiscipline {
                name: declared.into(),
                context: segment.name.clone(),
            });
        };
        disciplines[index] = Some(declared.into());
        domains[index] = Some(domain);
    }

    let mut resolve = |index: usize, domain: Domain, found: BTreeSet<SmolStr>| {
        let segment = &signal.segments[index];
        for (ordinal, left) in found.iter().enumerate() {
            for right in found.iter().skip(ordinal + 1) {
                if !db.are_compatible(left, right) {
                    return Err(ConnectError::IncompatibleNetDisciplines {
                        net: segment.name.clone(),
                        left: left.clone(),
                        right: right.clone(),
                    });
                }
            }
        }
        let warning_count = warnings.len();
        let resolved = match found.len() {
            0 => match segment.default_discipline.as_deref().or(default_discipline) {
                // "provided their domain is the same as the domain of the net"
                Some(default) if discipline_domain(db, default) == Some(domain) => {
                    Some(SmolStr::from(default))
                }
                Some(_) | None => None,
            },
            1 => found.iter().next().cloned(),
            _ => table.resolve_list(&found, &segment.name, &mut warnings)?,
        };
        warning_segments.extend(std::iter::repeat_n(index, warnings.len() - warning_count));
        Ok(resolved)
    };
    let children = |index: usize,
                    domain: Domain,
                    domains: &[Option<Domain>],
                    disciplines: &[Option<SmolStr>]| {
        signal.segments[index]
            .children
            .iter()
            .filter(|link| domains[link.lower] == Some(domain))
            .filter_map(|link| disciplines[link.lower].clone())
            .collect()
    };

    // Annex F.2 step 4. In detail mode a digital subtree may yet be
    // continuous. Applying discrete rules now could spuriously exclude it
    // or pass a discipline through what will be a mixed port.
    let order = signal.post_order()?;
    for &index in &order {
        if disciplines[index].is_some() {
            continue;
        }
        let segment = &signal.segments[index];
        // 4a. "Any net which is used in digital behavioral code shall be
        // considered digital. Any net whose child nets are all digital shall
        // be considered digital (discrete domain), any others shall be
        // considered analog (continuous domain)." A segment with no children
        // satisfies "all children digital" vacuously, which is the reading
        // that keeps a leaf out of the continuous domain it has no claim on.
        let domain = if segment.digital_behavioral {
            Domain::Discrete
        } else if segment
            .children
            .iter()
            .all(|link| domains[link.lower] != Some(Domain::Continuous))
        {
            Domain::Discrete
        } else {
            Domain::Continuous
        };
        domains[index] = Some(domain);

        if mode == ResolutionMode::Basic || domain == Domain::Continuous {
            disciplines[index] = resolve(
                index,
                domain,
                children(index, domain, &domains, &disciplines),
            )?;
        }
    }

    if mode == ResolutionMode::Detail {
        // F.2.2 step 5. Reverse post-order sees *all* parents before the
        // child, even for a multiply connected port. A parent with unknown
        // discipline still conveys its domain (an empty candidate list).
        let mut parents = HashMap::<usize, BTreeSet<SmolStr>>::new();
        for &index in order.iter().rev() {
            if let Some(found) = parents.remove(&index) {
                domains[index] = Some(Domain::Continuous);
                disciplines[index] = resolve(index, Domain::Continuous, found)?;
            }
            if domains[index] != Some(Domain::Continuous) {
                continue;
            }
            for link in &signal.segments[index].children {
                let child = &signal.segments[link.lower];
                if disciplines[link.lower].is_none() && !child.digital_behavioral {
                    let found = parents.entry(link.lower).or_default();
                    if let Some(discipline) = &disciplines[index] {
                        found.insert(discipline.clone());
                    }
                }
            }
        }

        // Coercion can leave whole digital subtrees behind the boundary.
        // Resolve only within each such subtree (§7.4.4.3, cases 2 and 3).
        for index in order {
            if domains[index] == Some(Domain::Discrete) && disciplines[index].is_none() {
                disciplines[index] = resolve(
                    index,
                    Domain::Discrete,
                    children(index, Domain::Discrete, &domains, &disciplines),
                )?;
            }
        }
    }

    // 4b's last bullet: "Otherwise the discipline is unknown. This is legal
    // provided the net has no mixed-port connections (i.e., it does not
    // connect through a port to a segment of a different domain). Otherwise
    // this is an error." A port is a connection in both directions, so a
    // segment's parent counts as much as its children do.
    let mut mixed_parent = vec![false; signal.segments.len()];
    for (index, segment) in signal.segments.iter().enumerate() {
        for link in &segment.children {
            mixed_parent[link.lower] |= domains[index] != domains[link.lower];
        }
    }
    for (index, segment) in signal.segments.iter().enumerate() {
        if disciplines[index].is_some() {
            continue;
        }
        let own_domain = domains[index];
        let crosses_domain = segment
            .children
            .iter()
            .any(|link| domains[link.lower] != own_domain)
            || mixed_parent[index];
        if crosses_domain {
            return Err(ConnectError::UnresolvedDiscipline {
                net: segment.name.clone(),
            });
        }
    }

    Ok(ResolvedSignal {
        warning_segments,
        disciplines,
        domains,
        warnings,
    })
}

/// One port a connect module instance bridges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectModuleBinding {
    /// The port's upper (actual) net segment.
    pub upper: usize,
    /// The port's lower (formal) net segment.
    pub lower: usize,
    pub instance: SmolStr,
    pub port: SmolStr,
    pub direction: PortDirection,
    /// Direction of conversion for this port, independent of other bindings.
    pub required: ConnectDirection,
}

/// One planned connect module instance.
#[derive(Debug, Clone)]
pub struct ConnectModuleInsertion {
    /// Index in the planning table's insertion rules. Keep the exact
    /// selected rule (including parameters and supplies) through merging.
    pub rule_index: usize,
    /// Section 7.8.5's generated instance name.
    pub instance: String,
    pub connect_module: SmolStr,
    pub mode: ConnectMode,
    /// Section 7.8.4 insertion rule 2: "The connect module for a port shall be
    /// instantiated in the context of the port's upper connection."
    pub context: usize,
    /// The resolved discipline on the continuous side of the boundary, and the
    /// name of the connect module port that binds to it.
    pub continuous: SmolStr,
    pub continuous_port: SmolStr,
    /// The same for the discrete side.
    pub discrete: SmolStr,
    pub discrete_port: SmolStr,
    /// Required by the group. Opposing bindings require a bidirectional
    /// converter even when the first binding alone only used one direction.
    pub direction: ConnectDirection,
    /// Every design port this one instance bridges, in traversal order. More
    /// than one is section 7.8.3.1's `merged`.
    pub bindings: Vec<ConnectModuleBinding>,
    pub parameters: Vec<ParameterOverride>,
}

/// What insertion planning produced.
#[derive(Debug, Clone, Default)]
pub struct ConnectModulePlan {
    pub insertions: Vec<ConnectModuleInsertion>,
    pub warnings: Vec<String>,
}

/// Section 7.8: plan every connect module instance a resolved signal needs.
///
/// Section 7.8.4 narrows the work before it starts: the rules "apply only to
/// mixed signals", and a connection element "is selected for each port where
/// one connection is analog and the other digital". Every other port is
/// checked for discipline compatibility without inserting a converter. A compatible
/// wholly digital or wholly analog signal therefore produces an empty plan.
pub fn plan_connect_modules(
    signal: &Signal,
    resolved: &ResolvedSignal,
    table: &ConnectRuleTable,
    db: &DisciplineDb,
) -> Result<ConnectModulePlan, ConnectError> {
    let mut plan = ConnectModulePlan::default();
    // Section 7.8.4 insertion rule 3 groups ports by their upper connection,
    // the module selected, and the bottom discipline; rule 4 gives every other
    // port its own instance. The key carries exactly rule 3's three parts.
    let mut merged: HashMap<(usize, SmolStr, SmolStr), usize> = HashMap::new();

    for (upper, segment) in signal.segments.iter().enumerate() {
        let Some(upper_domain) = resolved.domain(upper) else {
            continue;
        };
        for link in &segment.children {
            let Some(lower_domain) = resolved.domain(link.lower) else {
                continue;
            };
            let upper_discipline = resolved.discipline(upper).unwrap_or_default();
            let lower_discipline = resolved.discipline(link.lower).unwrap_or_default();
            if upper_domain == lower_domain {
                if !upper_discipline.is_empty() && !lower_discipline.is_empty() {
                    table.check_net_compatibility(
                        db,
                        upper_discipline,
                        lower_discipline,
                        &segment.name,
                    )?;
                }
                continue;
            }

            let (continuous, discrete) = if upper_domain == Domain::Continuous {
                (upper_discipline, lower_discipline)
            } else {
                (lower_discipline, upper_discipline)
            };
            let required = required_direction(link.direction, upper_domain);
            let discrete_segment = if upper_domain == Domain::Discrete {
                upper
            } else {
                link.lower
            };
            let value_kind = signal.segments[discrete_segment].value_kind;

            let rule_index = table
                .select_index(continuous, discrete, required, value_kind)
                .map_err(|error| match error {
                    // The selector knows the disciplines but not the net; the
                    // diagnostic clause 7 asks for names both.
                    ConnectError::NoConnectRule {
                        continuous,
                        discrete,
                        direction,
                        ..
                    } => ConnectError::NoConnectRule {
                        net: segment.name.clone(),
                        continuous,
                        discrete,
                        direction,
                    },
                    other => other,
                })?;

            let rule = &table.insertions[rule_index];
            let binding = ConnectModuleBinding {
                upper,
                lower: link.lower,
                instance: link.instance.clone(),
                port: link.port.clone(),
                direction: link.direction,
                required,
            };
            let bottom_discipline = SmolStr::from(lower_discipline);

            if rule.mode == ConnectMode::Merged {
                let key = (
                    upper,
                    rule.connect_module.clone(),
                    bottom_discipline.clone(),
                );
                if let Some(existing) = merged.get(&key) {
                    let insertion = &mut plan.insertions[*existing];
                    if insertion.direction != required {
                        insertion.direction = ConnectDirection::Bidirectional;
                    }
                    // Direction overrides can select two statements naming
                    // the same module. A single §7.8.4 merged instance needs
                    // one compatible rule. Never let traversal order choose
                    // its parameters, supply or effective port directions.
                    if insertion.rule_index != rule_index {
                        let previous = &table.insertions[insertion.rule_index];
                        let conflict = || ConnectError::ConflictingMergedRules {
                            net: segment.name.clone(),
                            module: rule.connect_module.clone(),
                        };
                        let group = if previous.direction.admits(insertion.direction) {
                            insertion.rule_index
                        } else if rule.direction.admits(insertion.direction) {
                            rule_index
                        } else {
                            table
                                .select_index(continuous, discrete, insertion.direction, value_kind)
                                .map_err(|_| conflict())?
                        };
                        let selected = &table.insertions[group];
                        if selected.connect_module != rule.connect_module
                            || selected.mode != ConnectMode::Merged
                            || !selected.same_configuration(rule)?
                            || !selected.same_configuration(previous)?
                        {
                            return Err(conflict());
                        }
                        if group != insertion.rule_index {
                            insertion.rule_index = group;
                            insertion.parameters.clone_from(&selected.parameters);
                        }
                    }
                    insertion.bindings.push(binding);
                    continue;
                }
                merged.insert(key, plan.insertions.len());
            }

            plan.insertions.push(ConnectModuleInsertion {
                rule_index,
                instance: insertion_instance_name(rule, segment, &binding, &bottom_discipline),
                connect_module: rule.connect_module.clone(),
                mode: rule.mode,
                context: upper,
                continuous: continuous.into(),
                continuous_port: rule.continuous.name.clone(),
                discrete: discrete.into(),
                discrete_port: rule.discrete.name.clone(),
                direction: required,
                bindings: vec![binding],
                parameters: rule.parameters.clone(),
            });
        }
    }

    plan.warnings = resolved.warnings.clone();
    Ok(plan)
}

/// Section 7.8.5's naming scheme. The separator is a double underscore.
fn insertion_instance_name(
    rule: &InsertionRule,
    segment: &NetSegment,
    binding: &ConnectModuleBinding,
    bottom_discipline: &str,
) -> String {
    match rule.mode {
        ConnectMode::Merged => format!(
            "{}__{}__{}",
            segment.name, rule.connect_module, bottom_discipline
        ),
        ConnectMode::Split => {
            format!("{}__{}__{}", segment.name, binding.instance, binding.port)
        }
    }
}

/// Which of Table 7-2's kinds a mixed port needs.
///
/// Section 7.6's two unidirectional examples turn on which side *drives*: an
/// `input` port is driven by its upper connection, an `output` port by its
/// lower one. The connect module reads the driving side, so its `input` port
/// carries that side's discipline.
fn required_direction(direction: PortDirection, upper_domain: Domain) -> ConnectDirection {
    let driver_is_upper = match direction {
        PortDirection::Input => true,
        PortDirection::Output => false,
        PortDirection::Inout => return ConnectDirection::Bidirectional,
    };
    let driver_domain = if driver_is_upper {
        upper_domain
    } else {
        match upper_domain {
            Domain::Continuous => Domain::Discrete,
            Domain::Discrete => Domain::Continuous,
        }
    };
    match driver_domain {
        Domain::Continuous => ConnectDirection::AnalogToDiscrete,
        Domain::Discrete => ConnectDirection::DiscreteToAnalog,
    }
}

/// Validate every `connectmodule` and `connectrules` block in a file, preserving
/// named configurations and their statement order for subsequent selection.
pub fn build_connect_rule_table(
    source: &SourceFile,
    db: &DisciplineDb,
) -> Result<ConnectRuleTable, ConnectError> {
    let mut modules = BTreeMap::new();
    for item in &source.items {
        if let Item::ConnectModule(module) = item {
            let decl = connect_module_decl(module, db)?;
            if let Some(first) = modules.get(&decl.name) {
                let first: &ConnectModuleDecl = first;
                return Err(ConnectError::DuplicateConnectDeclaration {
                    kind: "connectmodule",
                    name: decl.name,
                    first: first.span,
                    second: decl.span,
                });
            }
            modules.insert(decl.name.clone(), decl);
        }
    }

    // A block may name a shipped module (`connect d2a #(.vsup(1.8));`)
    // without declaring it: the shipped library is visible to every source,
    // and the module the source does not declare takes the shipped
    // declaration. A module the source declares, under any name, is its own.
    let mut implicit = BTreeSet::new();
    for item in &source.items {
        let Item::ConnectRules(block) = item else {
            continue;
        };
        for item in &block.items {
            let ConnectRulesItem::Insertion(insertion) = item else {
                continue;
            };
            if modules.contains_key(&insertion.connect_module) {
                continue;
            }
            let Some(module) = library::shipped_module(&insertion.connect_module) else {
                continue;
            };
            let mut decl = connect_module_decl(&module, db)?;
            // The statement that names it is the only place in this source
            // it can be found.
            decl.span = insertion.span;
            implicit.insert(decl.name.clone());
            modules.insert(decl.name.clone(), decl);
        }
    }

    let mut table = ConnectRuleTable {
        modules,
        implicit,
        ..Default::default()
    };
    for item in &source.items {
        let Item::ConnectRules(block) = item else {
            continue;
        };
        if let Some(first) = table.blocks.iter().find(|first| first.name == block.name) {
            return Err(ConnectError::DuplicateConnectDeclaration {
                kind: "connectrules",
                name: block.name.clone(),
                first: first.span,
                second: block.span,
            });
        }
        let insertion_start = table.insertions.len();
        let resolution_start = table.resolutions.len();
        extend_table(&mut table, block, db)?;
        table.blocks.push(ConnectRuleBlock {
            name: block.name.clone(),
            span: block.span,
            insertions: insertion_start..table.insertions.len(),
            resolutions: resolution_start..table.resolutions.len(),
        });
    }
    Ok(table)
}

fn extend_table(
    table: &mut ConnectRuleTable,
    block: &ConnectRulesDecl,
    db: &DisciplineDb,
) -> Result<(), ConnectError> {
    for item in &block.items {
        match item {
            ConnectRulesItem::Insertion(insertion) => {
                let rule = insertion_rule(table, insertion, db)?;
                table.insertions.push(rule);
            }
            ConnectRulesItem::Resolution(resolution) => {
                table.resolutions.push(resolution_rule(resolution, db)?);
            }
        }
    }
    Ok(())
}

fn resolution_rule(
    resolution: &ConnectResolution,
    db: &DisciplineDb,
) -> Result<ResolutionRule, ConnectError> {
    for name in &resolution.disciplines {
        if db.get_discipline(name).is_none() {
            return Err(ConnectError::UnknownDiscipline {
                name: name.clone(),
                context: "connect … resolveto".into(),
            });
        }
    }
    if let ConnectResolveTarget::Discipline(target) = &resolution.target
        && db.get_discipline(target).is_none()
    {
        return Err(ConnectError::UnknownDiscipline {
            name: target.clone(),
            context: "connect … resolveto".into(),
        });
    }
    Ok(ResolutionRule {
        disciplines: resolution.disciplines.iter().cloned().collect(),
        target: resolution.target.clone(),
        span: resolution.span,
    })
}

fn insertion_rule(
    table: &ConnectRuleTable,
    insertion: &ConnectInsertion,
    db: &DisciplineDb,
) -> Result<InsertionRule, ConnectError> {
    let decl = table
        .modules
        .get(&insertion.connect_module)
        .ok_or_else(|| ConnectError::UnknownConnectModule {
            name: insertion.connect_module.clone(),
            span: insertion.span,
        })?;

    let mut continuous = decl.continuous.clone();
    let mut discrete = decl.discrete.clone();

    if let Some(overrides) = &insertion.port_overrides {
        // Section 7.7.1: "the specified disciplines shall be compatible for
        // both the continuous and discrete disciplines of the given connect
        // module". Which override is which side is settled by the override's
        // own domain, not by its position, because Syntax 7-6 fixes no order.
        let mut sides = [&overrides.first, &overrides.second];
        let domains = sides.map(|side| discipline_domain(db, &side.discipline));
        for (side, domain) in sides.iter().zip(domains) {
            if domain.is_none() {
                return Err(ConnectError::UnknownDiscipline {
                    name: side.discipline.clone(),
                    context: insertion.connect_module.clone(),
                });
            }
        }
        if domains[0] == domains[1] {
            // Section 7.8: "When two disciplines are specified in a connect
            // statement, one shall be discrete and the other continuous."
            return Err(ConnectError::RuleDomains {
                module: insertion.connect_module.clone(),
                span: insertion.span,
            });
        }
        if domains[0] == Some(Domain::Discrete) {
            sides.swap(0, 1);
        }
        for (side, declared) in sides.iter().zip([&decl.continuous, &decl.discrete]) {
            if !disciplines_compatible(db, &side.discipline, &declared.discipline) {
                return Err(ConnectError::OverrideIncompatible {
                    module: insertion.connect_module.clone(),
                    declared: declared.discipline.clone(),
                    specified: side.discipline.clone(),
                    span: side.span,
                });
            }
        }
        continuous.discipline = sides[0].discipline.clone();
        discrete.discipline = sides[1].discipline.clone();
        if let (Some(first), Some(second)) = (sides[0].direction, sides[1].direction) {
            continuous.direction = first;
            discrete.direction = second;
        }
    }

    // With no directed override the declaration's own kind stands, already
    // validated against Table 7-2 when the module was read. An override that
    // named directions has to be checked again, because section 7.7.1 lets it
    // pick any pair and only Table 7-2's three are admissible.
    let direction = if insertion
        .port_overrides
        .as_ref()
        .is_some_and(|overrides| overrides.first.direction.is_some())
    {
        ConnectDirection::from_ports(continuous.direction, discrete.direction).ok_or_else(|| {
            ConnectError::ConnectModuleDirections {
                module: insertion.connect_module.clone(),
                span: insertion.span,
            }
        })?
    } else {
        decl.direction
    };

    // Resolve once, before comparing configurations or binding deck nets.
    let mut parameters = insertion.parameters.clone();
    let mut bound = HashMap::new();
    for parameter in &mut parameters {
        let Some(name) = &mut parameter.name else {
            continue;
        };
        let Some(port) = decl.supply_port(name, parameter.span)? else {
            continue;
        };
        if let Some(first) = bound.insert(&port.name, parameter.span) {
            return Err(ConnectError::DuplicateConnectDeclaration {
                kind: "supply port binding",
                name: format!("{}.{}", decl.name, port.name).into(),
                first,
                second: parameter.span,
            });
        }
        *name = port.name.clone();
        if supply_port_value(&parameter.value).is_none() {
            return Err(ConnectError::SupplyPortValue {
                module: insertion.connect_module.clone(),
                port: port.name.clone(),
                span: parameter.span,
            });
        }
    }

    Ok(InsertionRule {
        connect_module: insertion.connect_module.clone(),
        // Section 7.8.3: "The default is merged."
        mode: insertion.mode.unwrap_or(ConnectMode::Merged),
        parameters,
        continuous,
        discrete,
        supplies: decl.supplies.clone(),
        direction,
        span: insertion.span,
    })
}

impl ConnectModuleDecl {
    fn supply_port(
        &self,
        name: &str,
        span: Span,
    ) -> Result<Option<&ConnectModulePort>, ConnectError> {
        if self.supplies.is_empty() {
            return Ok(None);
        }
        if let Some(exact) = self.supplies.iter().find(|port| port.name == name) {
            return Ok(Some(exact));
        }
        if self
            .parameter_names
            .iter()
            .any(|parameter| parameter == name)
        {
            return Ok(None);
        }
        // Older decks also use SPICE casing for a unique supply formal.
        let mut matching = self
            .supplies
            .iter()
            .filter(|port| port.name.eq_ignore_ascii_case(name));
        let Some(first) = matching.next() else {
            return Ok(None);
        };
        if matching.next().is_some()
            || self
                .parameter_names
                .iter()
                .any(|parameter| parameter.eq_ignore_ascii_case(name))
        {
            return Err(ConnectError::AmbiguousSupplyPort {
                module: self.name.clone(),
                port: name.into(),
                span,
            });
        }
        Ok(Some(first))
    }
}

/// Reduce a `connectmodule` declaration to the two ports section 7.6 reads.
fn connect_module_decl(
    module: &Module,
    db: &DisciplineDb,
) -> Result<ConnectModuleDecl, ConnectError> {
    let mut ports: Vec<ConnectModulePort> = Vec::new();
    // Untyped ground declarations qualify the net without replacing its
    // discipline. Conflicting explicit declarations are rejected by semantics.
    let net_disciplines: HashMap<&str, &str> = module
        .nets
        .iter()
        .filter_map(|net| {
            net.discipline
                .as_deref()
                .map(|discipline| (net, discipline))
        })
        .flat_map(|(net, discipline)| {
            net.names
                .iter()
                .map(move |name| (name.as_str(), discipline))
        })
        .collect();

    for declaration in &module.port_declarations {
        for name in &declaration.names {
            let discipline = net_disciplines
                .get(name.as_str())
                .copied()
                .or(declaration.discipline.as_deref())
                .ok_or_else(|| ConnectError::ConnectModulePortDiscipline {
                    module: module.name.clone(),
                    port: name.clone(),
                    span: declaration.span,
                })?;
            let real =
                matches!(
                    declaration.net_type,
                    Some(crate::ast::PortNetType::Wreal(_) | crate::ast::PortNetType::Real)
                ) || module.digital_nets.iter().any(|net| {
                    net.kind.is_real() && net.items.iter().any(|item| item.name == *name)
                }) || module.variables.iter().any(|variable| {
                    variable.var_type == crate::ast::VarType::Real
                        && variable.items.iter().any(|item| item.name == *name)
                });
            ports.push(ConnectModulePort {
                value_kind: (discipline_domain(db, discipline) == Some(Domain::Discrete))
                    .then_some(if real {
                        ConnectValueKind::Real
                    } else {
                        ConnectValueKind::FourState
                    }),
                name: name.clone(),
                discipline: discipline.into(),
                direction: declaration.direction,
                inherited_property: inherited_attribute(
                    module,
                    declaration,
                    name,
                    "inh_conn_prop_name",
                )
                .map(|value| value.into()),
                inherited_default: inherited_attribute(
                    module,
                    declaration,
                    name,
                    "inh_conn_def_value",
                )
                .map(inherited_net_name),
            });
        }
    }
    // "First" is read from the port list, whatever order the declarations
    // are written in.
    ports.sort_by_key(|port| {
        module
            .ports
            .iter()
            .position(|header| header.name == port.name)
            .unwrap_or(usize::MAX)
    });

    if ports.len() < 2 {
        return Err(ConnectError::ConnectModulePortCount {
            module: module.name.clone(),
            found: ports.len(),
            span: module.span,
        });
    }

    let mut domains = Vec::with_capacity(ports.len());
    for port in &ports {
        domains.push(discipline_domain(db, &port.discipline).ok_or_else(|| {
            ConnectError::UnknownDiscipline {
                name: port.discipline.clone(),
                context: module.name.clone(),
            }
        })?);
    }
    let domains_refusal = || ConnectError::ConnectModuleDomains {
        module: module.name.clone(),
        span: module.span,
    };
    let mut discrete_ports = (0..ports.len()).filter(|&index| domains[index] == Domain::Discrete);
    let discrete = ports[discrete_ports.next().ok_or_else(domains_refusal)?].clone();
    if let Some(second) = discrete_ports.next() {
        // Two discrete ports and nothing else is section 7.6's refusal; a
        // further discrete port beside a conversion pair is a supply that
        // cannot be one.
        if ports.len() == 2 {
            return Err(domains_refusal());
        }
        return Err(ConnectError::ConnectModuleSupplyPort {
            module: module.name.clone(),
            port: ports[second].name.clone(),
            kind: if ports[second].value_kind == Some(ConnectValueKind::Real) {
                "a real-valued port"
            } else {
                "a discrete port"
            },
            span: module.span,
        });
    }

    // Section 7.6's conversion pair is the discrete port and the first
    // continuous port whose direction completes one of Table 7-2's rows. A
    // port marked with `inh_conn_prop_name` is a supply wherever it stands.
    let conversion = (0..ports.len()).find(|&index| {
        domains[index] == Domain::Continuous
            && ports[index].inherited_property.is_none()
            && ConnectDirection::from_ports(ports[index].direction, discrete.direction).is_some()
    });
    let Some(conversion) = conversion else {
        if domains.iter().all(|domain| *domain == Domain::Discrete) {
            return Err(domains_refusal());
        }
        return Err(ConnectError::ConnectModuleDirections {
            module: module.name.clone(),
            span: module.span,
        });
    };
    let continuous = ports[conversion].clone();
    let direction = ConnectDirection::from_ports(continuous.direction, discrete.direction)
        .expect("the conversion port completes a Table 7-2 row");

    let mut supplies = Vec::new();
    for (index, port) in ports.iter().enumerate() {
        if index == conversion || domains[index] == Domain::Discrete {
            continue;
        }
        if port.direction == PortDirection::Output {
            return Err(ConnectError::ConnectModuleSupplyPort {
                module: module.name.clone(),
                port: port.name.clone(),
                kind: "an output",
                span: module.span,
            });
        }
        supplies.push(port.clone());
    }

    Ok(ConnectModuleDecl {
        name: module.name.clone(),
        parameter_names: module
            .parameters
            .iter()
            .map(|p| p.name.clone())
            .chain(module.aliasparams.iter().map(|p| p.alias.clone()))
            .collect(),
        continuous,
        discrete,
        supplies,
        direction,
        span: module.span,
    })
}

/// The text of the attribute `name` on port `port`'s port declaration or on
/// a net declaration of it.
fn inherited_attribute<'a>(
    module: &'a Module,
    declaration: &'a crate::ast::PortDeclaration,
    port: &str,
    name: &str,
) -> Option<&'a str> {
    declaration
        .attributes
        .iter()
        .chain(
            module
                .nets
                .iter()
                .filter(|net| net.names.iter().any(|declared| declared == port))
                .flat_map(|net| net.attributes.iter()),
        )
        .find(|attribute| attribute.name == name)
        .and_then(crate::ast::Attribute::text_value)
}

/// Everything clause 7's machinery refuses, each naming what it refused.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ConnectError {
    #[error("unknown connectrules '{name}'; available configurations: {available:?}")]
    UnknownConnectRules {
        name: SmolStr,
        available: Vec<SmolStr>,
    },

    /// Located at `second`; a caller with a source map names where `first`
    /// was written, since the message itself carries no offsets.
    #[error("{kind} '{name}' is declared more than once")]
    DuplicateConnectDeclaration {
        kind: &'static str,
        name: SmolStr,
        first: Span,
        second: Span,
    },

    #[error(
        "connect statement names '{name}', which is not a declared connectmodule \
         (Verilog-AMS LRM 2.4 section 7.7.1)"
    )]
    UnknownConnectModule { name: SmolStr, span: Span },

    #[error(
        "connectmodule '{module}' declares {found} ports; Verilog-AMS LRM 2.4 section 7.6 \
         bridges one continuous and one discrete port"
    )]
    ConnectModulePortCount {
        module: SmolStr,
        found: usize,
        span: Span,
    },

    #[error(
        "connectmodule '{module}' declares port '{port}' beside the two ports it converts \
         between, as {kind}; a further port is a supply, an `inout` or `input` electrical port \
         bound to the net that powers the boundary"
    )]
    ConnectModuleSupplyPort {
        module: SmolStr,
        port: SmolStr,
        kind: &'static str,
        span: Span,
    },

    #[error(
        "the connect statement for '{module}' binds supply port '{port}' to a value that names \
         no net; give the name of a deck net, or 0 for ground"
    )]
    SupplyPortValue {
        module: SmolStr,
        port: SmolStr,
        span: Span,
    },

    #[error("ambiguous supply port '{port}' on connect module '{module}', use its exact spelling")]
    AmbiguousSupplyPort {
        module: SmolStr,
        port: SmolStr,
        span: Span,
    },

    #[error(
        "connectmodule '{module}' port '{port}' has no discipline; Verilog-AMS LRM 2.4 \
         section 7.6 selects a connect module by its port disciplines"
    )]
    ConnectModulePortDiscipline {
        module: SmolStr,
        port: SmolStr,
        span: Span,
    },

    #[error(
        "connectmodule '{module}' does not bridge one continuous and one discrete discipline \
         (Verilog-AMS LRM 2.4 section 7.8)"
    )]
    ConnectModuleDomains { module: SmolStr, span: Span },

    #[error(
        "connectmodule '{module}' port directions are not one of Verilog-AMS LRM 2.4 \
         Table 7-2's three combinations: continuous input with discrete output, \
         continuous output with discrete input, or both inout"
    )]
    ConnectModuleDirections { module: SmolStr, span: Span },

    #[error("undefined discipline '{name}' in {context}")]
    UnknownDiscipline { name: SmolStr, context: SmolStr },

    #[error(
        "connect statement for '{module}' overrides discipline '{declared}' with '{specified}', \
         which is not compatible with it (Verilog-AMS LRM 2.4 section 7.7.1)"
    )]
    OverrideIncompatible {
        module: SmolStr,
        declared: SmolStr,
        specified: SmolStr,
        span: Span,
    },

    #[error(
        "connect statement for '{module}' names two disciplines of the same domain; \
         Verilog-AMS LRM 2.4 section 7.8 requires one discrete and one continuous"
    )]
    RuleDomains { module: SmolStr, span: Span },

    #[error(
        "net '{net}' connects discipline '{continuous}' to discipline '{discrete}' and no \
         connect statement applies to that {} pair (Verilog-AMS LRM 2.4 section 7.8.4)",
        direction.label()
    )]
    NoConnectRule {
        net: SmolStr,
        continuous: SmolStr,
        discrete: SmolStr,
        direction: ConnectDirection,
    },

    #[error(
        "disciplines '{continuous}' and '{discrete}' match both connect module '{first}' and \
         '{second}'; Verilog-AMS LRM 2.4 section 7.8.4 requires one and only one"
    )]
    AmbiguousConnectRule {
        continuous: SmolStr,
        discrete: SmolStr,
        direction: ConnectDirection,
        first: SmolStr,
        second: SmolStr,
    },

    #[error(
        "net '{net}' requires incompatible directions, parameters or supplies on a single merged \
         '{module}' instance. Use one bidirectional configuration or split the connections"
    )]
    ConflictingMergedRules { net: SmolStr, module: SmolStr },

    #[error(
        "net '{net}' connects incompatible disciplines '{left}' and '{right}' (Verilog-AMS 2023 section 3.11)"
    )]
    IncompatibleNetDisciplines {
        net: SmolStr,
        left: SmolStr,
        right: SmolStr,
    },

    #[error(
        "net '{net}' carries disciplines {disciplines:?}, which a `resolveto exclude` statement \
         declares incompatible (Verilog-AMS LRM 2.4 section 7.7.2)"
    )]
    ExcludedDisciplines {
        net: SmolStr,
        disciplines: Vec<SmolStr>,
    },

    #[error(
        "net '{net}' has no resolved discipline and connects segments of different domains \
         (Verilog-AMS LRM 2.4 Annex F.2.1 step 4b)"
    )]
    UnresolvedDiscipline { net: SmolStr },

    #[error(
        "the connect statement for '{module}' passes a parameter positionally; \
         Verilog-AMS LRM 2.4 section 7.7.3 parameter values are bound to a connect \
         module's parameters by name"
    )]
    PositionalConnectParameter { module: SmolStr, span: Span },

    #[error(
        "the connect statement for '{module}' gives parameter '{parameter}' a value that is \
         not a numeric literal; a Verilog-AMS LRM 2.4 section 7.7.3 parameter is written \
         where no design scope exists to evaluate an expression against"
    )]
    NonLiteralConnectParameter {
        module: SmolStr,
        parameter: SmolStr,
        span: Span,
    },

    #[error("net segment {index} is not part of the signal")]
    UnknownSegment { index: usize },

    #[error("the signal's port hierarchy contains a cycle")]
    CyclicSignal,
}

impl ConnectError {
    /// The one construct this refusal blames, when it has one: the `connect`
    /// statement, the `connectmodule`, or the later of two declarations.
    pub fn span(&self) -> Option<Span> {
        match self {
            Self::DuplicateConnectDeclaration { second: span, .. }
            | Self::UnknownConnectModule { span, .. }
            | Self::ConnectModulePortCount { span, .. }
            | Self::ConnectModuleSupplyPort { span, .. }
            | Self::SupplyPortValue { span, .. }
            | Self::AmbiguousSupplyPort { span, .. }
            | Self::ConnectModulePortDiscipline { span, .. }
            | Self::ConnectModuleDomains { span, .. }
            | Self::ConnectModuleDirections { span, .. }
            | Self::OverrideIncompatible { span, .. }
            | Self::RuleDomains { span, .. }
            | Self::PositionalConnectParameter { span, .. }
            | Self::NonLiteralConnectParameter { span, .. } => Some(*span),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
