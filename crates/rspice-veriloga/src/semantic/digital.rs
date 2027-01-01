//! Semantic analysis of the discrete (IEEE 1364-2005) half of a module.
//!
//! This pass resolves and validates the digital grammar before canonical
//! process lowering:
//!
//!   * every declared signal has a resolvable, bounded shape;
//!   * every identifier a process reads or writes is declared;
//!   * every assignment writes something it is allowed to write;
//!   * every constant bit- and part-select is inside its signal;
//!   * every sensitivity list names signals and can actually trigger.
//!
//! Findings are recorded on the analyzer's accumulation channel rather than
//! returned, so a module with several digital defects reports all of them
//! alongside its analog ones.

use super::{
    AnalyzedModule, ConstantValue, MAX_DIGITAL_VECTOR_WIDTH, SemanticAnalyzer, Symbol, SymbolKind,
};
use crate::ast::*;
use crate::error::SemanticErrorKind;
use crate::source::Span;
use smol_str::SmolStr;
use std::collections::HashMap;

// ============================================================================
// Analyzed output
// ============================================================================

/// Discrete-domain content of an analyzed module.
///
/// Empty for purely continuous-domain models. Mixed and digital runtime models
/// lower this content into a canonical process plan for the event host. Analog
/// backends that cannot execute the plan use [`AnalyzedDigital::first_construct`]
/// to report the unsupported construct.
#[derive(Debug, Clone, Default)]
pub struct AnalyzedDigital {
    pub(crate) has_sdf: bool,
    /// Omitted inputs borrow the typed constant words of this specialization.
    input_defaults: Option<std::sync::Arc<HashMap<SmolStr, Vec<Expression>>>>,
    /// The library binding this module stands for: its `library.cell` is
    /// what `%l` prints at the root (IEEE 1364-2005 section 13.6); `None`
    /// outside a library binding.
    pub(crate) definition: Option<crate::ast::ModuleBinding>,
    pub analog_events: Vec<super::AnalogEventBinding>,
    /// A connect module's `driver_update` subscriptions: each port a process
    /// waits on that way, with the counter signal the wait was lowered onto
    /// and the first term that waits on it.
    pub driver_updates: Vec<(SmolStr, SmolStr, Span)>,
    pub event_assigned_variables: Vec<SmolStr>,
    pub immutable_analog_variables: Vec<SmolStr>,
    pub time_scale: crate::time_scale::ModuleTimeScale,
    pub(crate) compilation_precision: Option<i8>,
    /// Exact scalar constants that cannot occupy a numeric runtime slot.
    pub elaboration_parameters: Vec<AnalyzedPackedParameter>,
    /// Declared nets and variables, in declaration order.
    pub signals: Vec<AnalyzedDigitalSignal>,
    /// Occurrence-local wire identities created by connection elaboration.
    /// Instance flattening qualifies these names alongside ordinary signals.
    pub bit_aliases: Vec<ElaboratedDigitalBitAlias>,
    /// Processes with their static sensitivity resolved, in declaration order.
    pub processes: Vec<AnalyzedDigitalProcess>,
    /// Tasks and functions, in declaration order.
    pub routines: Vec<super::digital_routines::AnalyzedDigitalRoutine>,
    /// The resolution functions of the module's nettypes (IEEE 1800-2017
    /// section 6.6.7), in the order its nets first name them. A nettype net
    /// of the module indexes this list; see
    /// [`crate::ast::DigitalNetKind::Nettype`].
    pub resolution_functions: Vec<crate::ast::NettypeResolver>,
    /// The module's generate blocks (IEEE 1364-2005 section 12.4), by path
    /// below it (`g[0]`, `g[0].inner`), each after the block holding it.
    pub generate_blocks: Vec<SmolStr>,
    /// Hierarchical names that may name a task or function of a scope below
    /// this one (IEEE 1364-2005 section 12.5): the parser's symbol, mapped to
    /// the instance names and then the routine's name.
    pub routine_names: std::collections::BTreeMap<SmolStr, Vec<SmolStr>>,
    /// Signals of other scopes this module names hierarchically (IEEE
    /// 1364-2005 sections 12.5 and 12.6), by the symbol of the declaration
    /// borrowed for each. Lowering binds the symbol to the target's signal.
    pub signal_references: std::collections::BTreeMap<SmolStr, DigitalSignalReference>,
    pub(crate) package_variables: crate::ast::PackageVariables,
    /// Module instances this module names hierarchically as a scope argument
    /// of a system task (IEEE 1364-2005 sections 12.5, 17.4.2 and 18.1.2), by
    /// the parser's symbol.
    pub scope_references: std::collections::BTreeMap<SmolStr, DigitalScopeReference>,
    /// Hierarchical names that start at another top-level module, by the
    /// parser's symbol (IEEE 1364-2005 section 12.5).
    pub top_level_references: std::collections::BTreeMap<SmolStr, DigitalTopLevelReference>,
    /// Continuous assignments, in declaration order.
    pub continuous_assigns: Vec<AnalyzedContinuousAssign>,
    /// Module path delays (IEEE 1364-2005 section 14), one per source and
    /// destination, in declaration order.
    pub paths: Vec<AnalyzedSpecifyPath>,
    /// Timing checks (section 15), in declaration order, in the module's
    /// own names.
    pub timing_checks: Vec<SpecifyTimingCheck>,
    pub(crate) properties: Vec<crate::ast::ConcurrentAssertion>,
    pub(crate) clocking: Vec<crate::ast::ClockingBlock>,
    /// Instantiated child modules, elaborated flat into this module's scope.
    ///
    /// Empty as the analyzer leaves it — a module is analyzed on its own and
    /// knows nothing about what it instantiates. Hierarchy elaboration fills
    /// this in on the module it selects, depth-first in instance-declaration
    /// order, and every entry is already resolved against the scope it was
    /// instantiated in; see [`crate::semantic::digital_elaborate`].
    pub instances: Vec<ElaboratedDigitalInstance>,
    /// Parameters and localparams of *this* module a discrete-domain body may
    /// fold, by name.
    ///
    /// Only the compiled module's own. An elaborated instance's body is
    /// lowered against [`ElaboratedDigitalInstance::constants`] — the *child's*
    /// table — so a child's `{WIDTH{1'b0}}` folds with the child's `WIDTH` and
    /// never with the parent's, which would be a wrong answer wearing a right
    /// one's clothes.
    pub constants: DigitalConstants,
}

/// One source-to-destination pair of a module path delay (IEEE 1364-2005
/// section 14.2), in its module's own names.
#[derive(Debug, Clone)]
pub struct AnalyzedSpecifyPath {
    /// An input or inout port of the module.
    pub source: SmolStr,
    /// An output or inout port of the module.
    pub destination: SmolStr,
    /// A multi-bit parallel connection pairs bits by significance (§14.2.5).
    pub parallel: bool,
    pub edge: Option<crate::ast::EdgeKind>,
    /// The one-bit net that holds a state-dependent path's condition.
    pub condition: Option<SmolStr>,
    pub condition_pin: Option<SmolStr>,
    pub ifnone: bool,
    /// One, two, three, six or twelve delays, in the order written.
    pub delays: Vec<Expression>,
    /// The `PATHPULSE$` reject and error limits that apply to the path
    /// (section 14.6.1); `None` for the default, both the path's delay.
    pub pulse_limits: Option<(Expression, Expression)>,
    /// `pulsestyle_ondetect` on the destination (section 14.6.4.1).
    pub on_detect: bool,
    /// `showcancelled` on the destination (section 14.6.4.2).
    pub show_cancelled: bool,
    pub span: Span,
}

/// The target of a hierarchical reference to a discrete-domain signal.
#[derive(Debug, Clone)]
pub struct DigitalSignalReference {
    /// The target scope's instance path. Below the compiled root when
    /// `absolute`; otherwise below the referring scope.
    pub path: SmolStr,
    pub absolute: bool,
    /// The target's name in its own scope.
    pub name: SmolStr,
    /// The reference as written, for diagnostics: `u1.q`.
    pub written: SmolStr,
    pub span: Span,
    /// Set when the target is an item of a task, function or named block.
    pub local: Option<DigitalLocalReference>,
}

/// The module instance a hierarchical scope argument names.
#[derive(Debug, Clone)]
pub struct DigitalScopeReference {
    /// The instance's path. Below the compiled root when `absolute`;
    /// otherwise below the referring scope.
    pub path: SmolStr,
    pub absolute: bool,
    /// The reference as written, for diagnostics: `top.u1`.
    pub written: SmolStr,
    pub span: Span,
}

/// What a hierarchical name that starts at another top-level module names.
///
/// That module is a root of its own; linking the roots into one design
/// joins this module's copy of a signal to the signal itself.
#[derive(Debug, Clone)]
pub struct DigitalTopLevelReference {
    /// The other top-level module.
    pub root: SmolStr,
    /// Below `root`: the signal's elaborated name there (`u.flag`), or the
    /// path of the module instance a scope argument names, empty for `root`
    /// itself.
    pub path: SmolStr,
    /// For a scope argument, the named instance's module and time scale.
    pub scope: Option<(SmolStr, crate::time_scale::ModuleTimeScale)>,
    /// For a task or function name (sections 10.2.2 and 10.4.3), its
    /// declaration with every range closed in that module's scope and no
    /// body: what a call here is checked against. `path` is the routine's
    /// scope there, and the call runs that module's own routine.
    pub routine: Option<Box<crate::ast::DigitalRoutine>>,
    pub span: Span,
}

/// An item of a task, function or named block that a hierarchical reference
/// names (IEEE 1364-2005 section 12.5). A static routine's items and a named
/// block's variables have one copy per module instance (sections 10.2.1 and
/// 9.8.1), which digital lowering allocates once a reference names it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DigitalLocalReference {
    /// An argument, variable or function result of the static routine
    /// `routine`, by the item's name in the routine.
    Routine { routine: SmolStr, item: SmolStr },
    /// A variable a named block declares, by its declaration's span, in a
    /// process written in `generate_scope`.
    Block {
        generate_scope: Option<SmolStr>,
        declaration: Span,
    },
}

/// A scalar parameter retained exactly outside the analog numeric ABI.
#[derive(Debug, Clone)]
pub struct AnalyzedPackedParameter {
    pub is_given: bool,
    pub name: SmolStr,
    pub aliases: Vec<SmolStr>,
    pub is_public: bool,
    pub scope: super::ParameterScope,
    pub also_model: bool,
    pub value: crate::four_state::FourStateLiteral,
    pub bounds: Option<VectorBounds>,
}

/// The elaboration-time constants a discrete-domain body may fold.
///
/// IEEE 1364-2005 section 12.2 fixes a parameter at elaboration, so a
/// discrete-domain construct may name one wherever it needs a constant. The
/// analog half deliberately treats a parameter as a per-instance runtime value
/// and folds nothing, which is why this is a separate table rather than a
/// widening of the invariant environment.
///
/// Two tables and not one, because the two are asked different questions. A
/// replication count, a part-select bound and a delay want an integer and have
/// no reading for `2.5`; a real expression wants the value the author wrote and
/// has no reading for its integer part. A name can be in both — `parameter real
/// N = 2.0;` is a legitimate bit position and a legitimate real — and answers
/// each question in the domain that asked it.
#[derive(Debug, Clone, Default)]
pub struct DigitalConstants {
    pub(crate) icarus_parameter_widths: bool,
    pub(crate) parameter_array_types: crate::ast::ParameterArrayTypes,
    pub(crate) objects: super::bits::ObjectTypes,
    pub(crate) given: super::parameter_given::GivenParameters,
    /// Scalar declarations retained for typed digital constant evaluation.
    pub(crate) definitions: Vec<ParameterDecl>,
    /// Parameters whose default is a whole finite number, as that number.
    ///
    /// A non-integer default is absent rather than rounded: every place this is
    /// consulted wants a bit position or a repetition count, and there is no
    /// defensible integer for `parameter GAIN = 2.5`.
    pub integers: HashMap<SmolStr, i64>,
    /// Real parameter values. Semantic analysis seeds explicitly real
    /// declarations; digital lowering also infers untyped defaults from their
    /// expressions and evaluates integral operands before conversion to real.
    pub reals: HashMap<SmolStr, f64>,
    /// The same declarations whose default folds to an infinity or a NaN, as
    /// that value.
    ///
    /// Mixed parameters need finite elaboration slots. Standalone Verilog
    /// can represent the exact payload using the digital $bitstoreal path.
    pub non_finite_reals: HashMap<SmolStr, f64>,
    pub(crate) language: SourceLanguage,
    /// The module's functions, which a constant expression may call (IEEE
    /// 1364-2005 section 10.4.5).
    pub(crate) functions: ConstantFunctions,
}

/// The functions a constant expression of one module may call, shared by
/// every copy of that module's constant table.
pub(crate) type ConstantFunctions = std::sync::Arc<Vec<DigitalRoutine>>;

impl DigitalConstants {
    pub(crate) fn from_module(module: &Module) -> Self {
        Self {
            icarus_parameter_widths: module.icarus_parameter_widths,
            parameter_array_types: module.parameter_array_types.clone(),
            objects: super::bits::ObjectTypes::of(module),
            definitions: module
                .parameters
                .iter()
                .chain(&module.localparams)
                .cloned()
                .map(|mut parameter| {
                    super::packages::aggregates::constant_shape(module, &mut parameter);
                    parameter
                })
                .collect(),
            given: super::parameter_given::GivenParameters::new(module),
            functions: Self::functions_of(module),
            ..Default::default()
        }
    }

    /// The functions a module declares.
    pub(crate) fn functions_of(module: &Module) -> ConstantFunctions {
        std::sync::Arc::new(
            module
                .digital_routines
                .iter()
                .filter(|routine| routine.is_function())
                .cloned()
                .collect(),
        )
    }

    /// The integer a name denotes, if it denotes one.
    pub fn integer(&self, name: &str) -> Option<i64> {
        self.integers.get(name).copied()
    }

    /// The real a name denotes, whether explicitly declared or inferred.
    pub fn real(&self, name: &str) -> Option<f64> {
        self.reals.get(name).copied()
    }

    /// The non-finite value a name folds to, if that is why it denotes no
    /// discrete-domain real. For diagnostics only.
    pub fn non_finite_real(&self, name: &str) -> Option<f64> {
        self.non_finite_reals.get(name).copied()
    }
}

impl AnalyzedDigital {
    pub(super) fn input_default(&self, name: &str) -> Option<&[Expression]> {
        self.input_defaults.as_ref()?.get(name).map(Vec::as_slice)
    }

    pub fn is_empty(&self) -> bool {
        self.elaboration_parameters.is_empty() && !self.has_executable_content()
    }

    /// Exact elaboration constants alone do not require digital execution.
    pub fn has_executable_content(&self) -> bool {
        !self.signals.is_empty()
            || !self.processes.is_empty()
            || !self.continuous_assigns.is_empty()
            || !self.instances.is_empty()
            || !self.bit_aliases.is_empty()
    }

    /// The first discrete-domain construct a backend would have to execute.
    ///
    /// Declaration order, so the diagnostic points at the top of the digital
    /// section rather than at whichever construct a hash map happened to
    /// yield first.
    pub fn first_construct(&self) -> Option<DigitalConstruct> {
        let candidates = [
            self.signals.first().map(|signal| DigitalConstruct {
                keyword: signal.class.keyword(),
                detail: format!("declaration of `{}`", signal.name),
                span: signal.span,
            }),
            self.continuous_assigns
                .first()
                .map(|assignment| DigitalConstruct {
                    keyword: "assign",
                    detail: format!("continuous assignment to `{}`", assignment.target),
                    span: assignment.span,
                }),
            self.processes.first().map(|process| DigitalConstruct {
                keyword: process.kind.keyword(),
                detail: format!("process {}", process.id),
                span: process.span,
            }),
            // An elaborated child instance is discrete-domain content of this
            // module as surely as a `reg` is. Without this arm a module whose
            // only digital content came from a child would report nothing here
            // and compile into a device silently missing the whole hierarchy.
            self.instances.first().map(|instance| DigitalConstruct {
                keyword: "instance",
                detail: format!(
                    "digital instance `{}` of module `{}`",
                    instance.path, instance.module
                ),
                span: instance.span,
            }),
        ];
        candidates
            .into_iter()
            .flatten()
            .min_by_key(|construct| construct.span.start)
    }
}

/// One discrete-domain construct, named for a diagnostic.
#[derive(Debug, Clone)]
pub struct DigitalConstruct {
    /// Source keyword that opens the construct.
    pub keyword: &'static str,
    /// What it is, in the compiler's voice.
    pub detail: String,
    pub span: Span,
}

/// Refuse a module that carries discrete-domain content.
///
/// This is the one place the wording of the digital backend refusal lives.
/// Every entry point that turns an [`AnalyzedModule`] into something
/// executable calls it: the bytecode IR builder, hierarchy elaboration, and
/// canonical-IR artifact construction. A module reaches those only after parse
/// and semantic analysis have accepted it, which is deliberate — the author
/// gets real diagnostics for the digital source, and then one clear statement
/// that this compiler cannot run it.
pub(crate) fn reject_digital_content(module: &AnalyzedModule) -> crate::error::CompileResult<()> {
    let Some(construct) = module.digital.first_construct() else {
        return Ok(());
    };
    Err(crate::error::CompileError::CodeGen(
        crate::error::CodeGenError::with_span(
            crate::error::CodeGenErrorKind::UnsupportedDigitalExecution {
                construct: construct.keyword.to_string(),
                detail: format!("module `{}` contains a {}", module.name, construct.detail),
            },
            construct.span,
        ),
    ))
}

/// What kind of thing a discrete-domain name is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigitalSignalClass {
    Net(DigitalNetKind),
    Variable(DigitalVariableKind),
}

impl DigitalSignalClass {
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Net(kind) => kind.keyword(),
            Self::Variable(kind) => kind.keyword(),
        }
    }

    /// Whether a procedural assignment may write this name.
    ///
    /// IEEE 1364-2005 section 6.2: a procedural assignment drives a variable;
    /// a net is driven only by a continuous assignment or a primitive.
    pub const fn is_variable(self) -> bool {
        matches!(self, Self::Variable(_))
    }

    pub const fn is_two_state(self) -> bool {
        match self {
            Self::Net(DigitalNetKind::Nettype {
                integral: Some(ty), ..
            }) => ty.is_two_state(),
            Self::Net(_) => false,
            Self::Variable(kind) => kind.is_two_state(),
        }
    }

    pub(crate) const fn user_declaration(self) -> Option<u32> {
        match self {
            Self::Net(kind) => kind.user_declaration(),
            Self::Variable(_) => None,
        }
    }

    /// Whether the name carries a real value rather than four-state bits.
    ///
    /// Two spellings reach it, and they differ by IEEE 1364-2005 section 6.2's
    /// rule rather than by what they carry: a `wreal` is Verilog-AMS LRM 2.4
    /// section 3.7's real *net*, driven by continuous assignments, and a `real`
    /// is section 3.9's real *variable*, written procedurally. A process-local
    /// `real` is neither — it belongs to the process and is not a signal at all.
    pub const fn is_real(self) -> bool {
        match self {
            Self::Net(kind) => kind.is_real(),
            Self::Variable(kind) => kind.is_real(),
        }
    }

    /// How a real net combines its drivers, if it is one.
    pub const fn wreal_resolution(self) -> Option<WrealResolution> {
        match self {
            Self::Net(kind) => kind.resolution(),
            Self::Variable(_) => None,
        }
    }

    /// The resolution function of a nettype net, by its index in the
    /// module's resolution functions (IEEE 1800-2017 section 6.6.7).
    pub const fn nettype_resolution(self) -> Option<u32> {
        match self {
            Self::Net(kind) => kind.nettype_resolution(),
            Self::Variable(_) => None,
        }
    }
}

/// Resolved packed bounds of a vector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VectorBounds {
    /// Left bound, exactly as written.
    pub msb: i64,
    /// Right bound, exactly as written.
    pub lsb: i64,
}

impl VectorBounds {
    /// The scalar range: one bit, numbered zero.
    ///
    /// What a declaration with no range means, and the range every consumer of
    /// [`Self::position_of`] should stand in for a scalar so that the rule has
    /// one form rather than a special case at every call.
    pub const SCALAR: Self = Self { msb: 0, lsb: 0 };

    /// Width, saturated when it cannot fit in the compiler's width type.
    /// Such a range exceeds the supported signal limit and is rejected.
    pub const fn width(self) -> u32 {
        let width = self.msb.abs_diff(self.lsb).saturating_add(1);
        if width > u32::MAX as u64 {
            u32::MAX
        } else {
            width as u32
        }
    }

    pub const fn contains(self, index: i64) -> bool {
        let (low, high) = if self.msb <= self.lsb {
            (self.msb, self.lsb)
        } else {
            (self.lsb, self.msb)
        };
        index >= low && index <= high
    }

    /// Exact position when representable. Part reads use this to preserve their
    /// authored width even when both endpoints lie beyond the position range.
    pub const fn checked_position_of(self, index: i64) -> Option<i64> {
        if self.msb >= self.lsb {
            index.checked_sub(self.lsb)
        } else {
            self.lsb.checked_sub(index)
        }
    }

    /// Where the bit this range *names* `index` is stored, counting from the
    /// least significant end.
    ///
    /// **This is the one statement of the rule.** IEEE 1364-2005 section 4.3.1
    /// makes the *left* bound the most significant bit whatever its value, so a
    /// declared index is a name and not an offset: the position of `index` is
    /// its distance from the *right* bound, measured in the declared direction.
    /// `[7:0]` and `[3:0]` come out as the identity, `[7:4]` puts `x[4]` at the
    /// least significant end and `x[7]` at the most, and `[0:7]` puts `x[0]` at
    /// the most significant end because 0 is the left bound there.
    ///
    /// The answer is signed, and deliberately not an `Option`. An index the
    /// range does not name maps to a position outside the value — `x[3]` of a
    /// `[7:4]` reg lands at −1, `x[8]` at 4 — and both consumers already have
    /// the standard's answer for a position outside a value:
    /// [`part_select`](crate::canonical_ir::digital_value::part_select) reads
    /// `x` (section 5.2.1) and a partial write drops the bit (section 5.2.1's
    /// out-of-range left-hand side). Folding the two cases into one affine map
    /// is what keeps a *partially* out-of-range part select right as well: on a
    /// `[7:4]` reg, `x[5:2]` reads two real bits and two `x`s rather than
    /// failing whole.
    pub const fn position_of(self, index: i64) -> i64 {
        // An unrepresentable distance is necessarily outside a valid signal;
        // keep it outside instead of wrapping it into an unrelated bit.
        if self.msb >= self.lsb {
            index.saturating_sub(self.lsb)
        } else {
            self.lsb.saturating_sub(index)
        }
    }

    /// The index this range names the bit stored at `position`, which is
    /// [`Self::position_of`] run backwards.
    ///
    /// Stated here beside its inverse rather than derived at a call site,
    /// because a diagnostic that names a bit has to name it the way the module
    /// does: the bit at position 3 of a `reg [7:4]` is `x[7]`, and calling it
    /// `x[3]` names a bit the author cannot find.
    pub const fn index_at(self, position: i64) -> i64 {
        if self.msb >= self.lsb {
            self.lsb + position
        } else {
            self.lsb - position
        }
    }

    /// Every index this range names, most significant first.
    ///
    /// Declaration order — `[7:4]` yields 7, 6, 5, 4 and `[4:7]` yields 4, 5,
    /// 6, 7 — which is the order a bus's members are written in and the order
    /// a `b…` value change puts them in.
    pub fn indices_msb_first(self) -> impl Iterator<Item = i64> {
        let step = if self.msb >= self.lsb { -1 } else { 1 };
        let msb = self.msb;
        (0..i64::from(self.width())).map(move |offset| msb + step * offset)
    }

    /// Bounds as `[msb:lsb]`, for diagnostics.
    pub fn spelling(self) -> String {
        format!("[{}:{}]", self.msb, self.lsb)
    }
}

/// How IEEE 1364-2005 section 3.9 numbers an `integer`'s bits.
///
/// An `integer` has no declared range of its own, and section 3.9 gives it one
/// anyway: 32 bits, `[31:0]`. Named once because both the analyzer's bounds
/// check and the lowering that gives the variable its declared range have to
/// agree about which bit `i[31]` is.
pub const INTEGER_BOUNDS: VectorBounds = VectorBounds { msb: 31, lsb: 0 };

/// A scalar view of one unpacked real-net element. The view owns no storage or
/// drivers; elaboration binds it to the selected element's existing identity.
#[derive(Debug, Clone)]
pub struct DigitalElementAlias {
    pub array: SmolStr,
    pub offset: u32,
}

/// A declared discrete-domain net or variable.
#[derive(Debug, Clone)]
pub struct AnalyzedDigitalSignal {
    /// A SystemVerilog const variable accepts only its declaration initializer.
    pub is_const: bool,
    /// A directional incoming copy, never an alias of its connection.
    pub input_variable: bool,
    /// An authored SystemVerilog word whose traces carry signedness.
    pub sv_word: bool,
    pub sv_layout: Option<std::sync::Arc<rspice_veriloga_runtime::packed_word::PackedWordLayout>>,
    /// Private latch address of an analog control on a computed digital value.
    pub event_expression: Option<(
        Box<Expression>,
        crate::canonical_ir::digital::AnalogDigitalEvent,
    )>,
    /// Storage introduced during preparation, carried across hierarchy.
    pub synthetic: bool,
    pub element_alias: Option<DigitalElementAlias>,
    /// Context-free variable declaration assignment, evaluated in this instance's
    /// parameter scope and installed in discrete storage before process startup.
    pub initializer: Option<Expression>,
    /// A net's delay (`wire #5 w;`, IEEE 1364-2005 section 6.1.3), evaluated
    /// in this instance's parameter scope.
    pub delay: Option<crate::ast::Delay3>,
    pub name: SmolStr,
    pub class: DigitalSignalClass,
    pub signedness: Signedness,
    /// Packed range. `None` is a one-bit scalar, and is the only shape a real
    /// net has — see [`Self::width`].
    pub range: Option<VectorBounds>,
    /// Unpacked element bounds, distinct from each element's packed range.
    pub unpacked: Option<VectorBounds>,
    /// Authored unpacked axes; storage bounds above are flat for rank > 1.
    pub dimensions: Vec<VectorBounds>,
    /// Declared width in bits.
    ///
    /// Zero for a `wreal`, which has no bit width at all: Verilog-AMS LRM 2.4
    /// section 3.7 makes it a real-valued connection, not a vector of bits.
    /// The same spelling [`ProcessLocalKind::Real`] already uses, so that "how
    /// many bits does this carry" has one answer everywhere and `0` means the
    /// same thing in both places.
    pub width: u32,
    /// Whether the name is also a module port.
    ///
    /// `output q; reg q;` is the standard way to make a port procedurally
    /// assignable (IEEE 1364-2005 section 12.3.4), so the second declaration
    /// re-types the port instead of colliding with it.
    pub redeclares_port: bool,
    pub span: Span,
}

impl AnalyzedDigitalSignal {
    pub(crate) fn record_origin(&self) -> Option<u32> {
        match self.sv_layout.as_deref()?.kind {
            rspice_veriloga_runtime::packed_word::PackedKind::Record(origin) => Some(origin),
            _ => None,
        }
    }

    /// The expressions elaboration evaluates for this declaration: its
    /// initializer and its delay's values.
    pub(crate) fn elaboration_expressions(&self) -> impl Iterator<Item = &Expression> {
        self.initializer
            .iter()
            .chain(self.delay.iter().flat_map(|delay| &delay.values))
            .chain(
                self.event_expression
                    .iter()
                    .map(|(expression, _)| expression.as_ref()),
            )
    }
}

/// A process with its static sensitivity resolved.
#[derive(Debug, Clone)]
pub struct AnalyzedDigitalProcess {
    /// A single batch of module declaration assignments, before any processes.
    pub(crate) static_initializer: bool,
    /// A package declaration has one initializer across all occurrences.
    pub(crate) package_initializer: Option<Box<SmolStr>>,
    /// Shared storage aliases for lexical locals read by extracted analog events.
    pub analog_local_inputs: HashMap<Span, SmolStr>,
    pub id: DigitalProcessId,
    pub kind: DigitalProcessKind,
    /// Signals the process's opening event control waits on.
    ///
    /// `None` means the process has no single static sensitivity list: it
    /// opens with `@*`, with a delay, or with something other than a timing
    /// control.
    pub sensitivity: Option<Vec<AnalyzedSensitivity>>,
    /// Whether the opening event control was written `@*` / `@(*)`.
    pub implicit_sensitivity: bool,
    /// The body, unmodified. A later wave lowers this into process IR; keeping
    /// it verbatim is what lets that wave see the suspension points the author
    /// wrote.
    pub body: DigitalStatement,
    /// The generate blocks it was written in; see
    /// [`crate::ast::DigitalProcess::generate_scope`].
    pub generate_scope: Option<SmolStr>,
    pub span: Span,
}

/// One resolved term of a static sensitivity list.
#[derive(Debug, Clone)]
pub struct AnalyzedSensitivity {
    /// `None` is a level-sensitive term.
    pub edge: Option<EdgeKind>,
    pub signal: SmolStr,
    pub span: Span,
}

/// A resolved continuous assignment.
#[derive(Debug, Clone)]
pub struct AnalyzedContinuousAssign {
    /// Name of the driven net. A concatenation target reports its first name.
    pub target: SmolStr,
    pub assignment: ContinuousAssign,
    pub span: Span,
}

/// A wire-bit identity in elaboration names and normalized positions.
/// Module-local identities acquire qualified names when their instance is bound.
#[derive(Debug, Clone)]
pub struct ElaboratedDigitalBitAlias {
    pub left: SmolStr,
    pub left_bit: u32,
    pub right: SmolStr,
    /// Storage offset when the right-hand net is an unpacked array element.
    pub right_element: Option<u32>,
    pub right_bit: u32,
    pub span: Span,
}

/// One instantiated digital module, elaborated into the compiled module.
///
/// A frame, not a tree: hierarchy elaboration walks the instance tree once and
/// emits one of these per instance, depth-first in declaration order, each
/// already resolved against the scope it was instantiated in. Two instances of
/// one child module are two frames that share nothing, which is what makes
/// their processes and drivers separately addressable.
#[derive(Debug, Clone)]
pub struct ElaboratedDigitalInstance {
    /// Local port and connected parent net for receiver-specific SDF delays.
    pub(crate) sdf_pins: Vec<(SmolStr, SmolStr, crate::ast::PortDirection)>,
    pub analog_events: Vec<super::AnalogEventBinding>,
    pub event_assigned_variables: Vec<SmolStr>,
    pub immutable_analog_variables: Vec<SmolStr>,
    /// Local analog variable/array names mapped to their relocated storage.
    pub analog_variables: HashMap<SmolStr, SmolStr>,
    pub time_scale: crate::time_scale::ModuleTimeScale,
    pub(crate) compilation_precision: Option<i8>,
    /// Exact constants retained in this instance's own specialization scope.
    pub elaboration_parameters: Vec<AnalyzedPackedParameter>,
    /// Instance path below the compiled module: `g1`, or `u1.g2` when nested.
    ///
    /// The IEEE 1364-2005 section 12.4 hierarchical name, minus the top
    /// module. A `.` cannot occur in an identifier, so a path can never
    /// collide with a name the author wrote.
    pub path: SmolStr,
    /// The instantiated module's name, for diagnostics.
    pub module: SmolStr,
    /// The name the source declared the instantiated module by: a library
    /// binding's cell, otherwise [`Self::module`].
    pub cell: SmolStr,
    /// The instance's own nets and variables, in declaration order.
    pub signals: Vec<ElaboratedDigitalSignal>,
    /// The instance's processes, in declaration order.
    ///
    /// Each carries the process id its *source module* was given, which two
    /// instances of one module therefore share. Lowering allocates a fresh id
    /// per frame; the one here is never used as an identity.
    pub processes: Vec<AnalyzedDigitalProcess>,
    /// The instance's tasks and functions: each instance has its own static
    /// storage for them (IEEE 1364-2005 section 10.2.3).
    pub routines: Vec<super::digital_routines::AnalyzedDigitalRoutine>,
    /// The resolution functions of the instantiated module's nettypes,
    /// which its own nettype nets index (IEEE 1800-2017 section 6.6.7).
    pub resolution_functions: Vec<crate::ast::NettypeResolver>,
    /// The instance's generate blocks, by path below it.
    pub generate_blocks: Vec<SmolStr>,
    /// The instance's hierarchical routine names, relative to it.
    pub routine_names: std::collections::BTreeMap<SmolStr, Vec<SmolStr>>,
    /// The instance's hierarchical signal references, every path below the
    /// compiled root.
    pub signal_references: std::collections::BTreeMap<SmolStr, DigitalSignalReference>,
    pub(crate) package_variables: crate::ast::PackageVariables,
    /// The instance's hierarchical scope arguments, every path below the
    /// compiled root.
    pub scope_references: std::collections::BTreeMap<SmolStr, DigitalScopeReference>,
    /// The instance's hierarchical names into other top-level modules.
    pub top_level_references: std::collections::BTreeMap<SmolStr, DigitalTopLevelReference>,
    /// The instance's continuous assignments, in declaration order.
    pub continuous_assigns: Vec<AnalyzedContinuousAssign>,
    /// The implicit continuous assignments of this instance's variable output
    /// ports (IEEE 1364-2005 section 12.3.9.2), in port-declaration order.
    ///
    /// Written in *elaborated* names, not the instance's own: the target is
    /// the connected net as the connecting scope knows it, and the source is
    /// this instance's variable. They are the one construct here that is not
    /// something the author wrote.
    pub port_drivers: Vec<AnalyzedContinuousAssign>,
    pub bit_aliases: Vec<ElaboratedDigitalBitAlias>,
    /// The instantiated module's path delays, in its own names.
    pub paths: Vec<AnalyzedSpecifyPath>,
    /// The instantiated module's timing checks, in its own names.
    pub timing_checks: Vec<SpecifyTimingCheck>,
    pub(crate) properties: Vec<crate::ast::ConcurrentAssertion>,
    pub(crate) clocking: Vec<crate::ast::ClockingBlock>,
    /// The instantiated module's *own* integer parameters and localparams.
    ///
    /// Not the parent's, and not the parent's merged with the child's. A
    /// child's `{WIDTH{1'b0}}` means the child's `WIDTH`, and folding it with a
    /// parent's `WIDTH` would be a wrong answer wearing a right one's clothes —
    /// so the two tables never meet. With a parameter override on a digital
    /// instance refused (section 12.2), the child's declared defaults *are* its
    /// elaborated values, and every instance of one module sees the same table.
    pub constants: DigitalConstants,
    /// The instance statement, for diagnostics.
    pub span: Span,
}

/// One signal of an elaborated instance, with the name it takes in the flat
/// scope.
#[derive(Debug, Clone)]
pub struct ElaboratedDigitalSignal {
    /// The declaration as the instantiated module wrote it.
    pub declared: AnalyzedDigitalSignal,
    /// The name this signal has in the elaborated scope.
    ///
    /// Ordinarily `path.name`. A net port that collapsed onto the net it is
    /// connected to carries *that net's* elaborated name instead — which is
    /// what collapsing is, stated as a name rather than as a flag: the two
    /// declarations name one signal, so the elaborated plan has one.
    pub name: SmolStr,
}

// ============================================================================
// Analysis
// ============================================================================

/// A variable declared inside a process, in the block that declares it.
///
/// IEEE 1364-2005 section 9.8.1 gives a `begin`/`end` block its own
/// declarative region, so a name declared there is not a module signal and
/// does not collide with one — it shadows it for the extent of the block. The
/// analyzer therefore resolves names against a stack of these before it
/// consults the module's signals.
#[derive(Debug, Clone)]
pub struct AnalyzedProcessLocal {
    pub(super) read_only: Option<ReadOnlyLocal>,
    pub unpacked: Option<VectorBounds>,
    /// Authored unpacked axes; storage bounds above are flat for rank > 1.
    pub dimensions: Vec<VectorBounds>,
    pub name: SmolStr,
    pub kind: ProcessLocalKind,
    /// Packed range of a `reg`, `None` for a scalar or a non-vector type.
    pub range: Option<VectorBounds>,
    /// A `real drivers[]` argument of a nettype resolution function: the
    /// dynamic array of the net's driver values (IEEE 1800-2017 section
    /// 6.6.7). It is indexed for one driver's real value, so an index of it
    /// is an array read and never a select of bits the element has none of.
    pub dynamic_array: bool,
    pub width: u32,
    pub span: Span,
}

/// Why user code cannot assign a local.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReadOnlyLocal {
    ForeachIndex,
    Const,
}

/// What a process-local declaration declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessLocalKind {
    /// `reg [msb:lsb] name;`
    Reg,
    /// `integer name;` — IEEE 1364-2005 section 3.9 makes it 32 bits.
    Integer,
    /// `real name;`
    Real,
    /// `string name;`
    String,
    /// A named event in a task or named block.
    Event,
}

impl ProcessLocalKind {
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Reg => "reg",
            Self::Integer => "integer",
            Self::Real => "real",
            Self::String => "string",
            Self::Event => "event",
        }
    }

    /// Whether a bit or part select may name a bit of one.
    const fn is_selectable(self) -> bool {
        matches!(self, Self::Reg | Self::Integer)
    }
}

impl DigitalVariableDecl {
    /// Binding a routine-local typedef copies its range from the type
    /// definition. Only an inline range resolves in the routine's scope.
    pub(crate) fn inherited_bounds(&self) -> bool {
        self.range.as_ref().is_some_and(|range| {
            range.span.source != self.span.source
                || range.span.start < self.span.start
                || range.span.end > self.span.end
        })
    }
}

pub(crate) enum BlockDeclaration<'a> {
    Numeric(&'a VariableDecl),
    Packed(&'a DigitalVariableDecl),
}

impl DigitalBlock {
    pub(crate) fn local_declarations(
        &self,
        sv: bool,
    ) -> impl Iterator<Item = BlockDeclaration<'_>> {
        BlockDeclaration::ordered(&self.variables, &self.digital_variables, sv)
    }
}

impl<'a> BlockDeclaration<'a> {
    /// SV bounds see preceding declarations. The parser retains source
    /// order within each list, so merge the lists without sorting or copying.
    pub(crate) fn ordered(
        variables: &'a [VariableDecl],
        digital_variables: &'a [DigitalVariableDecl],
        sv: bool,
    ) -> impl Iterator<Item = Self> {
        let mut numeric = variables.iter().peekable();
        let mut packed = digital_variables.iter().peekable();
        std::iter::from_fn(move || {
            if let Some(n) = numeric.peek()
                && (!sv || packed.peek().is_none_or(|p| n.span.start <= p.span.start))
            {
                numeric.next().map(BlockDeclaration::Numeric)
            } else {
                packed.next().map(BlockDeclaration::Packed)
            }
        })
    }
}

/// Where a name resolves.
enum Resolution {
    /// A variable declared in an enclosing `begin`/`end` block.
    ProcessLocal(AnalyzedProcessLocal),
    Digital(usize),
    Analog(SymbolKind),
    Undeclared,
}

/// Whether a selector can be evaluated at runtime in this source position.
#[derive(Clone, Copy)]
enum SelectBound {
    /// Bit reads and procedural writes carry a runtime numeric selector.
    RuntimeBit,
    /// A continuous driver's target is currently fixed during elaboration.
    FixedBit,
    /// Constant part bounds determine the selected width and direction.
    Part,
}

/// Diagnostic code for an analog read of a packed discrete value wider than
/// the 31 bits Verilog-AMS 2023 Table 7-1 gives a bit grouping.
pub(super) const WIDE_DISCRETE_READ_CODE: &str = "VA-SEM-WIDE-DISCRETE-READ";

/// Diagnostic code for an `input` port driven inside its module and coerced
/// to `inout` (IEEE 1364-2005 section 12.3.8).
pub(super) const COERCED_INPUT_PORT_CODE: &str = "VA-SEM-COERCED-INPUT-PORT";

impl SystemFunction {
    /// Arity applies even when an operand is inspected only for its type.
    pub(crate) fn digital_pure_arity(&self) -> Option<usize> {
        match self.name.as_str() {
            crate::ast::BITS_TYPE
            | crate::ast::PACKED_SUBARRAY
            | crate::ast::PARAMETER_SUBARRAY => Some(self.args.len()),
            "$countbits" => Some(self.args.len().max(2)),
            "$onehot" | "$onehot0" | "$isunknown" | "$countones" => Some(1),
            name if crate::ast::ArrayQuery::from_name(name).is_some() => Some(self.args.len()),
            crate::ast::PACKED_AXIS_INDEX => Some(3),
            crate::ast::PACKED_ROW_INDEX
            | "$bits"
            | "$signed"
            | "$unsigned"
            | "$rtoi"
            | "$itor"
            | "$shortrealtobits"
            | "$bitstoshortreal"
            | "$clog2" => Some(1),
            name => crate::canonical_ir::digital_value::DigitalMathFunction::from_name(name)
                .map(|function| function.arity()),
        }
    }
}

impl SemanticAnalyzer {
    /// Resolve and validate the module's discrete-domain content.
    ///
    /// Runs after the module's analog declarations are in the symbol table, so
    /// a digital name that collides with a parameter, variable, node, or
    /// branch is caught, and so a digital expression can read an analog
    /// `integer` or `real`.
    pub(super) fn analyze_digital(&mut self, module: &Module, analyzed: &mut AnalyzedModule) {
        self.digital_has_sdf = false;
        analyzed.digital.time_scale = module.time_scale;
        analyzed.digital.compilation_precision = module.compilation_precision;
        let discrete_discipline = |name: &SmolStr| {
            self.disciplines
                .get_discipline(name)
                .is_some_and(|discipline| discipline.domain == crate::disciplines::Domain::Discrete)
        };
        let typed_discrete = module
            .nets
            .iter()
            .filter_map(|net| net.discipline.as_ref())
            .chain(
                module
                    .port_declarations
                    .iter()
                    .filter_map(|port| port.discipline.as_ref()),
            )
            .any(discrete_discipline);
        // A structural module whose undeclared port only joins discrete ports
        // below it (Annex F.2.1) has that port as a wire and nothing else.
        let implicit_only = !module.has_digital_content() && !typed_discrete;
        // Generate expansion rebinds a name it defers under a symbol of
        // its own, so both tables are asked.
        let routine_names: std::collections::BTreeMap<SmolStr, Vec<SmolStr>> = module
            .hierarchical_names
            .iter()
            .chain(
                module
                    .pending_hierarchical_references
                    .iter()
                    .map(|(symbol, reference)| (symbol, &reference.source)),
            )
            .filter(|(_, name)| {
                !name.absolute
                    && name.branch.is_none()
                    && name.segments.len() > 1
                    && name.segments.iter().all(|segment| segment.index.is_none())
            })
            .map(|(symbol, name)| {
                let segments = name.segments.iter().map(|segment| segment.name.clone());
                (symbol.clone(), segments.collect())
            })
            .collect();
        if implicit_only && !self.implicit_discrete_ports.contains_key(&module.name) {
            // An otherwise analog wrapper can observe a function of a
            // child or another root with only constant arguments.
            if !routine_names.is_empty() || !module.foreign_top_levels.is_empty() {
                analyzed.digital.routine_names = routine_names;
                analyzed.digital.top_level_references = module.foreign_top_levels.clone();
                analyzed.digital.constants = self.digital_constants(module);
            }
            return;
        }
        self.digital_selector_constants = self.digital_constants(module);
        self.check_port_declarations(module);
        self.register_digital_routines(module);

        let mut signals = self.collect_digital_signals(module, implicit_only);
        for signal in &mut signals {
            signal.synthetic = module.synthetic_digital.contains(&signal.name);
        }
        // IEEE 1364-2005 section 6.1.3: a net delay is the net's own.
        for net_delay in &module.net_delays {
            if let Some(signal) = signals.iter_mut().find(|signal| {
                signal.name == net_delay.name && matches!(signal.class, DigitalSignalClass::Net(_))
            }) {
                signal.delay = Some(net_delay.delay.clone());
            }
        }
        let index: HashMap<SmolStr, usize> = signals
            .iter()
            .enumerate()
            .map(|(position, signal)| (signal.name.clone(), position))
            .collect();

        for name in module.signed_implicit_ports() {
            if let Some(&id) = index.get(name) {
                signals[id].signedness = Signedness::Signed;
            }
        }

        // Clockvars have the type of the instance's sampled or driven signal.
        // Shape them before checking selections and expression sizing.
        for input in module.clocking.iter().flat_map(|block| &block.signals) {
            let (Some(&source), Some(&storage)) =
                (index.get(&input.source.name), index.get(&input.storage))
            else {
                continue; // The clocking lowerer reports an unresolved signal.
            };
            let value = &signals[source];
            if value.is_const && matches!(input.skew, ClockingSkew::Output { .. }) {
                self.reject_const_write(&input.source.name, input.source.span);
                continue;
            }
            if value.unpacked.is_some()
                || value.class.is_real()
                || value.sv_layout.is_some()
                || value.class == DigitalSignalClass::Variable(DigitalVariableKind::Event)
            {
                self.record_error_at(
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "clocking signal `{}` must be a simple packed integral signal",
                        input.source.name
                    )),
                    input.source.span,
                );
                continue;
            }
            let kind = match value.class {
                DigitalSignalClass::Variable(kind) => kind,
                class if class.is_two_state() => DigitalVariableKind::Integral(SvIntegralType::Bit),
                _ => DigitalVariableKind::Reg,
            };
            let (width, range, signedness) = (value.width, value.range, value.signedness);
            let sampled = &mut signals[storage];
            sampled.class = DigitalSignalClass::Variable(kind);
            sampled.width = width;
            sampled.range = range;
            sampled.signedness = signedness;
        }
        for property in &module.properties {
            if let Some(DigitalStatement::BlockingAssign(action)) = &property.failure {
                for (name, span) in action.target.written_names() {
                    self.check_read_only_write(name, span, &signals, &index);
                }
            }
        }
        let mut processes = Vec::new();
        for process in &module.digital_processes {
            processes.push(self.analyze_digital_process(process, &signals, &index));
        }
        if module.language == SourceLanguage::SystemVerilog {
            self.stage_sv_initializers(
                &mut signals,
                &index,
                &mut processes,
                &module.package_variables,
            );
        }
        let mut routines = self.analyze_digital_routines(module, &signals, &index);

        let mut continuous_assigns = Vec::new();
        // IEEE 1364-2005 section 6.1.2: a net declaration assignment *is* a
        // continuous assignment, so it becomes one here rather than being
        // dropped on the floor of the declaration — a net whose driver went
        // missing describes a different circuit and says nothing about it.
        for declaration in &module.digital_nets {
            for item in &declaration.items {
                let Some(init) = &item.init else { continue };
                let assignment = ContinuousAssign {
                    target: DigitalLValue::Identifier {
                        name: item.name.clone(),
                        span: item.span,
                    },
                    value: init.clone(),
                    delay: None,
                    strength: None,
                    gate: None,
                    span: item.span,
                };
                if let Some(analyzed) =
                    self.analyze_continuous_assign(&assignment, &signals, &index)
                {
                    continuous_assigns.push(analyzed);
                }
            }
        }
        for assignment in &module.continuous_assigns {
            if let Some(analyzed_assignment) =
                self.analyze_continuous_assign(assignment, &signals, &index)
            {
                continuous_assigns.push(analyzed_assignment);
            }
        }
        self.coerce_driven_input_ports(module, analyzed, &continuous_assigns);
        mark_floating_output_ports(module, analyzed, &continuous_assigns);
        let paths = self.analyze_specify_paths(module, &signals);
        let timing_checks = self.analyze_timing_checks(module, &signals);

        for process in &mut processes {
            super::digital_walk::rewrite_roots(&mut process.body, &mut |expression| {
                self.resolve_digital_accesses(expression)
            });
        }
        for routine in &mut routines {
            super::digital_walk::rewrite_roots(&mut routine.routine.body, &mut |expression| {
                self.resolve_digital_accesses(expression)
            });
        }
        for assign in &mut continuous_assigns {
            self.resolve_digital_accesses(&mut assign.assignment.value);
            for value in assign
                .assignment
                .delay
                .iter_mut()
                .flat_map(|delay| &mut delay.values)
            {
                self.resolve_digital_accesses(value);
            }
        }
        // A function that a nettype of this module names as its resolution
        // function is lowered on its own, against the driver array of the net
        // being resolved (IEEE 1800-2017 section 6.6.7), so it is not also one
        // of the module's routines. Nothing in the design can call it — its
        // argument is the kernel's array of the net's driver values, which no
        // call site has to hand it — and lowering it a second time as an
        // ordinary function would only refuse its body for reading that array.
        let routines: Vec<_> = routines
            .into_iter()
            .filter(|analyzed| {
                !module
                    .resolution_functions
                    .iter()
                    .any(|resolver| resolver.function.name == analyzed.routine.name)
            })
            .collect();
        let defaults = module
            .port_declarations
            .iter()
            .filter(|port| port.direction == PortDirection::Input)
            .flat_map(|port| &port.initializers);
        let mut input_defaults = None;
        for (name, value) in defaults.clone() {
            let Some(&slot) = index.get(name) else {
                self.record_error_at(
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "input default on non-digital port `{name}`"
                    )),
                    value.span(),
                );
                continue;
            };
            match crate::canonical_ir::digital_lower::input_default(
                &signals[slot],
                value,
                &self.digital_selector_constants,
                module.time_scale,
            ) {
                Ok(words) => {
                    input_defaults
                        .get_or_insert_with(HashMap::new)
                        .insert(name.clone(), words);
                }
                Err(detail) => self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!(
                        "default for input `{name}` must be constant: {detail}"
                    )),
                    value.span(),
                ),
            }
        }
        analyzed.digital = AnalyzedDigital {
            input_defaults: input_defaults.map(std::sync::Arc::new),
            has_sdf: self.digital_has_sdf,
            analog_events: Vec::new(),
            driver_updates: Vec::new(),
            event_assigned_variables: Vec::new(),
            immutable_analog_variables: Vec::new(),
            time_scale: module.time_scale,
            compilation_precision: module.compilation_precision,
            elaboration_parameters: std::mem::take(&mut analyzed.digital.elaboration_parameters),
            signals,
            bit_aliases: Vec::new(),
            processes,
            routines,
            resolution_functions: module.resolution_functions.clone(),
            generate_blocks: generate_blocks(module),
            routine_names,
            package_variables: module.package_variables.clone(),
            signal_references: module
                .foreign_digital
                .iter()
                .map(|(symbol, reference)| {
                    let written = module.hierarchical_names.get(symbol).map_or_else(
                        || format!("{}.{}", reference.path, reference.name),
                        |name| {
                            let segments = name.segments.iter().map(|s| s.name.as_str());
                            let path = segments.collect::<Vec<_>>().join(".");
                            if name.absolute {
                                format!("$root.{path}")
                            } else {
                                path
                            }
                        },
                    );
                    (
                        symbol.clone(),
                        DigitalSignalReference {
                            path: reference.path.clone(),
                            absolute: module.reference_context.is_some(),
                            name: reference.name.clone(),
                            written: written.into(),
                            span: reference.span,
                            local: reference.local.clone(),
                        },
                    )
                })
                .collect(),
            scope_references: module
                .foreign_scopes
                .iter()
                .map(|(symbol, path)| {
                    let written = module.hierarchical_names.get(symbol).map_or_else(
                        || path.to_string(),
                        |name| {
                            let segments = name.segments.iter().map(|s| s.name.as_str());
                            segments.collect::<Vec<_>>().join(".")
                        },
                    );
                    let span = module
                        .hierarchical_names
                        .get(symbol)
                        .map_or(module.span, |name| name.span);
                    (
                        symbol.clone(),
                        DigitalScopeReference {
                            path: path.clone(),
                            absolute: module.reference_context.is_some(),
                            written: written.into(),
                            span,
                        },
                    )
                })
                .collect(),
            top_level_references: module.foreign_top_levels.clone(),
            continuous_assigns,
            paths,
            timing_checks,
            properties: module.properties.clone(),
            clocking: module.clocking.clone(),
            // A module is analyzed on its own, so it knows nothing yet about
            // what it instantiates; hierarchy elaboration fills this in on the
            // module it selects.
            instances: Vec::new(),
            constants: self.digital_selector_constants.clone(),
            definition: module.binding.clone(),
        };
        let ranges = module
            .digital_nets
            .iter()
            .filter_map(|value| value.range.as_ref())
            .chain(
                module
                    .digital_variables
                    .iter()
                    .filter_map(|value| value.range.as_ref()),
            )
            .chain(
                module
                    .port_declarations
                    .iter()
                    .filter_map(|value| value.range.as_ref()),
            );
        let dimensions = module
            .digital_nets
            .iter()
            .flat_map(|value| &value.items)
            .chain(
                module
                    .digital_variables
                    .iter()
                    .flat_map(|value| &value.items),
            )
            .flat_map(|item| &item.dimensions);
        let shapes = ranges
            .flat_map(|range| [&range.msb, &range.lsb])
            .chain(dimensions.flat_map(|range| [&range.start, &range.end]))
            .chain(defaults.map(|(_, expression)| expression));
        let dependencies =
            crate::canonical_ir::digital_lower::digital_dependencies(&analyzed.digital, shapes);
        match dependencies {
            Ok(dependencies) => {
                if let Err(error) =
                    super::constant_dependencies::protect(analyzed, &dependencies, module.span)
                {
                    self.errors.push(error);
                }
            }
            // The digital lowering refused the constant, as lowering the
            // module would.
            Err(message) => {
                self.record_error_at(SemanticErrorKind::UnsupportedFeature(message), module.span)
            }
        }
        self.discrete_projection
            .register_signals(&analyzed.digital.signals);
        self.bind_discrete_analog_reads(module, analyzed);
    }

    fn bind_discrete_analog_reads(&mut self, module: &Module, analyzed: &mut AnalyzedModule) {
        let mut writes = std::collections::HashSet::new();
        let mut reads = std::collections::HashSet::new();
        let packed_scalars = analyzed
            .digital
            .signals
            .iter()
            .filter(|signal| signal.unpacked.is_none())
            .map(|signal| signal.name.clone())
            .collect();
        let unpacked_ranks = analyzed
            .digital
            .signals
            .iter()
            .map(|signal| (signal.name.clone(), signal.dimensions.len()))
            .collect();
        for block in [
            module.analog_block.as_ref(),
            module.analog_initial.as_ref(),
            module.analog_final.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            for statement in &block.statements {
                collect_analog_names_impl(
                    statement,
                    &mut writes,
                    &mut reads,
                    Some(&packed_scalars),
                    Some(&unpacked_ranks),
                );
            }
        }
        for signal in &analyzed.digital.signals {
            // An analog-owned numeric port is the analog variable of the same
            // name, which the analog body reads and writes as its own; the
            // discrete net only follows it.
            if self.analog_owned_ports.contains(&signal.name) {
                match analyzed
                    .variables
                    .iter()
                    .position(|variable| variable.name == signal.name)
                {
                    Some(variable) => analyzed
                        .analog_drivers
                        .push((variable, signal.name.clone())),
                    None => self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "The analog-owned port `{}` has no matching analog variable.",
                            signal.name
                        )),
                        signal.span,
                    ),
                }
                continue;
            }
            if writes.contains(&signal.name) {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!(
                        "The discrete signal `{}` cannot be written by the analog body; write it \
                         from a digital process instead.",
                        signal.name
                    )),
                    signal.span,
                );
            }
            if !reads.contains(&signal.name)
                && !writes.contains(&signal.name)
                && !reads.contains(OPAQUE_ANALOG_READ)
            {
                continue;
            }
            let integer = matches!(
                signal.class,
                DigitalSignalClass::Variable(DigitalVariableKind::Integer)
            );
            // VAMS-2023 Table 7-1 distinguishes integer variables from packed
            // bit groupings. The latter are zero-extended and limited to 31 bits,
            // independently of their signedness in a digital expression. A
            // grouping of 32 bits or more is an RSpice extension beyond the
            // table: it reads as a `real` holding the grouping's integer value,
            // signed when the declaration is, correctly rounded (exact below
            // 2^53). An X or Z bit leaves the read unavailable, as it does a
            // narrow one.
            let wide = !signal.class.is_real() && !integer && signal.width > 31;
            if wide {
                self.warn(
                    WIDE_DISCRETE_READ_CODE,
                    format!(
                        "analog read of the {}-bit packed discrete signal `{}` (and any other \
                         packed value of 32 bits or more in this module) goes beyond Verilog-AMS \
                         2023 Table 7-1, which limits a bit grouping read from the analog \
                         context to 31 bits; RSpice reads it as a real holding the integer \
                         value, signed only when the declaration is, exact below 2^53",
                        signal.width, signal.name
                    ),
                    module.span,
                );
            }
            let is_real = signal.class.is_real() || wide;
            let value_type = if is_real {
                super::ValueType::Real
            } else {
                super::ValueType::Integer
            };
            if let Some(bounds) = signal.unpacked {
                let layout = if let Some(layout) = analyzed.arrays.get(&signal.name) {
                    layout.clone()
                } else {
                    let layout = super::AnalyzedArray {
                        declared_dimensions: signal
                            .dimensions
                            .iter()
                            .map(|axis| (axis.msb, axis.lsb))
                            .collect(),
                        dimensions: signal
                            .dimensions
                            .iter()
                            .filter(|_| signal.dimensions.len() > 1)
                            .map(|axis| (axis.msb, axis.lsb))
                            .collect(),
                        base: analyzed.variables.len(),
                        lower: bounds.msb.min(bounds.lsb),
                        len: bounds.width() as usize,
                    };
                    let axes: Vec<_> = signal
                        .dimensions
                        .iter()
                        .map(|axis| (axis.msb, axis.lsb))
                        .collect();
                    let shape = crate::array_index::UnpackedArrayLayout::new(
                        &axes,
                        crate::semantic::max_array_elements(),
                    )
                    .expect("analyzed array");
                    for offset in 0..layout.len {
                        let mut name = signal.name.to_string();
                        for index in shape.indices(offset).expect("array element") {
                            name.push_str(&format!("[{index}]"));
                        }
                        analyzed.variables.push(super::AnalyzedVariable {
                            name: name.into(),
                            var_type: if is_real {
                                VarType::Real
                            } else {
                                VarType::Integer
                            },
                            value_type,
                            is_state: true,
                            retains_input: false,
                            is_event_controlled: true,
                            output: None,
                        });
                    }
                    analyzed.arrays.insert(signal.name.clone(), layout.clone());
                    self.arrays.insert(signal.name.clone(), layout.clone());
                    self.bind_discrete_read_symbol(signal, value_type);
                    layout
                };
                for slot in layout.base..layout.base + layout.len {
                    analyzed.variables[slot].is_state = true;
                    analyzed.variables[slot].is_event_controlled = true;
                    analyzed.event_state_variables.push(slot);
                }
                continue;
            }
            let slot = if let Some(slot) = analyzed
                .variables
                .iter()
                .position(|variable| variable.name == signal.name)
            {
                analyzed.variables[slot].is_state = true;
                if let Some(symbol) = self.symbols.lookup_mut(&signal.name) {
                    symbol.attrs.is_state = true;
                }
                slot
            } else {
                let slot = analyzed.variables.len();
                analyzed.variables.push(super::AnalyzedVariable {
                    name: signal.name.clone(),
                    var_type: if is_real {
                        VarType::Real
                    } else {
                        VarType::Integer
                    },
                    value_type,
                    is_state: true,
                    retains_input: false,
                    is_event_controlled: false,
                    output: None,
                });
                self.bind_discrete_read_symbol(signal, value_type);
                slot
            };
            analyzed.variables[slot].is_event_controlled = true;
            analyzed.event_state_variables.push(slot);
        }
        self.bind_discrete_validity(analyzed);
        analyzed.event_state_variables.sort_unstable();
        analyzed.event_state_variables.dedup();
    }

    /// A discrete net's discipline declaration and its numeric analog read
    /// describe one symbol. Reuse that declaration for scalar and array reads.
    fn bind_discrete_read_symbol(
        &mut self,
        signal: &AnalyzedDigitalSignal,
        value_type: super::ValueType,
    ) {
        let existing_discrete = self.symbols.lookup(&signal.name).is_some_and(|symbol| {
            symbol.kind == SymbolKind::Port
                || (symbol.kind == SymbolKind::Node
                    && symbol
                        .attrs
                        .discipline
                        .as_ref()
                        .and_then(|name| self.disciplines.get_discipline(name))
                        .is_some_and(|discipline| {
                            discipline.domain == crate::disciplines::Domain::Discrete
                        }))
        });
        if existing_discrete {
            let symbol = self
                .symbols
                .lookup_mut(&signal.name)
                .expect("existing discrete symbol");
            symbol.kind = SymbolKind::Variable;
            symbol.value_type = value_type;
            symbol.attrs.is_state = true;
        } else if let Err(error) = self.define_symbol(Symbol {
            name: signal.name.clone(),
            kind: SymbolKind::Variable,
            value_type,
            span: signal.span,
            attrs: Default::default(),
        }) {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(error.to_string()),
                signal.span,
            );
        }
    }

    /// Paired finite state lanes preserve availability without feeding a fake
    /// numeric value to analog expressions or putting NaNs in checkpoints.
    fn bind_discrete_validity(&mut self, analyzed: &mut AnalyzedModule) {
        let slots: HashMap<_, _> = analyzed
            .variables
            .iter()
            .enumerate()
            .map(|(slot, variable)| (variable.name.clone(), slot))
            .collect();
        for signal in &analyzed.digital.signals {
            // A generated cell view can already share the array's analog value
            // and validity pair. Do not bind that value slot a second time.
            if signal.element_alias.is_some() && self.discrete_validity.contains_key(&signal.name) {
                continue;
            }
            let layout = if let Some(bounds) = signal.unpacked {
                let Some(array) = analyzed.arrays.get(&signal.name) else {
                    continue;
                };
                if !analyzed.variables[array.base].is_event_controlled {
                    continue;
                }
                super::AnalyzedArray {
                    declared_dimensions: array.declared_dimensions.clone(),
                    dimensions: array.dimensions.clone(),
                    base: array.base,
                    lower: bounds.msb.min(bounds.lsb),
                    len: array.len,
                }
            } else {
                let Some(&slot) = slots.get(&signal.name) else {
                    continue;
                };
                if !analyzed.variables[slot].is_event_controlled {
                    continue;
                }
                super::AnalyzedArray {
                    declared_dimensions: Vec::new(),
                    dimensions: Vec::new(),
                    base: slot,
                    lower: 0,
                    len: 1,
                }
            };
            let validity_base = analyzed.variables.len();
            let mut suffix = validity_base;
            let validity_name: SmolStr = loop {
                let name: SmolStr = format!("__rspice_discrete_valid_{suffix}").into();
                if self.symbols.lookup(&name).is_none()
                    && !analyzed
                        .digital
                        .signals
                        .iter()
                        .any(|candidate| candidate.name == name)
                {
                    break name;
                }
                suffix += 1;
            };
            self.discrete_validity
                .insert(signal.name.clone(), validity_name.clone());
            if signal.unpacked.is_some() {
                let validity_layout = super::AnalyzedArray {
                    declared_dimensions: Vec::new(),
                    dimensions: Vec::new(),
                    base: validity_base,
                    lower: layout.lower,
                    len: layout.len,
                };
                self.arrays
                    .insert(validity_name.clone(), validity_layout.clone());
                analyzed
                    .arrays
                    .insert(validity_name.clone(), validity_layout);
            }
            self.define_symbol(Symbol {
                name: validity_name.clone(),
                kind: SymbolKind::Variable,
                value_type: super::ValueType::Integer,
                span: signal.span,
                attrs: Default::default(),
            })
            .expect("fresh validity symbol");
            for offset in 0..layout.len {
                let value_slot = layout.base + offset;
                let validity_slot = validity_base + offset;
                let name: SmolStr = if signal.unpacked.is_some() {
                    format!("{validity_name}[{}]", layout.lower + offset as i64).into()
                } else {
                    validity_name.clone()
                };
                self.discrete_validity
                    .insert(analyzed.variables[value_slot].name.clone(), name.clone());
                analyzed.variables.push(super::AnalyzedVariable {
                    name,
                    var_type: VarType::Integer,
                    value_type: super::ValueType::Integer,
                    is_state: true,
                    retains_input: false,
                    is_event_controlled: true,
                    output: None,
                });
                analyzed.event_state_variables.push(validity_slot);
                analyzed.discrete_inputs.push((value_slot, validity_slot));
            }
        }
    }

    pub(super) fn checked_discrete_read(&mut self, mut value: Expression) -> Expression {
        if let Expression::ArrayAccess(access) = &mut value {
            if access.packed.is_some() {
                return value;
            }
            if let Some(validity) = self.discrete_validity.get(&access.array) {
                access.discrete_validity = Some(validity.clone());
                self.discrete_reads
                    .push((access.array.clone(), access.span));
            }
            return value;
        }
        let validity = match &value {
            Expression::Identifier(identifier) => {
                self.discrete_validity.get(&identifier.name).map(|name| {
                    Expression::Identifier(Identifier {
                        name: name.clone(),
                        span: identifier.span,
                    })
                })
            }
            _ => None,
        };
        if let (Some(_), Expression::Identifier(identifier)) = (&validity, &value) {
            // An element of an unpacked array is read by its element name;
            // the read is of the array.
            let signal = identifier
                .name
                .split_once('[')
                .map_or(identifier.name.clone(), |(array, _)| array.into());
            self.discrete_reads.push((signal, identifier.span));
        }
        match validity {
            Some(validity) => Self::binary_expr(BinaryOp::DiscreteValue, validity, value),
            None => value,
        }
    }

    // ------------------------------------------------------------------
    // Declarations
    // ------------------------------------------------------------------

    fn collect_digital_signals(
        &mut self,
        module: &Module,
        implicit_only: bool,
    ) -> Vec<AnalyzedDigitalSignal> {
        let mut signals: Vec<AnalyzedDigitalSignal> = Vec::new();
        let mut seen: HashMap<SmolStr, Span> = HashMap::new();

        for declaration in &module.digital_nets {
            let keyword = declaration.kind.keyword();
            // Real bus ranges were expanded into array axes and scalar views.
            // Each element is still a real net without a packed bit width.
            let bounds = if declaration.kind.is_real() {
                None
            } else {
                self.resolve_vector_range(declaration.range.as_ref(), keyword)
            };
            for item in &declaration.items {
                self.push_digital_signal(
                    &mut signals,
                    &mut seen,
                    item,
                    DigitalSignalClass::Net(declaration.kind.resolved_kind()),
                    false,
                    declaration.signedness,
                    bounds,
                );
            }
        }
        for declaration in &module.digital_variables {
            // A `real` variable has neither a packed range nor a sign: IEEE
            // 1364-2005 section 3.9 gives it no bits to range over and no sign
            // bit to interpret. Each is refused where the source wrote it
            // rather than dropped, because `output real signed [3:0] v;` says
            // three things and only one of them is a real.
            let bounds = if declaration.kind.is_real() {
                if let Some(range) = &declaration.range {
                    self.record_error_at(
                        SemanticErrorKind::UnsupportedFeature(
                            "a packed range on a `real` has no meaning; IEEE 1364-2005 section \
                             3.9 makes a `real` a variable with no bit width"
                                .to_string(),
                        ),
                        range.span,
                    );
                }
                None
            } else {
                self.resolve_vector_range(declaration.range.as_ref(), "reg")
            };
            for item in &declaration.items {
                // Check after elaboration so enum methods have their resolved type.
                if let Some(value) = &item.init
                    && self.sv_types.is_some()
                {
                    self.check_named_enum_assignment(&item.name, value);
                }
                self.push_digital_signal(
                    &mut signals,
                    &mut seen,
                    item,
                    DigitalSignalClass::Variable(declaration.kind),
                    declaration.const_lifetime.is_some(),
                    declaration.signedness,
                    bounds,
                );
            }
        }
        self.promote_module_level_numeric_variables(module, &mut signals, &mut seen);
        self.reject_variable_input_ports(module, &signals);
        self.push_implicit_port_nets(module, implicit_only, &mut signals, &mut seen);
        for signal in &mut signals {
            if !self.sv_word_layouts.is_empty()
                && !signal.synthetic
                && let Some(types) = &self.sv_types
                && let Some(key) = types.objects.get(&signal.name)
                && module
                    .packed_query_axes
                    .as_deref()
                    .is_none_or(|axes| !axes.contains_key(&signal.name))
            {
                signal.sv_layout = self.sv_word_layouts.get(key).cloned();
            }
            signal.sv_word = module.language == SourceLanguage::SystemVerilog
                && signal.range.is_some()
                && !signal.synthetic;
            signal.element_alias = self.physical_nodes.real_aliases.get(&signal.name).cloned();
        }
        signals
    }

    /// IEEE 1364-2005 section 12.3.3: only an output port may be a variable.
    /// The rule binds every module, a root as much as a child, so it is
    /// checked against the module's own declarations rather than where an
    /// instance binds its ports. An integer port answers to it where module
    /// variables are promoted, and is never pushed as a signal.
    fn reject_variable_input_ports(&mut self, module: &Module, signals: &[AnalyzedDigitalSignal]) {
        for declaration in &module.port_declarations {
            if declaration.direction == PortDirection::Output {
                continue;
            }
            if declaration.direction == PortDirection::Input
                && matches!(declaration.net_type, Some(PortNetType::Variable(_)))
            {
                continue;
            }
            for name in &declaration.names {
                if let Some(signal) = signals
                    .iter()
                    .find(|signal| signal.name == *name && signal.class.is_variable())
                {
                    self.record_error_at(
                        SemanticErrorKind::VariableInputPort {
                            name: name.clone(),
                            direction: declaration.direction.label(),
                            variable: signal.class.keyword(),
                        },
                        signal.span,
                    );
                }
            }
        }
    }

    /// Assign real/integer storage to the context that writes it (VAMS-2023
    /// 7.2.2 and 7.3). Reads do not transfer ownership; a write in both contexts
    /// is illegal. Declaration initializers do not choose a domain.
    ///
    /// Process-local shadows are excluded before looking up module declarations.
    /// Analog reads of a promoted variable acquire a state-input binding below.
    fn promote_module_level_numeric_variables(
        &mut self,
        module: &Module,
        signals: &mut Vec<AnalyzedDigitalSignal>,
        seen: &mut HashMap<SmolStr, Span>,
    ) {
        let mut written: std::collections::HashSet<SmolStr> = std::collections::HashSet::new();
        for body in module
            .digital_processes
            .iter()
            .map(|process| &process.body)
            .chain(module.digital_routines.iter().map(|routine| &routine.body))
        {
            super::digital_walk::collect_module_writes(body, &mut written);
        }
        for assignment in &module.continuous_assigns {
            for (name, _) in assignment.target.written_names() {
                written.insert(name.clone());
            }
        }
        // What the continuous body does with each name, over every analog
        // block the module declares rather than only the first: `analog
        // initial x = 0;` beside `analog V(a) <+ x;` is two blocks and one
        // variable, and asking only one of them would answer about half a
        // module.
        let mut analog_writes = std::collections::HashSet::new();
        let mut analog_reads = std::collections::HashSet::new();
        let reads_stay_analog = module.analog_block.is_some()
            || module.analog_initial.is_some()
            || module.analog_final.is_some()
            || (module.digital_processes.is_empty() && !module.numeric_storage_is_digital());
        for block in [
            module.analog_block.as_ref(),
            module.analog_initial.as_ref(),
            module.analog_final.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            for statement in &block.statements {
                collect_analog_names(statement, &mut analog_writes, &mut analog_reads);
            }
        }
        for declaration in &module.variables {
            let (kind, signedness, range, width) = match declaration.var_type {
                VarType::Real => (DigitalVariableKind::Real, Signedness::Unsigned, None, 0),
                VarType::Integer => (
                    DigitalVariableKind::Integer,
                    Signedness::Signed,
                    Some(INTEGER_BOUNDS),
                    32,
                ),
                VarType::String => continue,
            };
            for item in &declaration.items {
                if !item.dimensions.is_empty()
                    && module.ports.iter().any(|port| port.name == item.name)
                {
                    self.record_error_at(
                        SemanticErrorKind::UnpackedPortArray {
                            name: item.name.clone(),
                        },
                        item.span,
                    );
                    continue;
                }
                let numeric_port = module
                    .port_declarations
                    .iter()
                    .find(|port| port.names.contains(&item.name));
                let real = declaration.var_type == VarType::Real;
                if numeric_port.is_some()
                    && let Some(first) = seen.get(&item.name)
                {
                    self.record_error_at(
                        SemanticErrorKind::DuplicateSymbol {
                            name: item.name.clone(),
                            first_defined: *first,
                        },
                        item.span,
                    );
                    continue;
                }
                // A module with processes and no analog block gives the
                // continuous domain nothing that could own the variable, so
                // the discrete one does even when it only reads it.
                if (!written.contains(&item.name) && numeric_port.is_none() && reads_stay_analog)
                    || seen.contains_key(&item.name)
                {
                    continue;
                }
                if let Some(port) = numeric_port {
                    if port.direction != PortDirection::Output {
                        self.record_error_at(
                            SemanticErrorKind::VariableInputPort {
                                name: item.name.clone(),
                                direction: port.direction.label(),
                                variable: if real { "real" } else { "integer" },
                            },
                            item.span,
                        );
                        continue;
                    }
                    if port.discipline.is_some()
                        || module.nets.iter().any(|net| net.names.contains(&item.name))
                    {
                        self.record_error_at(
                            SemanticErrorKind::InvalidExpression(format!(
                                "{} port `{}` cannot also be declared an analog net or given \
                                 a discipline; keep one declaration.",
                                if real { "Real" } else { "Integer" },
                                item.name
                            )),
                            item.span,
                        );
                        continue;
                    }
                    if let Some(port_range) = &port.range {
                        if real {
                            self.record_error_at(
                                SemanticErrorKind::UnsupportedFeature(format!(
                                    "real output `{}` has no bit width and cannot have a packed range",
                                    item.name
                                )),
                                port_range.span,
                            );
                            continue;
                        }
                        if self.resolve_vector_range(Some(port_range), "integer port")
                            != Some(INTEGER_BOUNDS)
                        {
                            self.record_error_at(
                                SemanticErrorKind::InvalidExpression(format!(
                                    "Integer port `{}` must have the range [31:0], as an integer \
                                     does.",
                                    item.name
                                )),
                                port_range.span,
                            );
                            continue;
                        }
                    }
                    // Written by the analog body alone, the variable is the
                    // port's one driver (Verilog-AMS LRM 2.4 section 7.3: its
                    // own domain writes it). The discrete net carries the
                    // value the analog half assigned, published in the coupled
                    // trial that assigned it.
                    if analog_writes.contains(&item.name) && !written.contains(&item.name) {
                        self.analog_owned_ports.insert(item.name.clone());
                    }
                }
                // Verilog-AMS LRM 2.4 section 7.3: a variable's own domain is
                // the only one that may write it. Two writers is a program the
                // standard does not admit, and no scheduling rule would make
                // it one.
                if analog_writes.contains(&item.name)
                    && !self.analog_owned_ports.contains(&item.name)
                {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "`{}` is written by both the analog body and a discrete process; \
                             Verilog-AMS LRM 2.4 section 7.3 allows a write only from the \
                             context of the variable's own domain, so one of the two writes \
                             has to go",
                            item.name
                        )),
                        item.span,
                    );
                    continue;
                }
                let (unpacked, dimensions) =
                    self.resolve_unpacked_range(&item.dimensions, &item.name);
                if !item.dimensions.is_empty() && unpacked.is_none() {
                    continue;
                }
                seen.insert(item.name.clone(), item.span);
                signals.push(AnalyzedDigitalSignal {
                    is_const: false,
                    input_variable: false,
                    sv_word: false,
                    sv_layout: None,
                    event_expression: None,
                    synthetic: false,
                    element_alias: None,
                    delay: None,
                    initializer: item.init.clone(),
                    unpacked,
                    dimensions,
                    name: item.name.clone(),
                    class: DigitalSignalClass::Variable(kind),
                    signedness,
                    range,
                    width,
                    redeclares_port: numeric_port.is_some(),
                    span: item.span,
                });
            }
        }
    }

    /// Each source and destination pair of the module's path delays (IEEE
    /// 1364-2005 section 14.2.1): a source is an input or inout port, and a
    /// destination an output or inout port, of the module's discrete nets
    /// and variables.
    fn analyze_specify_paths(
        &mut self,
        module: &Module,
        signals: &[AnalyzedDigitalSignal],
    ) -> Vec<AnalyzedSpecifyPath> {
        let direction = |name: &str| {
            module
                .port_declarations
                .iter()
                .find(|declaration| declaration.names.iter().any(|port| port == name))
                .map(|declaration| declaration.direction)
        };
        // Section 14.6.4: a pulse style names module path outputs.
        for style in &module.specify_pulse_styles {
            let discrete = signals
                .iter()
                .any(|signal| signal.name == style.output && signal.width > 0);
            if !discrete
                || !direction(&style.output).is_some_and(|found| found != PortDirection::Input)
            {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!(
                        "pulse style output `{}` is not an output or inout port of module `{}` \
                         with discrete bits; IEEE 1364-2005 section 14.6.4 styles module \
                         path outputs",
                        style.output, module.name
                    )),
                    style.span,
                );
            }
        }
        let mut paths = Vec::new();
        // The parser drives an internal one-bit net for each condition.
        // Keep a direct pin's source name for matching SDF COND records.
        let mut condition_pins = HashMap::new();
        if module
            .specify_paths
            .iter()
            .any(|path| path.condition.is_some())
        {
            for item in module.digital_nets.iter().flat_map(|net| &net.items) {
                if let Some(Expression::Identifier(pin)) = &item.init {
                    condition_pins.insert(&item.name, &pin.name);
                }
            }
        }
        for path in &module.specify_paths {
            let mut valid = true;
            // A source may not be an output, nor a destination an input.
            for (terminal, excluded, role, ports) in path
                .sources
                .iter()
                .map(|terminal| {
                    (
                        terminal,
                        PortDirection::Output,
                        "source",
                        "an input or inout",
                    )
                })
                .chain(path.destinations.iter().map(|terminal| {
                    (
                        terminal,
                        PortDirection::Input,
                        "destination",
                        "an output or inout",
                    )
                }))
            {
                let discrete = signals
                    .iter()
                    .any(|signal| signal.name == terminal.name && signal.width > 0);
                let fits = direction(&terminal.name).is_some_and(|found| found != excluded);
                if !discrete || !fits {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "module path {role} `{}` is not {ports} port of module `{}` with \
                             discrete bits; IEEE 1364-2005 section 14.2.1 runs a path from an \
                             input or inout port to an output or inout port",
                            terminal.name, module.name
                        )),
                        terminal.span,
                    );
                    valid = false;
                }
            }
            if !valid {
                continue;
            }
            let width = |name: &str| {
                signals
                    .iter()
                    .find(|signal| signal.name == name)
                    .map_or(0, |signal| signal.width)
            };
            // Section 14.6.1: a path's own `PATHPULSE$input$output`, which
            // a path declared with several terminals takes from its first
            // input and first output, else the module's `PATHPULSE$`.
            let limits_for = |input: &str, output: &str| {
                module.specify_pulse_limits.iter().rev().find(|limit| {
                    limit
                        .terminals
                        .as_ref()
                        .is_some_and(|(from, to)| from == input && to == output)
                })
            };
            let (first_source, first_destination) = (&path.sources[0], &path.destinations[0]);
            // Section 14.6.4: the last declaration of each pair names the
            // output's style.
            let styled = |output: &str, styles: [PulseStyle; 2]| {
                module
                    .specify_pulse_styles
                    .iter()
                    .rev()
                    .find(|style| style.output == output && styles.contains(&style.style))
                    .is_some_and(|style| style.style == styles[1])
            };
            for source in &path.sources {
                for destination in &path.destinations {
                    let pulse_limits = limits_for(&source.name, &destination.name)
                        .or_else(|| limits_for(&first_source.name, &first_destination.name))
                        .or_else(|| {
                            module
                                .specify_pulse_limits
                                .iter()
                                .rev()
                                .find(|limit| limit.terminals.is_none())
                        })
                        .map(|limit| {
                            (
                                limit.reject.clone(),
                                limit.error.clone().unwrap_or_else(|| limit.reject.clone()),
                            )
                        });
                    let (from, to) = (width(&source.name), width(&destination.name));
                    if !path.full && from != to {
                        self.record_error_at(
                            SemanticErrorKind::InvalidExpression(format!(
                                "module path source `{}` has {from} bit(s) and destination \
                                 `{}` {to}; IEEE 1364-2005 section 14.2.5 joins a parallel \
                                 connection (`=>`) only between a source and a destination of \
                                 the same width, so use a full connection (`*>`)",
                                source.name, destination.name
                            )),
                            path.span,
                        );
                        continue;
                    }
                    paths.push(AnalyzedSpecifyPath {
                        source: source.name.clone(),
                        destination: destination.name.clone(),
                        parallel: !path.full && from > 1,
                        edge: path.edge,
                        condition: path.condition.clone(),
                        condition_pin: path
                            .condition
                            .as_ref()
                            .and_then(|name| condition_pins.get(name).copied().cloned()),
                        ifnone: path.ifnone,
                        delays: path.delays.clone(),
                        pulse_limits,
                        on_detect: styled(
                            &destination.name,
                            [PulseStyle::OnEvent, PulseStyle::OnDetect],
                        ),
                        show_cancelled: styled(
                            &destination.name,
                            [PulseStyle::NoShowCancelled, PulseStyle::ShowCancelled],
                        ),
                        span: path.span,
                    });
                }
            }
        }
        paths
    }

    /// The module's timing checks (IEEE 1364-2005 section 15), each event's
    /// terminal a discrete signal of the module, its notifier a variable
    /// (A.7.5.2), and each delayed signal a net as wide as the signal
    /// it copies (section 15.8).
    fn analyze_timing_checks(
        &mut self,
        module: &Module,
        signals: &[AnalyzedDigitalSignal],
    ) -> Vec<SpecifyTimingCheck> {
        let signal = |name: &str| {
            signals
                .iter()
                .find(|signal| signal.name == name && signal.width > 0)
        };
        let mut checks = Vec::new();
        for check in &module.timing_checks {
            let name = check.kind.name();
            let mut problems = Vec::new();
            for event in std::iter::once(&check.reference).chain(&check.data) {
                if signal(&event.terminal.name).is_none() {
                    problems.push((
                        format!(
                            "`{name}` event terminal `{}` is no discrete signal of module `{}`",
                            event.terminal.name, module.name
                        ),
                        event.terminal.span,
                    ));
                }
            }
            let conditions = std::iter::once(&check.reference)
                .chain(&check.data)
                .filter_map(|event| event.condition.as_ref())
                .chain(&check.timestamp_condition)
                .chain(&check.timecheck_condition);
            for condition in conditions {
                // Section 15.6: a vector's least significant bit counts.
                if signal(&condition.signal.name).is_none() {
                    problems.push((
                        format!(
                            "`{name}` condition signal `{}` is no discrete signal of module \
                             `{}`; IEEE 1364-2005 section 15.6 conditions a check on a signal",
                            condition.signal.name, module.name
                        ),
                        condition.signal.span,
                    ));
                }
            }
            if let Some(notifier) = &check.notifier
                && !signal(&notifier.name)
                    .is_some_and(|found| matches!(found.class, DigitalSignalClass::Variable(_)))
            {
                problems.push((
                    format!(
                        "`{name}` notifier `{}` is not a variable of module `{}`; IEEE \
                         1364-2005 A.7.5.2 makes a notifier a variable (`notifier ::= \
                         variable_identifier`), which section 15.5 toggles",
                        notifier.name, module.name
                    ),
                    notifier.span,
                ));
            }
            for (delayed, source) in [
                (&check.delayed_reference, Some(&check.reference)),
                (&check.delayed_data, check.data.as_ref()),
            ] {
                let (Some(delayed), Some(source)) = (delayed, source) else {
                    continue;
                };
                // A.7.5.2: a bit-select names one bit.
                let width = |terminal: &crate::ast::SpecifyTerminal,
                             found: &AnalyzedDigitalSignal| {
                    match terminal.select {
                        Some(crate::ast::TerminalSelect::Bit { .. }) => 1,
                        _ => found.width,
                    }
                };
                let fits = signal(&delayed.name).is_some_and(|found| {
                    matches!(found.class, DigitalSignalClass::Net(_))
                        && signal(&source.terminal.name).is_some_and(|copied| {
                            width(&source.terminal, copied) == width(delayed, found)
                        })
                });
                if !fits {
                    problems.push((
                        format!(
                            "`{name}` delayed signal `{}` is not a net of module `{}` as wide \
                             as `{}`; IEEE 1364-2005 section 15.8 drives it with a delayed \
                             copy",
                            delayed.name, module.name, source.terminal.name
                        ),
                        delayed.span,
                    ));
                }
            }
            if problems.is_empty() {
                checks.push(check.clone());
            }
            for (message, span) in problems {
                self.record_error_at(SemanticErrorKind::InvalidExpression(message), span);
            }
        }
        checks
    }

    /// Coerce each of this module's own `input` ports that a continuous
    /// assignment inside the module drives to `inout`, with a warning.
    ///
    /// IEEE 1364-2005 section 12.3.8: a port declared `input` but used as an
    /// output may be coerced to `inout`, and is otherwise warned about. Coerced,
    /// the driver inside and the connection outside resolve on one net, as an
    /// `inout` port's two sides do (section 12.3.9.3), whether or not anybody
    /// instantiates the module. A gate primitive and a delayed signal's copy
    /// are continuous assignments by now, so they count as drivers too.
    ///
    /// A boundary that would put a converter on the port refuses it by its
    /// `AnalyzedPort::coerced_from_input` flag: a
    /// coerced port needs a bidirectional converter, which no `input` port
    /// was given. A real port bus is not coerced and stays refused.
    fn coerce_driven_input_ports(
        &mut self,
        module: &Module,
        analyzed: &mut AnalyzedModule,
        assignments: &[AnalyzedContinuousAssign],
    ) {
        let inputs: std::collections::HashSet<SmolStr> = module
            .port_declarations
            .iter()
            .filter(|declaration| declaration.direction == PortDirection::Input)
            .flat_map(|declaration| declaration.names.iter().cloned())
            .collect();
        let mut coerced = std::collections::HashSet::new();
        for assignment in assignments {
            for (name, span) in assignment.assignment.target.written_names() {
                if self.physical_nodes.real_input_buses.contains(name) {
                    self.record_error_at(
                        SemanticErrorKind::InvalidContribution(format!(
                            "cannot contribute to `{name}`, which module `{}` declares a real \
                             `input` port bus; IEEE 1364-2005 section 12.3.8 coerces an input \
                             port driven inside its module to inout, and this compiler does \
                             not coerce a real port bus",
                            module.name
                        )),
                        span,
                    );
                    continue;
                }
                if !inputs.contains(name) || !coerced.insert(name.clone()) {
                    continue;
                }
                for port in &mut analyzed.ports {
                    let lane = port
                        .name
                        .strip_prefix(name.as_str())
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('['));
                    if lane && port.direction == PortDirection::Input {
                        port.direction = PortDirection::Inout;
                        port.coerced_from_input = true;
                    }
                }
                self.warn(
                    COERCED_INPUT_PORT_CODE,
                    format!(
                        "`{name}` is an `input` port of module `{}` driven inside the module; \
                         IEEE 1364-2005 section 12.3.8 coerces it to inout, so its drivers \
                         inside and its connection outside resolve on one net",
                        module.name
                    ),
                    span,
                );
            }
        }
    }

    /// The module's foldable parameters and localparams, by name.
    ///
    /// Read out of the declarations rather than out of the analyzer's constant
    /// environments so the table names exactly what this module declares: the
    /// environments accumulate, and a table that inherited a neighbour's
    /// parameter would fold a name this module never wrote.
    fn digital_constants(&self, module: &Module) -> DigitalConstants {
        let mut constants = DigitalConstants {
            icarus_parameter_widths: module.icarus_parameter_widths,
            parameter_array_types: module.parameter_array_types.clone(),
            objects: super::bits::ObjectTypes::of(module),
            language: module.language,
            given: super::parameter_given::GivenParameters::new(module),
            functions: DigitalConstants::functions_of(module),
            ..Default::default()
        };
        let declarations = module.parameters.iter().chain(&module.localparams);
        for parameter in declarations {
            // Retain the authored expression even when the analog scalar
            // evaluator cannot represent its digital width or four-state value.
            if parameter.dimensions.is_empty() {
                constants.definitions.push(parameter.clone());
            }
            let Some(default) = &parameter.default else {
                continue;
            };
            let Ok(default) = self.normalize_integer_expression(default) else {
                continue;
            };
            let Some(value) = self.eval_const(&default) else {
                continue;
            };
            // A parameter array is a name with no scalar value at all; folding
            // its first element under the array's own name would answer a
            // question nobody asked.
            if !parameter.dimensions.is_empty() {
                continue;
            }
            let is_real = parameter.type_is_explicit && parameter.param_type == ParamType::Real;
            if !value.is_finite() {
                // Keep the bit payload separate from finite numeric slots.
                if is_real {
                    constants
                        .non_finite_reals
                        .insert(parameter.name.clone(), value);
                }
                continue;
            }
            if is_real {
                constants.reals.insert(parameter.name.clone(), value);
            }
            if let Some(value) = Self::exact_const_i64(value) {
                constants.integers.insert(parameter.name.clone(), value);
            }
        }
        constants
    }

    /// Declare the ports that nothing else declared.
    ///
    /// IEEE 1364-2005 section 12.3.3: a port with no net or variable
    /// declaration of its own is implicitly a net of the port's declared range.
    /// A structural design — `module c17 (N1, N2, N22); input N1, N2; output
    /// N22; ... endmodule` — declares nothing else at all, so without this its
    /// ports would be absent from the plan and every reference to one would be
    /// an undeclared name.
    ///
    /// Runs after the explicit declarations so that the two-declaration form of
    /// section 12.3.4 still wins: `output q; reg q;` has already put `q` in as
    /// a variable, and this adds nothing.
    ///
    /// Continuous disciplines stay in the analog domain. A discrete discipline
    /// such as `logic` still declares a wire when no explicit storage type is
    /// present, for both ports and internal nets.
    ///
    /// In a module with no digital content of its own, and in one with an
    /// analog block, a port that declares nothing is a wire only where Annex
    /// F.2.1 resolves it discrete (`implicit_discrete_ports`). One that an
    /// analog block probes, contributes to or declares a branch on, or that
    /// joins a continuous port below it, is a continuous node, and a discrete
    /// port that meets it converts through a connect module.
    fn push_implicit_port_nets(
        &mut self,
        module: &Module,
        implicit_only: bool,
        signals: &mut Vec<AnalyzedDigitalSignal>,
        seen: &mut HashMap<SmolStr, Span>,
    ) {
        let implicit = self.implicit_discrete_ports.get(&module.name).cloned();
        let resolved_only = implicit_only
            || module.analog_block.is_some()
            || module.analog_initial.is_some()
            || module.analog_final.is_some();
        let analog: std::collections::HashSet<&SmolStr> = module
            .nets
            .iter()
            .filter(|net| {
                net.discipline.as_ref().is_some_and(|name| {
                    self.disciplines
                        .get_discipline(name)
                        .is_some_and(|discipline| {
                            discipline.domain == crate::disciplines::Domain::Continuous
                        })
                })
            })
            .flat_map(|net| net.names.iter())
            .collect();
        for declaration in &module.port_declarations {
            if declaration.discipline.as_ref().is_some_and(|name| {
                self.disciplines
                    .get_discipline(name)
                    .is_some_and(|discipline| {
                        discipline.domain == crate::disciplines::Domain::Continuous
                    })
            }) {
                continue;
            }
            let bounds = self.resolve_vector_range(declaration.range.as_ref(), "wire");
            for name in &declaration.names {
                if seen.contains_key(name)
                    || analog.contains(name)
                    || (resolved_only
                        && super::interconnect::declares_nothing(module, name, &self.disciplines)
                        && !implicit.as_ref().is_some_and(|ports| ports.contains(name)))
                {
                    continue;
                }
                seen.insert(name.clone(), declaration.span);
                signals.push(AnalyzedDigitalSignal {
                    is_const: false,
                    input_variable: false,
                    sv_word: false,
                    sv_layout: None,
                    event_expression: None,
                    synthetic: false,
                    element_alias: None,
                    delay: None,
                    initializer: None,
                    unpacked: None,
                    dimensions: Vec::new(),
                    name: name.clone(),
                    class: DigitalSignalClass::Net(DigitalNetKind::Wire),
                    signedness: declaration.signedness,
                    range: bounds,
                    width: bounds.map_or(1, VectorBounds::width),
                    redeclares_port: true,
                    span: declaration.span,
                });
            }
        }
        for net in &module.nets {
            if !net.discipline.as_ref().is_some_and(|name| {
                self.disciplines
                    .get_discipline(name)
                    .is_some_and(|discipline| {
                        discipline.domain == crate::disciplines::Domain::Discrete
                    })
            }) {
                continue;
            }
            let bounds = self.resolve_vector_range(net.range.as_ref(), "wire");
            for name in &net.names {
                if seen.contains_key(name) {
                    if net.range.is_some()
                        && signals
                            .iter()
                            .find(|signal| signal.name == *name)
                            .is_some_and(|signal| signal.range != bounds)
                    {
                        self.record_error_at(
                            SemanticErrorKind::InvalidExpression(format!(
                                "Discrete net '{name}' is given different vector ranges by its \
                             discipline and by its storage or port declaration; make them the \
                             same."
                            )),
                            net.span,
                        );
                    }
                    continue;
                }
                let item = DigitalDeclItem {
                    name: name.clone(),
                    dimensions: net
                        .dimensions
                        .iter()
                        .find(|(target, _)| target == name)
                        .map_or_else(Vec::new, |(_, dimensions)| dimensions.clone()),
                    init: None,
                    span: net.span,
                };
                self.push_digital_signal(
                    signals,
                    seen,
                    &item,
                    DigitalSignalClass::Net(DigitalNetKind::Wire),
                    false,
                    Signedness::Unsigned,
                    bounds,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_digital_signal(
        &mut self,
        signals: &mut Vec<AnalyzedDigitalSignal>,
        seen: &mut HashMap<SmolStr, Span>,
        item: &DigitalDeclItem,
        class: DigitalSignalClass,
        is_const: bool,
        signedness: Signedness,
        range: Option<VectorBounds>,
    ) {
        if let Some(first_defined) = seen.get(&item.name) {
            self.record_error_at(
                SemanticErrorKind::DuplicateSymbol {
                    name: item.name.clone(),
                    first_defined: *first_defined,
                },
                item.span,
            );
            return;
        }

        // `output q; reg q;` re-types a port; anything else that already owns
        // the name is a collision.
        let mut redeclares_port = false;
        if let Some(existing) = self.symbols.lookup(&item.name) {
            if existing.kind == SymbolKind::Port {
                redeclares_port = true;
            } else if !(existing.kind == SymbolKind::Node
                && existing
                    .attrs
                    .discipline
                    .as_ref()
                    .and_then(|name| self.disciplines.get_discipline(name))
                    .is_some_and(|discipline| {
                        discipline.domain == crate::disciplines::Domain::Discrete
                    }))
            {
                self.record_error_at(
                    SemanticErrorKind::DuplicateSymbol {
                        name: item.name.clone(),
                        first_defined: existing.span,
                    },
                    item.span,
                );
                return;
            }
        }

        if !item.dimensions.is_empty()
            && redeclares_port
            && self.module_language != SourceLanguage::SystemVerilog
        {
            self.record_error_at(
                SemanticErrorKind::UnpackedPortArray {
                    name: item.name.clone(),
                },
                item.span,
            );
            return;
        }
        if !item.dimensions.is_empty() && redeclares_port && class.is_real() {
            self.record_error_at(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "array port `{}` requires an integral element type",
                    item.name
                )),
                item.span,
            );
            return;
        }
        let (unpacked, dimensions) = self.resolve_unpacked_range(&item.dimensions, &item.name);
        if !item.dimensions.is_empty() && unpacked.is_none() {
            return;
        }

        seen.insert(item.name.clone(), item.span);
        signals.push(AnalyzedDigitalSignal {
            is_const,
            input_variable: class.is_variable() && self.input_variables.contains(&item.name),
            sv_word: false,
            sv_layout: None,
            event_expression: None,
            synthetic: false,
            element_alias: None,
            delay: None,
            // VAMS-2023 8.2 initializes module variables before process
            // execution. Net declaration assignments remain ordinary drivers.
            initializer: matches!(class, DigitalSignalClass::Variable(_))
                .then(|| item.init.clone())
                .flatten(),
            name: item.name.clone(),
            unpacked,
            dimensions,
            class,
            signedness,
            range,
            // A real net has no bits, and says so with zero.
            width: if class.is_real() {
                0
            } else {
                range.map_or(1, VectorBounds::width)
            },
            redeclares_port,
            span: item.span,
        });
    }

    fn local_selector(
        &self,
        expression: &Expression,
    ) -> Option<crate::numeric_literal::NumericLiteralValue> {
        crate::canonical_ir::digital_lower::scoped_selector_constant(
            expression,
            &self.digital_selector_constants,
            self.current_time_scale,
            if self.module_language == SourceLanguage::SystemVerilog {
                &self.digital_scopes
            } else {
                &[]
            },
        )
    }

    fn resolve_unpacked_range(
        &mut self,
        dimensions: &[ArrayDimension],
        name: &str,
    ) -> (Option<VectorBounds>, Vec<VectorBounds>) {
        if dimensions.is_empty() {
            return (None, Vec::new());
        }
        // A use of a refused array is not a second error: without this, every
        // read of `m` added "Undeclared symbol: 'm'" after the refusal.
        let refused = |analyzer: &mut Self| -> (Option<VectorBounds>, Vec<VectorBounds>) {
            analyzer.refused_declarations.insert(name.into());
            (None, Vec::new())
        };
        let mut axes = Vec::with_capacity(dimensions.len());
        for dimension in dimensions {
            if dimension.by_size {
                let size = self.local_selector(&dimension.end);
                let bounds = match size {
                    Some(crate::numeric_literal::NumericLiteralValue::Integer(n)) => {
                        ArrayDimension::size_bounds(n)
                    }
                    _ => None,
                };
                let Some((msb, lsb)) = bounds else {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "The size of unpacked array `{name}` must be a positive integral constant"
                        )),
                        dimension.span,
                    );
                    return refused(self);
                };
                axes.push(VectorBounds { msb, lsb });
                continue;
            }
            let Some(axis) = self.resolve_constant_range(
                &VectorRange {
                    msb: dimension.start.clone(),
                    lsb: dimension.end.clone(),
                    span: dimension.span,
                },
                &format!("unpacked array {name}"),
            ) else {
                return refused(self);
            };
            axes.push(axis);
        }
        let bounds: Vec<_> = axes.iter().map(|axis| (axis.msb, axis.lsb)).collect();
        let Ok(layout) = crate::array_index::UnpackedArrayLayout::new(
            &bounds,
            crate::semantic::max_array_elements().min(u32::MAX as usize),
        ) else {
            // The limit is on entries, whatever each entry's width.
            let entries = axes.iter().fold(1_u128, |entries, axis| {
                entries.saturating_mul(u128::from(axis.msb.abs_diff(axis.lsb)) + 1)
            });
            let ranges: String = axes.iter().map(|axis| axis.spelling()).collect();
            self.record_error_at(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "Unpacked array `{name}` {ranges} has {entries} entries, more than this \
                     computer's memory holds"
                )),
                dimensions[0].span,
            );
            return refused(self);
        };
        let flat = if axes.len() == 1 {
            axes[0]
        } else {
            VectorBounds {
                msb: 0,
                lsb: layout.len() as i64 - 1,
            }
        };
        (Some(flat), axes)
    }

    /// Resolve a packed range to constant bounds.
    ///
    /// IEEE 1364-2005 section 5.2.1 requires both bounds to be constant
    /// expressions, and permits either direction.
    ///
    /// # Why a `parameter` counts as one here and not in the analog half
    ///
    /// The two halves disagree about what a parameter is, and both are right.
    /// A Verilog-A model parameter is a per-instance runtime value — the same
    /// compiled device serves a hundred instances with a hundred values — so
    /// nothing continuous-domain may fold it, and `eval_const_invariant`
    /// deliberately does not see one.
    ///
    /// A packed range is not a continuous-domain quantity. IEEE 1364-2005
    /// section 12.2 fixes a parameter's value at *elaboration*, and the width
    /// of `reg [WIDTH-1:0] q;` is decided then and cannot vary afterwards: a
    /// four-bit signal and a five-bit signal are different entries in the plan,
    /// not one entry with a runtime width. So a digital range is resolved
    /// against the declared defaults, which is what elaborating the top module
    /// with no overrides means.
    ///
    /// Digital child instances are reanalyzed after their effective parameter
    /// values are installed, so this same path resolves each specialized shape.
    pub(super) fn resolve_vector_range(
        &mut self,
        range: Option<&VectorRange>,
        keyword: &str,
    ) -> Option<VectorBounds> {
        let range = range?;
        let bounds = self.resolve_constant_range(range, keyword)?;
        if bounds.width() > MAX_DIGITAL_VECTOR_WIDTH {
            self.record_error_at(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "`{keyword}` vector {} is {} bits; this compiler supports at most {} \
                     bits per signal",
                    bounds.spelling(),
                    u128::from(bounds.msb.abs_diff(bounds.lsb)) + 1,
                    MAX_DIGITAL_VECTOR_WIDTH
                )),
                range.span,
            );
            return None;
        }
        Some(bounds)
    }

    /// The constant bounds of a range, in either direction, with no limit on
    /// how many positions they span: a packed range's limit is bits, an
    /// unpacked dimension's is entries, and each caller states its own.
    fn resolve_constant_range(
        &mut self,
        range: &VectorRange,
        keyword: &str,
    ) -> Option<VectorBounds> {
        let bound = |expression| {
            self.local_selector(expression).map(|value| match value {
                crate::numeric_literal::NumericLiteralValue::Integer(value) => {
                    ConstantValue::Integer(value)
                }
                crate::numeric_literal::NumericLiteralValue::Real(value) => {
                    ConstantValue::Real(value)
                }
            })
        };
        let (Some(msb), Some(lsb)) = (bound(&range.msb), bound(&range.lsb)) else {
            self.record_error_at(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "The bounds of `{keyword}` vector must be constants that fit a signed 64-bit \
                     integer."
                )),
                range.span,
            );
            return None;
        };
        if [msb, lsb]
            .iter()
            .any(|value| matches!(value, ConstantValue::Real(number) if number.fract() != 0.0))
        {
            self.record_error_at(
                SemanticErrorKind::TypeMismatch {
                    expected: "integer bounds".to_string(),
                    found: format!("[{}:{}]", msb.as_f64(), lsb.as_f64()),
                    context: format!("`{keyword}` vector range"),
                },
                range.span,
            );
            return None;
        }
        let (Some(msb), Some(lsb)) = (msb.as_exact_i64(), lsb.as_exact_i64()) else {
            self.record_error_at(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "The bounds of `{keyword}` vector must fit a signed 64-bit integer."
                )),
                range.span,
            );
            return None;
        };
        Some(VectorBounds { msb, lsb })
    }

    // ------------------------------------------------------------------
    // Processes
    // ------------------------------------------------------------------

    // The supported always_ff form can reuse the digital host's static
    // edge wait, including asynchronous reset terms in the same control.
    // Deferred events and timing hidden in routines are also checked on
    // the linked control flow, where all callees are known.
    fn check_specialized_process(&mut self, process: &DigitalProcess) {
        let body = match process.kind {
            DigitalProcessKind::Always
            | DigitalProcessKind::Initial
            | DigitalProcessKind::Elaboration => return,
            DigitalProcessKind::Final => {
                let mut found = None;
                super::digital_routines::find_function_violation::<true>(
                    &process.body,
                    &self.digital_routines,
                    &mut found,
                );
                if let Some((what, span)) = found {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "`final` contains {what}. IEEE 1800-2017 section 9.2.3 requires execution in zero time"
                        )),
                        span,
                    );
                }
                return;
            }
            DigitalProcessKind::AlwaysComb | DigitalProcessKind::AlwaysLatch => &process.body,
            DigitalProcessKind::AlwaysFf => {
                let DigitalStatement::Timing(DigitalTiming {
                    control: TimingControl::Event(event),
                    statement,
                    ..
                }) = &process.body
                else {
                    self.record_error_at(
                        SemanticErrorKind::UnsupportedFeature(
                            "`always_ff` requires one leading event control such as `@(posedge clk)`"
                                .to_string(),
                        ),
                        process.span,
                    );
                    return;
                };
                if event.repeat.is_some()
                    || !matches!(&event.sensitivity, Sensitivity::Explicit(terms)
                        if !terms.is_empty() && terms.iter().all(|term|
                            term.edge.is_some() && matches!(term.signal, Expression::Identifier(_))))
                {
                    self.record_error_at(
                        SemanticErrorKind::UnsupportedFeature(
                            "`always_ff` supports explicit posedge or negedge terms on named signals"
                                .to_string(),
                        ),
                        event.span,
                    );
                }
                let Some(body) = statement.as_deref() else {
                    return;
                };
                body
            }
        };
        if self.digital_statement_suspends(body) {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "`{}` body cannot contain a blocking timing control or suspending task",
                    process.kind.keyword()
                )),
                body.span(),
            );
        }
    }

    /// A variable declaration is not a parameter. Keep constant values in
    /// the initial store, and lower reads of live storage or impure calls
    /// in one straight-line program per instance (IEEE 1800-2017 6.8).
    fn stage_sv_initializers(
        &mut self,
        signals: &mut [AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
        processes: &mut Vec<AnalyzedDigitalProcess>,
        packages: &crate::ast::PackageVariables,
    ) {
        use crate::canonical_ir::digital::{DigitalSystemCallKind, DigitalTimeQuery};
        let mut pending = Vec::new();
        for (slot, signal) in signals.iter().enumerate() {
            let Some(value) = &signal.initializer else {
                continue;
            };
            if signal.is_const
                || matches!(
                    value,
                    Expression::Number(_)
                        | Expression::StringLit(_)
                        | Expression::Digital(DigitalExpr::FourState(_))
                )
            {
                continue;
            }
            let reads_storage =
                |name: &SmolStr| index.get(name).is_some_and(|&i| !signals[i].is_const);
            let mut runtime = false;
            let mut dimensions = Vec::new();
            let mut expression = Some(value);
            while let Some(root) = expression {
                crate::ast::visit_expression_while(root, &mut |part| {
                    runtime |= match part {
                        // Object queries do not evaluate the queried expression.
                        // Only an optional dimension argument can be a live read.
                        Expression::SystemFunction(call)
                            if call.is_object_query() && !call.is_subarray() =>
                        {
                            dimensions.extend(call.args.get(1));
                            return false;
                        }
                        Expression::Identifier(id) => reads_storage(&id.name),
                        Expression::ArrayAccess(access) => reads_storage(&access.array),
                        Expression::Digital(expr) => expr.base_name().is_some_and(reads_storage),
                        // Even a parameterless function can read or modify
                        // module storage. Call its instance specialization.
                        Expression::Call(call) => !call.resolved_builtin,
                        Expression::SystemFunction(call) => {
                            DigitalTimeQuery::from_name(&call.name).is_some()
                                || DigitalSystemCallKind::from_name(&call.name).is_some()
                        }
                        _ => false,
                    };
                    !runtime
                });
                expression = if runtime { None } else { dimensions.pop() };
            }
            if runtime {
                self.check_digital_expression(value, signals, index);
                pending.push(slot);
            }
        }
        if pending.is_empty() {
            return;
        }
        // Integral and real declarations can occupy different AST tables.
        // Keep their source order for a deterministic startup on either
        // scheduler, including multiple declarations on one line.
        pending.sort_by_key(|&slot| signals[slot].span.start);
        let mut id = processes
            .iter()
            .map(|p| p.id.0)
            .max()
            .map_or(0, |id| id + 1);
        let mut register = |body: DigitalStatement, span, package_initializer| {
            processes.push(AnalyzedDigitalProcess {
                static_initializer: true,
                package_initializer,
                analog_local_inputs: HashMap::new(),
                id: DigitalProcessId(id),
                kind: DigitalProcessKind::Initial,
                sensitivity: None,
                implicit_sensitivity: false,
                body,
                generate_scope: None,
                span,
            });
            id += 1;
        };
        let mut statements = Vec::new();
        for slot in pending {
            let signal = &mut signals[slot];
            let assignment = DigitalStatement::BlockingAssign(DigitalAssign {
                target: DigitalLValue::Identifier {
                    name: signal.name.clone(),
                    span: signal.span,
                },
                value: signal.initializer.take().expect("pending initializer"),
                timing: None,
                read_modify_write: false,
                span: signal.span,
            });
            if let Some(origin) = packages.as_deref().and_then(|p| p.get(&signal.name)) {
                // One owner is selected during hierarchy elaboration, after
                // resolving the actually instantiated modules and imports.
                register(assignment, signal.span, Some(Box::new(origin.clone())));
            } else {
                statements.push(assignment);
            }
        }
        if let Some(first) = statements.first() {
            let span = first.span();
            register(
                DigitalStatement::Block(DigitalBlock {
                    name: None,
                    variables: Vec::new(),
                    digital_variables: Vec::new(),
                    statements,
                    span,
                }),
                span,
                None,
            );
        }
    }

    fn analyze_digital_process(
        &mut self,
        process: &DigitalProcess,
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
    ) -> AnalyzedDigitalProcess {
        self.check_specialized_process(process);
        // IEEE 1364-2005 section 9.9.2: an `always` process restarts the
        // instant it finishes. One with no timing control anywhere in its body
        // never yields, so simulation time cannot advance past it.
        // A task enable counts when the task's body suspends.
        if process.kind == DigitalProcessKind::Always
            && !self.digital_statement_suspends(&process.body)
        {
            let detail = "`always` process has no timing control, so it never suspends and \
                          simulation time cannot advance; add an event control such as \
                          `@(posedge clk)` or a delay"
                .to_owned();
            self.record_error_at(
                // Icarus rejects this statically. In the ordinary dialect
                // nontermination remains a simulator admission constraint.
                if self.icarus_extensions {
                    SemanticErrorKind::InvalidExpression(detail)
                } else {
                    SemanticErrorKind::UnsupportedFeature(detail)
                },
                process.span,
            );
        }

        let (sensitivity, implicit_sensitivity) = match process.event_control() {
            Some(control) => match &control.sensitivity {
                Sensitivity::Implicit => (None, true),
                Sensitivity::Explicit(terms) => {
                    (self.resolve_sensitivity(terms, signals, index), false)
                }
            },
            None => (None, false),
        };

        self.digital_scopes.clear();
        match &process.body {
            // A generic declaration may contain checks in a branch no
            // instance selects. Check and format only the specialized calls.
            _ if process.kind == DigitalProcessKind::Elaboration => {}
            // The process's own event control was resolved above, each bad
            // name in it reported there, so only the statement it guards is
            // left to check. Checking the control again reported every one of
            // them twice.
            DigitalStatement::Timing(timing)
                if matches!(timing.control, TimingControl::Event(_)) =>
            {
                if let TimingControl::Event(event) = &timing.control
                    && let Some(count) = &event.repeat
                {
                    self.check_digital_expression(count, signals, index);
                }
                if let Some(inner) = &timing.statement {
                    self.check_digital_statement(inner, signals, index);
                }
            }
            body => self.check_digital_statement(body, signals, index),
        }
        self.digital_scopes.clear();

        AnalyzedDigitalProcess {
            static_initializer: false,
            package_initializer: None,
            analog_local_inputs: HashMap::new(),
            id: process.id,
            kind: process.kind,
            sensitivity,
            implicit_sensitivity,
            body: process.body.clone(),
            generate_scope: process.generate_scope.clone(),
            span: process.span,
        }
    }

    fn resolve_sensitivity(
        &mut self,
        terms: &[EventTerm],
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
    ) -> Option<Vec<AnalyzedSensitivity>> {
        let mut resolved = Vec::new();
        let mut computed = false;
        for term in terms {
            if let Expression::Identifier(identifier) = &term.signal
                && matches!(identifier.name.as_str(), "initial_step" | "final_step")
                && !index.contains_key(&identifier.name)
            {
                // Two passes read a process's sensitivity; report it once.
                if !self.errors.iter().any(|error| error.span == term.span) {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "`{0}` is an analog event, which an always or initial block cannot \
                             wait for; write `@({0})` in the analog block",
                            identifier.name
                        )),
                        term.span,
                    );
                }
                continue;
            }
            if let Some(name) = self.check_event_element(&term.signal, signals, index) {
                if term.edge.is_some() {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "`{name}` is a named event, which has no edges"
                        )),
                        term.span,
                    );
                } else if matches!(term.signal, Expression::Identifier(_)) {
                    resolved.push(AnalyzedSensitivity {
                        edge: None,
                        signal: name.clone(),
                        span: term.span,
                    });
                } else {
                    computed = true;
                }
                continue;
            }
            self.check_digital_expression(&term.signal, signals, index);
            let Expression::Identifier(identifier) = &term.signal else {
                computed = true;
                continue;
            };
            let name = identifier.name.clone();
            // IEEE 1364-2005 section 9.7.2 classifies an edge from a scalar
            // transition, and table 5-2 does so over the four values a bit can
            // take; an edge on a vector is an edge on its least significant
            // bit. A `wreal` has no bits, so there is no transition to
            // classify and no defensible reading of `posedge` on one — a
            // threshold crossing would be an invented rule, and the value
            // change the standard *does* define is what a bare term already
            // asks for.
            let real_kind = match self.resolve_digital_name(&name, index) {
                Resolution::ProcessLocal(local) if local.kind == ProcessLocalKind::Real => {
                    Some("real")
                }
                Resolution::Digital(position) if signals[position].class.is_real() => {
                    Some(signals[position].class.keyword())
                }
                _ => None,
            };
            if let Some(keyword) = real_kind.filter(|_| term.edge.is_some()) {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!(
                        "`{}` on `{name}`, which is a `{keyword}`; IEEE 1364-2005 section 9.7.2 \
                         classifies an edge from a bit transition and real storage has no bits, so \
                         write `@({name})` for the value-change event Verilog-AMS LRM 2.4 \
                         section 3.7 gives one",
                        match term.edge {
                            Some(EdgeKind::Posedge) => "posedge",
                            _ => "negedge",
                        }
                    )),
                    term.span,
                );
                continue;
            }
            resolved.push(AnalyzedSensitivity {
                edge: term.edge,
                signal: name,
                span: term.span,
            });
        }
        if computed { None } else { Some(resolved) }
    }

    // ------------------------------------------------------------------
    // Statements
    // ------------------------------------------------------------------

    pub(super) fn check_digital_statement(
        &mut self,
        statement: &DigitalStatement,
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
    ) {
        match statement {
            DigitalStatement::TaskEnable(enable) => self.check_task_enable(enable, signals, index),
            DigitalStatement::Disable(disable) => self.check_disable(disable),
            DigitalStatement::EventTrigger(trigger) => {
                self.check_event_trigger(trigger, signals, index)
            }
            DigitalStatement::Wait(wait) => {
                self.check_digital_expression(&wait.condition, signals, index);
                if let Some(inner) = &wait.statement {
                    self.check_digital_statement(inner, signals, index);
                }
            }
            DigitalStatement::Block(block) | DigitalStatement::Fork(block) => {
                let sv = self.module_language == SourceLanguage::SystemVerilog;
                let scope = self.collect_process_locals(block, sv.then_some((signals, index)));
                self.digital_scopes.push(scope);
                if !sv {
                    // The Verilog-AMS extension sees the entire block.
                    for init in block
                        .variables
                        .iter()
                        .flat_map(|d| &d.items)
                        .filter_map(|item| item.init.as_ref())
                        .chain(
                            block
                                .digital_variables
                                .iter()
                                .flat_map(|d| &d.items)
                                .filter_map(|item| item.init.as_ref()),
                        )
                    {
                        self.check_digital_expression(init, signals, index);
                    }
                }
                for inner in &block.statements {
                    self.check_digital_statement(inner, signals, index);
                }
                self.digital_scopes.pop();
            }
            DigitalStatement::BlockingAssign(assign)
            | DigitalStatement::NonblockingAssign(assign) => {
                self.check_digital_assignment(assign, signals, index);
            }
            DigitalStatement::Conditional(conditional) => {
                self.check_digital_expression(&conditional.condition, signals, index);
                self.check_digital_statement(&conditional.then_branch, signals, index);
                if let Some(branch) = &conditional.else_branch {
                    self.check_digital_statement(branch, signals, index);
                }
            }
            DigitalStatement::Case(case) => {
                self.check_digital_expression(&case.selector, signals, index);
                for item in &case.items {
                    for label in &item.labels {
                        self.check_digital_expression(label, signals, index);
                    }
                    self.check_digital_statement(&item.statement, signals, index);
                }
                if let Some(default) = &case.default {
                    self.check_digital_statement(default, signals, index);
                }
            }
            DigitalStatement::For(statement) => {
                for assignment in statement.init.iter().chain(&*statement.update) {
                    self.check_digital_assignment(assignment, signals, index);
                }
                self.check_digital_expression(&statement.condition, signals, index);
                if matches!(
                    statement.kind,
                    DigitalForKind::Foreach { .. } | DigitalForKind::ForeachInner
                ) && let Some(DigitalAssign {
                    target: DigitalLValue::Identifier { name, .. },
                    ..
                }) = statement.init.first()
                    && let Some(local) = self
                        .digital_scopes
                        .last_mut()
                        .and_then(|scope| scope.iter_mut().find(|local| local.name == *name))
                {
                    local.read_only = Some(ReadOnlyLocal::ForeachIndex);
                }
                self.check_digital_statement(&statement.body, signals, index);
            }
            DigitalStatement::While(statement) => {
                self.check_digital_expression(&statement.condition, signals, index);
                self.check_digital_statement(&statement.body, signals, index);
            }
            DigitalStatement::Repeat(statement) => {
                self.check_digital_expression(&statement.count, signals, index);
                self.check_digital_statement(&statement.body, signals, index);
            }
            DigitalStatement::Forever(statement) => {
                self.check_digital_statement(&statement.body, signals, index);
            }
            DigitalStatement::Timing(timing) => {
                self.check_timing_control(&timing.control, signals, index);
                if let Some(inner) = &timing.statement {
                    self.check_digital_statement(inner, signals, index);
                }
            }
            DigitalStatement::SystemTask(task) => {
                self.digital_has_sdf |= task.name == "$sdf_annotate";
                self.check_system_call(task, true, signals, index);
            }
            DigitalStatement::ProceduralContinuous(statement) => {
                match statement.kind {
                    // Section 9.3.1: a variable or a concatenation of them.
                    ProceduralContinuousKind::Assign | ProceduralContinuousKind::Deassign => {
                        self.check_digital_lvalue(&statement.target, signals, index, true)
                    }
                    // Section 9.3.2: a variable or a net, and a constant
                    // select of a net; the lowering resolves which.
                    ProceduralContinuousKind::Force | ProceduralContinuousKind::Release => {
                        for (name, span) in statement.target.written_names() {
                            if self.is_modport_input(name, span)
                                || self.check_read_only_write(name, span, signals, index)
                            {
                                continue;
                            }
                            if matches!(
                                self.resolve_digital_name(name, index),
                                Resolution::Undeclared
                            ) {
                                self.record_error_at(
                                    SemanticErrorKind::UndeclaredSymbol { name: name.clone() },
                                    span,
                                );
                            }
                        }
                    }
                }
                if let Some(value) = &statement.value {
                    self.check_digital_expression(value, signals, index);
                }
            }
            DigitalStatement::Jump(crate::ast::DigitalJump::Return(Some(value)), _) => {
                self.check_digital_expression(value, signals, index);
                if let Some((name, enums)) = &self.routine_enums
                    && let Some(expected) = enums.result
                    && let Some(span) = self.enum_mismatch(expected, value)
                {
                    self.errors.push(SvTypes::assignment_error(
                        self.enum_diagnostic_name(name),
                        span,
                    ));
                }
            }
            DigitalStatement::Jump(..) | DigitalStatement::Null(_) => {}
        }
    }

    /// Resolve the declarations of one `begin`/`end` block into a scope.
    ///
    /// VAMS-2023 section 6.8 gives each named block its own scope. A name
    /// shadows outer local and module declarations; only a second declaration
    /// in the same scope is a collision.
    pub(super) fn collect_process_locals(
        &mut self,
        block: &DigitalBlock,
        check: Option<(&[AnalyzedDigitalSignal], &HashMap<SmolStr, usize>)>,
    ) -> Vec<AnalyzedProcessLocal> {
        let check_initializer = |this: &mut Self, init: &Option<Expression>| {
            if let (Some((signals, index)), Some(init)) = (check, init) {
                this.check_digital_expression(init, signals, index);
            }
        };
        self.digital_scopes.push(Vec::new());
        for declaration in
            block.local_declarations(self.module_language == SourceLanguage::SystemVerilog)
        {
            match declaration {
                BlockDeclaration::Numeric(declaration) => {
                    let kind = match declaration.var_type {
                        VarType::Real => ProcessLocalKind::Real,
                        VarType::Integer => ProcessLocalKind::Integer,
                        VarType::String => ProcessLocalKind::String,
                    };
                    for item in &declaration.items {
                        self.push_process_local(
                            &item.name,
                            item.span,
                            &item.dimensions,
                            kind,
                            None,
                            None,
                        );
                        check_initializer(self, &item.init);
                    }
                }
                BlockDeclaration::Packed(declaration) => {
                    let outer = (self.module_language == SourceLanguage::SystemVerilog
                        && declaration.inherited_bounds())
                    .then(|| std::mem::take(&mut self.digital_scopes));
                    let range = self.resolve_vector_range(declaration.range.as_ref(), "reg");
                    if let Some(scopes) = outer {
                        self.digital_scopes = scopes;
                    }
                    let kind = if declaration.kind == DigitalVariableKind::Event {
                        ProcessLocalKind::Event
                    } else {
                        ProcessLocalKind::Reg
                    };
                    for item in &declaration.items {
                        self.push_process_local(
                            &item.name,
                            item.span,
                            &item.dimensions,
                            kind,
                            range,
                            declaration.const_lifetime.map(|_| ReadOnlyLocal::Const),
                        );
                        check_initializer(self, &item.init);
                    }
                }
            }
        }
        self.digital_scopes.pop().expect("block scope")
    }

    fn push_process_local(
        &mut self,
        name: &SmolStr,
        span: Span,
        axes: &[ArrayDimension],
        kind: ProcessLocalKind,
        range: Option<VectorBounds>,
        read_only: Option<ReadOnlyLocal>,
    ) {
        let (unpacked, dimensions) = self.resolve_unpacked_range(axes, name);
        if !axes.is_empty() && unpacked.is_none() {
            return;
        }
        let scope = self.digital_scopes.last_mut().expect("block scope");
        if let Some(existing) = scope.iter().find(|entry| entry.name == *name) {
            let first_defined = existing.span;
            self.record_error_at(
                SemanticErrorKind::DuplicateSymbol {
                    name: name.clone(),
                    first_defined,
                },
                span,
            );
            return;
        }
        let width = match kind {
            ProcessLocalKind::Integer => 32,
            ProcessLocalKind::Real | ProcessLocalKind::String => 0,
            ProcessLocalKind::Reg | ProcessLocalKind::Event => range.map_or(1, VectorBounds::width),
        };
        scope.push(AnalyzedProcessLocal {
            read_only,
            dynamic_array: false,
            unpacked,
            dimensions,
            name: name.clone(),
            kind,
            range,
            width,
            span,
        });
    }

    fn check_timing_control(
        &mut self,
        control: &TimingControl,
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
    ) {
        match control {
            TimingControl::Delay(delay) => {
                self.check_digital_expression(&delay.value, signals, index);
            }
            TimingControl::Event(event) => {
                if let Some(count) = &event.repeat {
                    self.check_digital_expression(count, signals, index);
                }
                match &event.sensitivity {
                    Sensitivity::Implicit => {}
                    Sensitivity::Explicit(terms) => {
                        self.resolve_sensitivity(terms, signals, index);
                    }
                }
            }
        }
    }

    /// Only scope zero can contain the formal, result or routine-local
    /// binding. A nested local with the same name hides that binding.
    fn enum_binding(&self, name: &SmolStr, literal: bool) -> Option<EnumOrigin> {
        if self.sv_types.is_none() && self.routine_enums.is_none() {
            return None;
        }
        if let Some(scope) = self
            .digital_scopes
            .iter()
            .rposition(|scope| scope.iter().any(|local| &local.name == name))
        {
            let (routine, enums) = self.routine_enums.as_ref()?;
            return if scope != 0 {
                None
            } else if name == routine {
                enums.result.map(Into::into)
            } else {
                enums.variables.get(name).copied().map(Into::into)
            };
        }
        let types = self.sv_types.as_deref()?;
        if literal && let Some(origin) = types.enumerators.get(name) {
            return Some((*origin).into());
        }
        types
            .object_enum(name)
            .map(Into::into)
            .or_else(|| types.foreign_enums.get(name).map(|(origin, _)| *origin))
    }

    pub(super) fn enum_diagnostic_name<'a>(&'a self, name: &'a str) -> &'a str {
        self.sv_types
            .as_ref()
            .and_then(|types| types.foreign_enums.get(name))
            .map_or(name, |(_, display)| display.as_str())
    }

    fn enum_field(&self, site: Span, object: &SmolStr) -> Option<(&SmolStr, Span)> {
        if let Some((_, enums)) = &self.routine_enums
            && let Some((name, origin)) = enums.fields.get(&site)
        {
            return Some((name, *origin));
        }
        let fields = self.sv_types.as_deref()?.enum_fields.as_deref()?;
        let alias = fields.references.get(&(site, object.clone()))?;
        let (name, origin) = fields.aliases.get(alias)?;
        Some((name, *origin))
    }

    pub(super) fn enum_target<'a>(
        &'a self,
        target: &'a DigitalLValue,
    ) -> Option<(&'a SmolStr, EnumOrigin)> {
        let object = match target {
            DigitalLValue::Identifier { name, .. }
            | DigitalLValue::BitSelect { name, .. }
            | DigitalLValue::PartSelect { name, .. } => name,
            DigitalLValue::ArraySelect(s) => &s.name,
            DigitalLValue::IndexedPartSelect(s) => &s.name,
            DigitalLValue::Concat { .. } => return None,
        };
        if let Some((name, span)) = self.enum_field(target.span(), object) {
            return Some((name, span.into()));
        }
        let name = match target {
            DigitalLValue::Identifier { name, .. } => name,
            _ => self.sv_types.as_deref()?.enum_target(target)?,
        };
        self.enum_binding(name, false).map(|origin| (name, origin))
    }

    fn enum_value_origin(&self, value: &Expression) -> Option<EnumOrigin> {
        let storage = match value {
            Expression::Digital(DigitalExpr::IntegralCast(cast))
                if cast.target.is_storage_view() =>
            {
                &*cast.operand
            }
            _ => value,
        };
        let object = match storage {
            Expression::Identifier(id) => Some(&id.name),
            Expression::ArrayAccess(access) => Some(&access.array),
            Expression::Digital(expr) => expr.base_name(),
            _ => None,
        };
        if let Some(object) = object
            && let Some((_, origin)) = self.enum_field(storage.span(), object)
        {
            return Some(origin.into());
        }
        match value {
            Expression::Identifier(id) => self.enum_binding(&id.name, true),
            Expression::Call(call) => self
                .digital_routines
                .get(&call.name)?
                .result_enum
                .map(Into::into),
            Expression::ArrayAccess(a) if a.packed.is_none() => {
                let types = self.sv_types.as_deref()?;
                (types.enum_ranks.get(&a.array) == Some(&1))
                    .then(|| self.enum_binding(&a.array, false))
                    .flatten()
            }
            Expression::Digital(DigitalExpr::ArraySelect(s)) => {
                let types = self.sv_types.as_deref()?;
                types
                    .enum_element(s)
                    .then(|| self.enum_binding(&s.name, false))
                    .flatten()
            }
            Expression::Digital(DigitalExpr::IntegralCast(cast)) => {
                let types = self.sv_types.as_deref()?;
                let id = cast.type_name(Some(types))?;
                types
                    .aliases
                    .get(&id.name)?
                    .enumeration
                    .as_ref()
                    .map(|e| e.span.into())
            }
            _ => None,
        }
    }

    pub(super) fn enum_mismatch(
        &self,
        expected: impl Into<EnumOrigin>,
        value: &Expression,
    ) -> Option<Span> {
        let expected = expected.into();
        let mut alternatives = Vec::new();
        let mut expr = value;
        loop {
            if let Expression::Conditional(c) = expr {
                alternatives.push(&*c.else_expr);
                expr = &c.then_expr;
            } else if self.enum_value_origin(expr) != Some(expected) {
                return Some(expr.span());
            } else {
                expr = alternatives.pop()?;
            }
        }
    }

    pub(super) fn check_enum_value(
        &mut self,
        name: &str,
        expected: impl Into<EnumOrigin>,
        value: &Expression,
    ) {
        if let Some(span) = self.enum_mismatch(expected, value) {
            self.errors.push(SvTypes::assignment_error(
                self.enum_diagnostic_name(name),
                span,
            ));
        }
    }

    // IEEE 1800 section 7.6 requires equivalent element types for
    // unpacked array copies, in either direction. A single enum element
    // may still be read as an integer. Check before splitting the driver
    // into one connection per word, even when no type queries are present.
    fn check_named_enum_assignment(&mut self, name: &SmolStr, value: &Expression) {
        let expected = self.enum_binding(name, false);
        let Some(types) = self
            .sv_types
            .as_deref()
            .filter(|t| !t.enum_ranks.is_empty())
        else {
            if let Some(origin) = expected {
                self.check_enum_value(name, origin, value);
            }
            return;
        };
        let array = expected.zip(types.enum_ranks.get(name).copied());
        let mut pending = Vec::new();
        let mut expr = value;
        loop {
            match (expr, array) {
                (Expression::Conditional(c), _) => {
                    pending.push(&*c.else_expr);
                    expr = &c.then_expr;
                    continue;
                }
                (Expression::ArrayLiteral(literal), Some((origin, rank))) => {
                    if let Some(span) = self.enum_pattern_mismatch(origin, rank, &literal.elements)
                    {
                        self.errors.push(SvTypes::assignment_error(
                            self.enum_diagnostic_name(name),
                            span,
                        ));
                        return;
                    }
                }
                (Expression::Identifier(id), _)
                    if (array.is_some() || types.enum_ranks.contains_key(&id.name))
                        && self.enum_binding(&id.name, false) != expected =>
                {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "array copy from `{}` to `{}` requires equivalent enum element types",
                            self.enum_diagnostic_name(&id.name),
                            self.enum_diagnostic_name(name)
                        )),
                        id.span,
                    );
                    return;
                }
                _ if expected.is_some() && self.enum_value_origin(expr) != expected => {
                    self.errors.push(SvTypes::assignment_error(
                        self.enum_diagnostic_name(name),
                        expr.span(),
                    ));
                    return;
                }
                _ => {}
            }
            let Some(next) = pending.pop() else { break };
            expr = next;
        }
    }

    // Check each written expression once. Replication changes the number
    // of elements, never their types or the remaining unpacked rank.
    fn enum_pattern_mismatch(
        &self,
        origin: EnumOrigin,
        rank: usize,
        elements: &[ArrayLiteralElement],
    ) -> Option<Span> {
        elements.iter().find_map(|item| match item {
            ArrayLiteralElement::Replication(rep) => {
                self.enum_pattern_mismatch(origin, rank, &rep.elements)
            }
            ArrayLiteralElement::Value(Expression::ArrayLiteral(row)) if rank > 1 => {
                self.enum_pattern_mismatch(origin, rank - 1, &row.elements)
            }
            ArrayLiteralElement::Value(expr) => self.enum_mismatch(origin, expr),
        })
    }

    fn check_enum_assignment(&mut self, target: &DigitalLValue, value: &Expression) {
        if let DigitalLValue::Identifier { name, span } = target
            && self.enum_field(*span, name).is_none()
        {
            self.check_named_enum_assignment(name, value);
        } else if let Some((name, expected)) = self.enum_target(target)
            && let Some(span) = self.enum_mismatch(expected, value)
        {
            self.errors.push(SvTypes::assignment_error(
                self.enum_diagnostic_name(name),
                span,
            ));
        }
    }

    fn check_digital_assignment(
        &mut self,
        assign: &DigitalAssign,
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
    ) {
        self.check_digital_lvalue(&assign.target, signals, index, true);
        self.check_enum_assignment(&assign.target, &assign.value);
        if let Some(timing) = &assign.timing {
            self.check_timing_control(timing, signals, index);
        }
        self.check_digital_expression(&assign.value, signals, index);
    }

    /// Validate an assignment target.
    ///
    /// `procedural` selects the IEEE 1364-2005 section 6.2 rule that applies:
    /// a procedural assignment drives a variable, a continuous assignment
    /// drives a net.
    pub(super) fn check_digital_lvalue(
        &mut self,
        target: &DigitalLValue,
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
        procedural: bool,
    ) {
        match target {
            DigitalLValue::ArraySelect(select) => {
                self.check_assignable(&select.name, select.span, signals, index, procedural);
                self.check_array_packed_select(select, signals, index);
                for child in select.children() {
                    self.check_digital_expression(child, signals, index);
                }
            }
            DigitalLValue::Concat { elements, .. } => {
                for element in elements {
                    self.check_digital_lvalue(element, signals, index, procedural);
                }
            }
            DigitalLValue::Identifier { name, span } => {
                self.check_assignable(name, *span, signals, index, procedural);
                let unpacked = match self.resolve_digital_name(name, index) {
                    Resolution::Digital(position) => signals[position].unpacked.is_some(),
                    Resolution::ProcessLocal(local) => local.unpacked.is_some(),
                    _ => false,
                };
                if unpacked && !procedural {
                    self.record_error_at(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "A continuous assignment to the whole array `{name}` is not supported; \
                         assign each element."
                        )),
                        *span,
                    );
                }
            }
            DigitalLValue::BitSelect {
                name,
                index: bit,
                span,
            } => {
                if self.check_assignable(name, *span, signals, index, procedural) {
                    let bound = if procedural {
                        SelectBound::RuntimeBit
                    } else {
                        SelectBound::FixedBit
                    };
                    self.check_bit_index(name, bit, signals, index, bound);
                }
                self.check_digital_expression(bit, signals, index);
            }
            DigitalLValue::PartSelect {
                name,
                msb,
                lsb,
                span,
            } => {
                if self.check_assignable(name, *span, signals, index, procedural) {
                    let high = self.check_bit_index(name, msb, signals, index, SelectBound::Part);
                    let low = self.check_bit_index(name, lsb, signals, index, SelectBound::Part);
                    self.check_part_select_direction(name, *span, high, low);
                }
                self.check_digital_expression(msb, signals, index);
                self.check_digital_expression(lsb, signals, index);
            }
            DigitalLValue::IndexedPartSelect(select) => {
                if self.check_assignable(&select.name, select.span, signals, index, procedural) {
                    self.check_indexed_part_select(select, signals, index, procedural);
                }
                for child in select.children() {
                    self.check_digital_expression(child, signals, index);
                }
            }
        }
    }

    /// IEEE 1364-2005 section 5.2.1: an indexed part-select names `width`
    /// bits of a vector, or of an array element after all its unpacked
    /// coordinates, and its width is a positive constant expression.
    ///
    /// The base may vary at run time except in a continuous assignment's
    /// target, whose net_lvalue takes a constant range expression (section
    /// A.8.5).
    fn check_indexed_part_select(
        &mut self,
        select: &IndexedPartSelectExpr,
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
        runtime_base: bool,
    ) {
        let name = &select.name;
        let rank = self.unpacked_rank(name, signals, index);
        if select.indices.len() != rank {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "indexed part-select of `{name}` follows {} unpacked indices, but `{name}` \
                     has {rank}; IEEE 1364-2005 section 5.2.1 selects bits of a vector or of \
                     one array element",
                    select.indices.len()
                )),
                select.span,
            );
            return;
        }
        if rank == 0 {
            self.check_bit_index(name, &select.base, signals, index, SelectBound::RuntimeBit);
        } else {
            let mut coordinates = select.indices.iter().cloned();
            let first = coordinates.next().expect("rank is positive");
            self.check_array_packed_select(
                &ArraySelectExpr {
                    name: name.clone(),
                    index: Box::new(first),
                    additional_indices: coordinates.collect(),
                    select: PackedSelect::Bit(select.base.clone()),
                    span: select.span,
                },
                signals,
                index,
            );
        }
        let width = self
            .digital_selector_value(&select.width, index)
            .and_then(|value| value.as_exact_i64());
        if !width.is_some_and(|width| width > 0 && width <= i64::from(MAX_DIGITAL_VECTOR_WIDTH)) {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "the width of an indexed part-select of `{name}` must be a positive constant \
                     expression; IEEE 1364-2005 section 5.2.1"
                )),
                select.width.span(),
            );
        }
        if !runtime_base
            && self.digital_selector_value(&select.base, index).is_none()
            && !self.unknown_selector(&select.base)
        {
            self.refuse_run_time_select_bound(name, &select.base, SelectBound::FixedBit);
        }
    }

    fn unknown_selector(&self, expression: &Expression) -> bool {
        (self.icarus_extensions
            || crate::canonical_ir::digital_lower::packed_axis_selector(expression))
            && crate::canonical_ir::digital_lower::unknown_selector(
                expression,
                &self.digital_selector_constants,
                self.current_time_scale,
                &self.digital_scopes,
            )
    }

    fn digital_selector_value(
        &self,
        expression: &Expression,
        index: &HashMap<SmolStr, usize>,
    ) -> Option<ConstantValue> {
        let mut runtime_name = false;
        crate::ast::visit_expression_while(expression, &mut |expression| {
            // The object is not read. The selector evaluator checks any
            // separate dimension argument as a value expression.
            if self.module_language == SourceLanguage::SystemVerilog
                && matches!(expression, Expression::SystemFunction(call) if call.is_object_query())
            {
                return false;
            }
            let name = match expression {
                Expression::Identifier(identifier) => Some(&identifier.name),
                Expression::ArrayAccess(access) => Some(&access.array),
                Expression::Digital(digital) => digital.base_name(),
                _ => None,
            };
            if let Some(name) = name
                && matches!(
                    self.resolve_digital_name(name, index),
                    Resolution::ProcessLocal(_)
                        | Resolution::Digital(_)
                        | Resolution::Analog(SymbolKind::Variable)
                )
            {
                runtime_name = true;
            }
            true
        });
        if runtime_name {
            return None;
        }
        use crate::numeric_literal::NumericLiteralValue::{Integer, Real};
        self.local_selector(expression).map(|value| match value {
            Integer(value) => ConstantValue::Integer(value),
            Real(value) => ConstantValue::Real(value),
        })
    }

    /// IEEE 1364-2005 §§4.9, 9.7.3. A named event can have unpacked
    /// dimensions, but cannot be sliced or used as an integral value.
    pub(super) fn check_event_element<'e>(
        &mut self,
        expr: &'e Expression,
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
    ) -> Option<&'e SmolStr> {
        let name = match expr {
            Expression::Identifier(id) => &id.name,
            Expression::ArrayAccess(access) => &access.array,
            Expression::Digital(DigitalExpr::ArraySelect(access)) => &access.name,
            _ => return None,
        };
        if !self.names_digital_event(name, signals, index) {
            return None;
        }
        let rank = self.unpacked_rank(name, signals, index);
        let valid = match expr {
            Expression::Identifier(_) => rank == 0,
            Expression::ArrayAccess(access) if rank == 1 && access.packed.is_none() => {
                self.check_digital_expression(&access.index, signals, index);
                true
            }
            Expression::Digital(DigitalExpr::ArraySelect(access)) => {
                if let Some((coordinates, None)) = access.split(rank) {
                    for coordinate in coordinates {
                        self.check_digital_expression(coordinate, signals, index);
                    }
                    true
                } else {
                    false
                }
            }
            _ => false,
        };
        if !valid {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "Named event `{name}` requires {rank} unpacked indices and no packed selection"
                )),
                expr.span(),
            );
        }
        self.check_event_declared_before(name, expr.span(), signals, index);
        Some(name)
    }

    fn unpacked_rank(
        &self,
        name: &SmolStr,
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
    ) -> usize {
        match self.resolve_digital_name(name, index) {
            Resolution::ProcessLocal(local) if local.dynamic_array => 1,
            Resolution::ProcessLocal(local) => local.dimensions.len(),
            Resolution::Digital(position) => signals[position].dimensions.len(),
            Resolution::Analog(SymbolKind::Variable | SymbolKind::Parameter) => self
                .arrays
                .get(name)
                .map_or(0, |array| array.dimensions.len().max(1)),
            _ => 0,
        }
    }

    fn check_array_packed_select(
        &mut self,
        select: &ArraySelectExpr,
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
    ) {
        let rank = self.unpacked_rank(&select.name, signals, index);
        let Some((_, packed)) = select.split(rank) else {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "Array `{}` needs {rank} unpacked indices before any packed selection.",
                    select.name
                )),
                select.span,
            );
            return;
        };
        if packed.is_none() {
            return;
        }
        let range = match self.resolve_digital_name(&select.name, index) {
            Resolution::ProcessLocal(local)
                if (local.unpacked.is_some() || local.dynamic_array)
                    && local.kind.is_selectable() =>
            {
                let range = local.range.or_else(|| {
                    (local.kind == ProcessLocalKind::Integer).then_some(INTEGER_BOUNDS)
                });
                let Some(range) = range else {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "A packed selection of `{}` needs vector or integer elements; a scalar \
                             element has no bits to select.",
                            select.name
                        )),
                        select.span,
                    );
                    return;
                };
                range
            }
            Resolution::Digital(position)
                if signals[position].unpacked.is_some() && !signals[position].class.is_real() =>
            {
                let Some(range) = signals[position].range else {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "A packed selection of `{}` needs vector or integer elements; a scalar \
                             element has no bits to select.",
                            select.name
                        )),
                        select.span,
                    );
                    return;
                };
                range
            }
            Resolution::Analog(SymbolKind::Variable | SymbolKind::Parameter)
                if self.arrays.contains_key(&select.name)
                    && self.symbols.lookup(&select.name).is_some_and(|symbol| {
                        symbol.value_type == crate::types::ValueType::Integer
                    }) =>
            {
                INTEGER_BOUNDS
            }
            _ => {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!(
                        "A packed selection of `{}` needs an unpacked array of four-state or \
                         integer elements.",
                        select.name
                    )),
                    select.span,
                );
                return;
            }
        };
        if let PackedSelect::Part { msb, lsb } = &select.select {
            let high = self
                .digital_selector_value(msb, index)
                .and_then(|v| v.as_exact_i64());
            let low = self
                .digital_selector_value(lsb, index)
                .and_then(|v| v.as_exact_i64());
            let (Some(high), Some(low)) = (high, low) else {
                if (high.is_some() || self.unknown_selector(msb))
                    && (low.is_some() || self.unknown_selector(lsb))
                {
                    return;
                }
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(
                        "The bounds of a packed array part-select must be constants that fit a \
                         signed 64-bit integer."
                            .into(),
                    ),
                    select.span,
                );
                return;
            };
            let width = high.abs_diff(low).checked_add(1);
            if width.is_none_or(|width| width > u64::from(MAX_DIGITAL_VECTOR_WIDTH)) {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(
                        "The packed array part-select is wider than a vector can be.".into(),
                    ),
                    select.span,
                );
                return;
            }
            self.check_part_select_direction(
                &select.name,
                select.span,
                Some((range, high)),
                Some((range, low)),
            );
        }
    }

    fn is_modport_input(&mut self, name: &SmolStr, span: Span) -> bool {
        let Some(path) = self
            .modport_inputs
            .as_ref()
            .and_then(|inputs| inputs.get(name))
        else {
            return false;
        };
        self.record_error_at(
            SemanticErrorKind::InvalidContribution(format!("modport input `{path}` is read-only")),
            span,
        );
        true
    }

    fn check_read_only_write(
        &mut self,
        name: &SmolStr,
        span: Span,
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
    ) -> bool {
        let target = self.resolve_digital_name(name, index);
        self.reject_read_only(name, span, &target, signals)
    }

    fn reject_read_only(
        &mut self,
        name: &SmolStr,
        span: Span,
        target: &Resolution,
        signals: &[AnalyzedDigitalSignal],
    ) -> bool {
        let read_only = match target {
            Resolution::Digital(position) if signals[*position].is_const => {
                Some(ReadOnlyLocal::Const)
            }
            Resolution::ProcessLocal(local) => local.read_only,
            _ => None,
        };
        match read_only {
            Some(ReadOnlyLocal::ForeachIndex) => self.record_error_at(
                SemanticErrorKind::InvalidContribution(format!(
                    "foreach index `{name}` is read-only"
                )),
                span,
            ),
            Some(ReadOnlyLocal::Const) => self.reject_const_write(name, span),
            None => return false,
        }
        true
    }

    fn reject_const_write(&mut self, name: &SmolStr, span: Span) {
        self.record_error_at(
            SemanticErrorKind::InvalidContribution(format!("const variable `{name}` is read-only")),
            span,
        );
    }

    /// Whether `name` may be written here, recording the reason if not.
    fn check_assignable(
        &mut self,
        name: &SmolStr,
        span: Span,
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
        procedural: bool,
    ) -> bool {
        self.check_declared_before(name, span, signals, index);
        if self.is_modport_input(name, span) {
            return false;
        }
        let target = self.resolve_digital_name(name, index);
        if matches!(&target, Resolution::ProcessLocal(local) if local.kind == ProcessLocalKind::Event)
            || matches!(&target, Resolution::Digital(id) if signals[*id].class == DigitalSignalClass::Variable(DigitalVariableKind::Event))
        {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "`{name}` is a named event, which has no value to assign; trigger it with `->`"
                )),
                span,
            );
            return false;
        }
        if self.reject_read_only(name, span, &target, signals) {
            return false;
        }
        match target {
            // A process-local is a variable of the process, so a procedural
            // assignment writes it and a continuous one cannot reach it at all.
            Resolution::ProcessLocal(local) => {
                if !procedural {
                    self.record_error_at(
                        SemanticErrorKind::InvalidContribution(format!(
                            "cannot contribute to `{name}`, which is a process-local `{}`; a continuous `assign` \
                             drives a net declared in the module",
                            local.kind.keyword()
                        )),
                        span,
                    );
                    return false;
                }
                true
            }
            Resolution::Digital(position) => {
                let signal = &signals[position];
                if !self.input_variables.is_empty() && self.input_variables.contains(name) {
                    self.record_error_at(
                        SemanticErrorKind::InvalidContribution(format!(
                            "cannot write input variable `{name}` inside its module"
                        )),
                        span,
                    );
                    return false;
                }
                if procedural && !signal.class.is_variable() {
                    self.record_error_at(
                        SemanticErrorKind::InvalidContribution(format!(
                            "cannot contribute to `{name}`, which is a `{}`; IEEE 1364-2005 section 6.2 lets a \
                             procedural assignment write only a variable, so declare it \
                             `reg` or drive it with a continuous `assign`",
                            signal.class.keyword()
                        )),
                        span,
                    );
                    return false;
                }
                if !procedural
                    && signal.class.is_variable()
                    && !(self.module_language == SourceLanguage::SystemVerilog
                        && matches!(
                            signal.class,
                            DigitalSignalClass::Variable(
                                DigitalVariableKind::Integral(_)
                                    | DigitalVariableKind::Reg
                                    | DigitalVariableKind::Integer
                            )
                        ))
                {
                    self.record_error_at(
                        SemanticErrorKind::InvalidContribution(format!(
                            "cannot contribute to `{name}`, which is a `{}`; a continuous `assign` drives a net, \
                             so declare it `wire` or write it from an `always` process",
                            signal.class.keyword()
                        )),
                        span,
                    );
                    return false;
                }
                true
            }
            Resolution::Analog(kind) => {
                // An analog `integer`/`real` is a variable and may be written
                // procedurally; anything else is not an assignment target.
                let assignable = procedural && kind == SymbolKind::Variable;
                if !assignable {
                    self.record_error_at(
                        SemanticErrorKind::InvalidContribution(format!(
                            "cannot contribute to `{name}`, which is a {kind:?} of the continuous-domain module \
                             and is not a discrete-domain assignment target"
                        )),
                        span,
                    );
                }
                assignable
            }
            Resolution::Undeclared => {
                self.record_error_at(
                    SemanticErrorKind::UndeclaredSymbol { name: name.clone() },
                    span,
                );
                false
            }
        }
    }

    /// Resolve a constant select index against its declared range.
    ///
    /// Answers the range it checked against and the index it checked, so that
    /// a part select's two bounds do not have to be resolved a second time to
    /// ask which of them is the more significant. `None` whenever there is
    /// nothing to answer: a refusal was recorded, or the index is a run-time
    /// value the lowering takes as one.
    ///
    /// `bound` says which of those the position is allowed to be here, and a
    /// position that is not constant where it has to be is refused in this
    /// pass — see [`SelectBound`].
    fn check_bit_index(
        &mut self,
        name: &SmolStr,
        expression: &Expression,
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
        bound: SelectBound,
    ) -> Option<(VectorBounds, i64)> {
        let rank = self.unpacked_rank(name, signals, index);
        if rank > 1 {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "Array `{name}` needs {rank} unpacked indices here; part of an array is not a \
                 single value."
                )),
                expression.span(),
            );
            return None;
        }
        let unpacked = match self.resolve_digital_name(name, index) {
            // A resolution function's driver array has no declared bounds and
            // no bits: `drivers[i]` reads one driver's real value, which is
            // an array read like any other unpacked one.
            Resolution::ProcessLocal(local) => local.unpacked.is_some() || local.dynamic_array,
            Resolution::Digital(position) => signals[position].unpacked.is_some(),
            Resolution::Analog(SymbolKind::Variable | SymbolKind::Parameter) => {
                self.arrays.contains_key(name)
            }
            _ => false,
        };
        if unpacked {
            if matches!(bound, SelectBound::Part) {
                self.record_error_at(
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "A slice of the unpacked array `{name}` cannot be used as a value yet; \
                         read the elements one at a time."
                    )),
                    expression.span(),
                );
            }
            return None;
        }
        let range = match self.resolve_digital_name(name, index) {
            Resolution::Digital(position) if signals[position].class.is_real() => {
                // Verilog-AMS LRM 2.4 section 3.7 makes a `wreal` a real-valued
                // connection. It has no bit representation to index into, and
                // the standard's own answer to "the bits of a real" is the
                // explicit `$realtobits` of that same clause.
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!(
                        "`{name}` is a `{}`, which carries a real value and has no bits to \
                         select; Verilog-AMS LRM 2.4 section 3.7 converts one to bits with \
                         `$realtobits`",
                        signals[position].class.keyword()
                    )),
                    expression.span(),
                );
                return None;
            }
            Resolution::Digital(position) => signals[position].range,
            Resolution::ProcessLocal(local) => {
                if !local.kind.is_selectable() {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "`{name}` is a `{}` local to its process, which has no bits to select.",
                            local.kind.keyword()
                        )),
                        expression.span(),
                    );
                    return None;
                }
                // IEEE 1364-2005 section 3.9 numbers an `integer`'s bits
                // [31:0]; a `reg` uses the range it was declared with.
                local.range.or(match local.kind {
                    ProcessLocalKind::Integer => Some(INTEGER_BOUNDS),
                    _ => None,
                })
            }
            Resolution::Analog(SymbolKind::Variable) => {
                if !self
                    .symbols
                    .lookup(name)
                    .is_some_and(|symbol| symbol.value_type == crate::types::ValueType::Integer)
                {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "Analog variable `{name}` has no bits to select; a packed selection \
                             needs integer storage."
                        )),
                        expression.span(),
                    );
                    return None;
                }
                Some(INTEGER_BOUNDS)
            }
            Resolution::Analog(_) | Resolution::Undeclared => return None,
        };
        let Some(range) = range else {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "A packed selection of `{name}` needs a vector or an integer; a scalar has no \
                     bits to select."
                )),
                expression.span(),
            );
            return None;
        };
        // Numeric bit selectors share runtime conversion for constants and
        // variables, including rounded reals and X/Z or out-of-range values.
        if matches!(bound, SelectBound::RuntimeBit) {
            return None;
        }
        let Some(value) = self.digital_selector_value(expression, index) else {
            if !self.unknown_selector(expression) {
                self.refuse_run_time_select_bound(name, expression, bound);
            }
            return None;
        };
        let Some(selected) = value.as_exact_i64() else {
            self.record_error_at(
                SemanticErrorKind::TypeMismatch {
                    expected: "integer bit index in the signed 64-bit index range".to_string(),
                    found: value.as_f64().to_string(),
                    context: format!("select on `{name}`"),
                },
                expression.span(),
            );
            return None;
        };
        // Out-of-range vector parts retain their authored indices for clipped
        // execution. Direction and width are checked by the caller.
        Some((range, selected))
    }

    /// Diagnose runtime expressions in positions whose language grammar requires
    /// constants: continuous net targets and fixed-bound part selects.
    /// Variable bit reads and procedural bit writes admit runtime expressions.
    fn refuse_run_time_select_bound(
        &mut self,
        name: &SmolStr,
        expression: &Expression,
        bound: SelectBound,
    ) {
        let kind = match bound {
            SelectBound::RuntimeBit => return,
            SelectBound::FixedBit => SemanticErrorKind::InvalidExpression(format!(
                "a continuous bit driver of `{name}` requires a constant selector; \
                 Verilog-AMS 2023 section A.8.5 requires constant expressions \
                 in a continuous assignment's net target"
            )),
            SelectBound::Part => SemanticErrorKind::InvalidExpression(format!(
                "a part select of `{name}` must have constant bounds; IEEE 1364-2005 section \
                 5.2.1 makes both bounds of a part select constant expressions, because the \
                 width they name is the select's type"
            )),
        };
        self.record_error_at(kind, expression.span());
    }

    /// IEEE 1364-2005 section 5.2.1: a part select is written in the direction
    /// its vector was declared in.
    ///
    /// `bus[0:3]` of a `reg [7:0]` is not a request for four bits in reverse;
    /// it is not a part select at all. Refused rather than reinterpreted,
    /// because the reinterpretation — silently reading `bus[3:0]` — is a wrong
    /// answer to a question the standard does not let an author ask, and the
    /// author who wrote it meant something the declaration cannot provide.
    ///
    /// Compare the authored indices directly: offsets can be unrepresentable
    /// for an out-of-range selection, but declaration direction remains exact.
    fn check_part_select_direction(
        &mut self,
        name: &SmolStr,
        span: Span,
        msb: Option<(VectorBounds, i64)>,
        lsb: Option<(VectorBounds, i64)>,
    ) {
        let (Some((range, high)), Some((_, low))) = (msb, lsb) else {
            return;
        };
        if high
            .abs_diff(low)
            .checked_add(1)
            .is_none_or(|width| width > u64::from(MAX_DIGITAL_VECTOR_WIDTH))
        {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(
                    "The packed part-select is wider than a vector can be.".into(),
                ),
                span,
            );
            return;
        }
        if high == low || (high > low) == (range.msb >= range.lsb) {
            return;
        }
        self.record_error_at(
            SemanticErrorKind::InvalidExpression(format!(
                "part select `{name}[{high}:{low}]` runs against the direction `{name}` was \
                 declared in, `{}`; IEEE 1364-2005 section 5.2.1 makes the left index of a \
                 part select the more significant of the two, so this names `{name}[{low}:{high}]` \
                 or nothing",
                range.spelling()
            )),
            span,
        );
    }

    // ------------------------------------------------------------------
    // Continuous assignments
    // ------------------------------------------------------------------

    fn analyze_continuous_assign(
        &mut self,
        assignment: &ContinuousAssign,
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
    ) -> Option<AnalyzedContinuousAssign> {
        // Only a complete SV assignment can denote an unpacked value.
        // Concatenation leaves and primitives still need individual elements.
        if self.module_language == SourceLanguage::SystemVerilog
            && assignment.gate.is_none()
            && let DigitalLValue::Identifier { name, span } = &assignment.target
            && index
                .get(name)
                .is_some_and(|&id| signals[id].unpacked.is_some())
        {
            self.check_assignable(name, *span, signals, index, false);
            if assignment.delay.is_some() || assignment.strength.is_some() {
                self.record_error_at(
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "a continuous assignment to array `{name}` with delay or strength needs individual element drivers"
                    )),
                    assignment.span,
                );
            }
        } else {
            self.check_digital_lvalue(&assignment.target, signals, index, false);
        }
        // In Verilog the variable target itself is illegal, diagnosed by
        // check_digital_lvalue. Only SV admits a plain variable driver.
        if self.module_language == SourceLanguage::SystemVerilog
            && (assignment.delay.is_some()
                || assignment.strength.is_some()
                || assignment.gate.is_some())
        {
            for (name, span) in assignment.target.written_names() {
                if index
                    .get(name)
                    .is_some_and(|&id| signals[id].class.is_variable())
                {
                    self.record_error_at(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "continuous assignment to variable `{name}` cannot use a primitive, strength or delay"
                        )), span);
                }
            }
        }
        for value in assignment.delay.iter().flat_map(|delay| &delay.values) {
            self.check_digital_expression(value, signals, index);
        }
        self.check_enum_assignment(&assignment.target, &assignment.value);
        self.check_digital_expression(&assignment.value, signals, index);

        let (target, _) = *assignment.target.written_names().first()?;
        Some(AnalyzedContinuousAssign {
            target: target.clone(),
            assignment: assignment.clone(),
            span: assignment.span,
        })
    }

    // ------------------------------------------------------------------
    // Expressions
    // ------------------------------------------------------------------

    /// A connect module's driver access function (Verilog-AMS LRM 2.4
    /// sections 9.22 and 9.23): called from a connect module, on a scalar
    /// discrete port of it, with a driver index after the port unless it is
    /// `$driver_count`.
    fn check_driver_query(
        &mut self,
        function: &crate::ast::SystemFunction,
        query: crate::canonical_ir::DigitalDriverQuery,
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
    ) {
        let name = query.name();
        if !self.in_connect_module {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "`{name}` (Verilog-AMS LRM 2.4 section 9.22) reads the drivers of a connect \
                     module's port, and only a connect module can call it"
                )),
                function.span,
            );
            return;
        }
        let arity = if query.takes_index() { 2 } else { 1 };
        if function.args.len() != arity {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(if query.takes_index() {
                    format!("`{name}` takes a port of its connect module and a driver index")
                } else {
                    format!("`{name}` takes one port of its connect module")
                }),
                function.span,
            );
            return;
        }
        let scalar_port = match &function.args[0] {
            Expression::Identifier(port) => {
                self.symbols
                    .lookup(&port.name)
                    .is_some_and(|symbol| symbol.kind == SymbolKind::Port)
                    && index
                        .get(&port.name)
                        .and_then(|&slot| signals.get(slot))
                        .is_some_and(|signal| signal.width == 1 && !signal.class.is_real())
            }
            _ => false,
        };
        if !scalar_port {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "`{name}` must name a scalar discrete port of its connect module."
                )),
                function.args[0].span(),
            );
        }
        if let Some(driver) = function.args.get(1) {
            self.check_digital_expression(driver, signals, index);
        }
    }

    /// Resolve every identifier a discrete-domain expression reads, and refuse
    /// the continuous-domain forms that cannot appear in one.
    pub(super) fn check_digital_expression(
        &mut self,
        expression: &Expression,
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
    ) {
        match expression {
            Expression::Number(_) | Expression::StringLit(_) | Expression::NullArgument(_) => {}
            Expression::Identifier(identifier) => {
                if self.names_digital_event(&identifier.name, signals, index) {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "`{}` is a named event, which has no value to read; wait for it \
                             with `@{}` (IEEE 1364-2005 section 9.7.3)",
                            identifier.name, identifier.name
                        )),
                        identifier.span,
                    );
                } else if matches!(
                    self.resolve_digital_name(&identifier.name, index),
                    Resolution::Undeclared
                ) {
                    self.record_error_at(
                        SemanticErrorKind::UndeclaredSymbol {
                            name: identifier.name.clone(),
                        },
                        identifier.span,
                    );
                } else if let Some(refusal) = self.continuous_net_read(&identifier.name, index) {
                    self.record_error_at(refusal, identifier.span);
                } else {
                    self.check_declared_before(&identifier.name, identifier.span, signals, index);
                }
            }
            Expression::Digital(digital) => {
                if let DigitalExpr::IntegralCast(cast) = digital
                    && let Some(types) = self.sv_types.as_deref()
                    && let Some(ty) = cast.type_name(Some(types))
                {
                    let alias = &types.aliases[&ty.name];
                    // A packed assignment pattern uses a private field
                    // alias for context sizing. This generated conversion
                    // must not act as an explicit user-written enum cast.
                    if let Some(fields) = types.enum_fields.as_deref()
                        && let Some((field, origin)) = fields.aliases.get(&ty.name)
                        && let Some(span) = self.enum_mismatch(*origin, &cast.operand)
                    {
                        self.errors.push(SvTypes::assignment_error(field, span));
                    }
                    if !alias.unpacked.is_empty() {
                        self.record_error_at(
                            SemanticErrorKind::UnsupportedFeature(
                                "casts to unpacked array types are not supported".into(),
                            ),
                            ty.span,
                        );
                    }
                    self.check_digital_expression(&cast.operand, signals, index);
                    return;
                }
                if let DigitalExpr::ArraySelect(select) = digital {
                    if self.names_digital_event(&select.name, signals, index) {
                        self.record_error_at(
                            SemanticErrorKind::InvalidExpression(format!(
                                "`{}` is a named event, which has no value to read",
                                select.name
                            )),
                            select.span,
                        );
                        return;
                    }
                    self.check_array_packed_select(select, signals, index);
                }
                if let Some(name) = digital.base_name() {
                    if matches!(
                        self.resolve_digital_name(name, index),
                        Resolution::Undeclared
                    ) {
                        self.record_error_at(
                            SemanticErrorKind::UndeclaredSymbol { name: name.clone() },
                            digital.span(),
                        );
                    } else if let Some(refusal) = self.continuous_net_read(name, index) {
                        self.record_error_at(refusal, digital.span());
                    } else if let DigitalExpr::PartSelect(select) = digital {
                        let high = self.check_bit_index(
                            name,
                            &select.msb,
                            signals,
                            index,
                            SelectBound::Part,
                        );
                        let low = self.check_bit_index(
                            name,
                            &select.lsb,
                            signals,
                            index,
                            SelectBound::Part,
                        );
                        self.check_part_select_direction(name, select.span, high, low);
                    } else if let DigitalExpr::IndexedPartSelect(select) = digital {
                        self.check_indexed_part_select(select, signals, index, true);
                    }
                }
                for child in digital.children() {
                    self.check_digital_expression(child, signals, index);
                }
            }
            Expression::ArrayAccess(access) => {
                if self.names_digital_event(&access.array, signals, index) {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "`{}` is a named event, which has no value to read",
                            access.array
                        )),
                        access.span,
                    );
                    return;
                }
                if matches!(
                    self.resolve_digital_name(&access.array, index),
                    Resolution::Undeclared
                ) {
                    self.record_error_at(
                        SemanticErrorKind::UndeclaredSymbol {
                            name: access.array.clone(),
                        },
                        access.span,
                    );
                } else {
                    self.check_bit_index(
                        &access.array,
                        &access.index,
                        signals,
                        index,
                        SelectBound::RuntimeBit,
                    );
                }
                self.check_digital_expression(&access.index, signals, index);
            }
            Expression::Binary(binary) => {
                // A left-associative chain (`a + b + ... + z`) is a left-deep
                // tree, so walk its left spine in a loop and recurse only into
                // the right operands, left to right as before: a chain of
                // hundreds of operators must not take one frame per operator.
                let mut rights = vec![&*binary.right];
                let mut left = &*binary.left;
                while let Expression::Binary(inner) = left {
                    rights.push(&*inner.right);
                    left = &*inner.left;
                }
                self.check_digital_expression(left, signals, index);
                for right in rights.into_iter().rev() {
                    self.check_digital_expression(right, signals, index);
                }
            }
            Expression::Unary(unary) => {
                self.check_digital_expression(&unary.operand, signals, index);
            }
            Expression::Conditional(conditional) => {
                for operand in conditional.operands() {
                    self.check_digital_expression(operand, signals, index);
                }
            }
            Expression::ArrayLiteral(literal) => {
                self.check_concatenation_operands(literal, &|name| {
                    index
                        .get(name)
                        .is_some_and(|position| signals[*position].class.is_real())
                });
                for element in &literal.elements {
                    match element {
                        ArrayLiteralElement::Value(value) => {
                            self.check_digital_expression(value, signals, index);
                        }
                        ArrayLiteralElement::Replication(replication) => {
                            self.check_digital_expression(&replication.count, signals, index);
                            for inner in &replication.elements {
                                if let ArrayLiteralElement::Value(value) = inner {
                                    self.check_digital_expression(value, signals, index);
                                }
                            }
                        }
                    }
                }
            }
            // Verilog-AMS LRM 2.4 section 7.3.3: "All continuous nets can be
            // probed from a discrete context using access functions." This is
            // the one continuous-domain form that belongs in a process, and
            // `check_analog_probe` decides which of its spellings this
            // compiler can serve.
            Expression::BranchAccess(access) => self.check_analog_probe(access, index),
            // Continuous-domain-only forms. The parser accepts them because
            // one expression grammar serves both halves of the language; they
            // are meaningless in a process, so they stop here by name.
            Expression::AnalogOperator(operator) => {
                self.record_error_at(
                    SemanticErrorKind::InvalidAnalogOperator(
                        "an analog operator is evaluated on every Newton iteration and has no \
                         meaning in a discrete-domain expression"
                            .to_string(),
                    ),
                    operator.span(),
                );
            }
            Expression::NoiseSource(source) => {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(
                        "a noise source contributes to a small-signal analysis and has no \
                         meaning in a discrete-domain expression"
                            .to_string(),
                    ),
                    source.span(),
                );
            }
            Expression::Call(call) => {
                if let Some(access) = self.digital_access_call(call) {
                    self.check_analog_probe(&access, index);
                    return;
                }
                if self.check_function_call(call, signals, index) {
                    return;
                }
                if self.module_language == SourceLanguage::VerilogAms
                    && let Some(math) =
                        crate::canonical_ir::digital_value::DigitalMathFunction::from_ams_name(
                            &call.name,
                        )
                {
                    if call.args.len() != math.arity() {
                        self.record_error_at(
                            SemanticErrorKind::InvalidExpression(format!(
                                "`{}` takes {} argument(s), and was given {}",
                                call.name,
                                math.arity(),
                                call.args.len()
                            )),
                            call.span,
                        );
                    }
                    for argument in &call.args {
                        self.check_digital_expression(argument, signals, index);
                    }
                    return;
                }
                // An event's own call is the term of its control, not an
                // expression of the process, so one here is read as a value.
                let kind = if matches!(call.name.as_str(), "cross" | "above" | "timer") {
                    SemanticErrorKind::InvalidAnalogOperator(
                        super::analog_event_function_value_message(&call.name),
                    )
                } else {
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "A call to `{}` inside a discrete-domain expression is not supported yet; \
                         assign the call's value to a variable first.",
                        call.name
                    ))
                };
                self.record_error_at(kind, call.span);
                for argument in &call.args {
                    self.check_digital_expression(argument, signals, index);
                }
            }
            Expression::SystemFunction(function) if function.expression_step().is_some() => {
                if let [operand] = function.args.as_slice()
                    && let Some(target) = super::digital_routines::expression_as_lvalue(operand)
                    && !matches!(target, DigitalLValue::Concat { .. })
                {
                    self.check_digital_lvalue(&target, signals, index, true);
                    self.check_digital_expression(operand, signals, index);
                } else {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(
                            "an increment or decrement requires a variable or a select of one"
                                .into(),
                        ),
                        function.span,
                    );
                }
            }
            Expression::SystemFunction(function) => {
                if let Some(query) =
                    crate::canonical_ir::DigitalDriverQuery::from_name(&function.name)
                {
                    self.check_driver_query(function, query, signals, index);
                    return;
                }
                if let Some(section) = match function.name.as_str() {
                    "$driver_delay" => Some("9.23.1"),
                    "$driver_next_state" => Some("9.23.2"),
                    "$driver_next_strength" => Some("9.23.3"),
                    _ => None,
                } {
                    self.record_error_at(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "`{}` (Verilog-AMS LRM 2.4 section {section}) reads a driver's \
                             pending transaction, which RSpice does not expose to a connect \
                             module yet",
                            function.name
                        )),
                        function.span,
                    );
                    return;
                }
                if crate::canonical_ir::DigitalTimeQuery::from_name(&function.name).is_some() {
                    if !function.args.is_empty() {
                        self.record_error_at(
                            SemanticErrorKind::InvalidExpression(format!(
                                "{} takes no arguments.",
                                function.name
                            )),
                            function.span,
                        );
                    }
                    return;
                }
                let module_query = function.name.eq_ignore_ascii_case("$simparam")
                    && matches!(function.args.first(), Some(Expression::StringLit(name))
                        if self.current_time_scale.parameter_value(&name.value).ok().flatten().is_some());
                if module_query {
                    if !(1..=2).contains(&function.args.len()) {
                        self.record_error_at(
                            SemanticErrorKind::InvalidExpression(
                                "$simparam takes a query name and at most one numeric default."
                                    .into(),
                            ),
                            function.span,
                        );
                    }
                    for argument in function.args.iter().skip(1) {
                        self.check_digital_expression(argument, signals, index);
                    }
                    return;
                }
                if function.name == crate::analog_tasks::CDS_GET_ANALOG_VALUE {
                    self.check_cds_get_analog_value(function);
                    return;
                }
                // The two the standard leaves open. Verilog-AMS LRM 2.4 section
                // 3.7 names them as the *only* bridge between a real net and
                // bits — "connection to explicitly declared 64-bit wires can be
                // done via system tasks `$realtobits` and `$bitstoreal`" — and
                // every refusal of an implicit conversion in this compiler
                // points the author at them, so accepting them is what makes
                // that advice followable.
                if matches!(function.name.as_str(), "$realtobits" | "$bitstoreal") {
                    if function.args.len() != 1 {
                        self.record_error_at(
                            SemanticErrorKind::InvalidExpression(format!(
                                "`{}` takes exactly one argument, but was given {}.",
                                function.name,
                                function.args.len()
                            )),
                            function.span,
                        );
                    }
                    for argument in &function.args {
                        self.check_digital_expression(argument, signals, index);
                    }
                    return;
                }
                self.check_system_call(function, false, signals, index);
            }
        }
    }

    /// `$cds_get_analog_value(path [, index [, quantity]])`, Cadence's read of
    /// an analog value anywhere in the deck.
    ///
    /// Only the subset whose meaning is unambiguous is accepted: the path is a
    /// string literal, so the host can resolve it before the run; the index
    /// is 0 or absent; the quantity is `"pot"`, the node's potential and the
    /// default, or `"flow"`, the branch current of an element that owns one.
    /// Each refusal names the call.
    fn check_cds_get_analog_value(&mut self, call: &SystemFunction) {
        let name = crate::analog_tasks::CDS_GET_ANALOG_VALUE;
        let mut refuse = |detail: String| {
            self.record_error_at(
                SemanticErrorKind::UnsupportedFeature(format!("`{name}`: {detail}")),
                call.span,
            );
        };
        if !(1..=3).contains(&call.args.len()) {
            refuse(format!(
                "takes a path, an optional index and an optional quantity, and was given {} \
                 argument(s)",
                call.args.len()
            ));
            return;
        }
        match &call.args[0] {
            Expression::StringLit(path) if !path.value.trim().is_empty() => {}
            Expression::StringLit(_) => refuse("the path names nothing".into()),
            _ => refuse(
                "the path must be a string literal; a computed path cannot be resolved against \
                 the deck before the run"
                    .into(),
            ),
        }
        if let Some(index) = call.args.get(1)
            && !matches!(index, Expression::Number(number) if number.value == 0.0)
        {
            refuse("the index must be 0; only a scalar node or branch can be read".into());
        }
        if let Some(quantity) = call.args.get(2) {
            match quantity {
                Expression::StringLit(quantity)
                    if matches!(quantity.value.as_str(), "pot" | "flow") => {}
                Expression::StringLit(quantity) => refuse(format!(
                    "unknown quantity \"{}\"; it is \"pot\" for a node's potential or \"flow\" \
                     for an element's branch current",
                    quantity.value
                )),
                _ => refuse("the quantity must be the string literal \"pot\" or \"flow\"".into()),
            }
        }
    }

    fn check_format_input(
        &mut self,
        argument: &Expression,
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
    ) {
        if let Expression::SystemFunction(f) = argument
            && f.name == "$sformatf"
            && self.module_language == SourceLanguage::SystemVerilog
        {
            if !matches!(f.args.first(), Some(Expression::StringLit(_))) {
                self.record_error_at(
                    SemanticErrorKind::UnsupportedFeature(
                        "an output call's $sformatf requires a literal format string".into(),
                    ),
                    f.span,
                );
            }
            for arg in f.args.iter().skip(1) {
                self.check_format_input(arg, signals, index);
            }
        } else {
            self.check_digital_expression(argument, signals, index);
        }
    }

    /// Check a system task enable (`task`) or a system function call in an
    /// expression against design P2 section 1.3's subset.
    ///
    /// The pure functions (`$signed`, `$unsigned`, `$rtoi`, `$itor`,
    /// `$clog2` and the section 17.11.2 math) are operators; the rest are host
    /// calls registered in [`crate::canonical_ir::digital::DigitalSystemCallKind`].
    /// A name outside both is refused by name: user system tasks would need
    /// VPI/PLI, which RSpice does not load (plan D-G).
    fn check_system_call(
        &mut self,
        call: &SystemFunction,
        task: bool,
        signals: &[AnalyzedDigitalSignal],
        index: &HashMap<SmolStr, usize>,
    ) {
        use crate::canonical_ir::digital::{DigitalArgumentUse, DigitalSystemCallKind};
        let name = call.name.as_str();
        if let Some(arity) = call.digital_pure_arity() {
            if task {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!(
                        "`{name}` is a system function and returns a value; IEEE 1364-2005 \
                         section 17 does not let it be enabled as a task"
                    )),
                    call.span,
                );
            } else if call.args.len() != arity {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(format!(
                        "`{name}` takes {arity} argument(s), but was given {}.",
                        call.args.len()
                    )),
                    call.span,
                );
            }
            for (position, argument) in call.args.iter().enumerate() {
                // A fixed subarray is a valid type argument even where an
                // ordinary expression would require a single element.
                if position != 0 || !call.is_object_query() {
                    self.check_digital_expression(argument, signals, index);
                    continue;
                }
                if let Expression::Identifier(id) = argument
                    && self
                        .sv_types
                        .as_ref()
                        .is_some_and(|types| types.aliases.contains_key(&id.name))
                {
                    continue;
                }
                for (argument, object) in argument.query_terms() {
                    let rank = |name: &SmolStr| {
                        if call.name == crate::ast::PARAMETER_SUBARRAY
                            && let Some(parameter) = self
                                .digital_selector_constants
                                .parameter_array_types
                                .as_ref()
                                .and_then(|types| types.get(name))
                            && matches!(
                                self.resolve_digital_name(name, index),
                                Resolution::Analog(SymbolKind::Parameter)
                            )
                        {
                            return parameter.extents.len();
                        }
                        self.unpacked_rank(name, signals, index)
                    };
                    if object
                        && let Expression::Digital(node) = argument
                        && let Some((array, consumed, _)) = node.range_selection()
                        && consumed < rank(array)
                    {
                        // An unevaluated slice retains the selected dimension.
                        // Check its indices, but do not try to read an array as
                        // a scalar. The query resolves its shape after binding.
                        for coordinate in node.children() {
                            self.check_digital_expression(coordinate, signals, index);
                        }
                    } else if object
                        && let Expression::ArrayAccess(access) = argument
                        && rank(&access.array) > 1
                    {
                        self.check_digital_expression(&access.index, signals, index);
                    } else if object
                        && let Expression::Digital(DigitalExpr::ArraySelect(access)) = argument
                        && matches!(access.select, PackedSelect::Bit(_))
                        && rank(&access.name) > 2 + access.additional_indices.len()
                    {
                        for coordinate in access.children() {
                            self.check_digital_expression(coordinate, signals, index);
                        }
                    } else {
                        self.check_digital_expression(argument, signals, index);
                    }
                }
            }
            return;
        }
        let Some(kind) = DigitalSystemCallKind::from_name(name) else {
            let detail = if matches!(
                name,
                "$countdrivers"
                    | "$getpattern"
                    | "$save"
                    | "$restart"
                    | "$incsave"
                    | "$scope"
                    | "$showscopes"
                    | "$showvars"
                    | "$list"
                    | "$key"
                    | "$nokey"
                    | "$log"
                    | "$nolog"
                    | "$reset"
                    | "$reset_count"
                    | "$reset_value"
                    | "$input"
            ) {
                format!(
                    "`{name}` is an IEEE 1364-2005 annex C informative task, which RSpice does \
                     not implement (RSpice checkpoints replace `$save`/`$restart`)"
                )
            } else if name.starts_with("$dumpports") {
                format!(
                    "`{name}` is an extended value change dump task (IEEE 1364-2005 section \
                     18.3), which RSpice does not implement; `$dumpvars` writes a four-state \
                     value change dump"
                )
            } else if name.starts_with("$q_")
                || name.starts_with("$async$")
                || name.starts_with("$sync$")
            {
                format!(
                    "`{name}` is a stochastic-queue or PLA task (IEEE 1364-2005 sections 17.5 \
                     and 17.6), which RSpice does not implement"
                )
            } else {
                format!(
                    "`{name}` is not a system task or function of the supported Verilog subset \
                     (IEEE 1364-2005 section 17); a user-defined system task needs VPI/PLI, \
                     which RSpice does not load"
                )
            };
            self.record_error_at(SemanticErrorKind::UnsupportedFeature(detail), call.span);
            for argument in &call.args {
                self.check_digital_expression(argument, signals, index);
            }
            return;
        };
        if !task && !kind.is_function() {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "`{name}` is a system task and gives no value; write it as a statement of its \
                     own."
                )),
                call.span,
            );
        }
        let (minimum, maximum) = kind.arity();
        let count = call.args.len();
        if count < minimum || maximum.is_some_and(|maximum| count > maximum) {
            let expected = match maximum {
                Some(maximum) if maximum == minimum => format!("{minimum}"),
                Some(maximum) => format!("{minimum} to {maximum}"),
                None => format!("at least {minimum}"),
            };
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "`{name}` takes {expected} argument(s), but was given {count}."
                )),
                call.span,
            );
        }
        for (position, argument) in call.args.iter().enumerate() {
            match kind.argument_use(position) {
                DigitalArgumentUse::Input
                    if kind.format_start().is_some_and(|start| position >= start) =>
                {
                    self.check_format_input(argument, signals, index);
                }
                DigitalArgumentUse::Input => {
                    self.check_digital_expression(argument, signals, index)
                }
                DigitalArgumentUse::Reference => match argument {
                    Expression::Identifier(_) | Expression::NullArgument(_) => {}
                    Expression::ArrayAccess(_)
                    | Expression::Digital(crate::ast::DigitalExpr::ArraySelect(_))
                        if kind == DigitalSystemCallKind::Dumpvars =>
                    {
                        self.check_digital_expression(argument, signals, index);
                    }
                    other if kind == DigitalSystemCallKind::SdfAnnotate => self.record_error_at(
                        SemanticErrorKind::InvalidExpression(
                            "argument 2 of `$sdf_annotate` must name a module instance".into(),
                        ),
                        other.span(),
                    ),
                    other if kind == DigitalSystemCallKind::PrintTimeScale => self.record_error_at(
                        SemanticErrorKind::InvalidExpression(
                            "the argument of `$printtimescale` names a module (IEEE \
                                 1364-2005 section 17.4.2), not an expression"
                                .into(),
                        ),
                        other.span(),
                    ),
                    other => self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "argument {} of `{name}` names a module instance, block or signal, \
                             not an expression",
                            position + 1
                        )),
                        other.span(),
                    ),
                },
                DigitalArgumentUse::Output
                | DigitalArgumentUse::InOut
                | DigitalArgumentUse::ArrayOutput
                | DigitalArgumentUse::ArrayOrOutput => {
                    if let Some(target) = super::digital_walk::system_call_output_name(argument) {
                        self.check_read_only_write(target, argument.span(), signals, index);
                    } else {
                        self.record_error_at(
                            SemanticErrorKind::InvalidExpression(format!(
                                "argument {} of `{name}` is written by the call, so it must name \
                                 a variable",
                                position + 1
                            )),
                            argument.span(),
                        );
                    }
                    self.check_digital_expression(argument, signals, index);
                }
            }
        }
    }

    /// Decide whether a probe of a continuous net can be served from a
    /// discrete-domain expression.
    ///
    /// # What the standard allows
    ///
    /// Verilog-AMS LRM 2.4 section 7.3 opens the whole cross-domain question
    /// with one sentence: "Read operations of nets and variables in both
    /// domains are allowed from both contexts. Write operations of nets and
    /// variables are only allowed from the context of their domain." Section
    /// 7.3.3 spends the read half of that on probes — "All continuous nets can
    /// be probed from a discrete context using access functions. All probes
    /// which are legal in a continuous context of a module are also legal in
    /// the discrete context of a module" — and its own example is the sampler
    /// this exists for:
    ///
    /// ```verilog
    /// always @(posedge clk)
    ///     out = V(in);
    /// ```
    ///
    /// So a probe in a process is not an error to be reported; the read half
    /// of section 7.3 is the whole point of a mixed module. What is decided
    /// here is which *spellings* of it this compiler can answer, and each
    /// refusal names the reason rather than the clause, because the clause
    /// permits all of them.
    ///
    /// Resolve the same physical access role as the analog context. The
    /// subsequent branch pass supplies solver-owned currents for flow reads.
    fn check_analog_probe(&mut self, access: &BranchAccess, index: &HashMap<SmolStr, usize>) {
        let resolved = match self.resolve_vector_access(access) {
            Ok(resolved) => resolved,
            Err(error) => {
                self.record_error_at(
                    SemanticErrorKind::InvalidExpression(error.to_string()),
                    access.span(),
                );
                return;
            }
        };
        let access = &resolved;
        let names: Vec<&SmolStr> = match access {
            BranchAccess::Nodes { pos, neg, .. } => {
                std::iter::once(pos).chain(neg.iter()).collect()
            }
            BranchAccess::Branch { name, .. } => vec![name],
        };
        if let Some(name) = names.into_iter().find(|name| {
            self.digital_scopes
                .iter()
                .any(|scope| scope.iter().any(|local| &local.name == *name))
        }) {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "`{name}` is a variable local to a process, not a net or a branch, so an \
                     access function cannot read it; name a net or a branch"
                )),
                access.span(),
            );
            return;
        }
        match access {
            BranchAccess::Nodes {
                access: function,
                pos,
                neg,
                ..
            } => {
                if !(neg.is_none()
                    && self
                        .symbols
                        .lookup(pos)
                        .is_some_and(|s| s.kind == SymbolKind::Branch))
                {
                    for net in std::iter::once(pos).chain(neg.iter()) {
                        self.check_probe_net(function, net, access.span(), index);
                    }
                }
            }
            BranchAccess::Branch {
                access: function,
                name,
                ..
            } => {
                if !self
                    .symbols
                    .lookup(name)
                    .is_some_and(|s| s.kind == SymbolKind::Branch)
                {
                    self.check_probe_net(function, name, access.span(), index);
                }
            }
        }
        match self.resolve_branch_access_kind(access, access.span()) {
            Ok(kind) => {
                if let BranchAccess::Branch {
                    access: function,
                    name,
                    ..
                } = access
                    && !self
                        .symbols
                        .lookup(name)
                        .is_some_and(|s| s.kind == SymbolKind::Branch)
                    && (kind != AccessKind::Flow
                        || !self
                            .symbols
                            .lookup(name)
                            .is_some_and(|s| s.kind == SymbolKind::Port))
                {
                    self.record_error_at(
                        SemanticErrorKind::InvalidExpression(format!(
                            "`{function}(<{name}>)` must name a declared branch or a port \
                                 whose flow is probed."
                        )),
                        access.span(),
                    );
                }
            }
            Err(error) => self.record_error_at(
                SemanticErrorKind::InvalidExpression(error.to_string()),
                access.span(),
            ),
        }
    }

    fn digital_access_call(&self, call: &CallExpr) -> Option<BranchAccess> {
        self.physical_access_call(call)
    }

    /// Keep the resolved nature and named-branch identity in the process AST,
    /// before hierarchy and simultaneous-flow lowering inspect its reads.
    fn resolve_digital_accesses(&self, root: &mut Expression) {
        let mut pending = vec![root];
        while let Some(expression) = pending.pop() {
            if let Expression::Call(call) = expression
                && let Some(access) = self.digital_access_call(call)
            {
                *expression = Expression::BranchAccess(access);
            }
            if let Expression::BranchAccess(access) = expression {
                if let Ok(resolved) = self.resolve_vector_access(access) {
                    *access = resolved;
                }
                if let Ok(kind) = self.resolve_branch_access_kind(access, access.span()) {
                    let normalized = match access {
                        BranchAccess::Nodes {
                            access,
                            pos,
                            neg: None,
                            span,
                            ..
                        } if self
                            .symbols
                            .lookup(pos)
                            .is_some_and(|s| s.kind == SymbolKind::Branch) =>
                        {
                            BranchAccess::Branch {
                                access: access.clone(),
                                kind: Some(kind),
                                name: pos.clone(),
                                span: *span,
                                index: None,
                            }
                        }
                        _ => access.clone().with_kind(kind),
                    };
                    *access = normalized;
                }
            } else {
                super::flow_probes::for_child_mut(expression, &mut |child| pending.push(child));
            }
        }
    }

    /// Refuse one operand of a discrete-domain probe that is not a continuous
    /// net of this module.
    fn check_probe_net(
        &mut self,
        function: &SmolStr,
        net: &SmolStr,
        span: Span,
        index: &HashMap<SmolStr, usize>,
    ) {
        if super::is_global_ground_name(net) {
            return;
        }
        // A name the module declared in its discrete half is refused first and
        // by that fact alone, without asking the discipline database. A `wire`
        // written in a process's own half of the module is a discrete net
        // whether or not discipline resolution ever gave it a discipline, and
        // the author who wrote `V(clk)` needs to be told that `clk` is not a
        // thing with a potential — not that it is undeclared.
        if index.contains_key(net) {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "`{function}({net})` probes `{net}`, which is a discrete-domain net and has \
                     no potential; a process reads one by naming it"
                )),
                span,
            );
            return;
        }
        // A net with no discipline of its own has not been resolved to a
        // discrete one either, so it is read as continuous — the same default
        // the analog half applies to an undeclared net.
        let resolved = self.symbols.lookup(net).map(|symbol| {
            let discrete = symbol.attrs.discipline.as_ref().is_some_and(|discipline| {
                self.disciplines
                    .get_discipline(discipline)
                    .is_some_and(|discipline| {
                        discipline.domain == crate::disciplines::Domain::Discrete
                    })
            });
            (symbol.kind, discrete)
        });
        let Some((kind, discrete)) = resolved else {
            self.record_error_at(
                SemanticErrorKind::UndeclaredSymbol { name: net.clone() },
                span,
            );
            return;
        };
        if !matches!(kind, SymbolKind::Port | SymbolKind::Node) {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "`{function}({net})` probes `{net}`, which is not a net."
                )),
                span,
            );
            return;
        }
        if discrete {
            self.record_error_at(
                SemanticErrorKind::InvalidExpression(format!(
                    "`{function}({net})` probes `{net}`, which is a discrete-domain net and has \
                     no potential; a process reads one by naming it"
                )),
                span,
            );
        }
    }

    /// The refusal for a process that names a continuous net as a value.
    ///
    /// Verilog-AMS LRM 2.4 section 7.3.3 lets a discrete context read a
    /// continuous net through an access function, `V(a)`, and gives the bare
    /// name no value there. A port that declares nothing and that an analog
    /// block uses as a node is one, so `always @(a)` beside `V(a)` meets this.
    fn continuous_net_read(
        &self,
        name: &SmolStr,
        index: &HashMap<SmolStr, usize>,
    ) -> Option<SemanticErrorKind> {
        if !matches!(
            self.resolve_digital_name(name, index),
            Resolution::Analog(SymbolKind::Port | SymbolKind::Node)
        ) {
            return None;
        }
        let discipline = self
            .symbols
            .lookup(name)
            .and_then(|symbol| symbol.attrs.discipline.as_ref())
            .and_then(|discipline| self.disciplines.get_discipline(discipline))
            .filter(|discipline| discipline.domain == crate::disciplines::Domain::Continuous)?;
        let access = [&discipline.potential, &discipline.flow]
            .into_iter()
            .flatten()
            .find_map(|nature| self.disciplines.get_nature(nature))
            .map_or("V", |nature| nature.access.as_str());
        Some(SemanticErrorKind::InvalidExpression(format!(
            "`{name}` is a continuous net, so a process reads it through an access function \
             such as `{access}({name})` rather than by its name (Verilog-AMS LRM 2.4 section \
             7.3.3)"
        )))
    }

    /// Where a name written inside a process resolves.
    ///
    /// Innermost declarative region first, per IEEE 1364-2005 section 9.8.1,
    /// then the module's discrete-domain signals, then its continuous-domain
    /// symbols. The order is the shadowing rule, and the lowering resolves in
    /// the same order — a name that meant the local here and the signal there
    /// would be two compilers.
    fn resolve_digital_name(&self, name: &SmolStr, index: &HashMap<SmolStr, usize>) -> Resolution {
        for scope in self.digital_scopes.iter().rev() {
            if let Some(local) = scope.iter().find(|local| local.name == *name) {
                return Resolution::ProcessLocal(local.clone());
            }
        }
        if let Some(position) = index.get(name) {
            return Resolution::Digital(*position);
        }
        match self.symbols.lookup(name) {
            Some(Symbol { kind, .. }) => Resolution::Analog(*kind),
            None => Resolution::Undeclared,
        }
    }
}

/// The name recorded for an expression form [`collect_analog_names`] cannot
/// look inside.
///
/// Not a legal Verilog identifier, so it can never collide with one the author
/// wrote. It exists so that "the analog body reads something this walk could
/// not enumerate" is a fact the read set carries rather than a silence.
const OPAQUE_ANALOG_READ: &str = "$opaque";

/// Collect module reads and writes before choosing cross-domain ownership.
/// Locals bind in declaration order, exactly as analog block lowering does:
/// an initializer sees its own declaration, but not a later local declaration.
/// Inactive branches still establish ownership. The worklist borrows syntax so
/// nested blocks, loops, events and expressions require no recursion or clones.
fn collect_analog_names(
    statement: &AnalogStatement,
    written: &mut std::collections::HashSet<SmolStr>,
    read: &mut std::collections::HashSet<SmolStr>,
) {
    collect_analog_names_impl(statement, written, read, None, None);
}

fn collect_analog_names_impl(
    statement: &AnalogStatement,
    written: &mut std::collections::HashSet<SmolStr>,
    read: &mut std::collections::HashSet<SmolStr>,
    packed_scalars: Option<&std::collections::HashSet<SmolStr>>,
    unpacked_ranks: Option<&HashMap<SmolStr, usize>>,
) {
    enum Work<'a> {
        Statement(&'a AnalogStatement),
        Assignment(&'a AssignmentStmt),
        Declare(&'a VariableItem),
        Leave(Vec<&'a SmolStr>),
        Write(&'a SmolStr),
        Read(&'a SmolStr),
        Expression(&'a Expression),
        Element(&'a ArrayLiteralElement),
        Event(&'a EventExpr),
    }
    let mut locals = HashMap::<&SmolStr, usize>::new();
    let mut pending = vec![Work::Statement(statement)];
    while let Some(work) = pending.pop() {
        match work {
            Work::Declare(item) => {
                *locals.entry(&item.name).or_default() += 1;
                if let Some(init) = &item.init {
                    pending.push(Work::Expression(init));
                }
            }
            Work::Leave(names) => {
                for name in names {
                    let depth = locals.get_mut(name).expect("entered analog local scope");
                    *depth -= 1;
                    if *depth == 0 {
                        locals.remove(name);
                    }
                }
            }
            Work::Write(name) => {
                if !locals.contains_key(name) {
                    written.insert(name.clone());
                }
            }
            Work::Read(name) => {
                if !locals.contains_key(name) {
                    read.insert(name.clone());
                }
            }
            Work::Assignment(assignment) => {
                pending.push(Work::Write(assignment.target_name()));
                if let LValue::ArrayAccess {
                    index,
                    additional_indices,
                    ..
                } = &assignment.target
                {
                    pending.push(Work::Expression(index));
                    pending.extend(additional_indices.iter().map(Work::Expression));
                }
                pending.push(Work::Expression(&assignment.value));
            }
            Work::Statement(statement) => match statement {
                AnalogStatement::Null(_) | AnalogStatement::Disable(_) => {}
                AnalogStatement::Contribution(contribution) => {
                    pending.push(Work::Expression(&contribution.value));
                }
                AnalogStatement::IndirectContribution(contribution) => {
                    pending.push(Work::Expression(&contribution.lhs));
                    pending.push(Work::Expression(&contribution.rhs));
                }
                AnalogStatement::Assignment(assignment) => {
                    pending.push(Work::Assignment(assignment));
                }
                AnalogStatement::Conditional(conditional) => {
                    pending.push(Work::Expression(&conditional.condition));
                    pending.push(Work::Statement(&conditional.then_branch));
                    if let Some(branch) = &conditional.else_branch {
                        pending.push(Work::Statement(branch));
                    }
                }
                AnalogStatement::Case(case) => {
                    pending.push(Work::Expression(&case.expr));
                    for item in &case.items {
                        pending.extend(item.matches.iter().map(Work::Expression));
                        pending.push(Work::Statement(&item.statement));
                    }
                    if let Some(default) = &case.default {
                        pending.push(Work::Statement(default));
                    }
                }
                AnalogStatement::For(statement) => {
                    pending.push(Work::Write(&statement.var));
                    pending.push(Work::Expression(&statement.init));
                    pending.push(Work::Expression(&statement.condition));
                    pending.push(Work::Assignment(&statement.update));
                    pending.push(Work::Statement(&statement.body));
                }
                AnalogStatement::While(statement) => {
                    pending.push(Work::Expression(&statement.condition));
                    pending.push(Work::Statement(&statement.body));
                }
                AnalogStatement::Repeat(statement) => {
                    pending.push(Work::Expression(&statement.count));
                    pending.push(Work::Statement(&statement.body));
                }
                AnalogStatement::Block(block) => {
                    let declarations: Vec<_> = block
                        .variables
                        .iter()
                        .flat_map(|declaration| &declaration.items)
                        .collect();
                    pending.push(Work::Leave(
                        declarations.iter().map(|item| &item.name).collect(),
                    ));
                    pending.extend(block.statements.iter().rev().map(Work::Statement));
                    pending.extend(declarations.into_iter().rev().map(Work::Declare));
                }
                AnalogStatement::EventControl(event) => {
                    pending.push(Work::Event(&event.event));
                    pending.push(Work::Statement(&event.statement));
                }
                AnalogStatement::Call(call) => {
                    pending.extend(call.args.iter().map(Work::Expression));
                }
            },
            Work::Event(event) => match event {
                EventExpr::Posedge { signal, .. }
                | EventExpr::Negedge { signal, .. }
                | EventExpr::Change { signal, .. } => {
                    pending.push(Work::Expression(signal));
                }
                EventExpr::Cross {
                    signal,
                    direction,
                    time_tol,
                    expr_tol,
                    enable,
                    ..
                } => {
                    pending.push(Work::Expression(signal));
                    pending.extend(
                        [direction, time_tol, expr_tol, enable]
                            .into_iter()
                            .flatten()
                            .map(|expression| Work::Expression(expression)),
                    );
                }
                EventExpr::Above {
                    signal,
                    time_tol,
                    expr_tol,
                    enable,
                    ..
                } => {
                    pending.push(Work::Expression(signal));
                    pending.extend(
                        [time_tol, expr_tol, enable]
                            .into_iter()
                            .flatten()
                            .map(|expression| Work::Expression(expression)),
                    );
                }
                EventExpr::Timer {
                    start,
                    period,
                    time_tol,
                    enable,
                    ..
                } => {
                    pending.push(Work::Expression(start));
                    pending.extend(
                        [period, time_tol, enable]
                            .into_iter()
                            .flatten()
                            .map(|expression| Work::Expression(expression)),
                    );
                }
                EventExpr::InitialStep { .. } | EventExpr::FinalStep { .. } => {}
                EventExpr::Or { left, right, .. } => {
                    pending.push(Work::Event(left));
                    pending.push(Work::Event(right));
                }
            },
            Work::Element(element) => match element {
                ArrayLiteralElement::Value(value) => pending.push(Work::Expression(value)),
                ArrayLiteralElement::Replication(replication) => {
                    pending.push(Work::Expression(&replication.count));
                    pending.extend(replication.elements.iter().map(Work::Element));
                }
            },
            Work::Expression(expression) => match expression {
                Expression::Number(_) | Expression::StringLit(_) | Expression::NullArgument(_) => {}
                Expression::Identifier(identifier) => pending.push(Work::Read(&identifier.name)),
                Expression::ArrayAccess(access) => {
                    if !packed_scalars.is_some_and(|names| names.contains(&access.array)) {
                        pending.push(Work::Read(&access.array));
                    }
                    pending.push(Work::Expression(&access.index));
                }
                // Probe endpoints identify topology, not same-named numeric storage.
                Expression::BranchAccess(_) => {}
                Expression::Binary(binary) => {
                    pending.push(Work::Expression(&binary.left));
                    pending.push(Work::Expression(&binary.right));
                }
                Expression::Unary(unary) => pending.push(Work::Expression(&unary.operand)),
                Expression::Conditional(conditional) => {
                    pending.push(Work::Expression(&conditional.condition));
                    pending.push(Work::Expression(&conditional.then_expr));
                    pending.push(Work::Expression(&conditional.else_expr));
                }
                Expression::Call(call) => {
                    pending.extend(call.args.iter().map(Work::Expression));
                }
                Expression::SystemFunction(function) => {
                    pending.extend(function.args.iter().map(Work::Expression));
                }
                // Parsed operators are calls. Preserve the conservative sentinel
                // if internal syntax reaches this pre-lowering walk.
                Expression::AnalogOperator(_) => {
                    read.insert(OPAQUE_ANALOG_READ.into());
                }
                Expression::NoiseSource(source) => match source {
                    NoiseSource::White { power, .. } => pending.push(Work::Expression(power)),
                    NoiseSource::Flicker {
                        power, exponent, ..
                    } => {
                        pending.push(Work::Expression(power));
                        pending.push(Work::Expression(exponent));
                    }
                    NoiseSource::Table { data, .. } => {
                        pending.extend(data.iter().map(Work::Expression));
                    }
                },
                Expression::Digital(digital) => {
                    if let Some(name) = digital.base_name()
                        && (packed_scalars.is_none()
                            || matches!(digital, DigitalExpr::ArraySelect(access)
                                if unpacked_ranks.and_then(|ranks| ranks.get(name)).and_then(|rank| access.split(*rank)).is_some_and(|(_, packed)| packed.is_none()))
                            || !matches!(
                                digital,
                                DigitalExpr::PartSelect(_) | DigitalExpr::ArraySelect(_)
                            ))
                    {
                        pending.push(Work::Read(name));
                    }
                    pending.extend(digital.children().into_iter().map(Work::Expression));
                }
                Expression::ArrayLiteral(literal) => {
                    pending.extend(literal.elements.iter().map(Work::Element));
                }
            },
        }
    }
}

/// Mark each `output` net of `module` that a continuous assignment inside
/// reads and nothing inside drives ([`AnalyzedPort::floating_output`]). An
/// instance connection may drive it, so a port any instance connects is not
/// marked.
fn mark_floating_output_ports(
    module: &Module,
    analyzed: &mut AnalyzedModule,
    assignments: &[AnalyzedContinuousAssign],
) {
    let variables: std::collections::HashSet<&SmolStr> = module
        .digital_variables
        .iter()
        .flat_map(|declaration| declaration.items.iter().map(|item| &item.name))
        .collect();
    let outputs: std::collections::HashSet<&SmolStr> = module
        .port_declarations
        .iter()
        .filter(|declaration| {
            declaration.direction == PortDirection::Output
                && matches!(
                    declaration.net_type,
                    None | Some(crate::ast::PortNetType::Wire(_))
                )
        })
        .flat_map(|declaration| declaration.names.iter())
        .filter(|name| !variables.contains(name))
        .collect();
    if outputs.is_empty() {
        return;
    }
    let mut driven = std::collections::HashSet::new();
    let mut read = std::collections::HashSet::new();
    let names = |expression: &Expression, into: &mut std::collections::HashSet<SmolStr>| {
        crate::ast::visit_expression(expression, &mut |node| {
            let name = match node {
                Expression::Identifier(identifier) => Some(&identifier.name),
                Expression::ArrayAccess(access) => Some(&access.array),
                Expression::Digital(expression) => expression.base_name(),
                _ => None,
            };
            if let Some(name) = name {
                into.insert(name.clone());
            }
        });
    };
    for assignment in assignments {
        for (name, _) in assignment.assignment.target.written_names() {
            driven.insert(name.clone());
        }
        names(&assignment.assignment.value, &mut read);
    }
    for connection in module
        .instances
        .iter()
        .flat_map(|instance| &instance.connections)
    {
        let (crate::ast::Connection::Ordered { signal, .. }
        | crate::ast::Connection::Named { signal, .. }) = connection;
        if let Some(expression) = signal {
            names(expression, &mut driven);
        }
    }
    for port in &mut analyzed.ports {
        let name = port
            .name
            .split_once('[')
            .map_or(port.name.as_str(), |(name, _)| name);
        if port.direction == PortDirection::Output
            && outputs.contains(&SmolStr::new(name))
            && read.contains(name)
            && !driven.contains(name)
        {
            port.floating_output = true;
        }
    }
}

/// The generate blocks of `module`, by path below it, each after the block
/// holding it.
fn generate_blocks(module: &crate::ast::Module) -> Vec<SmolStr> {
    let mut blocks: Vec<(usize, String)> = module
        .hierarchical_scopes
        .keys()
        .filter(|path| !path.is_empty())
        .map(|path| {
            let mut name = String::new();
            for key in path {
                if !name.is_empty() {
                    name.push('.');
                }
                name.push_str(&key.name);
                if let Some(index) = key.index {
                    name.push_str(&format!("[{index}]"));
                }
            }
            (path.len(), name)
        })
        .collect();
    blocks.sort();
    blocks.into_iter().map(|(_, name)| name.into()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole storage rule, at every shape of declaration IEEE 1364-2005
    /// section 3.3.1 permits.
    ///
    /// The left bound is the most significant bit whatever its value, so a
    /// declared index is a *name*: it is the distance from the right bound,
    /// measured in the declared direction. `[7:0]` is the identity, which is
    /// why the rule was invisible for as long as every range was anchored at
    /// zero.
    #[test]
    fn a_declared_index_is_its_distance_from_the_right_bound() {
        let descending = VectorBounds { msb: 7, lsb: 0 };
        assert_eq!(descending.position_of(7), 7);
        assert_eq!(descending.position_of(0), 0);

        // Section 3.3.1: "The values may be positive, negative, or zero, and
        // lsb value may be greater than, equal to, or less than msb value."
        // `[0:7]` therefore names its *most* significant bit 0.
        let ascending = VectorBounds { msb: 0, lsb: 7 };
        assert_eq!(ascending.position_of(0), 7);
        assert_eq!(ascending.position_of(7), 0);

        // Neither of these reaches bit zero, and both are four bits wide.
        let high = VectorBounds { msb: 7, lsb: 4 };
        assert_eq!(high.width(), 4);
        assert_eq!(high.position_of(7), 3);
        assert_eq!(high.position_of(4), 0);

        let high_ascending = VectorBounds { msb: 4, lsb: 7 };
        assert_eq!(high_ascending.width(), 4);
        assert_eq!(high_ascending.position_of(4), 3);
        assert_eq!(high_ascending.position_of(7), 0);

        // A one-bit vector is not the same declaration as a scalar, and its
        // one bit is still named by the bound it was declared with.
        let single = VectorBounds { msb: 3, lsb: 3 };
        assert_eq!(single.width(), 1);
        assert_eq!(single.position_of(3), 0);

        assert_eq!(VectorBounds::SCALAR.width(), 1);
        assert_eq!(VectorBounds::SCALAR.position_of(0), 0);

        // Section 3.9 numbers an `integer`'s 32 bits [31:0].
        assert_eq!(INTEGER_BOUNDS.width(), 32);
        assert_eq!(INTEGER_BOUNDS.position_of(31), 31);

        // And the inverse, which is what names a bit in a diagnostic.
        for bounds in [
            descending,
            ascending,
            high,
            high_ascending,
            single,
            VectorBounds::SCALAR,
        ] {
            for index in bounds.indices_msb_first() {
                assert_eq!(
                    bounds.index_at(bounds.position_of(index)),
                    index,
                    "{} round trip at {index}",
                    bounds.spelling()
                );
            }
        }
    }

    /// An index the declaration does not name has no bit, and lands off the
    /// value rather than folding onto one that is there.
    ///
    /// The map is affine and not an absolute distance for exactly this reason:
    /// `|3 − 4|` would put `x[3]` of a `reg [7:4]` at position 1, which is
    /// `x[5]`. Off the end is what IEEE 1364-2005 section 5.2.1's `x` and
    /// section 5.2.1's dropped write are both built on.
    #[test]
    fn an_index_the_declaration_does_not_name_lands_outside_the_value() {
        let high = VectorBounds { msb: 7, lsb: 4 };
        assert!(!high.contains(3));
        assert_eq!(high.position_of(3), -1);
        assert!(!high.contains(8));
        assert_eq!(high.position_of(8), 4);

        let ascending = VectorBounds { msb: 4, lsb: 7 };
        assert_eq!(ascending.position_of(8), -1);
        assert_eq!(ascending.position_of(3), 4);

        let descending = VectorBounds { msb: 7, lsb: 0 };
        assert_eq!(descending.position_of(-1), -1);
        assert_eq!(descending.position_of(8), 8);
    }

    /// Declaration order, which is the order a bus's members are written in.
    #[test]
    fn indices_come_back_most_significant_first() {
        let collect = |bounds: VectorBounds| bounds.indices_msb_first().collect::<Vec<_>>();
        assert_eq!(collect(VectorBounds { msb: 1, lsb: 0 }), vec![1, 0]);
        assert_eq!(collect(VectorBounds { msb: 0, lsb: 1 }), vec![0, 1]);
        assert_eq!(collect(VectorBounds { msb: 7, lsb: 4 }), vec![7, 6, 5, 4]);
        assert_eq!(collect(VectorBounds { msb: 4, lsb: 7 }), vec![4, 5, 6, 7]);
        assert_eq!(collect(VectorBounds { msb: 3, lsb: 3 }), vec![3]);

        // Declaration order is always the same *positions*, high to low: the
        // leading declared index is the most significant bit either way, which
        // is what keeps a boundary's first net on a port's top bit.
        for bounds in [
            VectorBounds { msb: 1, lsb: 0 },
            VectorBounds { msb: 0, lsb: 1 },
            VectorBounds { msb: 7, lsb: 4 },
            VectorBounds { msb: 4, lsb: 7 },
        ] {
            let positions: Vec<i64> = bounds
                .indices_msb_first()
                .map(|index| bounds.position_of(index))
                .collect();
            let expected: Vec<i64> = (0..i64::from(bounds.width())).rev().collect();
            assert_eq!(positions, expected, "{}", bounds.spelling());
        }
    }
}
