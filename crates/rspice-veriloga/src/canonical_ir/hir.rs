//! HIR: the first canonical level, still shaped like the source module.
//!
//! [`HirModel::from_analyzed_module`] takes the semantic analyzer's output and
//! assigns stable ids to every port, node, branch, parameter, variable, array,
//! and contribution.
//!
//! The module body arrives in two forms. [`HirModel::body`] is the analog block
//! as written: `if`/`case`/loops are nested [`HirRegion`]s, so a construct can
//! still be reported — and compiled — against the shape the author wrote.
//! [`HirModel::statements`] is the same block with conditionals already folded
//! into `guard ? value : previous`; it is what the backends being replaced read,
//! and it goes away with the last of them. See
//! `design/VERILOGA_BACKEND_PLAN.md`.

use serde::{Deserialize, Serialize};
use smol_str::SmolStr;
use std::collections::{HashMap, HashSet};

use crate::ast::{
    AccessKind, AnalogOperator, ArrayLiteralElement, BinaryOp, BranchAccess, Expression,
    LimiterArgument, NoiseSource, PortDirection, UnaryOp,
};
use crate::disciplines::Domain;
use crate::numeric_literal::parse_integer_literal;
use crate::semantic::{
    AnalogSiteGuard, AnalogSiteId, AnalyzedModule, AnalyzedRegion, AnalyzedStatement,
    ParameterScope, VectorBounds,
};
use crate::types::{ParameterRange, ValueType};

use super::{
    ArrayId, BranchId, CANONICAL_IR_SCHEMA_VERSION, CanonicalMetadata, CompilerPhase,
    ContributionId, ExprId, IrDiagnostic, IrValidationResult, ModuleId, NodeId, ParamId, PortId,
    SourceSpanRef, VariableId,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CanonicalValueType {
    Real,
    Integer,
    String,
    Boolean,
    NatureAccess,
    Void,
    Unknown,
    Error,
}

impl From<ValueType> for CanonicalValueType {
    fn from(value: ValueType) -> Self {
        match value {
            ValueType::Real => Self::Real,
            ValueType::Integer => Self::Integer,
            ValueType::String => Self::String,
            ValueType::Boolean => Self::Boolean,
            ValueType::NatureAccess => Self::NatureAccess,
            ValueType::Void => Self::Void,
            ValueType::Unknown => Self::Unknown,
            ValueType::Error => Self::Error,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HirParamRange {
    /// Declared literal bounds. `inf` in a bound is the *absence* of a bound,
    /// not an infinity, but a bound literal too large for a `f64` parses to
    /// one, so both encode through [`crate::json_float`]: written as `null` an
    /// infinite bound reads back as `None`, deleting it rather than refusing.
    #[serde(with = "crate::json_float::option")]
    pub min: Option<f64>,
    #[serde(with = "crate::json_float::option")]
    pub max: Option<f64>,
    #[serde(default)]
    pub min_parameter: Option<SmolStr>,
    #[serde(default)]
    pub max_parameter: Option<SmolStr>,
    #[serde(default)]
    pub min_expression: Option<HirExprRef>,
    #[serde(default)]
    pub max_expression: Option<HirExprRef>,
    pub min_exclusive: bool,
    pub max_exclusive: bool,
    /// Literal excluded values. Filled by the same constant fold as `min` and
    /// `max` (`SemanticAnalyzer::parse_range`), but with none of a bound's
    /// `inf`-is-an-absence rule: `exclude` takes a plain expression, so
    /// `exclude inf` folds to an infinity and lands here. Encodes through
    /// [`crate::json_float`].
    #[serde(with = "crate::json_float::vec")]
    pub exclude: Vec<f64>,
    #[serde(default)]
    pub exclude_parameters: Vec<SmolStr>,
    #[serde(default)]
    pub exclude_expressions: Vec<HirExprRef>,
    /// The complete set for a union or any interval exclusion.
    #[serde(default)]
    pub intervals: Vec<crate::types::NumericInterval<HirExprRef>>,
    /// Source labels for the dependent endpoints in declaration order.
    #[serde(default)]
    pub interval_texts: Vec<SmolStr>,
    /// How [`Self::min_expression`] reads in the preprocessed source. Only
    /// for presentation: the expression is what gets evaluated.
    #[serde(default)]
    pub min_text: Option<SmolStr>,
    /// How [`Self::max_expression`] reads in the preprocessed source.
    #[serde(default)]
    pub max_text: Option<SmolStr>,
    /// How each of [`Self::exclude_expressions`] reads in the preprocessed
    /// source, in the same order.
    #[serde(default)]
    pub exclude_texts: Vec<SmolStr>,
}

impl HirParamRange {
    pub fn from_range(range: &ParameterRange) -> Self {
        Self {
            min: range.min,
            max: range.max,
            min_parameter: range.min_parameter.clone(),
            max_parameter: range.max_parameter.clone(),
            min_expression: None,
            max_expression: None,
            min_exclusive: range.min_exclusive,
            max_exclusive: range.max_exclusive,
            exclude: range.exclude.clone(),
            exclude_parameters: range.exclude_parameters.clone(),
            exclude_expressions: Vec::new(),
            intervals: Vec::new(),
            interval_texts: Vec::new(),
            min_text: None,
            max_text: None,
            exclude_texts: Vec::new(),
        }
    }

    /// Fill the presentation text of every expression-valued bound and
    /// exclusion from the source its spans index.
    fn record_source_text(&mut self, source: &str) {
        let text = |expression: &HirExprRef| {
            let span = expression.span;
            let text = usize::try_from(span.start)
                .ok()
                .zip(usize::try_from(span.end).ok())
                .and_then(|(start, end)| source.get(start..end))
                .map(str::trim)
                .filter(|text| !text.is_empty());
            // A span that does not index this source still names a bound
            // that depends on other parameters; say what kind it is.
            SmolStr::from(text.unwrap_or(expression.kind.as_str()))
        };
        self.min_text = self.min_expression.as_ref().map(text);
        self.max_text = self.max_expression.as_ref().map(text);
        self.exclude_texts = self.exclude_expressions.iter().map(text).collect();
        self.interval_texts = self
            .intervals
            .iter()
            .flat_map(|i| i.expressions())
            .map(text)
            .collect();
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HirExprRef {
    pub id: ExprId,
    pub kind: SmolStr,
    pub span: SourceSpanRef,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HirExpression {
    pub id: ExprId,
    pub kind: HirExprKind,
    pub span: SourceSpanRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HirAnalogOperator {
    Limit {
        proposed: ExprId,
        candidate: ExprId,
        type_metadata: Option<ExprId>,
        selector: SmolStr,
    },
    LimiterArgument {
        argument: HirLimiterArgument,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HirLimiterArgument {
    Proposed,
    Previous,
}

impl From<LimiterArgument> for HirLimiterArgument {
    fn from(value: LimiterArgument) -> Self {
        match value {
            LimiterArgument::Proposed => Self::Proposed,
            LimiterArgument::Previous => Self::Previous,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum HirExprKind {
    /// An explicitly omitted positional argument (`,,`). Only operators whose
    /// LRM grammar assigns meaning to a null argument may retain this node.
    NullArgument,
    Number {
        /// Non-finite when the literal is the `inf` constant or the `+inf`
        /// sentinel `$bound_step` resets its task variable to, so it encodes
        /// through [`crate::json_float`].
        #[serde(with = "crate::json_float")]
        value: f64,
        raw: SmolStr,
    },
    StringLiteral {
        value: SmolStr,
    },
    Identifier {
        name: SmolStr,
    },
    SystemFunction {
        name: SmolStr,
        args: Vec<ExprId>,
    },
    Binary {
        op: SmolStr,
        left: ExprId,
        right: ExprId,
    },
    Unary {
        op: SmolStr,
        operand: ExprId,
    },
    ArrayIndex {
        operand: ExprId,
        lower: i64,
        len: u32,
    },
    Conditional {
        condition: ExprId,
        then_expr: ExprId,
        else_expr: ExprId,
    },
    Call {
        name: SmolStr,
        args: Vec<ExprId>,
    },
    BranchAccess {
        access: SmolStr,
        kind: AccessKind,
        pos: SmolStr,
        neg: Option<SmolStr>,
    },
    NamedBranchAccess {
        access: SmolStr,
        kind: AccessKind,
        name: SmolStr,
    },
    ArrayAccess {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        packed: Option<HirPackedArrayIndex>,
        array: SmolStr,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        discrete_validity: Option<SmolStr>,
        index: ExprId,
    },
    ArrayLiteral {
        elements: Vec<ExprId>,
        #[serde(default)]
        assignment_pattern: bool,
    },
    AnalogOperator {
        op: HirAnalogOperator,
    },
    NoiseSource {
        /// Dense structural identity assigned while lowering the source-order
        /// analog body. Labels do not define process correlation.
        #[serde(default)]
        process_id: u32,
        source: SmolStr,
        operands: Vec<ExprId>,
        name: Option<SmolStr>,
    },
}

/// One scalar terminal. A vector port contributes one of these per lane,
/// most significant first; [`HirFormalPort`] records how they group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HirPort {
    pub id: PortId,
    pub name: SmolStr,
    pub direction: PortDirection,
    pub discipline: SmolStr,
    /// Per-declaration override of the module's discrete default, kept
    /// separate from a declaration for interconnect resolution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qualified_discipline: Option<SmolStr>,
    pub nature_potential: Option<SmolStr>,
    pub nature_flow: Option<SmolStr>,
    /// The net the converter on this discrete port takes its supply from,
    /// as the port's `supplySensitivity` attribute names it. The engine
    /// resolves it in the instance's scope and binds the converter to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supply_sensitivity: Option<SmolStr>,
    /// The net the port's `groundSensitivity` attribute names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ground_sensitivity: Option<SmolStr>,
    /// Declared `input`, driven inside the module, and coerced to the
    /// `inout` that `direction` says (IEEE 1364-2005 section 12.3.8). A
    /// circuit node converts no such port.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub coerced_from_input: bool,
    /// The units of the port's potential where its discipline's potential
    /// nature is not a voltage (`K` on a thermal port); `None` is volts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub potential_units: Option<SmolStr>,
    /// The units of the port's flow where its discipline's flow nature is not
    /// a current (`W` on a thermal port); `None` is amperes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow_units: Option<SmolStr>,
}

/// One port of the module header as declared, before vector expansion.
///
/// Direction and discipline belong to every lane alike and are read from
/// [`HirModel::ports`]; validation requires the lanes to agree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HirFormalPort {
    pub name: SmolStr,
    /// Domain of the port's discipline.
    pub domain: Domain,
    /// Declared `[msb:lsb]`, exactly as written (`[0:7]` stays ascending);
    /// `None` for a scalar.
    pub range: Option<VectorBounds>,
    /// The terminals this port binds, most significant first. A discrete
    /// vector is a single terminal carrying the whole signal.
    pub lanes: Vec<PortId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HirParameter {
    #[serde(default)]
    pub instance_string: Option<Box<crate::types::InstanceString>>,
    pub id: ParamId,
    pub name: SmolStr,
    #[serde(default = "default_true")]
    pub is_public: bool,
    pub scope: ParameterScope,
    #[serde(default)]
    pub also_model: bool,
    pub value_type: CanonicalValueType,
    /// Ordered unpacked declaration dimensions. Empty means scalar. Bounds
    /// remain expressions because an earlier scalar parameter override may
    /// change an array's shape during instance elaboration.
    #[serde(default)]
    pub dimensions: Vec<HirParameterDimension>,
    /// Folded literal default. `parameter real x = inf;` names the Verilog-AMS
    /// infinity, so this can be non-finite and encodes through
    /// [`crate::json_float`] — `null` here would delete the default silently.
    #[serde(with = "crate::json_float::option")]
    pub default: Option<f64>,
    #[serde(default, with = "crate::json_float::option")]
    pub elaboration_value: Option<f64>,
    #[serde(default)]
    pub elaboration_given: Option<bool>,
    pub default_expr: Option<HirExprRef>,
    pub range: Option<HirParamRange>,
    pub aliases: Vec<SmolStr>,
    /// The declaration's `units` attribute.
    #[serde(default)]
    pub units: Option<SmolStr>,
    /// The declaration's `desc` attribute.
    #[serde(default)]
    pub description: Option<SmolStr>,
    /// The default as the source spells it, when it is a literal: a number
    /// with its scale factor, or an array of them. Presentation only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_text: Option<SmolStr>,
}

/// The value of a declaration whose default is a literal: what follows its
/// `=`, ahead of any `from` or `exclude`. A literal holds no identifier, so a
/// word starting with either can only be that clause.
fn literal_default_text(declaration: &str) -> String {
    let value = declaration
        .split_once('=')
        .map_or(declaration, |(_, value)| value);
    value
        .split_whitespace()
        .take_while(|word| !word.starts_with("from") && !word.starts_with("exclude"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether `text` is the expression as a literal spells it: a number, signed
/// or not, or an array of them. A default the compiler folded, `2 * 50k`,
/// holds a number that no longer matches what was written.
fn spells_literal(expressions: &[HirExpression], id: ExprId, text: &str) -> bool {
    let text = text.trim();
    match expressions
        .get(usize::from(id))
        .map(|expression| &expression.kind)
    {
        Some(HirExprKind::Number { raw, .. }) => raw.as_str() == text,
        Some(HirExprKind::Unary { operand, .. }) => text
            .strip_prefix(['-', '+'])
            .is_some_and(|rest| spells_literal(expressions, *operand, rest)),
        Some(HirExprKind::ArrayLiteral { elements, .. }) => text
            .strip_prefix('\'')
            .unwrap_or(text)
            .strip_prefix('{')
            .and_then(|rest| rest.strip_suffix('}'))
            .is_some_and(|inner| {
                let written = inner.split(',').collect::<Vec<_>>();
                written.len() == elements.len()
                    && elements
                        .iter()
                        .zip(written)
                        .all(|(element, text)| spells_literal(expressions, *element, text))
            }),
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HirParameterDimension {
    /// Declared left bound; direction is intentionally not normalized.
    pub left: HirExprRef,
    /// Declared right bound; direction is intentionally not normalized.
    pub right: HirExprRef,
    pub span: SourceSpanRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HirVariable {
    pub id: VariableId,
    pub name: SmolStr,
    pub value_type: CanonicalValueType,
    pub is_state: bool,
    /// Reads may consume the immutable entry input before the current write.
    pub retains_input: bool,
    /// Present when the module reports this variable at an operating point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<HirOutputVariable>,
}

/// A module-scope variable the source describes with `desc` and `units`
/// attributes: an operating-point output of every instance, read by name
/// (`@x1[gm]`) and listed beside the instance's terminal currents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HirOutputVariable {
    /// The `units` attribute, empty when the source gives none.
    pub units: SmolStr,
    /// The `desc` attribute, empty when the source gives none.
    pub description: SmolStr,
    /// How an instance's multiplicity scales the reported value.
    pub scaling: HirOutputScaling,
    /// The declaring instance is a child. Its flattened storage has no
    /// source name a deck can request as an output of the enclosing model.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub flattened: bool,
}

/// The `multiplicity` attribute of an operating-point output: whether an
/// instance with multiplicity `m` reports `m` times the module's value, a
/// `1/m` share of it, or the value itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HirOutputScaling {
    #[default]
    Unscaled,
    Multiply,
    Divide,
}

impl HirOutputVariable {
    /// The output a declaration's attributes describe, if any: a variable is
    /// an output when it carries `desc` (or `info`) or `units`.
    pub(crate) fn from_attributes(attributes: &[crate::ast::Attribute]) -> Option<Self> {
        let text = |names: &[&str]| {
            attributes.iter().rev().find_map(|attribute| {
                names
                    .iter()
                    .any(|name| attribute.name.as_str() == *name)
                    .then(|| match &attribute.value {
                        Some(crate::ast::Expression::StringLit(text)) => Some(text.value.clone()),
                        _ => None,
                    })
                    .flatten()
            })
        };
        let description = text(&["desc", "info"]);
        let units = text(&["units", "unit"]);
        if description.is_none() && units.is_none() {
            return None;
        }
        let scaling = match text(&["multiplicity"]).as_deref() {
            Some(text) if text.eq_ignore_ascii_case("multiply") => HirOutputScaling::Multiply,
            Some(text) if text.eq_ignore_ascii_case("divide") => HirOutputScaling::Divide,
            _ => HirOutputScaling::Unscaled,
        };
        Some(Self {
            units: units.unwrap_or_default(),
            description: description.unwrap_or_default(),
            scaling,
            flattened: false,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HirArray {
    pub id: ArrayId,
    pub name: SmolStr,
    pub base: VariableId,
    pub lower: i64,
    pub len: u32,
    /// Authored axes for multidimensional storage; empty retains the 1D layout.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dimensions: Vec<(i64, i64)>,
}

impl HirArray {
    pub(crate) fn layout(&self) -> Option<crate::array_index::UnpackedArrayLayout> {
        let bounds = if self.dimensions.is_empty() {
            vec![(
                self.lower,
                self.lower
                    .checked_add(i64::from(self.len).checked_sub(1)?)?,
            )]
        } else {
            if self.dimensions.len() < 2 || self.lower != 0 {
                return None;
            }
            self.dimensions.clone()
        };
        // Numeric parameter arrays and packed projection banks can exceed
        // the smaller source-variable admission limit.
        let limit = crate::semantic::max_array_elements();
        let layout = crate::array_index::UnpackedArrayLayout::new(&bounds, limit).ok()?;
        (layout.len() == self.len as usize).then_some(layout)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HirBranch {
    pub id: BranchId,
    pub name: SmolStr,
    pub pos_node: SmolStr,
    pub neg_node: SmolStr,
    pub discipline: SmolStr,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HirInternalNode {
    /// Explicit tolerance for a coupled Laplace dynamic output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub laplace_abstol: Option<f64>,
    /// Private mathematical state rather than an electrical node.
    pub is_state: bool,
    pub id: NodeId,
    pub name: SmolStr,
    pub discipline: SmolStr,
    pub index: u32,
    /// The units of the node's potential where its discipline's potential
    /// nature is not a voltage (`K` on a thermal node); `None` is volts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub potential_units: Option<SmolStr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HirContributionKind {
    Current,
    Potential,
    Indirect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HirContribution {
    pub id: ContributionId,
    pub branch: SmolStr,
    pub declared_branch: Option<SmolStr>,
    pub kind: HirContributionKind,
    pub equation_abstol: Option<HirExprRef>,
    pub expression: HirExprRef,
    pub expr_type: CanonicalValueType,
    pub span: SourceSpanRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HirAssignment {
    pub occurrence_source: Option<crate::analog_occurrences::AnalogOccurrenceSource>,
    pub target: VariableId,
    pub target_name: SmolStr,
    pub index: Option<HirExprRef>,
    pub expr: HirExprRef,
    pub expr_type: CanonicalValueType,
    pub span: SourceSpanRef,
    pub unfiltered_initial_step_guard: Option<SmolStr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HirLoop {
    pub condition: HirExprRef,
    pub body: Vec<HirStatement>,
    pub span: SourceSpanRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HirStatement {
    Assignment(HirAssignment),
    Loop(HirLoop),
    Task(crate::analog_tasks::AnalogTaskCall<HirExprRef, SourceSpanRef>),
    Initialization {
        phase: rspice_veriloga_runtime::AnalogEvaluationPhase,
        body: Vec<HirStatement>,
        span: SourceSpanRef,
    },
}

/// One step of the analog block, with control flow intact.
///
/// The counterpart of [`HirStatement`] for consumers that need the shape rather
/// than the guard-folded flattening. Expressions here are as the source wrote
/// them: an assignment inside a conditional holds its own right-hand side, not
/// `cond ? written : previous`.
///
/// [`HirModel::statements`] and [`HirModel::body`] describe the same module by
/// two routes. The flat list is what the existing backends read; this is what
/// the CFG level consumes, and the flat list goes away with the last of those
/// backends. See `design/VERILOGA_BACKEND_PLAN.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HirRegion {
    Assignment(HirAssignment),
    Contribution(HirContribution),
    Conditional {
        condition: HirExprRef,
        then_body: Vec<HirRegion>,
        else_body: Vec<HirRegion>,
        span: SourceSpanRef,
    },
    Loop {
        condition: HirExprRef,
        body: Vec<HirRegion>,
        span: SourceSpanRef,
    },
    Task(crate::analog_tasks::AnalogTaskCall<HirExprRef, SourceSpanRef>),
    Initialization {
        phase: rspice_veriloga_runtime::AnalogEvaluationPhase,
        body: Vec<HirRegion>,
        span: SourceSpanRef,
    },
}

/// One run of body expression ids and the run of executed ids it names.
///
/// Runs rather than pairs, because a correspondence between two lowerings of
/// one source expression is an *offset*, not a table.
/// [`HirLowerer::lower_expr`] appends children before their parent and mints
/// each id from the arena's length, so lowering a subtree occupies a contiguous
/// block of ids ending at the root. Two lowerings of the same
/// [`crate::ast::Expression`] therefore walk identically and mint identically
/// many ids in identically the same order, which makes the whole subtree's
/// correspondence `executed_start + (body - body_start)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HirCorrespondenceSpan {
    /// First body-copy id in the run.
    pub body_start: u32,
    /// The executed-copy id that `body_start` names.
    pub executed_start: u32,
    /// How many ids the run covers. Never zero.
    pub len: u32,
}

/// Which executed expression each structured-body expression is a second
/// lowering of.
///
/// [`HirModel`] lowers a module twice into one arena: once as the guard-folded
/// `contributions`/`statements` the runtimes execute and checkpoint, and again
/// as the structured `body` the CFG consumes. The two copies share no ids, so a
/// CFG value naming its `ddt` by [`ExprId`] names an expression that
/// [`crate::canonical_ir::state::CanonicalStateLayout`] — which numbers the
/// executed copy, because that is the copy whose records the runtime allocates —
/// has never seen. This is the map across.
///
/// ## Built, not matched
///
/// The analyzer stamps one [`crate::semantic::AnalogSiteId`] on both recordings
/// of every analog-block step at the moment it clones one expression into two
/// ([`crate::semantic::AnalyzedRegion`] and the flat sink), and names the guard
/// shape it is about to fold. Lowering reads that stamp: it knows which executed
/// root a region's expression is the authored half of, walks off the guard
/// wrapper by the recorded shape, and pairs the two subtrees by their lengths.
/// Nothing here compares expression *content* to decide what pairs with what.
///
/// Congruence is nevertheless checked while the span is built — kind
/// discriminants must agree position for position — because one thing can make
/// two lowerings of one expression differ: `HirLowerer`'s array-replication work
/// budget is per module, so a replication expanded in the first copy can be
/// refused in the second. A run that fails congruence is not recorded, and the
/// operator inside it is then simply unmapped, which every consumer must refuse
/// by name rather than guess at.
///
/// ## What is deliberately not covered
///
/// A `case` selector that needs a snapshot has one assignment in both
/// copies. Its arms compare the same temporary in both representations
/// and pair like ordinary conditionals. Pure localparam definitions and `$bound_step`
/// resets exist only in the executed copy and pair with nothing in the body.
/// Module variable initializers have explicit initialization regions in both
/// representations and participate in correspondence like ordinary assignments.
/// An unpaired operator is detectable: [`Self::executed`] returns `None`, and
/// [`crate::canonical_ir::state::CfgStateAllocation`] refuses the model by name.
///
/// A named block's local initializer is *not* in that list. It is a step of the
/// block, so the analyzer records it in the region tree as well as the flat
/// sink, under one site, and it pairs here like any other assignment. It did
/// not always: recording it only into the sink left the CFG with no definition
/// of the local at all, and the read of it fell through to Verilog-AMS
/// zero-initialisation — a wrong number rather than a refusal, which is why the
/// pairing is asserted in `tests/cfg_lowering.rs` rather than assumed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HirExecutedCorrespondence {
    /// Sorted by `body_start` and pairwise disjoint, so a lookup is a binary
    /// search and a builder that overlapped two sites is a detectable bug
    /// rather than a silent last-writer-wins.
    spans: Vec<HirCorrespondenceSpan>,
}

impl HirExecutedCorrespondence {
    /// The executed-copy expression `body` is a second lowering of.
    pub fn executed(&self, body: ExprId) -> Option<ExprId> {
        let body = body.index();
        let index = match self
            .spans
            .binary_search_by_key(&body, |span| span.body_start)
        {
            Ok(index) => index,
            Err(0) => return None,
            Err(index) => index - 1,
        };
        let span = self.spans.get(index)?;
        let offset = body.checked_sub(span.body_start)?;
        if offset >= span.len {
            return None;
        }
        Some(ExprId::from(
            usize::try_from(span.executed_start.checked_add(offset)?).ok()?,
        ))
    }

    /// Every run, in body-id order.
    pub fn spans(&self) -> &[HirCorrespondenceSpan] {
        &self.spans
    }
}

/// Accumulates [`HirExecutedCorrespondence`] runs while the body is lowered.
#[derive(Debug, Default)]
struct CorrespondenceBuilder {
    spans: Vec<HirCorrespondenceSpan>,
}

impl CorrespondenceBuilder {
    /// Pair the body subtree ending at `body_root` with the executed subtree
    /// ending at `executed_root`.
    ///
    /// `body_start` is the arena length captured before the body subtree was
    /// lowered, so the run is `body_start ..= body_root`. The executed run has
    /// the same length by construction and ends at `executed_root`; both are
    /// re-checked against the arena before anything is recorded.
    fn pair(
        &mut self,
        expressions: &[HirExpression],
        body_start: usize,
        body_root: ExprId,
        executed_root: ExprId,
    ) {
        let body_root = body_root.index() as usize;
        let executed_root = executed_root.index() as usize;
        let Some(len) = body_root.checked_sub(body_start).map(|len| len + 1) else {
            return;
        };
        let Some(executed_start) = executed_root.checked_sub(len - 1) else {
            return;
        };
        // The executed copy is lowered first, so it must end before the body
        // copy begins; a run that straddles the two halves is a bug in the
        // caller's unwrapping, not a correspondence.
        if executed_root >= body_start {
            return;
        }
        for offset in 0..len {
            let (Some(body), Some(executed)) = (
                expressions.get(body_start + offset),
                expressions.get(executed_start + offset),
            ) else {
                return;
            };
            if !same_expression_kind(&body.kind, &executed.kind) {
                return;
            }
        }
        let (Ok(body_start), Ok(executed_start), Ok(len)) = (
            u32::try_from(body_start),
            u32::try_from(executed_start),
            u32::try_from(len),
        ) else {
            return;
        };
        self.spans.push(HirCorrespondenceSpan {
            body_start,
            executed_start,
            len,
        });
    }

    fn finish(mut self) -> HirExecutedCorrespondence {
        self.spans.sort_unstable_by_key(|span| span.body_start);
        // Nested regions pair their own subtrees, so an outer run can cover an
        // inner one. Keep the first (outermost) and drop anything it already
        // covers: both answer the same question, and a disjoint list is what
        // makes the lookup a binary search.
        let mut spans: Vec<HirCorrespondenceSpan> = Vec::with_capacity(self.spans.len());
        for span in self.spans {
            if let Some(previous) = spans.last()
                && span.body_start < previous.body_start + previous.len
            {
                continue;
            }
            spans.push(span);
        }
        HirExecutedCorrespondence { spans }
    }
}

/// Whether two lowered expressions are the same construct.
///
/// Discriminant equality plus the operand counts a walk depends on. It is not
/// structural equality — the ids differ, which is the whole point — but it is
/// enough that a positional pairing between the two runs cannot land an
/// operator on something that is not the same operator.
fn same_expression_kind(left: &HirExprKind, right: &HirExprKind) -> bool {
    match (left, right) {
        (HirExprKind::NullArgument, HirExprKind::NullArgument) => true,
        (HirExprKind::Number { value: left, .. }, HirExprKind::Number { value: right, .. }) => {
            left.to_bits() == right.to_bits()
        }
        (
            HirExprKind::StringLiteral { value: left },
            HirExprKind::StringLiteral { value: right },
        ) => left == right,
        (HirExprKind::Identifier { name: left }, HirExprKind::Identifier { name: right }) => {
            left == right
        }
        (
            HirExprKind::BranchAccess {
                access: left_access,
                kind: left_kind,
                pos: left_pos,
                neg: left_neg,
            },
            HirExprKind::BranchAccess {
                access: right_access,
                kind: right_kind,
                pos: right_pos,
                neg: right_neg,
            },
        ) => {
            left_access == right_access
                && left_kind == right_kind
                && left_pos == right_pos
                && left_neg == right_neg
        }
        (
            HirExprKind::NamedBranchAccess {
                access: left_access,
                kind: left_kind,
                name: left_name,
            },
            HirExprKind::NamedBranchAccess {
                access: right_access,
                kind: right_kind,
                name: right_name,
            },
        ) => left_access == right_access && left_kind == right_kind && left_name == right_name,
        (
            HirExprKind::SystemFunction {
                name: left_name,
                args: left_args,
            },
            HirExprKind::SystemFunction {
                name: right_name,
                args: right_args,
            },
        )
        | (
            HirExprKind::Call {
                name: left_name,
                args: left_args,
            },
            HirExprKind::Call {
                name: right_name,
                args: right_args,
            },
        ) => left_name == right_name && left_args.len() == right_args.len(),
        (
            HirExprKind::ArrayLiteral {
                elements: left,
                assignment_pattern: left_pattern,
            },
            HirExprKind::ArrayLiteral {
                elements: right,
                assignment_pattern: right_pattern,
            },
        ) => left.len() == right.len() && left_pattern == right_pattern,
        (
            HirExprKind::NoiseSource {
                source: left_source,
                operands: left_operands,
                ..
            },
            HirExprKind::NoiseSource {
                source: right_source,
                operands: right_operands,
                ..
            },
        ) => left_source == right_source && left_operands.len() == right_operands.len(),
        (
            HirExprKind::ArrayIndex {
                lower: a, len: al, ..
            },
            HirExprKind::ArrayIndex {
                lower: b, len: bl, ..
            },
        ) => a == b && al == bl,
        (HirExprKind::Unary { op: left, .. }, HirExprKind::Unary { op: right, .. }) => {
            left == right
        }
        (
            HirExprKind::ArrayAccess {
                array: left,
                packed: left_packed,
                discrete_validity: left_validity,
                ..
            },
            HirExprKind::ArrayAccess {
                array: right,
                packed: right_packed,
                discrete_validity: right_validity,
                ..
            },
        ) => {
            left == right
                && left_validity == right_validity
                && left_packed.as_ref().map(|p| p.layout) == right_packed.as_ref().map(|p| p.layout)
        }
        (HirExprKind::Binary { op: left, .. }, HirExprKind::Binary { op: right, .. }) => {
            left == right
        }
        (HirExprKind::Conditional { .. }, HirExprKind::Conditional { .. }) => true,
        (HirExprKind::AnalogOperator { op: left }, HirExprKind::AnalogOperator { op: right }) => {
            same_analog_operator(left, right)
        }
        _ => false,
    }
}

/// Whether two analog operators are the same operator.
///
/// Operators compare by discriminant alone; both payload-bearing cases also
/// compare their selector or argument.
fn same_analog_operator(left: &HirAnalogOperator, right: &HirAnalogOperator) -> bool {
    match (left, right) {
        (
            HirAnalogOperator::Limit { selector: left, .. },
            HirAnalogOperator::Limit {
                selector: right, ..
            },
        ) => left == right,
        (
            HirAnalogOperator::LimiterArgument { argument: left },
            HirAnalogOperator::LimiterArgument { argument: right },
        ) => left == right,
        _ => std::mem::discriminant(left) == std::mem::discriminant(right),
    }
}

/// The executed root one analog site produced, and how it wraps the authored
/// expression the structured body holds.
#[derive(Debug, Clone, Copy)]
struct ExecutedSite {
    value: ExprId,
    value_guard: AnalogSiteGuard,
    index: Option<ExprId>,
    equation_abstol: Option<ExprId>,
    /// The contribution a contribution statement is part of.
    contribution: Option<ContributionId>,
}

impl ExecutedSite {
    /// Walk off the guard wrapper to the executed copy of the authored
    /// expression.
    ///
    /// `None` when the lowered tree does not have the shape the analyzer said
    /// it folded — which cannot happen through the compiler's own pipeline, and
    /// is a refusal rather than an assertion because a hand-built
    /// `AnalyzedModule` can reach here.
    fn authored(&self, expressions: &[HirExpression]) -> Option<ExprId> {
        match self.value_guard {
            AnalogSiteGuard::None => Some(self.value),
            AnalogSiteGuard::Select => match &expressions.get(self.value.index() as usize)?.kind {
                HirExprKind::Conditional { then_expr, .. } => Some(*then_expr),
                _ => None,
            },
            AnalogSiteGuard::Conjunction => {
                match &expressions.get(self.value.index() as usize)?.kind {
                    // The lowering spells a binary operator with `{:?}`, so the
                    // label is asked for the same way rather than written out.
                    HirExprKind::Binary { op, right, .. }
                        if *op == format!("{:?}", BinaryOp::And) =>
                    {
                        Some(*right)
                    }
                    _ => None,
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HirPackedArrayIndex {
    pub bit: ExprId,
    pub layout: rspice_veriloga_runtime::array_index::PackedArrayLayout,
}

/// Fixed packed selection applied to four-state storage before analog conversion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HirDiscreteSelection {
    /// Chunk contains value bits and a known-bit mask instead of a numeric group.
    #[serde(default)]
    pub encoded: bool,
    /// Sample the unsigned ceiling logarithm of the whole signal.
    pub clog2: bool,
    pub value: VariableId,
    pub signal: SmolStr,
    pub lsb: i64,
    pub width: u32,
}

/// An analog event control on a digital edge: `@(posedge d)` or
/// `@(negedge d)` on a discrete signal inside an `analog` block (Verilog-AMS
/// LRM 2.4 section 7.3.4).
///
/// The guarded statement reads `value`, an integer discrete input the mixed
/// host raises to one for the coupled trial whose digital settle produced the
/// edge, and holds at zero otherwise. Section 7.3.6.2 runs the statement at
/// the real promotion of the digital time; the engine lands an accepted
/// timepoint on every digital tick, so that trial is the one at the edge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HirDiscreteEdge {
    pub value: VariableId,
    pub signal: SmolStr,
    /// The event it waits on: an edge, or any change of the signal's value
    /// (`@(d)`, Verilog-AMS LRM 2.4 section 5.10.5).
    pub edge: super::digital::AnalogDigitalEvent,
}

/// An analog-owned numeric output port: the analog variable that is
/// the one driver of a discrete signal (Verilog-AMS LRM 2.4 section 7.3 lets
/// only its own domain write it). The mixed host publishes the variable's
/// candidate value into the signal in the coupled trial that produced it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HirAnalogDriver {
    pub variable: VariableId,
    pub signal: SmolStr,
}

/// An analog read of a discrete signal and where it is written, for a refusal
/// of a read that found `x` or `z` to name the line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HirDiscreteRead {
    /// The signal read, as the mixed host names its inputs: an unpacked
    /// array's element read is a read of the array, and a child instance's
    /// read carries the instance's name for the signal.
    pub signal: SmolStr,
    /// The read in the compiled document, which a replay of the artifact
    /// places it by.
    pub span: SourceSpanRef,
    /// The file and line it is written on.
    pub origin: super::digital::DigitalSourceLine,
}

/// Carried from [`crate::semantic::PrivateSwitch`]: a switch branch whose
/// current `state` only its own equation reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HirPrivateSwitch {
    pub kind: VariableId,
    pub state: SmolStr,
    pub pos: SmolStr,
    pub neg: SmolStr,
    /// The potential arm writes zero, so it shorts `pos` to `neg`.
    pub shorts: bool,
}

/// The variables of the modules placed inside one: by a module's path below
/// it (`.stage.amp`), its declared names and the outer module's names for them.
pub type PlacedVariables =
    std::collections::BTreeMap<SmolStr, std::collections::BTreeMap<SmolStr, SmolStr>>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HirModel {
    pub module_id: ModuleId,
    pub module_name: SmolStr,
    pub schema_version: u32,
    pub source_package: SmolStr,
    pub source_digest: SmolStr,
    /// Full BLAKE3 identity of the exact preprocessed source closure.
    pub source_identity: SmolStr,
    pub compiler_version: SmolStr,
    pub feature_flags: Vec<SmolStr>,
    /// Effective module-scoped `default_transition` value in seconds.
    /// Zero is legal and denotes an abrupt transition.
    #[serde(default = "canonical_default_transition")]
    pub default_transition: f64,
    pub ports: Vec<HirPort>,
    /// The header's ports as declared, partitioning [`Self::ports`].
    pub formal_ports: Vec<HirFormalPort>,
    pub parameters: Vec<HirParameter>,
    pub variables: Vec<HirVariable>,
    /// Value/validity state slot pairs for numeric discrete reads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discrete_inputs: Vec<[VariableId; 2]>,
    /// Explicit digital signal identity for every numeric input value slot.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub discrete_bindings: std::collections::BTreeMap<VariableId, SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discrete_selections: Vec<HirDiscreteSelection>,
    /// Digital edges analog event controls wait on; each value slot is also a
    /// discrete input bound to the edge's signal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discrete_edges: Vec<HirDiscreteEdge>,
    /// Analog numeric variables that drive discrete output ports.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub analog_drivers: Vec<HirAnalogDriver>,
    /// Discrete input value slots read inside analog event bodies. A transient
    /// trial samples them at the value the trial's digital activity settled;
    /// every other discrete input reads its left limit, the value before that
    /// activity, so a value that steps at a timepoint acts from the first
    /// instant after it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discrete_event_reads: Vec<VariableId>,
    /// Per-control operand captures. A read with no digital predicate
    /// always sees its settled value, even in a co-timed digital round.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discrete_event_captures: Vec<(VariableId, Vec<VariableId>)>,
    /// Checked file name, mode and optional string table for each `$fopen`
    /// used by a generated device. Runtime programs keep their own site table.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub file_opens: std::collections::BTreeMap<u32, rspice_veriloga_runtime::AnalogSystemSite>,
    /// The variables of each module placed inside this one, by which another
    /// instance's `$simprobe` finds them.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub placed_variables: PlacedVariables,
    /// Every analog read of a discrete signal, in source order. Filled by the
    /// compile that owns the source map.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discrete_reads: Vec<HirDiscreteRead>,
    /// Sorted names whose values must be published during ordinary analog
    /// evaluation for discrete-domain readers. They are not electrical unknowns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub digital_observations: Vec<SmolStr>,
    /// Sorted state variables holding switch-branch source kinds.
    pub switch_branch_variables: Vec<VariableId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub private_switches: Vec<HirPrivateSwitch>,
    pub arrays: Vec<HirArray>,
    pub branches: Vec<HirBranch>,
    pub contributions: Vec<HirContribution>,
    pub statements: Vec<HirStatement>,
    /// Indices into [`Self::statements`] of the module prologue.
    ///
    /// Pure localparam definitions have no [`Self::body`] counterpart. Every
    /// CFG evaluates these definitions before its selected execution phase.
    /// Variable declarations and analog initial blocks have explicit phase
    /// wrappers in both representations and are excluded from this list.
    /// Carried from [`crate::semantic::AnalyzedModule::prologue_statements`],
    /// since hierarchy elaboration may interleave each module's statements.
    #[serde(default)]
    pub prologue_statements: Vec<u32>,
    /// The analog block with its control flow intact; see [`HirRegion`].
    pub body: Vec<HirRegion>,
    /// Which executed expression each [`Self::body`] expression is a second
    /// lowering of. See [`HirExecutedCorrespondence`].
    #[serde(default)]
    pub executed_correspondence: HirExecutedCorrespondence,
    pub expressions: Vec<HirExpression>,
    /// Setup-only tolerances keyed by ddt, idt and idtmod expression.
    /// The executed and authored copies each name their own operator.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub integration_tolerances: std::collections::BTreeMap<ExprId, HirExprRef>,
    pub internal_nodes: Vec<HirInternalNode>,
    /// Strictly increasing local node indices (ports then internals).
    /// Only explicit nature constraints are stored.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub node_tolerances: Vec<(usize, rspice_veriloga_runtime::NatureTolerances)>,
    pub ground_nodes: Vec<SmolStr>,
    /// SPICE cells the design instantiates, one per occurrence, for the host
    /// to build from its own netlist ([`crate::CompilerOptions::external_cells`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_leaves: Vec<HirExternalLeaf>,
    /// Discrete ports the design links on a circuit node of its own: a port
    /// an in-design discipline boundary joins to a continuous net, and a
    /// variable a SPICE leaf reads. The host links each as it links a
    /// deck-level discrete port, so the deck's converters convert it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hoisted_ports: Vec<HirHoistedPort>,
    /// The `` `default_discipline `` in force where the module was declared
    /// (Verilog-AMS LRM 2.4 sections 3.8 and 10.2), always a discrete one. A
    /// deck-level discrete port that declares no discipline converts as it;
    /// `None` leaves such a port the default discrete discipline, `logic`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_discipline: Option<SmolStr>,
    /// Local nets `$analog_node_alias` and `$analog_port_alias` bind to deck
    /// nodes, in call order; see [`HirNodeAlias`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub node_aliases: Vec<HirNodeAlias>,
    /// Carried from [`crate::semantic::AnalyzedModule::noise_branches`]: the
    /// branch, `[pos, neg]` with ground spelled `0`, that a noise process is
    /// written on when its contribution now sits on another branch.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub noise_branches: std::collections::BTreeMap<u32, [SmolStr; 2]>,
    /// AC-only unit processes. Labels never select an analysis.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub ac_stimuli: std::collections::BTreeMap<u32, crate::semantic::AcQuadrature>,
}

/// A local net `$analog_node_alias(net, "path")` or
/// `$analog_port_alias(net, "path")` binds to a node of the deck (Verilog-AMS
/// LRM 2.4 section 9), called in `analog initial` with constant arguments.
///
/// The net is a hidden terminal of the module: a trailing entry of
/// [`HirModel::ports`] that no formal port owns, which the host connects to
/// the deck node `path` names, or leaves unconnected when it names none.
/// `V(net)` reads and `I(net) <+` contributes through it as through any
/// terminal, so the Jacobian is exact in every analysis, and the call's value
/// is that terminal's `$port_connected`: 1 when bound, 0 when not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HirNodeAlias {
    /// The local net, as declared.
    pub net: SmolStr,
    /// The deck path as written: absolute from the deck root, as `.print`
    /// spells it, with `$root.` accepted.
    pub path: SmolStr,
    /// `$analog_port_alias`: the path names a port of an instance.
    pub port: bool,
}

/// One discrete signal of the design linked on a circuit node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HirHoistedPort {
    /// The signal in the digital plan.
    pub signal: SmolStr,
    /// Bit 0 of a scalar four-state signal; `None` for a real one.
    pub bit: Option<u32>,
    /// The way the port faces, from the design's side.
    pub direction: crate::ast::PortDirection,
    pub net: HirExternalNet,
    /// The port's discrete discipline, declared, resolved from the ports it
    /// joins below (Annex F.2.1), or its module's `` `default_discipline ``
    /// (section 3.8); `None` for `logic`. The connect statement that converts
    /// the port is the one that names it.
    #[serde(default)]
    pub discipline: Option<SmolStr>,
    /// The supply net the port's `supplySensitivity` attribute names, in the
    /// scope of the module that declares the port: Cadence's supply-sensitive
    /// form, whose converter takes its levels from that net. `None` without
    /// the attribute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supply_sensitivity: Option<HirExternalNet>,
    /// The net the port's `groundSensitivity` attribute names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ground_sensitivity: Option<HirExternalNet>,
}

/// One SPICE leaf of the design: an instance of a deck cell, or of an Annex E
/// passive primitive, inside the HDL hierarchy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HirExternalLeaf {
    /// The cell, as the host's table spells it: a `.subckt` or model-card
    /// name, or `resistor`, `capacitor` or `inductor`.
    pub cell: SmolStr,
    /// The instance's path below the selected root, `xldo` or `xa.r1`.
    pub instance: SmolStr,
    /// What each of the cell's ports connects, in the cell's port order.
    pub connections: Vec<HirExternalNet>,
    /// Numeric overrides by the cell's parameter names, as written.
    pub parameters: Vec<(SmolStr, f64)>,
}

/// The circuit node one leaf port, or one hoisted discrete port, lands on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HirExternalNet {
    Ground,
    /// The node the instance binds to this port of the selected root.
    Port(PortId),
    /// A net inside the design. The host names its node `<instance>.<net>`:
    /// the analog half's internal node of that name when it has one.
    Net(SmolStr),
}

/// The arms of the right-nested conditional chain at `id` in `expressions`,
/// outermost first, each `(conditional, condition, then)`, and the expression
/// its last else-branch holds; no arms and `id` itself for any other
/// expression.
///
/// A chain `a ? x : b ? y : ...` has no length limit, so a walk over the HIR (or the
/// MIR, which shares its expression arena) follows one with this loop instead
/// of recursing down its else-branches.
pub(crate) fn conditional_chain(
    expressions: &[HirExpression],
    id: ExprId,
) -> (Vec<[ExprId; 3]>, ExprId) {
    let mut arms = Vec::new();
    let mut tail = id;
    while let Some(HirExpression {
        kind:
            HirExprKind::Conditional {
                condition,
                then_expr,
                else_expr,
            },
        ..
    }) = expressions.get(usize::from(tail))
    {
        arms.push([tail, *condition, *then_expr]);
        tail = *else_expr;
    }
    (arms, tail)
}

impl HirModel {
    /// [`conditional_chain`] over this model's expressions.
    pub(crate) fn conditional_chain(&self, id: ExprId) -> (Vec<[ExprId; 3]>, ExprId) {
        conditional_chain(&self.expressions, id)
    }

    pub fn from_analyzed_module(metadata: &CanonicalMetadata, module: &AnalyzedModule) -> Self {
        let branch_names = module
            .branches
            .iter()
            .map(|branch| branch.name.clone())
            .collect();
        let mut lowerer = HirLowerer::new(branch_names);
        let mut parameters: Vec<_> = module
            .parameters
            .iter()
            .enumerate()
            .map(|(index, parameter)| {
                let dimensions = parameter
                    .dimensions
                    .iter()
                    .map(|dimension| HirParameterDimension {
                        left: lowerer.lower_expr(&dimension.left),
                        right: lowerer.lower_expr(&dimension.right),
                        span: SourceSpanRef::from(dimension.span),
                    })
                    .collect();
                let default_expr = parameter
                    .default_expr
                    .as_ref()
                    .map(|expr| lowerer.lower_expr(expr));
                let range = parameter.range.as_ref().map(|range| {
                    let mut lowered = HirParamRange::from_range(range);
                    lowered.min_expression = range
                        .min_expression
                        .as_ref()
                        .map(|expression| lowerer.lower_expr(expression));
                    lowered.max_expression = range
                        .max_expression
                        .as_ref()
                        .map(|expression| lowerer.lower_expr(expression));
                    lowered.exclude_expressions = range
                        .exclude_expressions
                        .iter()
                        .map(|expression| lowerer.lower_expr(expression))
                        .collect();
                    lowered.intervals = range
                        .intervals
                        .iter()
                        .map(|interval| interval.map(|expression| lowerer.lower_expr(expression)))
                        .collect();
                    lowered
                });
                HirParameter {
                    instance_string: parameter.instance_string.clone(),
                    id: ParamId::from(index),
                    name: parameter.name.clone(),
                    is_public: parameter.is_public,
                    scope: parameter.scope,
                    also_model: parameter.also_model,
                    value_type: CanonicalValueType::from(parameter.value_type),
                    dimensions,
                    default: parameter.default,
                    elaboration_value: parameter.elaboration_value,
                    elaboration_given: parameter.elaboration_given,
                    default_expr,
                    range,
                    aliases: Vec::new(),
                    units: parameter.units.clone(),
                    description: parameter.description.clone(),
                    default_text: None,
                }
            })
            .collect();

        for alias in &module.param_aliases {
            if let Some(parameter) = parameters.get_mut(alias.target) {
                parameter.aliases.push(alias.alias.clone());
            }
        }

        let mut arrays: Vec<_> = module.arrays.iter().collect();
        arrays.sort_by_key(|(name, _)| *name);
        let arrays = arrays
            .into_iter()
            .enumerate()
            .map(|(index, (name, array))| HirArray {
                id: ArrayId::from(index),
                name: name.clone(),
                base: VariableId::from(array.base),
                lower: array.lower,
                len: u32::try_from(array.len).expect("array length exceeds u32::MAX"),
                dimensions: array.dimensions.clone(),
            })
            .collect();

        // The executed copy is lowered first and records, per analog site, the
        // root it produced and the guard shape wrapped around it. The body
        // lowering below reads that back to pair its own ids with these.
        let mut executed_sites: HashMap<AnalogSiteId, ExecutedSite> = HashMap::new();

        let span = crate::metrics::FineSpan::new("hir.executed_copy");
        let contributions = module
            .contributions
            .iter()
            .enumerate()
            .map(|(index, contribution)| {
                // A contribution that sums several statements lowers each, as
                // its executed copy, and then their sum.
                let mut expression = None;
                for member in contribution.statements() {
                    let value = lowerer.lower_expr(&member.expression);
                    executed_sites.insert(
                        member.site,
                        ExecutedSite {
                            value: value.id,
                            value_guard: member.expression_guard,
                            index: None,
                            equation_abstol: None,
                            contribution: Some(ContributionId::from(index)),
                        },
                    );
                    expression = Some(match expression {
                        None => value,
                        Some(sum) => lowerer.push_sum(sum, value),
                    });
                }
                let expression = expression.expect("a contribution has a statement");
                let equation_abstol = contribution
                    .equation_abstol
                    .as_ref()
                    .map(|expr| lowerer.lower_expr(expr));
                if let Some(site) = executed_sites.get_mut(&contribution.site) {
                    site.equation_abstol = equation_abstol.as_ref().map(|expr| expr.id);
                }
                HirContribution {
                    id: ContributionId::from(index),
                    branch: contribution.branch.clone(),
                    declared_branch: contribution.declared_branch.clone(),
                    kind: contribution_kind(contribution.indirect, contribution.is_current),
                    equation_abstol,
                    expression,
                    expr_type: CanonicalValueType::from(contribution.expr_type),
                    span: SourceSpanRef::from(contribution.span),
                }
            })
            .collect();

        let statements = module
            .statements
            .iter()
            .map(|statement| lower_statement(&mut lowerer, statement, &mut executed_sites))
            .collect();
        span.finish(&format!(
            "module={} expressions={} sites={}",
            module.name,
            lowerer.expressions.len(),
            executed_sites.len()
        ));

        // The analyzer records a region and pushes the flat contribution at the
        // same program point, so a pre-order walk of the body meets them in the
        // order they were assigned ids. `validate_body` re-checks that against
        // the flat list rather than trusting it.
        let span = crate::metrics::FineSpan::new("hir.body_copy");
        let executed_expression_count = lowerer.expressions.len();
        let mut next_contribution = 0usize;
        let mut correspondence = CorrespondenceBuilder::default();
        let body = module
            .body
            .iter()
            .map(|region| {
                lower_region(
                    &mut lowerer,
                    &mut next_contribution,
                    region,
                    &executed_sites,
                    &mut correspondence,
                )
            })
            .collect();

        let executed_correspondence = correspondence.finish();
        let expressions = lowerer.expressions;
        span.finish(&format!(
            "module={} executed_expressions={executed_expression_count} total_expressions={}",
            module.name,
            expressions.len()
        ));

        Self {
            module_id: ModuleId::new(0),
            module_name: module.name.clone(),
            schema_version: metadata.schema_version,
            source_package: metadata.source_package.clone(),
            source_digest: metadata.source_digest.clone(),
            source_identity: metadata.source_identity.clone(),
            compiler_version: metadata.compiler_version.clone(),
            feature_flags: metadata.feature_flags.clone(),
            default_transition: module.default_transition,
            placed_variables: module.placed_variables.clone(),
            file_opens: module
                .analog_system_calls
                .iter()
                .enumerate()
                .filter(|(_, call)| {
                    call.site.function == rspice_veriloga_runtime::AnalogSystemFunction::Fopen
                })
                .map(|(index, call)| (index as u32, call.site.clone()))
                .collect(),
            ports: module
                .ports
                .iter()
                .enumerate()
                .map(|(index, port)| HirPort {
                    id: PortId::from(index),
                    name: port.name.clone(),
                    direction: port.direction,
                    discipline: port.discipline.clone(),
                    qualified_discipline: module
                        .qualified_disciplines
                        .as_deref()
                        .and_then(|m| m.get(&port.name))
                        .cloned(),
                    nature_potential: port.nature_potential.clone(),
                    nature_flow: port.nature_flow.clone(),
                    supply_sensitivity: port.supply_sensitivity.clone(),
                    ground_sensitivity: port.ground_sensitivity.clone(),
                    coerced_from_input: port.coerced_from_input,
                    potential_units: None,
                    flow_units: None,
                })
                .collect(),
            formal_ports: module
                .formal_ports
                .iter()
                .map(|port| HirFormalPort {
                    name: port.name.clone(),
                    domain: port.domain,
                    range: port.bounds,
                    lanes: port.lanes.iter().copied().map(PortId::from).collect(),
                })
                .collect(),
            parameters,
            switch_branch_variables: module
                .switch_branch_variables
                .iter()
                .copied()
                .map(VariableId::from)
                .collect(),
            private_switches: module
                .private_switches
                .iter()
                .map(|switch| HirPrivateSwitch {
                    kind: VariableId::from(switch.kind),
                    state: switch.state.clone(),
                    pos: switch.pos.clone(),
                    neg: switch.neg.clone(),
                    shorts: switch.shorts,
                })
                .collect(),
            variables: module
                .variables
                .iter()
                .enumerate()
                .map(|(index, variable)| HirVariable {
                    id: VariableId::from(index),
                    name: variable.name.clone(),
                    value_type: CanonicalValueType::from(variable.value_type),
                    is_state: variable.is_state,
                    retains_input: variable.retains_input,
                    output: variable.output.clone(),
                })
                .collect(),
            arrays,
            branches: module
                .branches
                .iter()
                .enumerate()
                .map(|(index, branch)| HirBranch {
                    id: BranchId::from(index),
                    name: branch.name.clone(),
                    pos_node: branch.pos_node.clone(),
                    neg_node: branch.neg_node.clone(),
                    discipline: branch.discipline.clone(),
                })
                .collect(),
            contributions,
            statements,
            prologue_statements: module
                .prologue_statements
                .iter()
                .filter_map(|index| u32::try_from(*index).ok())
                .collect(),
            body,
            executed_correspondence,
            expressions,
            integration_tolerances: lowerer.integration_tolerances,
            internal_nodes: module
                .internal_nodes
                .iter()
                .map(|node| HirInternalNode {
                    is_state: node.is_state,
                    laplace_abstol: node.laplace_abstol,
                    id: NodeId::from(node.index),
                    name: node.name.clone(),
                    discipline: node.discipline.clone(),
                    index: u32::try_from(node.index).expect("internal node index exceeds u32::MAX"),
                    potential_units: None,
                })
                .collect(),
            node_tolerances: module.local_node_tolerances(),
            ground_nodes: module.ground_nodes.clone(),
            external_leaves: module.external_leaves.clone(),
            hoisted_ports: module.hoisted_ports.clone(),
            default_discipline: module.default_discipline.clone(),
            node_aliases: module.node_aliases.clone(),
            noise_branches: module.noise_branches.clone(),
            ac_stimuli: module.ac_stimuli.clone(),
            digital_observations: Vec::new(),
            discrete_reads: Vec::new(),
            discrete_selections: module
                .discrete_selections
                .iter()
                .map(|selection| HirDiscreteSelection {
                    encoded: selection.encoded,
                    clog2: selection.clog2,
                    value: VariableId::from(selection.value),
                    signal: selection.signal.clone(),
                    lsb: selection.lsb,
                    width: selection.width,
                })
                .collect(),
            discrete_edges: module
                .discrete_edges
                .iter()
                .map(|edge| HirDiscreteEdge {
                    value: VariableId::from(edge.value),
                    signal: edge.signal.clone(),
                    edge: edge.edge,
                })
                .collect(),
            analog_drivers: module
                .analog_drivers
                .iter()
                .map(|(variable, signal)| HirAnalogDriver {
                    variable: VariableId::from(*variable),
                    signal: signal.clone(),
                })
                .collect(),
            discrete_event_captures: module
                .discrete_event_captures
                .iter()
                .map(|(value, flags)| {
                    (
                        VariableId::from(*value),
                        flags.iter().copied().map(VariableId::from).collect(),
                    )
                })
                .collect(),
            discrete_event_reads: module
                .discrete_event_reads
                .iter()
                .map(|&value| VariableId::from(value))
                .collect(),
            discrete_bindings: module
                .discrete_inputs
                .iter()
                .map(|&(value, _)| {
                    let signal = module
                        .discrete_selections
                        .iter()
                        .find(|selection| selection.value == value)
                        .map(|selection| &selection.signal)
                        .or_else(|| module.discrete_bindings.get(&value))
                        .unwrap_or(&module.variables[value].name);
                    (VariableId::from(value), signal.clone())
                })
                .collect(),
            discrete_inputs: module
                .discrete_inputs
                .iter()
                .map(|&(value, validity)| [VariableId::from(value), VariableId::from(validity)])
                .collect(),
        }
    }

    /// Record how each parameter-dependent range bound reads in `source`,
    /// the preprocessed text this model's spans index.
    ///
    /// Lowering sees only the analyzed module, which carries spans and no
    /// text, so the compile entry that holds the source calls this before the
    /// artifact is sealed.
    pub fn record_parameter_source_text(&mut self, source: &str) {
        for range in self
            .parameters
            .iter_mut()
            .filter_map(|parameter| parameter.range.as_mut())
        {
            range.record_source_text(source);
        }
        let expressions = &self.expressions;
        for parameter in &mut self.parameters {
            parameter.default_text = parameter
                .default_expr
                .as_ref()
                .and_then(|default| {
                    let start = usize::try_from(default.span.start).ok()?;
                    let end = usize::try_from(default.span.end).ok()?;
                    let text = literal_default_text(source.get(start..end)?);
                    spells_literal(expressions, default.id, &text).then_some(text)
                })
                .map(SmolStr::from);
        }
    }

    /// Record the units of every port and internal node whose discipline's
    /// natures are not voltage and current, from the natures `disciplines`
    /// declares, so a host can list a thermal node in kelvin.
    pub fn record_nature_units(&mut self, disciplines: &crate::disciplines::DisciplineDb) {
        // A nature's units, where they are not the electrical ones.
        let units = |discipline: &str, flow: bool| -> Option<SmolStr> {
            let discipline = disciplines.get_discipline(discipline)?;
            let (nature, electrical) = if flow {
                (discipline.flow.as_ref()?, "A")
            } else {
                (discipline.potential.as_ref()?, "V")
            };
            let units = disciplines.get_nature(nature)?.units.trim();
            (!units.is_empty() && units != electrical).then(|| SmolStr::from(units))
        };
        for port in &mut self.ports {
            port.potential_units = units(&port.discipline, false);
            port.flow_units = units(&port.discipline, true);
        }
        for node in &mut self.internal_nodes {
            node.potential_units = units(&node.discipline, false);
        }
    }

    pub fn validate(&self) -> IrValidationResult {
        if self.schema_version != CANONICAL_IR_SCHEMA_VERSION {
            return Err(vec![IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                format!(
                    "unsupported HIR schema version {}; expected {}",
                    self.schema_version, CANONICAL_IR_SCHEMA_VERSION
                ),
            )]);
        }

        let mut diagnostics = Vec::new();

        if self.module_name.is_empty() {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                "HIR module name must not be empty",
            ));
        }

        if !self.default_transition.is_finite() || self.default_transition < 0.0 {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                format!(
                    "HIR default_transition must be finite and non-negative, got {}",
                    self.default_transition
                ),
            ));
        }

        validate_dense_port_ids(&mut diagnostics, &self.ports);
        validate_formal_ports(
            &mut diagnostics,
            &self.ports,
            &self.formal_ports,
            &self.node_aliases,
        );
        validate_dense_parameter_ids(&mut diagnostics, &self.parameters);
        validate_dense_variable_ids(&mut diagnostics, &self.variables);
        if self
            .variables
            .iter()
            .any(|variable| variable.retains_input && !variable.is_state)
        {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                "retained procedural inputs must have accepted state storage",
            ));
        }
        if self
            .digital_observations
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
            || self.digital_observations.iter().any(|name| {
                !self.variables.iter().any(|variable| {
                    variable.name == *name
                        && matches!(
                            variable.value_type,
                            CanonicalValueType::Real | CanonicalValueType::Integer
                        )
                })
            })
        {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirLowering,
                "digital observations must name unique sorted scalar analog variables",
            ));
        }
        if self
            .switch_branch_variables
            .windows(2)
            .any(|ids| ids[0] >= ids[1])
            || self.switch_branch_variables.iter().any(|id| {
                self.variables
                    .get(id.index() as usize)
                    .is_none_or(|variable| {
                        !variable.is_state || variable.value_type != CanonicalValueType::Real
                    })
            })
        {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                "switch-branch variables must be sorted, unique real event-state slots",
            ));
        }
        if self.private_switches.iter().any(|switch| {
            self.switch_branch_variables
                .binary_search(&switch.kind)
                .is_err()
                || switch.pos == switch.neg
                || !self
                    .internal_nodes
                    .iter()
                    .any(|node| node.is_state && node.name == switch.state)
        }) {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                "a private switch must name a switch-branch kind, a private current and two distinct nodes",
            ));
        }
        let mut input_slots = std::collections::HashSet::new();
        if self.discrete_inputs.iter().any(|pair| {
            pair.iter().any(|id| {
                !input_slots.insert(*id)
                    || self.variables.get(usize::from(*id)).is_none_or(|variable| {
                        !variable.is_state
                            || !matches!(
                                variable.value_type,
                                CanonicalValueType::Integer | CanonicalValueType::Real
                            )
                    })
            })
        }) {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                "discrete input value/validity pairs must use distinct numeric state slots",
            ));
        }
        let input_values: HashSet<_> = self.discrete_inputs.iter().map(|pair| pair[0]).collect();
        if self.discrete_bindings.len() != input_values.len()
            || input_values.iter().any(|value| {
                self.discrete_bindings
                    .get(value)
                    .is_none_or(|name| name.is_empty())
            })
        {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                "every discrete input must name exactly one digital signal binding",
            ));
        }
        let mut selected = HashSet::new();
        if self.discrete_selections.iter().any(|selection| {
            // A numeric group of 32 bits or more reads as a real holding its
            // unsigned value (an extension beyond Verilog-AMS 2023 Table 7-1).
            let (widths, value_type) = if selection.clog2 {
                (
                    1..=crate::semantic::MAX_DIGITAL_VECTOR_WIDTH,
                    CanonicalValueType::Integer,
                )
            } else if selection.encoded {
                (
                    1..=crate::array_index::PACKED_CHUNK_BITS,
                    CanonicalValueType::Integer,
                )
            } else if selection.width > 31 {
                (32..=u32::MAX, CanonicalValueType::Real)
            } else {
                (1..=31, CanonicalValueType::Integer)
            };
            !input_values.contains(&selection.value)
                || !selected.insert(selection.value)
                || self.discrete_bindings.get(&selection.value) != Some(&selection.signal)
                || !widths.contains(&selection.width)
                || (selection.clog2 && (selection.encoded || selection.lsb != 0))
                || self
                    .variables
                    .get(usize::from(selection.value))
                    .is_none_or(|variable| variable.value_type != value_type)
        }) {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                "packed discrete selections must name unique input slots: integer ones for whole-signal $clog2, 1..31 bits for numeric groups or 1..15 bits for encoded chunks, real ones for numeric groups of 32 bits or more",
            ));
        }
        let mut edged = HashSet::new();
        if self.discrete_edges.iter().any(|edge| {
            !input_values.contains(&edge.value)
                || !edged.insert(edge.value)
                || selected.contains(&edge.value)
                || self.discrete_bindings.get(&edge.value) != Some(&edge.signal)
                || self
                    .variables
                    .get(usize::from(edge.value))
                    .is_none_or(|variable| variable.value_type != CanonicalValueType::Integer)
        }) {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                "digital edge events must name unique, unselected integer input slots bound to their signals",
            ));
        }
        let mut driving = HashSet::new();
        let mut driven = HashSet::new();
        if self.analog_drivers.iter().any(|driver| {
            !driving.insert(driver.variable)
                || !driven.insert(&driver.signal)
                || driver.signal.is_empty()
                || input_slots.contains(&driver.variable)
                || self
                    .variables
                    .get(usize::from(driver.variable))
                    .is_none_or(|variable| {
                        !matches!(
                            variable.value_type,
                            CanonicalValueType::Integer | CanonicalValueType::Real
                        )
                    })
        }) {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                "analog drivers must be distinct integer or real variables, each driving one signal and separate from discrete inputs",
            ));
        }
        let mut settled = HashSet::new();
        if self.discrete_event_reads.iter().any(|value| {
            !input_values.contains(value) || !settled.insert(*value) || edged.contains(value)
        }) {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                "discrete event-body reads must name unique discrete input values that are not edge flags",
            ));
        }
        let mut captures = HashSet::new();
        if self.discrete_event_captures.iter().any(|(value, flags)| {
            !settled.contains(value)
                || !captures.insert(*value)
                || flags.is_empty()
                || flags.iter().any(|flag| !edged.contains(flag))
        }) {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                "a digital operand capture needs a unique event read and its triggering edge flags",
            ));
        }
        validate_dense_array_ids(&mut diagnostics, &self.arrays);
        validate_dense_branch_ids(&mut diagnostics, &self.branches);
        validate_dense_contribution_ids(&mut diagnostics, &self.contributions);
        validate_dense_internal_node_ids(&mut diagnostics, &self.internal_nodes);
        let mut previous = None;
        for &(index, limits) in &self.node_tolerances {
            let physical = index < self.ports.len()
                || self
                    .internal_nodes
                    .get(index - self.ports.len())
                    .is_some_and(|node| !node.is_state);
            if !physical
                || previous.is_some_and(|i| i >= index)
                || limits.is_empty()
                || !limits.is_valid()
            {
                diagnostics.push(IrDiagnostic::global_error(
                    CompilerPhase::HirValidation,
                    format!("invalid or duplicate nature tolerance on local node {index}"),
                ));
            }
            previous = Some(index);
        }
        self.validate_expressions(&mut diagnostics);
        self.validate_arrays(&mut diagnostics);
        self.validate_parameter_aliases(&mut diagnostics);
        self.validate_parameter_expression_refs(&mut diagnostics);
        diagnostics.extend(super::parameter_array::validate_parameter_array_contract(
            CompilerPhase::HirValidation,
            &self.parameters,
            &self.expressions,
        ));
        self.validate_branches(&mut diagnostics);
        self.validate_contributions(&mut diagnostics);
        if !self.integration_tolerances.is_empty() {
            let parameters = self.parameters.iter().map(|p| p.name.as_str()).collect();
            for (&operator, tolerance) in &self.integration_tolerances {
                self.validate_expr_ref(&mut diagnostics, "integration tolerance", tolerance);
                if !matches!(
                    self.expressions.get(usize::from(operator)).map(|expr| &expr.kind),
                    Some(HirExprKind::Call { name, .. }) if matches!(name.as_str(), "ddt" | "idt" | "idtmod")
                ) || !is_parameter_expression(&self.expressions, tolerance.id, &parameters)
                {
                    diagnostics.push(IrDiagnostic::error(
                        CompilerPhase::HirValidation,
                        "integration tolerance must bind a ddt, idt or idtmod site to a parameter-only expression",
                        tolerance.span,
                    ));
                }
            }
        }
        self.validate_statements(&mut diagnostics, &self.statements, true, false);
        self.validate_body(&mut diagnostics);

        if diagnostics.is_empty() {
            Ok(())
        } else {
            Err(diagnostics)
        }
    }

    fn validate_expressions(&self, diagnostics: &mut Vec<IrDiagnostic>) {
        let known_nodes = self.known_node_names();
        let declared_branches = self.declared_branch_names();
        let value_symbols = ValueSymbols {
            known: self.known_value_symbol_names(),
            indexed: self
                .arrays
                .iter()
                .map(|array| array.name.clone())
                .chain(
                    self.parameters
                        .iter()
                        .filter(|parameter| !parameter.dimensions.is_empty())
                        .map(|parameter| parameter.name.clone()),
                )
                .collect(),
        };
        let discrete_inputs: HashSet<_> = self.discrete_inputs.iter().copied().collect();
        let discrete_selections: HashMap<_, _> = self
            .discrete_selections
            .iter()
            .map(|selection| (selection.value, selection))
            .collect();

        for (expected, expression) in self.expressions.iter().enumerate() {
            let expected = u32::try_from(expected).expect("HIR expression count exceeds u32::MAX");
            if expression.id.index() != expected {
                diagnostics.push(IrDiagnostic::global_error(
                    CompilerPhase::HirValidation,
                    format!(
                        "HIR expression IDs must be dense: expected ExprId({}) at index {}, found {}",
                        expected, expected, expression.id
                    ),
                ));
            }

            self.validate_expression_children(
                diagnostics,
                expression,
                &known_nodes,
                &declared_branches,
                &value_symbols,
                &discrete_inputs,
                &discrete_selections,
            );
        }
    }

    fn validate_expression_children(
        &self,
        diagnostics: &mut Vec<IrDiagnostic>,
        expression: &HirExpression,
        known_nodes: &HashSet<SmolStr>,
        declared_branches: &HashSet<SmolStr>,
        value_symbols: &ValueSymbols,
        discrete_inputs: &HashSet<[VariableId; 2]>,
        discrete_selections: &HashMap<VariableId, &HirDiscreteSelection>,
    ) {
        match &expression.kind {
            HirExprKind::NullArgument
            | HirExprKind::Number { .. }
            | HirExprKind::StringLiteral { .. } => {}
            HirExprKind::Identifier { name } => {
                self.validate_identifier(diagnostics, expression, name, value_symbols);
            }
            HirExprKind::BranchAccess { pos, neg, .. } => {
                self.validate_branch_access_node(diagnostics, expression, pos, known_nodes);
                if let Some(neg) = neg {
                    self.validate_branch_access_node(diagnostics, expression, neg, known_nodes);
                }
            }
            HirExprKind::NamedBranchAccess { name, .. } => {
                if !declared_branches.contains(name) {
                    diagnostics.push(IrDiagnostic::error(
                        CompilerPhase::HirValidation,
                        format!("HIR unknown named branch access '{}'", name),
                        expression.span,
                    ));
                }
            }
            HirExprKind::SystemFunction { args, .. } => {
                self.validate_expression_child_list(diagnostics, expression, "arg", args);
            }
            HirExprKind::Call { name, args } => {
                self.validate_expression_child_list(diagnostics, expression, "arg", args);
                self.validate_filter_call_vectors(diagnostics, name, args);
                self.validate_zi_call_budget(diagnostics, expression, name, args);
            }
            HirExprKind::Binary { left, right, .. } => {
                self.validate_expression_child(diagnostics, expression, "left", *left);
                self.validate_expression_child(diagnostics, expression, "right", *right);
            }
            HirExprKind::ArrayIndex {
                operand,
                lower,
                len,
            } => {
                self.validate_expression_child(diagnostics, expression, "operand", *operand);
                if *len == 0
                    || u64::from(*len) > crate::semantic::max_array_elements() as u64
                    || lower.checked_add(i64::from(*len) - 1).is_none()
                {
                    diagnostics.push(IrDiagnostic::error(
                        CompilerPhase::HirValidation,
                        "invalid checked array coordinate bounds",
                        expression.span,
                    ));
                }
            }
            HirExprKind::Unary { operand, .. } => {
                self.validate_expression_child(diagnostics, expression, "operand", *operand);
            }
            HirExprKind::Conditional {
                condition,
                then_expr,
                else_expr,
            } => {
                self.validate_expression_child(diagnostics, expression, "condition", *condition);
                self.validate_expression_child(diagnostics, expression, "then_expr", *then_expr);
                self.validate_expression_child(diagnostics, expression, "else_expr", *else_expr);
            }
            HirExprKind::ArrayAccess {
                array,
                index,
                discrete_validity,
                packed,
            } => {
                if let Some(packed) = packed {
                    self.validate_expression_child(
                        diagnostics,
                        expression,
                        "packed bit",
                        packed.bit,
                    );
                    let layout = packed.layout;
                    let valid =
                        self.arrays
                            .iter()
                            .find(|a| a.name == *array)
                            .is_some_and(|array| {
                                array.lower == 0
                                    && layout.chunk_len() == Some(array.len as usize)
                                    && discrete_validity.is_some()
                                    && (0..array.len).all(|offset| {
                                        let chunks = layout.chunks_per_word().unwrap();
                                        let lsb = (offset % chunks)
                                            * crate::array_index::PACKED_CHUNK_BITS;
                                        array
                                            .base
                                            .index()
                                            .checked_add(offset)
                                            .and_then(|id| {
                                                discrete_selections
                                                    .get(&VariableId::from(id as usize))
                                            })
                                            .is_some_and(|selection| {
                                                selection.encoded
                                                    && selection.lsb == i64::from(lsb)
                                                    && selection.width
                                                        == (layout.width().unwrap() - lsb).min(
                                                            crate::array_index::PACKED_CHUNK_BITS,
                                                        )
                                            })
                                    })
                            });
                    if !valid {
                        diagnostics.push(IrDiagnostic::error(CompilerPhase::HirValidation,
                            "packed indexed reads require a valid layout and matching encoded chunk inputs", expression.span));
                    }
                }
                self.validate_expression_child(diagnostics, expression, "index", *index);
                self.validate_array_access_target(
                    diagnostics,
                    expression,
                    array,
                    &value_symbols.known,
                );
                if let Some(validity) = discrete_validity {
                    let value = self.arrays.iter().find(|a| a.name == *array);
                    let valid = self.arrays.iter().find(|a| a.name == *validity);
                    let paired = value.zip(valid).is_some_and(|(value, valid)| {
                        value.lower == valid.lower
                            && value.len == valid.len
                            && [value, valid].into_iter().all(|array| {
                                usize::from(array.base)
                                    .checked_add(array.len as usize)
                                    .is_some_and(|end| end <= self.variables.len())
                            })
                            && (0..value.len).all(|offset| {
                                value
                                    .base
                                    .index()
                                    .checked_add(offset)
                                    .zip(valid.base.index().checked_add(offset))
                                    .is_some_and(|(value, valid)| {
                                        discrete_inputs.contains(&[
                                            VariableId::from(value as usize),
                                            VariableId::from(valid as usize),
                                        ])
                                    })
                            })
                    });
                    if !paired {
                        diagnostics.push(IrDiagnostic::error(CompilerPhase::HirValidation,
                            "indexed discrete read requires equally shaped declared value/validity pairs",
                            expression.span));
                    }
                }
            }
            HirExprKind::ArrayLiteral { elements, .. } => {
                self.validate_expression_child_list(diagnostics, expression, "element", elements);
            }
            HirExprKind::AnalogOperator { op } => {
                self.validate_analog_operator_children(diagnostics, expression, op);
            }
            HirExprKind::NoiseSource {
                process_id,
                operands,
                ..
            } => {
                if *process_id == u32::MAX {
                    diagnostics.push(IrDiagnostic::error(
                        CompilerPhase::HirValidation,
                        "HIR noise source is missing its semantic process identity",
                        expression.span,
                    ));
                }
                self.validate_expression_child_list(diagnostics, expression, "operand", operands);
            }
        }
    }

    fn validate_identifier(
        &self,
        diagnostics: &mut Vec<IrDiagnostic>,
        expression: &HirExpression,
        name: &SmolStr,
        value_symbols: &ValueSymbols,
    ) {
        if value_symbols.indexed.contains(name) {
            diagnostics.push(IrDiagnostic::error(
                CompilerPhase::HirValidation,
                format!("HIR array identifier '{}' requires an index", name),
                expression.span,
            ));
            return;
        }

        if !value_symbols.known.contains(name) {
            diagnostics.push(IrDiagnostic::error(
                CompilerPhase::HirValidation,
                format!("HIR unknown identifier '{}'", name),
                expression.span,
            ));
        }
    }

    fn validate_array_access_target(
        &self,
        diagnostics: &mut Vec<IrDiagnostic>,
        expression: &HirExpression,
        name: &SmolStr,
        value_symbols: &HashSet<SmolStr>,
    ) {
        let local_array_count = self
            .arrays
            .iter()
            .filter(|array| array.name == *name)
            .count();
        let parameter = self
            .parameters
            .iter()
            .find(|parameter| parameter.name == *name);
        let parameter_rank = parameter.map_or(0, |parameter| parameter.dimensions.len());

        if local_array_count > 1 {
            diagnostics.push(IrDiagnostic::error(
                CompilerPhase::HirValidation,
                format!("HIR array access target '{}' is ambiguous", name),
                expression.span,
            ));
            return;
        }

        if local_array_count == 1 {
            return;
        }

        if parameter_rank == 1 {
            return;
        }

        if parameter_rank > 1 {
            diagnostics.push(IrDiagnostic::error(
                CompilerPhase::HirValidation,
                format!(
                    "HIR parameter array access '{}' supplies one index for declared rank {}",
                    name, parameter_rank
                ),
                expression.span,
            ));
        } else if value_symbols.contains(name) {
            diagnostics.push(IrDiagnostic::error(
                CompilerPhase::HirValidation,
                format!("HIR scalar symbol '{}' must not be indexed", name),
                expression.span,
            ));
        } else {
            diagnostics.push(IrDiagnostic::error(
                CompilerPhase::HirValidation,
                format!("HIR unknown array access target '{}'", name),
                expression.span,
            ));
        }
    }

    fn validate_branch_access_node(
        &self,
        diagnostics: &mut Vec<IrDiagnostic>,
        expression: &HirExpression,
        node: &SmolStr,
        known_nodes: &HashSet<SmolStr>,
    ) {
        if !known_nodes.contains(node) {
            diagnostics.push(IrDiagnostic::error(
                CompilerPhase::HirValidation,
                format!("HIR unknown branch access node '{}'", node),
                expression.span,
            ));
        }
    }

    fn validate_analog_operator_children(
        &self,
        diagnostics: &mut Vec<IrDiagnostic>,
        expression: &HirExpression,
        op: &HirAnalogOperator,
    ) {
        match op {
            HirAnalogOperator::Limit {
                proposed,
                candidate,
                type_metadata,
                ..
            } => {
                self.validate_expression_child(diagnostics, expression, "proposed", *proposed);
                self.validate_expression_child(diagnostics, expression, "candidate", *candidate);
                self.validate_optional_expression_child(
                    diagnostics,
                    expression,
                    "type_metadata",
                    *type_metadata,
                );
            }
            HirAnalogOperator::LimiterArgument { .. } => {}
        }
    }

    fn validate_zi_call_budget(
        &self,
        diagnostics: &mut Vec<IrDiagnostic>,
        expression: &HirExpression,
        name: &SmolStr,
        args: &[ExprId],
    ) {
        if !matches!(
            name.to_ascii_lowercase().as_str(),
            "zi_zp" | "zi_zd" | "zi_np" | "zi_nd"
        ) || args.len() < 3
        {
            return;
        }
        let scalar_count = |id: ExprId| {
            self.expressions
                .get(usize::from(id))
                .map(|child| match &child.kind {
                    HirExprKind::NullArgument => 0,
                    HirExprKind::ArrayLiteral { elements, .. } => elements.len(),
                    _ => 1,
                })
        };
        let (Some(numerator), Some(denominator)) = (scalar_count(args[1]), scalar_count(args[2]))
        else {
            return;
        };
        if let Err(error) =
            crate::zfilter::validate_zi_runtime_operand_budget(name, numerator, denominator)
        {
            diagnostics.push(IrDiagnostic::error(
                CompilerPhase::HirValidation,
                error.to_string(),
                expression.span,
            ));
        }
    }

    fn validate_filter_call_vectors(
        &self,
        diagnostics: &mut Vec<IrDiagnostic>,
        name: &SmolStr,
        args: &[ExprId],
    ) {
        let normalized = name.to_ascii_lowercase();
        let Some(roles) = crate::semantic::filter_vector_roles(&normalized) else {
            return;
        };

        for (index, role, allow_null) in [(1, roles.0, roles.2), (2, roles.1, false)] {
            let Some(id) = args.get(index) else {
                return;
            };
            let Some(argument) = self.expressions.get(usize::from(*id)) else {
                continue;
            };
            let detail = match &argument.kind {
                HirExprKind::NullArgument if allow_null => continue,
                HirExprKind::NullArgument => format!("{name} {role} operand may not be null"),
                HirExprKind::ArrayLiteral {
                    assignment_pattern: true,
                    ..
                } => continue,
                HirExprKind::ArrayLiteral { .. } => format!(
                    "{name} {role} vector must be an assignment pattern opened with `'{{` or an array identifier; ordinary concatenation `{{...}}` is not a Verilog-AMS array value"
                ),
                _ => format!(
                    "{name} {role} operand must be an assignment pattern opened with `'{{` or an array identifier; a scalar expression is not a filter vector"
                ),
            };
            diagnostics.push(IrDiagnostic::error(
                CompilerPhase::HirValidation,
                detail,
                argument.span,
            ));
        }
    }

    fn validate_optional_expression_child(
        &self,
        diagnostics: &mut Vec<IrDiagnostic>,
        expression: &HirExpression,
        label: &str,
        child: Option<ExprId>,
    ) {
        if let Some(child) = child {
            self.validate_expression_child(diagnostics, expression, label, child);
        }
    }

    fn validate_expression_child_list(
        &self,
        diagnostics: &mut Vec<IrDiagnostic>,
        expression: &HirExpression,
        label: &str,
        children: &[ExprId],
    ) {
        for (index, child) in children.iter().copied().enumerate() {
            self.validate_expression_child(
                diagnostics,
                expression,
                &format!("{label}[{index}]"),
                child,
            );
        }
    }

    fn validate_expression_child(
        &self,
        diagnostics: &mut Vec<IrDiagnostic>,
        expression: &HirExpression,
        label: &str,
        child: ExprId,
    ) {
        if usize::from(child) >= self.expressions.len() {
            diagnostics.push(IrDiagnostic::error(
                CompilerPhase::HirValidation,
                format!(
                    "HIR expression {} child {} {} is outside expression arena length {}",
                    expression.id,
                    label,
                    child,
                    self.expressions.len()
                ),
                expression.span,
            ));
            return;
        }

        if child.index() >= expression.id.index() {
            diagnostics.push(IrDiagnostic::error(
                CompilerPhase::HirValidation,
                format!(
                    "HIR expression {} child {} {} violates expression postorder",
                    expression.id, label, child
                ),
                expression.span,
            ));
        }
    }

    fn validate_arrays(&self, diagnostics: &mut Vec<IrDiagnostic>) {
        let variable_count = self.variables.len();
        let mut names = HashSet::new();
        let mut valid_ranges = Vec::<(usize, usize, &SmolStr)>::new();

        for array in &self.arrays {
            if array.name.is_empty() {
                diagnostics.push(IrDiagnostic::global_error(
                    CompilerPhase::HirValidation,
                    "HIR array name must not be empty",
                ));
            } else if !names.insert(array.name.clone()) {
                diagnostics.push(IrDiagnostic::global_error(
                    CompilerPhase::HirValidation,
                    format!("HIR duplicate array name '{}'", array.name),
                ));
            }

            let base = usize::from(array.base);
            let Ok(len) = usize::try_from(array.len) else {
                diagnostics.push(IrDiagnostic::global_error(
                    CompilerPhase::HirValidation,
                    format!("HIR array '{}' length cannot fit this target", array.name),
                ));
                continue;
            };
            if len == 0 {
                diagnostics.push(IrDiagnostic::global_error(
                    CompilerPhase::HirValidation,
                    format!("HIR array '{}' must not have zero length", array.name),
                ));
            } else if i128::from(array.lower) + len as i128 - 1 > i128::from(i64::MAX) {
                diagnostics.push(IrDiagnostic::global_error(
                    CompilerPhase::HirValidation,
                    format!(
                        "HIR array '{}' logical index range overflows i64",
                        array.name
                    ),
                ));
            }
            let Some(end) = base.checked_add(len) else {
                diagnostics.push(IrDiagnostic::global_error(
                    CompilerPhase::HirValidation,
                    format!(
                        "HIR array '{}' base overflows variable index space",
                        array.name
                    ),
                ));
                continue;
            };

            if base >= variable_count || end > variable_count {
                diagnostics.push(IrDiagnostic::global_error(
                    CompilerPhase::HirValidation,
                    format!(
                        "HIR array '{}' base {} with len {} exceeds variable count {}",
                        array.name, array.base, len, variable_count
                    ),
                ));
                continue;
            }

            if let Some(layout) = array.layout() {
                for (offset, variable) in self.variables[base..end].iter().enumerate() {
                    if variable.name.as_str()
                        != crate::array_index::element_name(&array.name, &layout, offset)
                    {
                        diagnostics.push(IrDiagnostic::global_error(
                            CompilerPhase::HirValidation,
                            format!("HIR array '{}' has inconsistent element names", array.name),
                        ));
                        break;
                    }
                }
            } else {
                diagnostics.push(IrDiagnostic::global_error(
                    CompilerPhase::HirValidation,
                    format!(
                        "HIR array '{}' has an invalid coordinate layout",
                        array.name
                    ),
                ));
            }
            if len != 0 {
                let element_type = self.variables[base].value_type;
                if let Some(variable) = self.variables[base..end]
                    .iter()
                    .find(|variable| variable.value_type != element_type)
                {
                    diagnostics.push(IrDiagnostic::global_error(
                        CompilerPhase::HirValidation,
                        format!(
                            "HIR array '{}' mixes element type {:?} with variable '{}' type {:?}",
                            array.name, element_type, variable.name, variable.value_type
                        ),
                    ));
                }
                valid_ranges.push((base, end, &array.name));
            }
        }

        valid_ranges.sort_by(|left, right| {
            (left.0, left.1, left.2.as_str()).cmp(&(right.0, right.1, right.2.as_str()))
        });
        let mut active: Option<(usize, &SmolStr)> = None;
        for (base, end, name) in valid_ranges {
            if let Some((active_end, active_name)) = active
                && base < active_end
            {
                diagnostics.push(IrDiagnostic::global_error(
                    CompilerPhase::HirValidation,
                    format!(
                        "HIR array '{}' storage range [{base}:{end}) overlaps array '{}' ending at {}",
                        name, active_name, active_end
                    ),
                ));
            }
            if active.is_none_or(|(active_end, _)| end > active_end) {
                active = Some((end, name));
            }
        }
    }

    fn validate_parameter_aliases(&self, diagnostics: &mut Vec<IrDiagnostic>) {
        let parameter_names: HashSet<_> = self
            .parameters
            .iter()
            .map(|parameter| parameter.name.clone())
            .collect();
        let mut observed_parameter_names = HashSet::new();
        let mut aliases = HashSet::new();

        for parameter in &self.parameters {
            if !observed_parameter_names.insert(parameter.name.clone()) {
                diagnostics.push(IrDiagnostic::global_error(
                    CompilerPhase::HirValidation,
                    format!("HIR duplicate parameter name '{}'", parameter.name),
                ));
            }

            for alias in &parameter.aliases {
                if alias.is_empty() {
                    diagnostics.push(IrDiagnostic::global_error(
                        CompilerPhase::HirValidation,
                        format!(
                            "HIR parameter alias for '{}' must not be empty",
                            parameter.name
                        ),
                    ));
                }

                if parameter_names.contains(alias) {
                    diagnostics.push(IrDiagnostic::global_error(
                        CompilerPhase::HirValidation,
                        format!(
                            "HIR parameter alias '{}' collides with parameter name",
                            alias
                        ),
                    ));
                }

                if !aliases.insert(alias.clone()) {
                    diagnostics.push(IrDiagnostic::global_error(
                        CompilerPhase::HirValidation,
                        format!("HIR duplicate parameter alias '{}'", alias),
                    ));
                }
            }
        }
    }

    fn validate_parameter_expression_refs(&self, diagnostics: &mut Vec<IrDiagnostic>) {
        for parameter in &self.parameters {
            for (dimension_index, dimension) in parameter.dimensions.iter().enumerate() {
                self.validate_expr_ref(
                    diagnostics,
                    &format!(
                        "parameter '{}' dimension {} left bound",
                        parameter.name, dimension_index
                    ),
                    &dimension.left,
                );
                self.validate_expr_ref(
                    diagnostics,
                    &format!(
                        "parameter '{}' dimension {} right bound",
                        parameter.name, dimension_index
                    ),
                    &dimension.right,
                );
            }
            if let Some(default_expr) = &parameter.default_expr {
                self.validate_expr_ref(
                    diagnostics,
                    &format!("parameter '{}' default", parameter.name),
                    default_expr,
                );
            }
            if let Some(range) = &parameter.range {
                if let Some(expression) = &range.min_expression {
                    self.validate_expr_ref(
                        diagnostics,
                        &format!("parameter '{}' lower range bound", parameter.name),
                        expression,
                    );
                }
                if let Some(expression) = &range.max_expression {
                    self.validate_expr_ref(
                        diagnostics,
                        &format!("parameter '{}' upper range bound", parameter.name),
                        expression,
                    );
                }
                for expression in range
                    .exclude_expressions
                    .iter()
                    .chain(range.intervals.iter().flat_map(|i| i.expressions()))
                {
                    self.validate_expr_ref(
                        diagnostics,
                        &format!("parameter '{}' range value", parameter.name),
                        expression,
                    );
                }
            }
        }
    }

    fn validate_branches(&self, diagnostics: &mut Vec<IrDiagnostic>) {
        let known_nodes = self.known_node_names();
        let mut branch_names = HashSet::new();

        for branch in &self.branches {
            if branch.name.is_empty() {
                diagnostics.push(IrDiagnostic::global_error(
                    CompilerPhase::HirValidation,
                    "HIR branch name must not be empty",
                ));
            } else if !branch_names.insert(branch.name.clone()) {
                diagnostics.push(IrDiagnostic::global_error(
                    CompilerPhase::HirValidation,
                    format!("HIR duplicate branch name '{}'", branch.name),
                ));
            }

            if !known_nodes.contains(&branch.pos_node) {
                diagnostics.push(IrDiagnostic::global_error(
                    CompilerPhase::HirValidation,
                    format!(
                        "HIR branch '{}' pos_node '{}' is unknown",
                        branch.name, branch.pos_node
                    ),
                ));
            }

            if !branch.neg_node.is_empty() && !known_nodes.contains(&branch.neg_node) {
                diagnostics.push(IrDiagnostic::global_error(
                    CompilerPhase::HirValidation,
                    format!(
                        "HIR branch '{}' neg_node '{}' is unknown",
                        branch.name, branch.neg_node
                    ),
                ));
            }
        }
    }

    fn validate_contributions(&self, diagnostics: &mut Vec<IrDiagnostic>) {
        let known_nodes = self.known_node_names();
        let declared_branches = self.declared_branch_names();

        for contribution in &self.contributions {
            if contribution.equation_abstol.is_some()
                != (contribution.kind == HirContributionKind::Indirect)
            {
                diagnostics.push(IrDiagnostic::error(
                    CompilerPhase::HirValidation,
                    "indirect contributions require an equation tolerance",
                    contribution.span,
                ));
            }
            if let Some(tolerance) = &contribution.equation_abstol {
                self.validate_expr_ref(diagnostics, "equation tolerance", tolerance);
                let parameters = self
                    .parameters
                    .iter()
                    .map(|parameter| parameter.name.as_str())
                    .collect();
                if !is_parameter_expression(&self.expressions, tolerance.id, &parameters) {
                    diagnostics.push(IrDiagnostic::error(
                        CompilerPhase::HirValidation,
                        "equation tolerance must depend only on parameters and pure arithmetic",
                        tolerance.span,
                    ));
                }
            }
            self.validate_expr_ref(
                diagnostics,
                &format!("contribution {} expression", contribution.id.index()),
                &contribution.expression,
            );

            if contribution.branch.is_empty() {
                diagnostics.push(IrDiagnostic::error(
                    CompilerPhase::HirValidation,
                    "HIR contribution branch name must not be empty",
                    contribution.span,
                ));
            } else if !is_valid_contribution_branch(
                contribution.branch.as_str(),
                &known_nodes,
                &declared_branches,
            ) {
                diagnostics.push(IrDiagnostic::error(
                    CompilerPhase::HirValidation,
                    format!("HIR unknown contribution branch '{}'", contribution.branch),
                    contribution.span,
                ));
            }
        }
    }

    fn validate_statements(
        &self,
        diagnostics: &mut Vec<IrDiagnostic>,
        statements: &[HirStatement],
        allow_initialization: bool,
        initialization: bool,
    ) {
        for statement in statements {
            match statement {
                HirStatement::Initialization { phase, body, span } => {
                    if !allow_initialization
                        || *phase == rspice_veriloga_runtime::AnalogEvaluationPhase::Evaluation
                    {
                        diagnostics.push(IrDiagnostic::error(CompilerPhase::HirValidation, "initialization must be a top-level declaration or initialization phase", *span));
                    }
                    self.validate_statements(diagnostics, body, false, true)
                }
                HirStatement::Task(task) => {
                    if task.initialization != initialization {
                        diagnostics.push(IrDiagnostic::error(
                            CompilerPhase::HirValidation,
                            "analog task initialization flag disagrees with its execution phase",
                            task.span,
                        ));
                    }
                    if !task.is_executable() {
                        diagnostics.push(IrDiagnostic::error(
                            CompilerPhase::HirValidation,
                            "invalid analog task kind or arguments",
                            task.span,
                        ));
                    }
                    for expression in task.expressions() {
                        self.validate_expr_ref(diagnostics, "analog task operand", expression);
                    }
                }
                HirStatement::Assignment(assignment) => {
                    self.validate_expr_ref(
                        diagnostics,
                        &format!("assignment '{}' expression", assignment.target_name),
                        &assignment.expr,
                    );
                    if let Some(index) = &assignment.index {
                        self.validate_expr_ref(
                            diagnostics,
                            &format!("assignment '{}' index", assignment.target_name),
                            index,
                        );
                    }

                    let target_index = usize::from(assignment.target);
                    if target_index >= self.variables.len() {
                        diagnostics.push(IrDiagnostic::error(
                            CompilerPhase::HirValidation,
                            format!(
                                "HIR assignment target {} is outside variable count {}",
                                assignment.target,
                                self.variables.len()
                            ),
                            assignment.span,
                        ));
                        continue;
                    }

                    self.validate_assignment_shape(diagnostics, assignment);
                }
                HirStatement::Loop(loop_statement) => {
                    self.validate_expr_ref(
                        diagnostics,
                        "loop condition",
                        &loop_statement.condition,
                    );
                    self.validate_statements(
                        diagnostics,
                        &loop_statement.body,
                        false,
                        initialization,
                    );
                }
            }
        }
    }

    /// Check the structured body against the flat lists it duplicates.
    ///
    /// The two are produced by one walk, so they must agree: every region
    /// contribution carries the id of the flat contribution recorded at the
    /// same program point, and the body must account for all of them. If that
    /// correspondence ever slips, a CFG built from the body would stamp the
    /// wrong branch — so it is checked, not assumed.
    fn validate_body(&self, diagnostics: &mut Vec<IrDiagnostic>) {
        let flat_phases = self
            .statements
            .iter()
            .filter_map(|statement| {
                if let HirStatement::Initialization { phase, span, .. } = statement {
                    Some((*phase, *span))
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        let structured_phases = self
            .body
            .iter()
            .filter_map(|region| {
                if let HirRegion::Initialization { phase, span, .. } = region {
                    Some((*phase, *span))
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        if flat_phases != structured_phases
            || flat_phases.iter().any(|(phase, _)| {
                *phase == rspice_veriloga_runtime::AnalogEvaluationPhase::Evaluation
            })
        {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                "initialization regions disagree with the executable phase order",
            ));
        }
        self.validate_task_correspondence(diagnostics);
        let mut expected_contribution = 0usize;
        self.validate_regions(
            diagnostics,
            &self.body,
            &mut expected_contribution,
            true,
            false,
        );

        if expected_contribution != self.contributions.len() {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                format!(
                    "HIR body holds {} contributions but the module records {}",
                    expected_contribution,
                    self.contributions.len()
                ),
            ));
        }
    }

    fn validate_task_correspondence(&self, diagnostics: &mut Vec<IrDiagnostic>) {
        type Task = crate::analog_tasks::AnalogTaskCall<HirExprRef, SourceSpanRef>;
        fn collect<'a>(
            statements: &'a [HirStatement],
            tasks: &mut HashMap<u32, &'a Task>,
            diagnostics: &mut Vec<IrDiagnostic>,
        ) {
            for statement in statements {
                match statement {
                    HirStatement::Initialization { body, .. } => collect(body, tasks, diagnostics),
                    HirStatement::Task(task) => {
                        if tasks.insert(task.site, task).is_some() {
                            diagnostics.push(IrDiagnostic::error(
                                CompilerPhase::HirValidation,
                                "duplicate analog task site",
                                task.span,
                            ));
                        }
                    }
                    HirStatement::Loop(loop_) => collect(&loop_.body, tasks, diagnostics),
                    HirStatement::Assignment(_) => {}
                }
            }
        }
        fn validate(
            model: &HirModel,
            regions: &[HirRegion],
            tasks: &mut HashMap<u32, &Task>,
            diagnostics: &mut Vec<IrDiagnostic>,
        ) {
            for region in regions {
                match region {
                    HirRegion::Task(task) => {
                        let Some(executed) = tasks.remove(&task.site) else {
                            diagnostics.push(IrDiagnostic::error(
                                CompilerPhase::HirValidation,
                                "analog task region has no unique executable site",
                                task.span,
                            ));
                            continue;
                        };
                        let same = task.guard.is_none()
                            && task.kind == executed.kind
                            && task.span == executed.span
                            && task.initialization == executed.initialization
                            && task.instance == executed.instance
                            && task.arguments.len() == executed.arguments.len()
                            && task.arguments.iter().zip(&executed.arguments).all(
                                |(body, flat)| {
                                    use crate::analog_tasks::AnalogTaskOperand::*;
                                    match (body, flat) {
                                        (Real(body), Real(flat))
                                        | (Integer(body), Integer(flat)) => {
                                            model.executed_correspondence.executed(body.id)
                                                == Some(flat.id)
                                        }
                                        (String(body), String(flat)) => body == flat,
                                        (
                                            StringIndex {
                                                index: body,
                                                values,
                                            },
                                            StringIndex {
                                                index: flat,
                                                values: table,
                                            },
                                        ) => {
                                            values == table
                                                && model.executed_correspondence.executed(body.id)
                                                    == Some(flat.id)
                                        }
                                        _ => false,
                                    }
                                },
                            );
                        if !same {
                            diagnostics.push(IrDiagnostic::error(
                                CompilerPhase::HirValidation,
                                "analog task region disagrees with its executable site",
                                task.span,
                            ));
                        }
                    }
                    HirRegion::Conditional {
                        then_body,
                        else_body,
                        ..
                    } => {
                        validate(model, then_body, tasks, diagnostics);
                        validate(model, else_body, tasks, diagnostics);
                    }
                    HirRegion::Loop { body, .. } | HirRegion::Initialization { body, .. } => {
                        validate(model, body, tasks, diagnostics)
                    }
                    HirRegion::Assignment(_) | HirRegion::Contribution(_) => {}
                }
            }
        }
        let mut tasks = HashMap::new();
        collect(&self.statements, &mut tasks, diagnostics);
        validate(self, &self.body, &mut tasks, diagnostics);
        for task in tasks.values() {
            diagnostics.push(IrDiagnostic::error(
                CompilerPhase::HirValidation,
                "executable analog task has no structured region",
                task.span,
            ));
        }
    }

    fn validate_regions(
        &self,
        diagnostics: &mut Vec<IrDiagnostic>,
        regions: &[HirRegion],
        next_contribution: &mut usize,
        allow_initialization: bool,
        initialization: bool,
    ) {
        for region in regions {
            match region {
                HirRegion::Initialization { phase, body, span } => {
                    if !allow_initialization
                        || *phase == rspice_veriloga_runtime::AnalogEvaluationPhase::Evaluation
                    {
                        diagnostics.push(IrDiagnostic::error(CompilerPhase::HirValidation, "initialization region must be a top-level declaration or initialization phase", *span));
                    }
                    self.validate_regions(diagnostics, body, next_contribution, false, true)
                }
                HirRegion::Task(task) => {
                    if task.initialization != initialization {
                        diagnostics.push(IrDiagnostic::error(CompilerPhase::HirValidation, "analog task region initialization flag disagrees with its execution phase", task.span));
                    }
                    for expression in task.expressions() {
                        self.validate_expr_ref(diagnostics, "analog task operand", expression);
                    }
                }
                HirRegion::Assignment(assignment) => {
                    self.validate_expr_ref(
                        diagnostics,
                        &format!("region assignment '{}' expression", assignment.target_name),
                        &assignment.expr,
                    );
                    if let Some(index) = &assignment.index {
                        self.validate_expr_ref(
                            diagnostics,
                            &format!("region assignment '{}' index", assignment.target_name),
                            index,
                        );
                    }

                    let target_index = usize::from(assignment.target);
                    if target_index >= self.variables.len() {
                        diagnostics.push(IrDiagnostic::error(
                            CompilerPhase::HirValidation,
                            format!(
                                "HIR region assignment target {} is outside variable count {}",
                                assignment.target,
                                self.variables.len()
                            ),
                            assignment.span,
                        ));
                        continue;
                    }

                    self.validate_assignment_shape(diagnostics, assignment);
                }
                HirRegion::Contribution(contribution) => {
                    if initialization {
                        diagnostics.push(IrDiagnostic::error(
                            CompilerPhase::HirValidation,
                            "analog contributions cannot execute during initialization",
                            contribution.span,
                        ));
                    }
                    self.validate_expr_ref(
                        diagnostics,
                        &format!("region contribution '{}' expression", contribution.branch),
                        &contribution.expression,
                    );

                    // An equation's statements share its id: a repeated id
                    // names a current equation met earlier in the walk.
                    let index = usize::from(contribution.id);
                    let repeated = index < *next_contribution
                        && contribution.kind == HirContributionKind::Current
                        && self
                            .contributions
                            .get(index)
                            .is_some_and(|flat| flat.kind == HirContributionKind::Current);
                    if index != *next_contribution && !repeated {
                        diagnostics.push(IrDiagnostic::error(
                            CompilerPhase::HirValidation,
                            format!(
                                "HIR region contribution id {} is out of walk order; expected {}",
                                contribution.id, next_contribution
                            ),
                            contribution.span,
                        ));
                    } else if let Some(flat) = self.contributions.get(index) {
                        if flat.branch != contribution.branch
                            || flat.kind != contribution.kind
                            || flat.equation_abstol != contribution.equation_abstol
                        {
                            diagnostics.push(IrDiagnostic::error(
                                CompilerPhase::HirValidation,
                                format!(
                                    "HIR region contribution {} targets '{}' but the flat form targets '{}'",
                                    contribution.id, contribution.branch, flat.branch
                                ),
                                contribution.span,
                            ));
                        }
                    } else {
                        diagnostics.push(IrDiagnostic::error(
                            CompilerPhase::HirValidation,
                            format!(
                                "HIR region contribution id {} is outside contribution count {}",
                                contribution.id,
                                self.contributions.len()
                            ),
                            contribution.span,
                        ));
                    }

                    if !repeated {
                        *next_contribution += 1;
                    }
                }
                HirRegion::Conditional {
                    condition,
                    then_body,
                    else_body,
                    ..
                } => {
                    self.validate_expr_ref(diagnostics, "region condition", condition);
                    self.validate_regions(
                        diagnostics,
                        then_body,
                        next_contribution,
                        false,
                        initialization,
                    );
                    self.validate_regions(
                        diagnostics,
                        else_body,
                        next_contribution,
                        false,
                        initialization,
                    );
                }
                HirRegion::Loop {
                    condition, body, ..
                } => {
                    self.validate_expr_ref(diagnostics, "region loop condition", condition);
                    self.validate_regions(
                        diagnostics,
                        body,
                        next_contribution,
                        false,
                        initialization,
                    );
                }
            }
        }
    }

    fn validate_expr_ref(
        &self,
        diagnostics: &mut Vec<IrDiagnostic>,
        owner: &str,
        expr_ref: &HirExprRef,
    ) {
        let index = usize::from(expr_ref.id);
        let Some(expression) = self.expressions.get(index) else {
            diagnostics.push(IrDiagnostic::error(
                CompilerPhase::HirValidation,
                format!(
                    "HIR expression ref {} id {} is outside expression arena length {}",
                    owner,
                    expr_ref.id,
                    self.expressions.len()
                ),
                expr_ref.span,
            ));
            return;
        };

        let actual_kind = expression.kind.label();
        if expr_ref.kind.as_str() != actual_kind {
            diagnostics.push(IrDiagnostic::error(
                CompilerPhase::HirValidation,
                format!(
                    "HIR expression ref {} kind '{}' does not match '{}'",
                    owner, expr_ref.kind, actual_kind
                ),
                expr_ref.span,
            ));
        }
    }

    fn validate_assignment_shape(
        &self,
        diagnostics: &mut Vec<IrDiagnostic>,
        assignment: &HirAssignment,
    ) {
        let target_variable = &self.variables[usize::from(assignment.target)];
        let array_by_name = self
            .arrays
            .iter()
            .find(|array| array.name == assignment.target_name);
        let array_by_base = self
            .arrays
            .iter()
            .find(|array| array.base == assignment.target);

        if assignment.index.is_some() {
            if let Some(array) = array_by_name {
                if assignment.target != array.base {
                    diagnostics.push(IrDiagnostic::error(
                        CompilerPhase::HirValidation,
                        format!(
                            "HIR indexed assignment '{}' target {} must match array base {}",
                            assignment.target_name, assignment.target, array.base
                        ),
                        assignment.span,
                    ));
                }
            } else if let Some(array) = array_by_base {
                diagnostics.push(IrDiagnostic::error(
                    CompilerPhase::HirValidation,
                    format!(
                        "HIR indexed assignment target name '{}' does not match array '{}'",
                        assignment.target_name, array.name
                    ),
                    assignment.span,
                ));
            } else {
                if assignment.target_name != target_variable.name {
                    diagnostics.push(IrDiagnostic::error(
                        CompilerPhase::HirValidation,
                        format!(
                            "HIR assignment target name '{}' does not match variable '{}'",
                            assignment.target_name, target_variable.name
                        ),
                        assignment.span,
                    ));
                }

                diagnostics.push(IrDiagnostic::error(
                    CompilerPhase::HirValidation,
                    format!(
                        "HIR scalar assignment '{}' must not have an index",
                        assignment.target_name
                    ),
                    assignment.span,
                ));
            }
        } else if let Some(array) = array_by_name {
            diagnostics.push(IrDiagnostic::error(
                CompilerPhase::HirValidation,
                format!(
                    "HIR array assignment '{}' must include an index",
                    array.name
                ),
                assignment.span,
            ));
        } else if assignment.target_name != target_variable.name {
            diagnostics.push(IrDiagnostic::error(
                CompilerPhase::HirValidation,
                format!(
                    "HIR assignment target name '{}' does not match variable '{}'",
                    assignment.target_name, target_variable.name
                ),
                assignment.span,
            ));
        }
    }

    fn known_node_names(&self) -> HashSet<SmolStr> {
        let mut known = HashSet::new();
        known.insert("0".into());
        known.extend(self.ports.iter().map(|port| port.name.clone()));
        known.extend(self.internal_nodes.iter().map(|node| node.name.clone()));
        known.extend(self.ground_nodes.iter().cloned());
        known
    }

    pub(crate) fn known_value_symbol_names(&self) -> HashSet<SmolStr> {
        let mut known = HashSet::new();
        for parameter in &self.parameters {
            known.insert(parameter.name.clone());
        }
        known.extend(self.variables.iter().map(|variable| variable.name.clone()));
        known.extend(self.arrays.iter().map(|array| array.name.clone()));
        known.extend(self.ports.iter().map(|port| port.name.clone()));
        known.extend(self.internal_nodes.iter().map(|node| node.name.clone()));
        known.extend(self.ground_nodes.iter().cloned());
        known
    }

    fn declared_branch_names(&self) -> HashSet<SmolStr> {
        self.branches
            .iter()
            .filter(|branch| !branch.name.is_empty())
            .map(|branch| branch.name.clone())
            .collect()
    }
}

/// The names an identifier expression may read, and those of them it may
/// read only through an index: local arrays and array parameters.
struct ValueSymbols {
    known: HashSet<SmolStr>,
    indexed: HashSet<SmolStr>,
}

/// Call name given to a discrete-domain expression that reached HIR lowering.
///
/// No function registry defines it, so CFG lowering refuses it by name. It
/// exists only so that this structurally unreachable case fails closed instead
/// of silently becoming a real constant.
const UNLOWERABLE_DIGITAL_CALL: &str = "__rspice_unlowerable_digital";

const fn default_true() -> bool {
    true
}

fn validate_dense_port_ids(diagnostics: &mut Vec<IrDiagnostic>, ports: &[HirPort]) {
    for (expected, port) in ports.iter().enumerate() {
        let expected = u32::try_from(expected).expect("HIR port count exceeds u32::MAX");
        if port.id.index() != expected {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                format!(
                    "HIR port IDs must be dense: expected PortId({}) at index {}, found {}",
                    expected, expected, port.id
                ),
            ));
        }
    }
}

/// Every terminal belongs to exactly one formal port, and the lanes of one
/// formal port share the direction and discipline the port is reported with.
fn validate_formal_ports(
    diagnostics: &mut Vec<IrDiagnostic>,
    ports: &[HirPort],
    formal_ports: &[HirFormalPort],
    node_aliases: &[HirNodeAlias],
) {
    // An aliased net is a hidden terminal: one of the trailing ports, in call
    // order, that no formal port owns.
    let hidden = ports.len().saturating_sub(node_aliases.len());
    if node_aliases.len() > ports.len()
        || ports[hidden..]
            .iter()
            .zip(node_aliases)
            .any(|(port, alias)| port.name != alias.net)
    {
        diagnostics.push(IrDiagnostic::global_error(
            CompilerPhase::HirValidation,
            "HIR node aliases must name the trailing terminals in call order".to_string(),
        ));
    }
    let ports = &ports[..hidden];
    let mut owner = vec![None; ports.len()];
    for formal in formal_ports {
        let mut error = |detail: String| {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                format!("HIR formal port '{}' {detail}", formal.name),
            ));
        };
        let Some(first) = formal.lanes.first() else {
            error("binds no terminal".into());
            continue;
        };
        let Some(first) = ports.get(usize::from(*first)) else {
            error(format!("names missing terminal {first}"));
            continue;
        };
        for lane in &formal.lanes {
            let Some(port) = ports.get(usize::from(*lane)) else {
                error(format!("names missing terminal {lane}"));
                continue;
            };
            if let Some(previous) = owner[usize::from(*lane)].replace(&formal.name) {
                error(format!(
                    "shares terminal '{}' with formal port '{previous}'",
                    port.name
                ));
            }
            if port.direction != first.direction || port.discipline != first.discipline {
                error(format!(
                    "lane '{}' disagrees with lane '{}' on direction or discipline",
                    port.name, first.name
                ));
            }
        }
    }
    for (port, owner) in ports.iter().zip(&owner) {
        if owner.is_none() {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                format!("HIR terminal '{}' belongs to no formal port", port.name),
            ));
        }
    }
}

fn validate_dense_parameter_ids(diagnostics: &mut Vec<IrDiagnostic>, parameters: &[HirParameter]) {
    for (expected, parameter) in parameters.iter().enumerate() {
        let expected = u32::try_from(expected).expect("HIR parameter count exceeds u32::MAX");
        if parameter.id.index() != expected {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                format!(
                    "HIR parameter IDs must be dense: expected ParamId({}) at index {}, found {}",
                    expected, expected, parameter.id
                ),
            ));
        }
    }
}

fn validate_dense_variable_ids(diagnostics: &mut Vec<IrDiagnostic>, variables: &[HirVariable]) {
    for (expected, variable) in variables.iter().enumerate() {
        let expected = u32::try_from(expected).expect("HIR variable count exceeds u32::MAX");
        if variable.id.index() != expected {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                format!(
                    "HIR variable IDs must be dense: expected VariableId({}) at index {}, found {}",
                    expected, expected, variable.id
                ),
            ));
        }
    }
}

fn validate_dense_array_ids(diagnostics: &mut Vec<IrDiagnostic>, arrays: &[HirArray]) {
    for (expected, array) in arrays.iter().enumerate() {
        let expected = u32::try_from(expected).expect("HIR array count exceeds u32::MAX");
        if array.id.index() != expected {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                format!(
                    "HIR array IDs must be dense: expected ArrayId({}) at index {}, found {}",
                    expected, expected, array.id
                ),
            ));
        }
    }
}

fn validate_dense_branch_ids(diagnostics: &mut Vec<IrDiagnostic>, branches: &[HirBranch]) {
    for (expected, branch) in branches.iter().enumerate() {
        let expected = u32::try_from(expected).expect("HIR branch count exceeds u32::MAX");
        if branch.id.index() != expected {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                format!(
                    "HIR branch IDs must be dense: expected BranchId({}) at index {}, found {}",
                    expected, expected, branch.id
                ),
            ));
        }
    }
}

fn validate_dense_contribution_ids(
    diagnostics: &mut Vec<IrDiagnostic>,
    contributions: &[HirContribution],
) {
    for (expected, contribution) in contributions.iter().enumerate() {
        let expected = u32::try_from(expected).expect("HIR contribution count exceeds u32::MAX");
        if contribution.id.index() != expected {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                format!(
                    "HIR contribution IDs must be dense: expected ContributionId({}) at index {}, found {}",
                    expected, expected, contribution.id
                ),
            ));
        }
    }
}

fn validate_dense_internal_node_ids(
    diagnostics: &mut Vec<IrDiagnostic>,
    internal_nodes: &[HirInternalNode],
) {
    for (expected, internal_node) in internal_nodes.iter().enumerate() {
        let expected = u32::try_from(expected).expect("HIR internal node count exceeds u32::MAX");
        if internal_node.id.index() != expected {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                format!(
                    "HIR internal node IDs must be dense: expected NodeId({}) at index {}, found {}",
                    expected, expected, internal_node.id
                ),
            ));
        }

        if internal_node
            .laplace_abstol
            .is_some_and(|tol| !internal_node.is_state || !tol.is_finite() || tol <= 0.0)
        {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                format!("Invalid Laplace tolerance on node {}", internal_node.name),
            ));
        }

        if internal_node.index != internal_node.id.index() {
            diagnostics.push(IrDiagnostic::global_error(
                CompilerPhase::HirValidation,
                format!(
                    "HIR internal node index {} does not match id {}",
                    internal_node.index, internal_node.id
                ),
            ));
        }
    }
}

fn is_valid_contribution_branch(
    branch: &str,
    known_nodes: &HashSet<SmolStr>,
    declared_branches: &HashSet<SmolStr>,
) -> bool {
    if declared_branches.contains(branch) {
        return true;
    }

    if let Some((pos, neg)) = branch.split_once(',') {
        return known_nodes.contains(pos) && known_nodes.contains(neg);
    }

    known_nodes.contains(branch)
}

/// Lower one executed statement, recording the root each analog site produced.
///
/// The record is what the body lowering pairs against; it is written here
/// rather than derived later because here is the only place the site stamp and
/// the freshly minted id are both in hand.
fn lower_statement(
    lowerer: &mut HirLowerer,
    statement: &AnalyzedStatement,
    executed_sites: &mut HashMap<AnalogSiteId, ExecutedSite>,
) -> HirStatement {
    match statement {
        AnalyzedStatement::Initialization {
            phase, body, span, ..
        } => HirStatement::Initialization {
            phase: *phase,
            body: body
                .iter()
                .map(|statement| lower_statement(lowerer, statement, executed_sites))
                .collect(),
            span: SourceSpanRef::from(*span),
        },
        AnalyzedStatement::Task(task) => {
            let lowered = task.map(SourceSpanRef::from(task.span), |expression| {
                lowerer.lower_expr(expression)
            });
            let arguments = lowered
                .expressions()
                .skip(usize::from(lowered.guard.is_some()))
                .map(|expression| expression.id)
                .collect();
            lowerer.task_arguments.insert(task.site, arguments);
            HirStatement::Task(lowered)
        }
        AnalyzedStatement::Assignment(assignment) => {
            let index = assignment
                .index
                .as_ref()
                .map(|expr| lowerer.lower_expr(expr));
            let expr = lowerer.lower_expr(&assignment.expression);
            executed_sites.insert(
                assignment.site,
                ExecutedSite {
                    value: expr.id,
                    value_guard: assignment.expression_guard,
                    index: index.as_ref().map(|index| index.id),
                    equation_abstol: None,
                    contribution: None,
                },
            );
            HirStatement::Assignment(HirAssignment {
                occurrence_source: assignment.occurrence_source,
                target: VariableId::from(assignment.var_index),
                target_name: assignment.target.clone(),
                index,
                expr,
                expr_type: CanonicalValueType::from(assignment.expr_type),
                span: SourceSpanRef::from(assignment.span),
                unfiltered_initial_step_guard: assignment.unfiltered_initial_step_guard.clone(),
            })
        }
        AnalyzedStatement::Loop(loop_statement) => {
            let condition = lowerer.lower_expr(&loop_statement.condition);
            executed_sites.insert(
                loop_statement.site,
                ExecutedSite {
                    value: condition.id,
                    value_guard: loop_statement.condition_guard,
                    index: None,
                    equation_abstol: None,
                    contribution: None,
                },
            );
            HirStatement::Loop(HirLoop {
                condition,
                body: loop_statement
                    .body
                    .iter()
                    .map(|statement| lower_statement(lowerer, statement, executed_sites))
                    .collect(),
                span: SourceSpanRef::from(loop_statement.span),
            })
        }
    }
}

/// Lower one region, numbering contributions in the order the analyzer met them
/// and pairing each authored expression with its executed twin.
fn lower_region(
    lowerer: &mut HirLowerer,
    next_contribution: &mut usize,
    region: &AnalyzedRegion,
    executed_sites: &HashMap<AnalogSiteId, ExecutedSite>,
    correspondence: &mut CorrespondenceBuilder,
) -> HirRegion {
    match region {
        AnalyzedRegion::Initialization { phase, body, span } => HirRegion::Initialization {
            phase: *phase,
            body: body
                .iter()
                .map(|region| {
                    lower_region(
                        lowerer,
                        next_contribution,
                        region,
                        executed_sites,
                        correspondence,
                    )
                })
                .collect(),
            span: SourceSpanRef::from(*span),
        },
        AnalyzedRegion::Task(task) => {
            let arguments = lowerer
                .task_arguments
                .get(&task.site)
                .cloned()
                .unwrap_or_default();
            let mut argument_index = 0;
            let lowered = task.map(SourceSpanRef::from(task.span), |expression| {
                let start = lowerer.expressions.len();
                let lowered = lowerer.lower_expr(expression);
                if let Some(&executed) = arguments.get(argument_index) {
                    correspondence.pair(&lowerer.expressions, start, lowered.id, executed);
                }
                argument_index += 1;
                lowered
            });
            HirRegion::Task(lowered)
        }
        AnalyzedRegion::Assignment(assignment) => {
            let executed = executed_sites.get(&assignment.site).copied();
            let index = assignment.index.as_ref().map(|expr| {
                let start = lowerer.expressions.len();
                let lowered = lowerer.lower_expr(expr);
                // An array index is never guarded: the fallback re-reads the
                // same element, so only the value is wrapped.
                if let Some(executed_index) = executed.and_then(|site| site.index) {
                    correspondence.pair(&lowerer.expressions, start, lowered.id, executed_index);
                }
                lowered
            });
            let start = lowerer.expressions.len();
            let expr = lowerer.lower_expr(&assignment.expression);
            pair_authored(lowerer, correspondence, executed, start, expr.id);
            HirRegion::Assignment(HirAssignment {
                occurrence_source: assignment.occurrence_source,
                target: VariableId::from(assignment.var_index),
                target_name: assignment.target.clone(),
                index,
                expr,
                expr_type: CanonicalValueType::from(assignment.expr_type),
                span: SourceSpanRef::from(assignment.span),
                unfiltered_initial_step_guard: assignment.unfiltered_initial_step_guard.clone(),
            })
        }
        AnalyzedRegion::Contribution(contribution) => {
            // The statements of one equation share its id; the first to be
            // met in the walk is the next one.
            let executed = executed_sites.get(&contribution.site).copied();
            let id = executed
                .and_then(|site| site.contribution)
                .unwrap_or_else(|| ContributionId::from(*next_contribution));
            *next_contribution = (*next_contribution).max(usize::from(id) + 1);
            let start = lowerer.expressions.len();
            let expression = lowerer.lower_expr(&contribution.expression);
            pair_authored(lowerer, correspondence, executed, start, expression.id);
            HirRegion::Contribution(HirContribution {
                id,
                branch: contribution.branch.clone(),
                declared_branch: contribution.declared_branch.clone(),
                kind: contribution_kind(contribution.indirect, contribution.is_current),
                // Tolerances are immutable configuration expressions, shared
                // by the authored body and its executed contribution.
                equation_abstol: executed.and_then(|site| site.equation_abstol).map(|id| {
                    let expression = &lowerer.expressions[usize::from(id)];
                    HirExprRef {
                        id,
                        kind: expression.kind.label().into(),
                        span: expression.span,
                    }
                }),
                expression,
                expr_type: CanonicalValueType::from(contribution.expr_type),
                span: SourceSpanRef::from(contribution.span),
            })
        }
        AnalyzedRegion::Conditional {
            condition,
            condition_site,
            then_body,
            else_body,
            span,
        } => {
            let executed = condition_site.and_then(|site| executed_sites.get(&site).copied());
            let start = lowerer.expressions.len();
            let condition = lowerer.lower_expr(condition);
            pair_authored(lowerer, correspondence, executed, start, condition.id);
            let then_body = lower_regions(
                lowerer,
                next_contribution,
                then_body,
                executed_sites,
                correspondence,
            );
            let else_body = lower_regions(
                lowerer,
                next_contribution,
                else_body,
                executed_sites,
                correspondence,
            );
            HirRegion::Conditional {
                condition,
                then_body,
                else_body,
                span: SourceSpanRef::from(*span),
            }
        }
        AnalyzedRegion::Loop {
            condition,
            site,
            body,
            span,
        } => {
            let executed = executed_sites.get(site).copied();
            let start = lowerer.expressions.len();
            let condition = lowerer.lower_expr(condition);
            pair_authored(lowerer, correspondence, executed, start, condition.id);
            let body = lower_regions(
                lowerer,
                next_contribution,
                body,
                executed_sites,
                correspondence,
            );
            HirRegion::Loop {
                condition,
                body,
                span: SourceSpanRef::from(*span),
            }
        }
    }
}

/// Record the run pairing a just-lowered authored subtree with its executed twin.
fn pair_authored(
    lowerer: &HirLowerer,
    correspondence: &mut CorrespondenceBuilder,
    executed: Option<ExecutedSite>,
    start: usize,
    root: ExprId,
) {
    let Some(executed) = executed else { return };
    let Some(authored) = executed.authored(&lowerer.expressions) else {
        return;
    };
    correspondence.pair(&lowerer.expressions, start, root, authored);
}

fn lower_regions(
    lowerer: &mut HirLowerer,
    next_contribution: &mut usize,
    regions: &[AnalyzedRegion],
    executed_sites: &HashMap<AnalogSiteId, ExecutedSite>,
    correspondence: &mut CorrespondenceBuilder,
) -> Vec<HirRegion> {
    regions
        .iter()
        .map(|region| {
            lower_region(
                lowerer,
                next_contribution,
                region,
                executed_sites,
                correspondence,
            )
        })
        .collect()
}

#[derive(Debug, Default)]
struct HirLowerer {
    expressions: Vec<HirExpression>,
    integration_tolerances: std::collections::BTreeMap<ExprId, HirExprRef>,
    task_arguments: HashMap<u32, Vec<ExprId>>,
    declared_branches: HashSet<SmolStr>,
    replication_work: usize,
}

impl HirLowerer {
    fn new(declared_branches: HashSet<SmolStr>) -> Self {
        Self {
            expressions: Vec::new(),
            integration_tolerances: Default::default(),
            task_arguments: HashMap::new(),
            declared_branches,
            replication_work: 0,
        }
    }

    /// `left + right`, of two expressions already lowered.
    fn push_sum(&mut self, left: HirExprRef, right: HirExprRef) -> HirExprRef {
        let id = ExprId::from(self.expressions.len());
        let span = left.span;
        self.expressions.push(HirExpression {
            id,
            kind: HirExprKind::Binary {
                op: format!("{:?}", BinaryOp::Add).into(),
                left: left.id,
                right: right.id,
            },
            span,
        });
        HirExprRef {
            id,
            kind: "binary".into(),
            span,
        }
    }

    fn lower_expr(&mut self, expr: &Expression) -> HirExprRef {
        if let Expression::Conditional(conditional) = expr {
            return self.lower_conditional_chain(conditional);
        }
        let kind_label = expression_kind(expr);
        let span = SourceSpanRef::from(expr.span());
        let kind = self.lower_expr_kind(expr);
        let id = ExprId::from(self.expressions.len());

        self.expressions.push(HirExpression { id, kind, span });

        HirExprRef {
            id,
            kind: kind_label,
            span,
        }
    }

    /// Lower a right-nested `?:` chain in a loop, pushing the expressions
    /// lowering each arm's else-branch in turn would push, in the same order:
    /// every arm's condition and then-branch, the last else-branch, then one
    /// conditional per arm from the innermost out.
    fn lower_conditional_chain(&mut self, conditional: &crate::ast::ConditionalExpr) -> HirExprRef {
        let (arms, tail) = conditional.chain();
        let mut lowered = Vec::with_capacity(arms.len());
        for arm in &arms {
            let condition = self.lower_expr(&arm.condition).id;
            lowered.push((condition, self.lower_expr(&arm.then_expr).id));
        }
        let mut else_expr = self.lower_expr(tail);
        for (arm, (condition, then_expr)) in arms.iter().zip(lowered).rev() {
            let id = ExprId::from(self.expressions.len());
            let span = SourceSpanRef::from(arm.span);
            self.expressions.push(HirExpression {
                id,
                kind: HirExprKind::Conditional {
                    condition,
                    then_expr,
                    else_expr: else_expr.id,
                },
                span,
            });
            else_expr = HirExprRef {
                id,
                kind: "conditional".into(),
                span,
            };
        }
        else_expr
    }

    fn lower_expr_kind(&mut self, expr: &Expression) -> HirExprKind {
        match expr {
            // A discrete-domain expression has no continuous-domain lowering.
            // Semantic analysis refuses one before any module reaches HIR, so
            // this arm is unreachable through the compiler's own pipeline; it
            // lowers to a call no registry defines so that a module arriving
            // by some other route fails closed in CFG lowering rather than
            // acquiring a number it does not have.
            Expression::Digital(digital) => HirExprKind::Call {
                name: SmolStr::new(format!(
                    "{UNLOWERABLE_DIGITAL_CALL}_{}",
                    digital.construct().replace(['-', ' '], "_")
                )),
                args: Vec::new(),
            },
            Expression::NullArgument(_) => HirExprKind::NullArgument,
            Expression::Number(number) => HirExprKind::Number {
                value: number.value,
                raw: number.raw.clone(),
            },
            Expression::StringLit(string) => HirExprKind::StringLiteral {
                value: string.value.clone(),
            },
            Expression::Identifier(identifier) => {
                if let Some(value) = builtin_constant_value(identifier.name.as_str()) {
                    HirExprKind::Number {
                        value,
                        raw: identifier.name.clone(),
                    }
                } else {
                    HirExprKind::Identifier {
                        name: identifier.name.clone(),
                    }
                }
            }
            Expression::SystemFunction(function) => self
                .lower_noise_call(&function.name, &function.args)
                .unwrap_or_else(|| HirExprKind::SystemFunction {
                    name: function.name.clone(),
                    args: self.lower_expr_ids(&function.args),
                }),
            Expression::Binary(binary) => HirExprKind::Binary {
                op: format!("{:?}", binary.op).into(),
                left: self.lower_expr(&binary.left).id,
                right: self.lower_expr(&binary.right).id,
            },
            Expression::Unary(crate::ast::UnaryExpr {
                op: UnaryOp::ArrayIndex { lower, len },
                operand,
                ..
            }) => HirExprKind::ArrayIndex {
                operand: self.lower_expr(operand).id,
                lower: *lower,
                len: *len,
            },
            Expression::Unary(unary) => HirExprKind::Unary {
                // Scalar runtime lanes already use binary64. Preserve the
                // semantic conversion's identity without adding a runtime op.
                op: format!(
                    "{:?}",
                    if unary.op == UnaryOp::ToReal {
                        UnaryOp::Pos
                    } else {
                        unary.op
                    }
                )
                .into(),
                operand: self.lower_expr(&unary.operand).id,
            },
            Expression::Conditional(conditional) => HirExprKind::Conditional {
                condition: self.lower_expr(&conditional.condition).id,
                then_expr: self.lower_expr(&conditional.then_expr).id,
                else_expr: self.lower_expr(&conditional.else_expr).id,
            },
            Expression::Call(call) => {
                let (args, tolerance) = crate::semantic::integration_arguments(call);
                let kind =
                    self.lower_noise_call(&call.name, args)
                        .unwrap_or_else(|| HirExprKind::Call {
                            name: call.name.clone(),
                            args: self.lower_expr_ids(args),
                        });
                if let Some(operand) = tolerance {
                    let value = self.lower_expr(operand);
                    // lower_expr appends this call immediately after its children.
                    self.integration_tolerances
                        .insert(ExprId::from(self.expressions.len()), value);
                }
                kind
            }
            Expression::BranchAccess(access) => self.lower_branch_access_kind(access),
            Expression::ArrayAccess(array) => {
                let index = self.lower_expr(&array.index).id;
                let packed = array.packed.as_ref().map(|packed| HirPackedArrayIndex {
                    bit: self.lower_expr(&packed.bit).id,
                    layout: packed.layout,
                });
                HirExprKind::ArrayAccess {
                    packed,
                    array: array.array.clone(),
                    discrete_validity: array.discrete_validity.clone(),
                    index,
                }
            }
            Expression::ArrayLiteral(array) => HirExprKind::ArrayLiteral {
                elements: self.lower_array_literal_elements(&array.elements),
                assignment_pattern: array.assignment_pattern,
            },
            Expression::AnalogOperator(operator) => self.lower_analog_operator(operator),
            Expression::NoiseSource(source) => self.lower_noise_source(source),
        }
    }

    fn lower_expr_ids(&mut self, expressions: &[Expression]) -> Vec<ExprId> {
        expressions
            .iter()
            .map(|expr| self.lower_expr(expr).id)
            .collect()
    }

    /// Public source compilation materializes supported assignment-pattern
    /// replication in semantic analysis. This defensive path also handles a
    /// handcrafted `AnalyzedModule`: valid closed integer replication is
    /// lowered with shared child IDs, while malformed or unsafe retained
    /// replication becomes an unknown sentinel that canonical validation
    /// rejects. No untrusted AST can panic the lowering boundary.
    fn lower_array_literal_elements(&mut self, elements: &[ArrayLiteralElement]) -> Vec<ExprId> {
        self.lower_array_literal_elements_at_depth(elements, 0)
    }

    fn lower_array_literal_elements_at_depth(
        &mut self,
        elements: &[ArrayLiteralElement],
        depth: usize,
    ) -> Vec<ExprId> {
        let max_elements = crate::semantic::max_array_elements();
        let max_work = crate::semantic::max_replication_work();
        const MAX_DEPTH: usize = 128;

        if depth >= MAX_DEPTH {
            return elements
                .first()
                .map(|element| vec![self.lower_invalid_replication(element.span())])
                .unwrap_or_default();
        }

        let mut lowered = Vec::new();
        for element in elements {
            match element {
                ArrayLiteralElement::Value(expression) => {
                    lowered.push(self.lower_expr(expression).id);
                }
                ArrayLiteralElement::Replication(replication) => {
                    let Some(count) = exact_retained_replication_count(&replication.count)
                        .and_then(|count| usize::try_from(count).ok())
                    else {
                        lowered.push(self.lower_invalid_replication(replication.span));
                        continue;
                    };
                    if replication.elements.is_empty() {
                        lowered.push(self.lower_invalid_replication(replication.span));
                        continue;
                    }
                    let body = self
                        .lower_array_literal_elements_at_depth(&replication.elements, depth + 1);
                    let Some(additional) = count.checked_mul(body.len()) else {
                        lowered.push(self.lower_invalid_replication(replication.span));
                        continue;
                    };
                    let Some(projected) = lowered.len().checked_add(additional) else {
                        lowered.push(self.lower_invalid_replication(replication.span));
                        continue;
                    };
                    let Some(projected_work) = self.replication_work.checked_add(additional) else {
                        lowered.push(self.lower_invalid_replication(replication.span));
                        continue;
                    };
                    if projected > max_elements || projected_work > max_work {
                        lowered.push(self.lower_invalid_replication(replication.span));
                        continue;
                    }
                    if lowered.try_reserve(additional).is_err() {
                        lowered.push(self.lower_invalid_replication(replication.span));
                        continue;
                    }
                    self.replication_work = projected_work;
                    for _ in 0..count {
                        lowered.extend(body.iter().copied());
                    }
                }
            }
        }
        lowered
    }

    fn lower_invalid_replication(&mut self, span: crate::source::Span) -> ExprId {
        let id = ExprId::from(self.expressions.len());
        self.expressions.push(HirExpression {
            id,
            kind: HirExprKind::Identifier {
                name: "__rspice_invalid_retained_replication".into(),
            },
            span: SourceSpanRef::from(span),
        });
        id
    }

    fn lower_branch_access_kind(&self, access: &BranchAccess) -> HirExprKind {
        let Some(kind) = access.kind() else {
            // A malformed analyzed module must fail validation, rather than
            // silently assigning a physical role to an unresolved access.
            return HirExprKind::Identifier {
                name: "__rspice_unresolved_branch_access".into(),
            };
        };
        match access {
            BranchAccess::Nodes {
                access, pos, neg, ..
            } if neg.is_none() && self.declared_branches.contains(pos) => {
                HirExprKind::NamedBranchAccess {
                    access: access.clone(),
                    kind,
                    name: pos.clone(),
                }
            }
            BranchAccess::Nodes {
                access, pos, neg, ..
            } => HirExprKind::BranchAccess {
                access: access.clone(),
                kind,
                pos: pos.clone(),
                neg: neg.clone(),
            },
            BranchAccess::Branch { access, name, .. } if self.declared_branches.contains(name) => {
                HirExprKind::NamedBranchAccess {
                    access: access.clone(),
                    kind,
                    name: name.clone(),
                }
            }
            BranchAccess::Branch { access, name, .. } => HirExprKind::BranchAccess {
                access: access.clone(),
                kind,
                pos: name.clone(),
                neg: None,
            },
        }
    }

    fn lower_optional_expr_id(&mut self, expression: &Option<Box<Expression>>) -> Option<ExprId> {
        expression.as_ref().map(|expr| self.lower_expr(expr).id)
    }

    fn lower_analog_operator(&mut self, operator: &AnalogOperator) -> HirExprKind {
        let op = match operator {
            AnalogOperator::Limit {
                proposed,
                candidate,
                type_metadata,
                selector,
                ..
            } => HirAnalogOperator::Limit {
                proposed: self.lower_expr(proposed).id,
                candidate: self.lower_expr(candidate).id,
                type_metadata: self.lower_optional_expr_id(type_metadata),
                selector: selector.clone(),
            },
            AnalogOperator::LimiterArgument { argument, .. } => {
                HirAnalogOperator::LimiterArgument {
                    argument: (*argument).into(),
                }
            }
        };

        HirExprKind::AnalogOperator { op }
    }

    fn lower_noise_source(&mut self, source: &NoiseSource) -> HirExprKind {
        let assigned = match source {
            NoiseSource::White { process_id, .. }
            | NoiseSource::Flicker { process_id, .. }
            | NoiseSource::Table { process_id, .. } => *process_id,
        };
        // Missing identity is malformed analyzed input. Preserve a sentinel so
        // HIR/CFG validation fails closed instead of correlating unrelated
        // sites through an independently restarted counter.
        let process_id = assigned.unwrap_or(u32::MAX);
        match source {
            NoiseSource::White { power, name, .. } => HirExprKind::NoiseSource {
                process_id,
                source: "White".into(),
                operands: vec![self.lower_expr(power).id],
                name: name.clone(),
            },
            NoiseSource::Flicker {
                power,
                exponent,
                name,
                ..
            } => HirExprKind::NoiseSource {
                process_id,
                source: "Flicker".into(),
                operands: vec![self.lower_expr(power).id, self.lower_expr(exponent).id],
                name: name.clone(),
            },
            NoiseSource::Table {
                data,
                log_interp,
                name,
                ..
            } => HirExprKind::NoiseSource {
                process_id,
                source: if *log_interp { "TableLog" } else { "Table" }.into(),
                operands: self.lower_expr_ids(data),
                name: name.clone(),
            },
        }
    }

    fn lower_noise_call(&mut self, name: &SmolStr, args: &[Expression]) -> Option<HirExprKind> {
        let normalized = name.trim_start_matches('$').to_ascii_lowercase();
        let (source, operand_count) = match normalized.as_str() {
            "white_noise" if !args.is_empty() => ("White", 1),
            "flicker_noise" if args.len() >= 2 => ("Flicker", 2),
            "noise_table" if !args.is_empty() => ("Table", 1),
            "noise_table_log" if !args.is_empty() => ("TableLog", 1),
            _ => return None,
        };
        // Executable semantic lowering canonicalizes noise calls into the
        // typed NoiseSource form. A retained raw call is malformed input and
        // must not acquire a second, independently numbered identity stream.
        let process_id = u32::MAX;
        let label = args
            .get(operand_count)
            .and_then(|expression| match expression {
                Expression::StringLit(string) => Some(string.value.clone()),
                _ => None,
            });
        let operands = if matches!(source, "Table" | "TableLog") {
            match &args[0] {
                Expression::ArrayLiteral(array) => {
                    self.lower_array_literal_elements(&array.elements)
                }
                expression => vec![self.lower_expr(expression).id],
            }
        } else {
            self.lower_expr_ids(&args[..operand_count])
        };
        Some(HirExprKind::NoiseSource {
            process_id,
            source: source.into(),
            operands,
            name: label,
        })
    }
}

fn exact_retained_replication_count(expression: &Expression) -> Option<i64> {
    let evaluate = |expression| exact_retained_replication_count(expression);
    match expression {
        Expression::Number(number) => parse_integer_literal(number.raw.as_str()).ok().flatten(),
        Expression::Unary(unary) => {
            let value = evaluate(&unary.operand)?;
            match unary.op {
                UnaryOp::ToInteger => i32::try_from(value).ok().map(i64::from),
                UnaryOp::ToReal => None,
                UnaryOp::ArrayIndex { lower, len } => {
                    crate::array_index::checked_integer_array_slot(value, 0, len as usize, lower)
                        .ok()
                        .map(|value| value as i64)
                }
                UnaryOp::Pos => Some(value),
                UnaryOp::Neg => value.checked_neg(),
                UnaryOp::Not => Some(i64::from(value == 0)),
                UnaryOp::BitNot => Some(!value),
            }
        }
        Expression::Binary(binary) => {
            let left = evaluate(&binary.left)?;
            let right = evaluate(&binary.right)?;
            match binary.op {
                BinaryOp::CheckedValue | BinaryOp::DiscreteValue => None,
                BinaryOp::IntAdd
                | BinaryOp::IntSub
                | BinaryOp::IntMul
                | BinaryOp::IntDiv
                | BinaryOp::IntMod
                | BinaryOp::IntPow => crate::integer_runtime::integer_arithmetic(
                    binary.op.integer_arithmetic()?,
                    left as f64,
                    right as f64,
                )
                .ok()
                .map(|v| v as i64),
                BinaryOp::Add => left.checked_add(right),
                BinaryOp::Sub => left.checked_sub(right),
                BinaryOp::Mul => left.checked_mul(right),
                BinaryOp::Div => left.checked_div(right),
                BinaryOp::Mod => left.checked_rem(right),
                BinaryOp::Pow => left.checked_pow(u32::try_from(right).ok()?),
                BinaryOp::Eq => Some(i64::from(left == right)),
                BinaryOp::Ne => Some(i64::from(left != right)),
                BinaryOp::Lt => Some(i64::from(left < right)),
                BinaryOp::Le => Some(i64::from(left <= right)),
                BinaryOp::Gt => Some(i64::from(left > right)),
                BinaryOp::Ge => Some(i64::from(left >= right)),
                BinaryOp::And => Some(i64::from(left != 0 && right != 0)),
                BinaryOp::Or => Some(i64::from(left != 0 || right != 0)),
                BinaryOp::Shl => left.checked_shl(u32::try_from(right).ok()?),
                BinaryOp::Shr => left.checked_shr(u32::try_from(right).ok()?),
                BinaryOp::BitAnd => Some(left & right),
                BinaryOp::BitOr => Some(left | right),
                BinaryOp::BitXor => Some(left ^ right),
            }
        }
        Expression::Conditional(conditional) => {
            // A right-nested chain is followed in a loop.
            let mut conditional = conditional;
            loop {
                if evaluate(&conditional.condition)? != 0 {
                    break evaluate(&conditional.then_expr);
                }
                match &*conditional.else_expr {
                    Expression::Conditional(next) => conditional = next,
                    tail => break evaluate(tail),
                }
            }
        }
        _ => None,
    }
}

fn contribution_kind(indirect: bool, is_current: bool) -> HirContributionKind {
    if indirect {
        HirContributionKind::Indirect
    } else if is_current {
        HirContributionKind::Current
    } else {
        HirContributionKind::Potential
    }
}

/// Configuration expressions may depend on parameters and pure arithmetic only.
/// Iterate with a visited set so malformed serialized graphs cannot recurse.
pub(super) fn is_parameter_expression(
    expressions: &[HirExpression],
    root: ExprId,
    parameters: &HashSet<&str>,
) -> bool {
    let mut pending = vec![root];
    let mut seen = HashSet::new();
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        let Some(expression) = expressions.get(usize::from(id)) else {
            return false;
        };
        match &expression.kind {
            HirExprKind::Number { value, .. } if value.is_finite() => {}
            HirExprKind::Identifier { name } if parameters.contains(name.as_str()) => {}
            HirExprKind::Unary { operand, .. } | HirExprKind::ArrayIndex { operand, .. } => {
                pending.push(*operand)
            }
            HirExprKind::Binary { left, right, .. } => pending.extend([*left, *right]),
            HirExprKind::Conditional {
                condition,
                then_expr,
                else_expr,
            } => pending.extend([*condition, *then_expr, *else_expr]),
            HirExprKind::Call { name, args }
                if matches!(
                    name.as_str(),
                    "abs"
                        | "sqrt"
                        | "exp"
                        | "ln"
                        | "log"
                        | "log10"
                        | "sin"
                        | "cos"
                        | "tan"
                        | "sinh"
                        | "cosh"
                        | "tanh"
                        | "asin"
                        | "acos"
                        | "atan"
                        | "asinh"
                        | "acosh"
                        | "atanh"
                        | "expm1"
                        | "ln1p"
                        | "atan2"
                        | "hypot"
                        | "floor"
                        | "ceil"
                        | "min"
                        | "max"
                        | "pow"
                ) =>
            {
                pending.extend(args)
            }
            _ => return false,
        }
    }
    true
}

impl HirExprKind {
    /// The kind's name in diagnostics and artifact references.
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::NullArgument => "null_argument",
            Self::Number { .. } => "number",
            Self::StringLiteral { .. } => "string",
            Self::Identifier { .. } => "identifier",
            Self::SystemFunction { .. } => "system_function",
            Self::Binary { .. } => "binary",
            Self::Unary { .. } => "unary",
            Self::ArrayIndex { .. } => "array-index",
            Self::Conditional { .. } => "conditional",
            Self::Call { .. } => "call",
            Self::BranchAccess { .. } | Self::NamedBranchAccess { .. } => "branch_access",
            Self::ArrayAccess { .. } => "array_access",
            Self::ArrayLiteral { .. } => "array_literal",
            Self::AnalogOperator { .. } => "analog_operator",
            Self::NoiseSource { .. } => "noise_source",
        }
    }
}

fn expression_kind(expr: &Expression) -> SmolStr {
    match expr {
        Expression::NullArgument(_) => "null_argument",
        Expression::Number(_) => "number",
        Expression::StringLit(_) => "string",
        Expression::Identifier(_) => "identifier",
        Expression::SystemFunction(_) => "system_function",
        Expression::Binary(_) => "binary",
        Expression::Unary(_) => "unary",
        Expression::Conditional(_) => "conditional",
        Expression::Call(_) => "call",
        Expression::BranchAccess(_) => "branch_access",
        Expression::ArrayAccess(_) => "array_access",
        Expression::ArrayLiteral(_) => "array_literal",
        Expression::AnalogOperator(_) => "analog_operator",
        Expression::NoiseSource(_) => "noise_source",
        Expression::Digital(_) => "digital",
    }
    .into()
}

const fn canonical_default_transition() -> f64 {
    1.0e-9
}

fn builtin_constant_value(name: &str) -> Option<f64> {
    match name {
        "M_PI" | "P_PI" => Some(std::f64::consts::PI),
        "M_E" | "P_E" => Some(std::f64::consts::E),
        "M_LN2" => Some(std::f64::consts::LN_2),
        "M_LN10" => Some(std::f64::consts::LN_10),
        "M_LOG2E" => Some(std::f64::consts::LOG2_E),
        "M_LOG10E" => Some(std::f64::consts::LOG10_E),
        "M_SQRT2" => Some(std::f64::consts::SQRT_2),
        "inf" => Some(f64::INFINITY),
        _ => None,
    }
}
