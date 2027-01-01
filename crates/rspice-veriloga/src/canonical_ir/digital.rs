//! Digital processes as canonical-IR functions.
//!
//! A module lowers to a set of functions. The analog block is one, as it has
//! always been. Each `always` or `initial` process is another, and this module
//! defines what one of those is: a [`CfgFunction`] plus the metadata a
//! scheduler needs to decide when to run it.
//!
//! # What the process function does *not* desugar
//!
//! The suspension points stay where the author wrote them. `always @(posedge
//! clk) q <= d;` lowers to a function whose entry block ends in
//! [`CfgTerminator::Wait`](super::cfg::CfgTerminator::Wait), not to a function
//! that is somehow called when `clk` rises. The difference matters as soon as
//! a process has two suspension points, because then there is no single
//! "sensitivity list" to hoist and no single place to call it from — the
//! process is a coroutine, and the graph has to say so.
//!
//! # Where the two process kinds differ, structurally
//!
//! IEEE 1364-2005 section 9.9.2 says an `always` process restarts as soon as
//! it finishes; section 9.9.1 says an `initial` process runs once. That is a
//! difference in the graph, not a flag a runtime consults:
//!
//! - an `initial` process ends in `Return`;
//! - an `always` process ends in a back edge to its own entry block, so
//!   `Return` never appears in one.
//!
//! Making the restart an edge means the loop is visible to every pass that
//! walks the CFG, and means a process that can complete without suspending —
//! which section 9.9.2 makes a hang — is a cycle with no `Wait` on it, a
//! property that can be checked on the graph.
//!
//! # Execution contract for the process interpreter
//!
//! This wave produces the IR and nothing executes it. What an interpreter must
//! honour, stated here because it is a property of the representation rather
//! than of any one backend:
//!
//! 1. **A `Wait` suspends the process** and names the block to resume into.
//!    Resuming means entering `resume` with `resume_args` bound to its block
//!    parameters, exactly as a `Jump` would. A process's live state across a
//!    suspension is therefore carried in block parameters, not in a side
//!    table.
//! 2. **Signals are not SSA values.** A [`CfgValueKind::DigitalSignalRead`]
//!    reads the signal's current value at the moment the node runs; a write
//!    node updates it. Two reads of one signal on either side of a `Wait` are
//!    two nodes and may differ, which is the whole point.
//! 3. **A nonblocking write does not take effect where it appears.** It
//!    evaluates its right-hand side in the region it is written in and defers
//!    the update to [`DigitalSchedulingRegion::NonBlockingAssign`]. Every
//!    deferred update in a time slot is applied after every process in the
//!    slot has run, which is what makes `a <= b; b <= a;` a swap.
//! 4. **A blocking write takes effect immediately**, before the next
//!    instruction in the same block.
//!
//! # The plan is flat, and hierarchy is gone from it
//!
//! A Verilog design is a tree of module instances; this is not. A
//! [`CanonicalDigitalPlan`] is one signal table, one process list, and one
//! driver list for the whole compiled design, with every instantiated module
//! already elaborated into it by
//! [`digital_elaborate`](crate::semantic::digital_elaborate). Nothing here or
//! downstream — not the interpreter, not the event kernel that follows it —
//! ever asks which instance something came from.
//!
//! What survives the flattening is identity, in three places:
//!
//! * a [`DigitalSignal`] of an instance is named by its instance path
//!   (`u1.g2.n1`, the IEEE 1364-2005 section 12.4 hierarchical name minus the
//!   top module), which no author-written identifier can collide with because
//!   an identifier cannot contain a `.`;
//! * each instance's processes get their own [`DigitalProcessId`]s, so two
//!   instances of one module are two things a scheduler resumes rather than
//!   one resumed twice;
//! * each instance's drivers get their own [`DigitalDriverId`]s on whatever
//!   net they end up driving.
//!
//! ## What a port connection became
//!
//! IEEE 1364-2005 section 12.3.9 reads a port connection two ways, and the
//! elaboration chooses between them **by the port's declared class**:
//!
//! * **A port declared as a net collapsed.** The port and the net it was
//!   connected to are *one* entry in [`CanonicalDigitalPlan::signals`].
//!   Section 12.3.9.3 makes an inout connection precisely this join, and
//!   section 12.3.10 — which asks what net type results from connecting
//!   dissimilar nets — is a question that only exists because the two nets
//!   become one. For an input or an output the join and the assignment
//!   readings agree whenever both sides are plain nets with no delay, and the
//!   cases where they would not agree are refused by the elaboration rather
//!   than decided here.
//! * **A variable output port did not.** Section 12.3.9.2 permits `output q;
//!   reg q;`, and a variable cannot be joined with a net: it keeps its own
//!   signal and the connection appears in [`CanonicalDigitalPlan::drivers`] as
//!   an ordinary continuous driver of the connected net.
//!
//! Collapsing does not merge drivers. Two instances driving one net through
//! collapsed output ports are two entries in
//! [`CanonicalDigitalPlan::drivers`] with indices 0 and 1 on that net, which
//! is what [`DigitalDriverId`] exists to keep apart — a resolver sees both
//! contributions, exactly as it would for two `assign` statements written side
//! by side.
//!
//! # Where a declared index is stored
//!
//! **A [`FourStateValue`](super::digital_value::FourStateValue) holds a
//! signal's bits at positions counting up from the least significant end, and
//! the bit a declaration names `index` sits at
//! [`VectorBounds::position_of(index)`](VectorBounds::position_of) — its
//! distance from the declaration's *right* bound.** That is the whole storage
//! rule, and [`VectorBounds::position_of`] is the only place it is written
//! down: the lowering calls it to turn a source-level select into a positional
//! [`CfgValueKind::DigitalPartSelect`](super::cfg::CfgValueKind::DigitalPartSelect),
//! [`apply_write`](super::digital_eval::apply_write) calls it to place a
//! partial write, and the host's driver resolver calls it to place a partial
//! contribution.
//!
//! The distinction only shows itself on a range that is not anchored at zero.
//! IEEE 1364-2005 section 4.3.1 lets a vector be declared over any two bounds,
//! and makes the left one the most significant bit whatever its value, so
//! `reg [7:4] x` is a *four-bit* value whose bits are named 7, 6, 5 and 4 —
//! `x[4]` is its least significant bit and `x[7]` its most, and `x[3]` is not
//! one of its bits at all. A [`DigitalWriteSelect`] and the `msb`/`lsb` of a
//! source-level part select are therefore names, and only a
//! [`CfgValueKind::DigitalPartSelect`](super::cfg::CfgValueKind::DigitalPartSelect)
//! — which slices values that were never declared, such as a concatenation's
//! right-hand side — is positional.
//!
//! [`CfgValueKind::DigitalSignalRead`]: super::cfg::CfgValueKind::DigitalSignalRead

use super::ValueId;
use super::cfg::CfgFunction;
use super::diagnostic::SourceSpanRef;
use super::ids::{DigitalAnalogProbeId, DigitalProcessId, DigitalSignalId};
use crate::semantic::VectorBounds;
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

/// Simulator time functions evaluated at a process's current activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DigitalTimeQuery {
    Time,
    ShortTime,
    RealTime,
    AbsoluteTime,
}

impl DigitalTimeQuery {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "$time" => Some(Self::Time),
            "$stime" => Some(Self::ShortTime),
            "$realtime" => Some(Self::RealTime),
            "$abstime" => Some(Self::AbsoluteTime),
            _ => None,
        }
    }

    pub(crate) fn bit_width(self) -> Option<u32> {
        match self {
            Self::Time => Some(64),
            Self::ShortTime => Some(32),
            Self::RealTime | Self::AbsoluteTime => None,
        }
    }

    pub(crate) fn value_type(self) -> super::cfg::CfgValueType {
        self.bit_width()
            .map_or(super::cfg::CfgValueType::Real, |width| {
                super::cfg::CfgValueType::FourState { width }
            })
    }
}
/// A connect module's driver access function (Verilog-AMS LRM 2.4 section
/// 9.22), evaluated over the drivers of the net its port joins: those of
/// ordinary modules and code models, never a connect module's own.
///
/// Section 9.23's `$driver_delay`, `$driver_next_state` and
/// `$driver_next_strength` read a driver's pending transaction, which no
/// host exposes yet; the analyzer refuses them by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DigitalDriverQuery {
    /// `$driver_count`: the number of drivers (section 9.22.1).
    Count,
    /// `$driver_state`: one driver's value, 0, 1, x or z (section 9.22.2).
    State,
    /// `$driver_strength`: one driver's strength, strength0 in bits 5-3 and
    /// strength1 in bits 2-0 (section 9.22.3, Figure 9-3).
    Strength,
    /// `$driver_type`: one driver's `driver_access.vams` bits (section
    /// 9.23.4); 0, `DRIVER_UNKNOWN`, where the host cannot tell.
    Type,
}

impl DigitalDriverQuery {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "$driver_count" => Some(Self::Count),
            "$driver_state" => Some(Self::State),
            "$driver_strength" => Some(Self::Strength),
            "$driver_type" => Some(Self::Type),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Count => "$driver_count",
            Self::State => "$driver_state",
            Self::Strength => "$driver_strength",
            Self::Type => "$driver_type",
        }
    }

    /// The width of the result: one four-state bit for a state, an
    /// `integer` otherwise.
    pub const fn bit_width(self) -> u32 {
        match self {
            Self::State => 1,
            Self::Count | Self::Strength | Self::Type => 32,
        }
    }

    /// Whether the result is a signed `integer`.
    pub const fn signed(self) -> bool {
        !matches!(self, Self::State)
    }

    /// Whether the call names a driver by index after the signal.
    pub const fn takes_index(self) -> bool {
        !matches!(self, Self::Count)
    }
}

/// A connect module's `driver_update` subscription (Verilog-AMS LRM 2.4
/// section 9.22.4): the host adds one to `counter` whenever a driver of the
/// net `port` joins takes a new value, so a process waiting on any change of
/// `counter` runs on every driver update, whether or not the net's resolved
/// value changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DigitalDriverUpdate {
    pub port: DigitalSignalId,
    pub counter: DigitalSignalId,
}

/// Scheduling region of one simulation time slot.
///
/// IEEE 1364-2005 section 11 stratifies a time slot so that a nonblocking
/// assignment reads the values its right-hand sides had before any of them
/// updated.
///
/// This mirrors the event kernel's own region vocabulary rather than importing
/// it. The compiler does not depend on the kernel — a front end that could not
/// be built without the simulator it feeds is a front end that cannot be
/// tested on its own — so the two enums are kept identical by name and order
/// and mapped one-for-one where they meet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DigitalSchedulingRegion {
    /// Blocking assignments, evaluation, and process continuation.
    Active,
    /// Explicitly deferred to after the active region drains (`#0`).
    Inactive,
    /// Nonblocking assignment updates. The right-hand side was evaluated in an
    /// earlier region; only the update lands here.
    NonBlockingAssign,
    /// Passive observation of a settled slot.
    Monitor,
}

impl DigitalSchedulingRegion {
    /// Every region, in execution order.
    pub const ORDERED: [Self; 4] = [
        Self::Active,
        Self::Inactive,
        Self::NonBlockingAssign,
        Self::Monitor,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Inactive => "inactive",
            Self::NonBlockingAssign => "nonblocking-assign",
            Self::Monitor => "monitor",
        }
    }
}

/// Edge qualifier on a sensitivity term.
///
/// Restated here rather than reused from the syntax tree: the canonical IR is
/// serialized and must not inherit a parser type's layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DigitalEdge {
    Posedge,
    Negedge,
}

impl DigitalEdge {
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Posedge => "posedge",
            Self::Negedge => "negedge",
        }
    }
}

/// The digital event an analog event control waits on (Verilog-AMS LRM 2.4
/// section 5.10.5): an IEEE 1364-2005 section 9.7.2 edge of the signal's
/// least significant bit, or any change of its value (section 9.7.1), `x`
/// and `z` included.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AnalogDigitalEvent {
    Posedge,
    Negedge,
    Change,
}

impl AnalogDigitalEvent {
    /// The event as a sensitivity term's qualifier: its edge, or `None` for a
    /// change, which a level-sensitive term waits on.
    pub const fn edge(self) -> Option<DigitalEdge> {
        match self {
            Self::Posedge => Some(DigitalEdge::Posedge),
            Self::Negedge => Some(DigitalEdge::Negedge),
            Self::Change => None,
        }
    }
}

impl From<DigitalEdge> for AnalogDigitalEvent {
    fn from(edge: DigitalEdge) -> Self {
        match edge {
            DigitalEdge::Posedge => Self::Posedge,
            DigitalEdge::Negedge => Self::Negedge,
        }
    }
}

/// One term of a sensitivity list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DigitalSensitivityTerm {
    pub signal: DigitalSignalId,
    /// `None` is level-sensitive: any value change triggers it.
    pub edge: Option<DigitalEdge>,
    /// Half-open positions from the LSB for a statically selected read
    /// in `always_comb` or `always_latch`. Omitted for whole signals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bits: Option<(u32, u32)>,
}

impl DigitalSensitivityTerm {
    pub const fn whole(signal: DigitalSignalId, edge: Option<DigitalEdge>) -> Self {
        Self {
            signal,
            edge,
            bits: None,
        }
    }

    pub(crate) fn valid_selection(&self, signal: &DigitalSignal) -> bool {
        self.bits.is_none_or(|(start, end)| {
            self.edge.is_none() && !signal.kind.is_real() && start < end && end <= signal.width
        })
    }
}

/// One computed event expression, evaluated at registration and input changes.
/// Its root uses the ordinary typed digital expression graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DigitalEventExpression {
    pub value: super::ids::ValueId,
    pub edge: Option<DigitalEdge>,
    /// For an array of named or analog assignment events, value computes the selected index.
    /// Index changes alone are not assignments and cannot trigger this term.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment: Option<DigitalAssignmentEventSelection>,
    /// For @* on an automatic array, value reads its first slot. Changes
    /// anywhere within this contiguous range wake the suspended activation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_count: Option<std::num::NonZeroU32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DigitalAssignmentEventSelection {
    pub array: DigitalArrayRef,
    pub signed: bool,
}

/// How a sensitivity list came to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DigitalSensitivityOrigin {
    /// The author wrote the terms.
    Explicit,
    /// The author wrote `@*` or `@(*)` and the terms were computed from the
    /// guarded statement's read set, per IEEE 1364-2005 section 9.7.5.
    Implicit,
    /// A SystemVerilog specialized procedure. Retain its ownership contract
    /// across artifact decoding, hierarchy flattening and cross-root linking.
    AlwaysFf,
    AlwaysComb,
    AlwaysLatch,
}

/// How a real net combines the contributions of its drivers.
///
/// Restated here rather than reused from the syntax tree, for the reason
/// [`DigitalEdge`] is: the canonical IR is serialized and must not inherit a
/// parser type's layout.
///
/// [`Self::Single`] is Verilog-AMS LRM 2.4 section 6.5.3 — "there can be a
/// maximum of one driver of a real-valued net" — and is what a plain `wreal`
/// selects. The next four are the real-number-modelling extension the LRM does
/// not define, opted into by writing `wrealsum`, `wrealavg`, `wrealmin` or
/// `wrealmax` on the declaration.
///
/// The fold itself is the *kernel's*, exactly as IEEE 1364-2005 table 4-1's is:
/// which value a net takes from several drivers is a simulation rule over the
/// whole net, and the compiler's job is to say which rule, not to apply it.
/// [`Self::Function`] is the one case where the rule is the *design's* — the
/// function IEEE 1800-2017 section 6.6.7 lets a nettype name — and even then
/// the kernel decides when to apply it and over which drivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DigitalRealResolution {
    /// One driver, and a second is refused.
    #[default]
    Single,
    Sum,
    Average,
    Minimum,
    Maximum,
    /// The resolution function of the net's nettype (IEEE 1800-2017 section
    /// 6.6.7), by its entry in [`CanonicalDigitalPlan::real_resolvers`].
    Function(DigitalRealResolverId),
    /// `wreal4state` starts at Z and resolves disagreement to X.
    FourState,
}

impl DigitalRealResolution {
    /// The net-type keyword a net of this resolution is declared with.
    ///
    /// `nettype` for [`Self::Function`]: no net-type keyword selects a
    /// resolution function, since what selects it is the `with` clause of
    /// the nettype the net is declared with.
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Single => "wreal",
            Self::Sum => "wrealsum",
            Self::Average => "wrealavg",
            Self::Minimum => "wrealmin",
            Self::Maximum => "wrealmax",
            Self::FourState => "wreal4state",
            Self::Function(_) => "nettype",
        }
    }

    /// Whether a net of this resolution resolves through a function the
    /// nettype's author wrote (IEEE 1800-2017 section 6.6.7) rather than
    /// through one of the Verilog-AMS rules the kernel holds itself.
    pub const fn is_user_function(self) -> bool {
        matches!(self, Self::Function(_))
    }
}

/// Which value of each `min : typ : max` expression elaboration keeps (IEEE
/// 1364-2005 section 5.3): a delay's, a parameter's or any other's. The
/// default is the typical value, as Icarus Verilog's `-Ttyp` is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DigitalDelaySelect {
    Min,
    #[default]
    Typ,
    Max,
}

impl DigitalDelaySelect {
    /// The spelling `.options hdl_delay_select` gives this selection.
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Min => "min",
            Self::Typ => "typ",
            Self::Max => "max",
        }
    }
}

/// What kind of value a signal carries.
///
/// A separate axis from `width` and from
/// [`DigitalSignal::procedurally_assignable`], because it is a separate
/// question: `reg`/`wire` decides *who may write it*, the width decides *how
/// many bits*, and this decides *what a bit even is*. A real net has no bits at
/// all (Verilog-AMS LRM 2.4 section 3.7), which is why the two cannot be folded
/// into one enum without one of them lying.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DigitalSignalKind {
    /// IEEE 1364-2005's four-state value, at the declared width.
    #[default]
    FourState,
    /// Verilog-AMS LRM 2.4 section 3.7's real-valued net, with the resolution
    /// its net-type keyword named.
    Real(DigitalRealResolution),
    /// SystemVerilog two-state variable. Storage uses the same packed
    /// representation, with every unknown bit converted to zero on entry.
    TwoState,
    /// A packed net with a user function. The resolver table is shared
    /// with real nets, but the operands and result stay in the bit domain.
    ResolvedIntegral {
        resolver: DigitalRealResolverId,
        two_state: bool,
    },
}

impl DigitalSignalKind {
    pub const fn is_two_state(self) -> bool {
        matches!(
            self,
            Self::TwoState
                | Self::ResolvedIntegral {
                    two_state: true,
                    ..
                }
        )
    }

    pub const fn is_real(self) -> bool {
        matches!(self, Self::Real(_))
    }

    pub const fn resolution(self) -> Option<DigitalRealResolution> {
        match self {
            Self::FourState | Self::TwoState | Self::ResolvedIntegral { .. } => None,
            Self::Real(resolution) => Some(resolution),
        }
    }
}

/// Typed, constant initial storage for a numeric variable declaration.
/// This is installed before processes run, not replayed as a procedural driver.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DigitalInitialValue {
    FourState(super::digital_value::FourStateValue),
    Real(f64),
}

/// A checked, contiguous group of scalar signal cells for an unpacked array.
/// Storage follows increasing logical index, independently of declaration direction.
/// Keeping ordinary signal IDs preserves element-level events and checkpoint state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DigitalArrayRef {
    pub base: DigitalSignalId,
    pub lower: i64,
    pub len: u32,
}

impl DigitalArrayRef {
    /// The bounded storage range; malformed artifacts must not create huge walks.
    pub fn cell_range(self) -> Option<std::ops::Range<u32>> {
        if self.len == 0 || u64::from(self.len) > crate::semantic::max_array_elements() as u64 {
            return None;
        }
        self.lower.checked_add(i64::from(self.len) - 1)?;
        Some(self.base.index()..self.base.index().checked_add(self.len)?)
    }

    /// Resolve in the integer domain, including indices beyond f64 precision.
    pub fn element(self, index: i64) -> Option<DigitalSignalId> {
        self.cell_range()?;
        let offset = rspice_veriloga_runtime::array_index::checked_integer_array_slot(
            index,
            0,
            self.len as usize,
            self.lower,
        )
        .ok()?;
        Some(DigitalSignalId::new(self.base.index() + offset as u32))
    }
}

/// An unpacked variable declaration over scalar element storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalArray {
    pub name: SmolStr,
    /// Authored bounds for a one-dimensional array; zero-based flat bounds for
    /// a multidimensional array, whose declaration order is in `dimensions`.
    pub bounds: (i64, i64),
    /// Authored multidimensional bounds. Empty retains the one-dimensional
    /// representation above; multiple dimensions use zero-based flat storage.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dimensions: Vec<(i64, i64)>,
    pub storage: DigitalArrayRef,
}

impl DigitalArray {
    pub(super) fn declared_dimensions(&self) -> &[(i64, i64)] {
        if self.dimensions.is_empty() {
            std::slice::from_ref(&self.bounds)
        } else {
            &self.dimensions
        }
    }

    pub fn layout(
        &self,
    ) -> Result<crate::array_index::UnpackedArrayLayout, crate::array_index::ArrayShapeError> {
        crate::array_index::UnpackedArrayLayout::new(
            self.declared_dimensions(),
            crate::semantic::max_array_elements(),
        )
    }

    pub fn element_name(&self, offset: usize) -> Option<SmolStr> {
        self.element_name_with_layout(&self.layout().ok()?, offset)
    }

    pub(crate) fn element_name_with_layout(
        &self,
        layout: &crate::array_index::UnpackedArrayLayout,
        offset: usize,
    ) -> Option<SmolStr> {
        let mut name = self.name.to_string();
        for index in layout.indices(offset)? {
            use std::fmt::Write;
            write!(name, "[{index}]").expect("writing to a string");
        }
        Some(name.into())
    }
}

/// A static lexical declaration whose value needs scheduler-visible storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalLocalStorage {
    /// Logical unpacked index; None identifies a scalar declaration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element: Option<i64>,
    pub process: DigitalProcessId,
    pub declaration: super::ids::DigitalLocalId,
    pub name: SmolStr,
}

/// A declared discrete-domain net or variable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigitalSignal {
    /// Storage allocated by the compiler, excluded from module-scope dumps.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub synthetic: bool,
    /// Lexical identity for addressable process-local storage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<DigitalLocalStorage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_value: Option<DigitalInitialValue>,
    pub id: DigitalSignalId,
    pub name: SmolStr,
    /// What the signal carries.
    ///
    /// Defaulted on the wire format so that a plan serialized before real nets
    /// existed still decodes as the four-state design it was.
    #[serde(default, skip_serializing_if = "is_four_state")]
    pub kind: DigitalSignalKind,
    /// A user-defined net (IEEE 1800-2017 section 6.6.7). Its declared data
    /// type determines the initial value. Only whole-net drivers are legal.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nettype: bool,
    /// Declared width in bits. A scalar is one, and a real net is zero — it has
    /// no bits, and says so the same way a process-local `real` does.
    pub width: u32,
    /// Left and right bounds exactly as written, `None` for a scalar. Retained
    /// because IEEE 1364-2005 section 5.2.1 makes `[7:0]` and `[0:7]` different
    /// declarations, and a bit select has to agree with the one written.
    pub bounds: Option<(i64, i64)>,
    pub signed: bool,
    /// Authored integer variable, distinct from a signed packed reg. Cross-domain
    /// access preserves its signed 32-bit value; packed bits are zero-extended.
    #[serde(default)]
    pub integer: bool,
    /// Whether a procedural assignment may drive it (`reg` can, `wire` cannot).
    pub procedurally_assignable: bool,
    /// A declared SystemVerilog input variable keeps private storage.
    /// A connection supplies its value through a directional copy.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub input_variable: bool,
    /// Traces of a SystemVerilog packed declaration carry its signedness.
    /// Older plans and other languages leave waveform coding unspecified.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sv_word: bool,
    /// Optional member slices and enum labels, shared by declarations of one type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sv_layout: Option<std::sync::Arc<rspice_veriloga_runtime::packed_word::PackedWordLayout>>,
    /// A named event's storage (IEEE 1364-2005 section 9.7.3): a one-bit
    /// variable each trigger toggles, which a value change dump declares as an
    /// `event` (section 18.2.3.8) and writes as `1` at each step it fires.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub event: bool,
    pub span: SourceSpanRef,
    /// Where the signal was declared, once a source map has resolved the
    /// span; what a waveform's "go to declaration" opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<DigitalSourceLine>,
}

impl DigitalSignal {
    /// Fixed record members are part of one stored value. The bit offsets
    /// are for the runtime only and confer no packed language semantics.
    pub fn record_layout(&self) -> Option<&rspice_veriloga_runtime::packed_word::PackedWordLayout> {
        self.sv_layout.as_deref().filter(|word| {
            matches!(
                word.kind,
                rspice_veriloga_runtime::packed_word::PackedKind::Record(_)
            )
        })
    }

    pub fn record_default(&self) -> Option<super::digital_value::FourStateValue> {
        use super::digital_value::FourStateValue;
        use crate::four_state::FourStateBit;
        use rspice_veriloga_runtime::packed_word::PackedKind;
        let record = self.record_layout()?;
        let mut value = FourStateValue::zero(self.width);
        for field in &record.fields {
            if field.kind == PackedKind::Bits {
                for index in field.offset..field.offset + field.width()? {
                    value.set_bit(index, FourStateBit::Unknown);
                }
            }
        }
        Some(value)
    }

    pub fn valid_record_value(&self, value: &super::digital_value::FourStateValue) -> bool {
        use crate::four_state::FourStateBit;
        use rspice_veriloga_runtime::packed_word::PackedKind;
        let Some(record) = self.record_layout() else {
            return true;
        };
        value.width() == self.width
            && (!value.has_unknown()
                || record.fields.iter().all(|field| {
                    field.kind == PackedKind::Bits
                        || field.width().is_some_and(|width| {
                            (field.offset..field.offset + width).all(|i| {
                                matches!(value.bit(i), FourStateBit::Zero | FourStateBit::One)
                            })
                        })
                }))
    }

    pub(crate) fn requires_single_driver(&self) -> bool {
        !self.procedurally_assignable
            && match self.kind {
                DigitalSignalKind::Real(resolution) => resolution == DigitalRealResolution::Single,
                DigitalSignalKind::ResolvedIntegral { .. } => false,
                _ => self.nettype,
            }
    }

    /// A timing condition the parser represented by a synthetic driver.
    pub fn is_timing_condition_expression(&self) -> bool {
        self.synthetic
            && self
                .name
                .rsplit('.')
                .next()
                .is_some_and(|name| name.starts_with(crate::ast::CHECK_CONDITION_PREFIX))
    }

    /// The range this signal's bits are named over.
    ///
    /// [`VectorBounds::SCALAR`] for a signal declared without one, which has
    /// the one bit every scalar has and numbers it zero. The bounds field
    /// stays a bare pair on the wire; this is the view of it every consumer of
    /// the storage rule asks for, so that "what does index `i` mean here" has
    /// one answer for a vector and a scalar alike.
    pub fn declared_range(&self) -> VectorBounds {
        match self.bounds {
            Some((msb, lsb)) => VectorBounds { msb, lsb },
            None => VectorBounds::SCALAR,
        }
    }
}

/// Whether a signal kind is the default, for the wire format.
fn is_four_state(kind: &DigitalSignalKind) -> bool {
    matches!(kind, DigitalSignalKind::FourState)
}

/// The authored net pair or named branch of a continuous-domain read.
///
/// Verilog-AMS LRM 2.4 section 7.3.3: "All continuous nets can be probed from
/// a discrete context using access functions. All probes which are legal in a
/// continuous context of a module are also legal in the discrete context of a
/// module." Section 7.3's opening paragraph is what makes that a *read* and
/// only a read — "Read operations of nets and variables in both domains are
/// allowed from both contexts. Write operations of nets and variables are only
/// allowed from the context of their domain" — so nothing here can be
/// contributed to.
///
/// # Why the nets are named rather than numbered
///
/// The analog levels are lowered from the analyzed module by `hir`/`mir`,
/// which allocate a [`NodeId`](super::ids::NodeId) per continuous net, and the
/// discrete plan is lowered from the same module by `digital_lower`, which
/// never sees that allocation. A probe carrying a `NodeId` would make one pass
/// depend on the other's numbering; a probe carrying the author's own net name
/// is resolvable by whichever side has the mapping — which is the host, the
/// same way it already resolves a bridge's signal by name.
///
/// # What the reader owes
///
/// A value, at the time section 7.3.6.3 fixes: "the analog value calculated
/// for the time corresponding to a real promotion of the digital time at which
/// the expression is evaluated". The plan cannot enforce that; it can only
/// make the probe a *leaf*, so that two reads on either side of a suspension
/// are two calls and may differ, exactly as two reads of a signal are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DigitalAnalogProbeTarget {
    Nodes {
        positive: SmolStr,
        negative: Option<SmolStr>,
    },
    Branch {
        name: SmolStr,
    },
    Variable {
        name: SmolStr,
    },
    /// An object of the deck outside the module, named by its absolute path
    /// in the flattened hierarchy as `.print` spells it (`xdiv.m`, with
    /// `$root.` accepted): a node for a potential, an element that owns a
    /// branch current for a flow. Cadence's `$cds_get_analog_value` reads it;
    /// the host resolves the path once the deck is flattened, so a module
    /// carries it as written.
    External {
        path: SmolStr,
    },
}

/// The value domain of a continuous-domain read. Integer variables retain
/// their declared 32-bit signed domain rather than becoming real operands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DigitalAnalogQuantity {
    Potential,
    Flow,
    RealVariable,
    IntegerVariable,
}

impl From<crate::ast::AccessKind> for DigitalAnalogQuantity {
    fn from(kind: crate::ast::AccessKind) -> Self {
        match kind {
            crate::ast::AccessKind::Potential => Self::Potential,
            crate::ast::AccessKind::Flow => Self::Flow,
        }
    }
}

/// A typed solver sample requested by a discrete-domain expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalAnalogProbe {
    /// Private occurrence counter signal for an analog event subscription.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_signal: Option<DigitalSignalId>,
    /// Read a constant-after-startup or event-assigned value from its last
    /// assignment, without a new numerical evaluation (VAMS 7.3.6.3).
    #[serde(default)]
    pub retained: bool,
    pub id: DigitalAnalogProbeId,
    /// Authored nature access function, resolved to its physical role.
    pub access: SmolStr,
    pub quantity: DigitalAnalogQuantity,
    pub target: DigitalAnalogProbeTarget,
    pub span: SourceSpanRef,
}

impl DigitalAnalogProbe {
    pub fn spelling(&self) -> String {
        match &self.target {
            DigitalAnalogProbeTarget::Nodes {
                positive,
                negative: Some(negative),
            } => format!("{}({}, {})", self.access, positive, negative),
            DigitalAnalogProbeTarget::Nodes {
                positive,
                negative: None,
            } => format!("{}({})", self.access, positive),
            DigitalAnalogProbeTarget::Branch { name } => format!("{}(<{}>)", self.access, name),
            DigitalAnalogProbeTarget::Variable { name } => name.to_string(),
            DigitalAnalogProbeTarget::External { path } => match self.quantity {
                DigitalAnalogQuantity::Flow => format!("{}(\"{path}\", 0, \"flow\")", self.access),
                _ => format!("{}(\"{path}\")", self.access),
            },
        }
    }
}

/// Which bits of a signal an assignment drives.
///
/// The indices are the signal's own **names** for its bits, as written; where
/// those bits are stored is [`VectorBounds::position_of`]'s answer and
/// [`Self::low_position`] is how every consumer asks it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DigitalWriteSelect {
    /// The whole signal.
    Whole,
    /// One bit, by declared index.
    Bit(i64),
    /// A constant part select, bounds as written.
    Part { msb: i64, lsb: i64 },
}

impl DigitalWriteSelect {
    /// Selected width and direction, checked before sizing or applying a write.
    /// Out-of-range endpoints remain valid; the runtime clips their bits.
    pub(crate) fn checked_width(&self, range: VectorBounds) -> Option<u32> {
        let width = match self {
            Self::Whole => u64::from(range.width()),
            Self::Bit(_) => 1,
            Self::Part { msb, lsb } => {
                if msb != lsb && (msb > lsb) != (range.msb >= range.lsb) {
                    return None;
                }
                msb.abs_diff(*lsb).checked_add(1)?
            }
        };
        (width <= u64::from(crate::semantic::MAX_DIGITAL_VECTOR_WIDTH)).then_some(width as u32)
    }

    /// Where this select's least significant bit is stored on a signal
    /// declared over `range`, counting from the least significant end.
    ///
    /// The one thing a partial write needs and the one thing a partial
    /// contribution needs, so it is answered once: a value of the select's
    /// width is laid down from here upwards, and whatever falls outside the
    /// signal is dropped, which is IEEE 1364-2005 section 5.2.1's rule for an
    /// out-of-range left-hand side.
    ///
    /// Signed, because a select the range does not wholly name starts below
    /// the value — `x[5:2]` of a `reg [7:4]` starts at −2, and only its top
    /// two bits land.
    pub fn low_position(&self, range: VectorBounds) -> i64 {
        match self {
            Self::Whole => 0,
            Self::Bit(index) => range.position_of(*index),
            Self::Part { msb, lsb } => range.position_of(*msb).min(range.position_of(*lsb)),
        }
    }
}

/// Restrict a packed selection to a fixed member or a dynamically addressed
/// subarray. The latter carries a 64-bit SSA result, in storage bit positions.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndexedOrigin {
    #[default]
    Whole,
    Fixed(u32),
    Dynamic(ValueId),
    /// The row displacement is relative to a field, which need not
    /// start at a multiple of the row width in the enclosing word.
    Field {
        row: ValueId,
        offset: u32,
        width: u32,
        /// Nonzero for a repeated field in a packed array of structs.
        /// The displacement includes the start of the selected element.
        #[serde(default)]
        stride: u32,
    },
}

impl IndexedOrigin {
    pub(crate) fn operand(self) -> Option<ValueId> {
        if let Self::Dynamic(id) | Self::Field { row: id, .. } = self {
            Some(id)
        } else {
            None
        }
    }
    pub(crate) fn map_operand(&mut self, map: &mut impl FnMut(ValueId) -> ValueId) {
        if let Self::Dynamic(id) | Self::Field { row: id, .. } = self {
            *id = map(*id);
        }
    }
}

/// Packed selection for an array write or a pure four-state value update.
/// Unlike a captured `DigitalWriteSelect`, a bit index here is an SSA value:
/// it is evaluated at the update and resolved before a store write is deferred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DigitalArrayWriteSelect {
    Whole,
    Bit {
        index: ValueId,
        signed: bool,
    },
    Part {
        msb: i64,
        lsb: i64,
    },
    /// `[base +: width]` (`ascending`) or `[base -: width]`, IEEE 1364-2005
    /// section 5.2.1: a constant width at a run-time base, resolved through
    /// [`indexed_part_bounds`] to a [`Self::Part`] when written.
    Indexed {
        base: ValueId,
        signed: bool,
        width: u32,
        ascending: bool,
        #[serde(default)]
        origin: IndexedOrigin,
    },
}

impl DigitalArrayWriteSelect {
    pub(crate) fn origin(self) -> IndexedOrigin {
        match self {
            Self::Indexed { origin, .. } => origin,
            _ => IndexedOrigin::Whole,
        }
    }

    pub(crate) fn operands(self) -> impl Iterator<Item = ValueId> {
        self.origin().operand().into_iter().chain(self.operand())
    }

    pub fn operand(self) -> Option<ValueId> {
        match self {
            Self::Bit { index, .. } => Some(index),
            Self::Indexed { base, .. } => Some(base),
            _ => None,
        }
    }

    pub fn map_operands(&mut self, map: &mut impl FnMut(ValueId) -> ValueId) {
        match self {
            Self::Bit { index, .. } => *index = map(*index),
            Self::Indexed { base, origin, .. } => {
                origin.map_operand(map);
                *base = map(*base);
            }
            Self::Whole | Self::Part { .. } => {}
        }
    }
}

/// The part an indexed part-select names once its base is known, as `(msb,
/// lsb)` indices written in the direction `bounds` was declared in.
///
/// IEEE 1364-2005 section 5.2.1: `+:` names `width` indices counting up from
/// `base`, `-:` counting down, and the declared direction decides which end
/// is most significant (`v[0 +: 8]` is `v[7:0]` of a `[31:0]` vector and
/// `v[0:7]` of a `[0:31]` one). `None` when the indices are not representable,
/// which places every bit outside any vector.
pub(crate) fn indexed_part_bounds(
    bounds: VectorBounds,
    base: i64,
    width: u32,
    ascending: bool,
) -> Option<(i64, i64)> {
    let span = i64::from(width.checked_sub(1)?);
    let low = if ascending {
        base
    } else {
        base.checked_sub(span)?
    };
    let high = low.checked_add(span)?;
    Some(if bounds.msb >= bounds.lsb {
        (high, low)
    } else {
        (low, high)
    })
}

/// The overlapping part of an indexed select. `storage` counts from the
/// backing object's low bit and `operand` from the selected value's low bit.
/// Do the clipping in the member's own range before adding its physical offset.
pub(crate) struct IndexedSlice {
    pub storage: u32,
    pub operand: u32,
    pub width: u32,
}

pub(crate) fn indexed_slice(
    bounds: VectorBounds,
    base: i64,
    width: u32,
    ascending: bool,
    offset: u32,
) -> Option<IndexedSlice> {
    let position = bounds.position_of(base);
    let low = if ascending == (bounds.msb >= bounds.lsb) {
        position
    } else {
        position.saturating_sub(i64::from(width) - 1)
    };
    let start = low.max(0);
    let end = low
        .saturating_add(i64::from(width))
        .min(i64::from(bounds.width()));
    if start >= end {
        return None;
    }
    Some(IndexedSlice {
        storage: offset.checked_add(start as u32)?,
        operand: (start - low) as u32,
        width: (end - start) as u32,
    })
}

/// The destination of one write.
///
/// A concatenation target is not represented here. `{carry, sum} = ...` lowers
/// to one write per element over slices of the right-hand side, because that
/// is what it means; keeping the concatenation would put a second, different
/// notion of "target" into every consumer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalWriteTarget {
    pub signal: DigitalSignalId,
    pub select: DigitalWriteSelect,
}

/// One `always` or `initial` process, lowered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CfgDigitalProcess {
    /// Owning module's units and precision, retained after hierarchy flattening.
    pub time_scale: crate::time_scale::ModuleTimeScale,
    /// Dense declaration-ordered identity allocated after elaboration.
    pub id: DigitalProcessId,
    pub kind: DigitalProcessKind,
    pub function: CfgFunction,
    /// The list the process suspends on every pass, when it has one.
    ///
    /// An opening event control, or the fixed wait after each evaluation
    /// of a continuous assignment, `always_comb` or `always_latch`. A process
    /// with different suspension sites may have no single static list.
    pub static_sensitivity: Option<DigitalStaticSensitivity>,
    pub span: SourceSpanRef,
    /// Where the process was written, once a source map has resolved the
    /// span; what a diagnostic naming the process prints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<DigitalSourceLine>,
}

impl CfgDigitalProcess {
    /// Where the host starts this procedure after initializing static locals.
    pub fn startup_resume(&self) -> Option<super::ids::BlockId> {
        use super::cfg::{CfgTerminator, DigitalWait};
        self.function
            .blocks
            .iter()
            .find_map(|block| match block.terminator {
                CfgTerminator::Wait {
                    wait: DigitalWait::Startup,
                    resume,
                    ..
                } => Some(resume),
                _ => None,
            })
    }
}

/// A process's static sensitivity list and where it came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigitalStaticSensitivity {
    pub terms: Vec<DigitalSensitivityTerm>,
    pub origin: DigitalSensitivityOrigin,
}

/// Which process this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DigitalProcessKind {
    /// Restarts as soon as it finishes (IEEE 1364-2005 section 9.9.2).
    Always,
    /// Runs once (IEEE 1364-2005 section 9.9.1).
    Initial,
    /// A continuous assignment: a permanent driver on a net (section 6.1).
    ///
    /// A process kind rather than a fourth kind of thing, because what a
    /// continuous assignment *does* is what an `always @(operands)` does —
    /// evaluate an expression whenever an operand changes. What it does not do
    /// is write a variable, and that is the whole difference: its write is a
    /// [`CfgValueKind::DigitalDriverWrite`] carrying a driver identity, so the
    /// contribution of this driver stays separable from the contributions of
    /// every other driver on the same net.
    ///
    /// The evaluation is in the *entry* block and the suspension follows it,
    /// which is the other structural difference from an `always @*`. A driver
    /// is active from the start of the simulation rather than from the first
    /// change of an operand, so it evaluates once before it ever waits.
    ///
    /// [`CfgValueKind::DigitalDriverWrite`]: super::cfg::CfgValueKind::DigitalDriverWrite
    ContinuousAssign,
    /// SystemVerilog zero-time procedure invoked only at normal termination.
    Final,
    /// A batch of SystemVerilog declaration assignments, executed once
    /// before the host starts any procedural or continuous activity.
    StaticInitializer,
}

impl DigitalProcessKind {
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Initial => "initial",
            Self::ContinuousAssign => "assign",
            Self::Final => "final",
            Self::StaticInitializer => "initializer",
        }
    }

    /// Whether the lowered function ends by looping back to its entry.
    pub const fn restarts(self) -> bool {
        matches!(self, Self::Always | Self::ContinuousAssign)
    }
}

/// Stable identity of one driver of one net.
///
/// The compiler's half of the identity the event kernel completes. A kernel
/// names a driven point by instance, node, port, and driver index; a plan names
/// a *device*'s driven point, so it fixes the part that is the device's — which
/// net, and which of that net's drivers this is — and the kernel supplies the
/// instance the device itself was instantiated as. Nothing here depends on the
/// kernel's own type: the two are kept parallel by shape and mapped where they
/// meet, for the same reason [`DigitalSchedulingRegion`] is.
///
/// The index is declaration order among the drivers of that one net, and says
/// nothing about any other net's drivers. Elaborating a hierarchy does not
/// weaken that: the order is the elaboration order — the compiled module's own
/// assignments, then each instance in depth-first declaration order with its
/// assignments and then its implicit port drivers — which is a function of the
/// source, so a driver keeps its index across recompilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DigitalDriverId {
    pub signal: DigitalSignalId,
    pub index: u32,
}

/// One continuous driver of a net, as the plan declares it.
///
/// Listed on the plan rather than discovered by walking every process, because
/// a kernel has to know how many drivers a net has *before* it runs any of
/// them: resolving a multi-driver net means combining one contribution per
/// driver, and a driver that has not run yet still contributes `z`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigitalDriver {
    pub id: DigitalDriverId,
    /// Which bits of the net this driver drives.
    ///
    /// `assign bus[3:0] = ...` drives four of them and leaves the rest to
    /// whatever else drives the net, so resolution is per bit and not per net.
    pub target: DigitalWriteTarget,
    /// The process whose function computes it.
    pub process: DigitalProcessId,
    pub span: SourceSpanRef,
}

/// A strength level of IEEE 1364-2005 section 7.9, weakest first.
///
/// The discriminants are the levels' positions on one side of the section
/// 7.10 scale, which is what the store's strength arithmetic counts in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DigitalStrengthLevel {
    HighZ = 0,
    Small = 1,
    Medium = 2,
    Weak = 3,
    Large = 4,
    Pull = 5,
    Strong = 6,
    Supply = 7,
}

/// A drive strength (section 7.9): the strength a driver gives a 0 and a 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DigitalDriveStrength {
    pub zero: DigitalStrengthLevel,
    pub one: DigitalStrengthLevel,
}

impl DigitalDriveStrength {
    /// What a driver without a strength specification drives (section 7.9).
    pub const STRONG: Self = Self {
        zero: DigitalStrengthLevel::Strong,
        one: DigitalStrengthLevel::Strong,
    };
}

/// A net type other than `wire`/`tri` (IEEE 1364-2005 section 4.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DigitalNetType {
    /// `wand` and `triand`: wired AND (table 4-2).
    Wand,
    /// `wor` and `trior`: wired OR (table 4-3).
    Wor,
    /// `tri0`: a pull-down at pull strength (section 4.6.4).
    Tri0,
    /// `tri1`: a pull-up at pull strength.
    Tri1,
    /// `supply0`: a constant 0 at supply strength (section 4.6.6).
    Supply0,
    /// `supply1`: a constant 1 at supply strength.
    Supply1,
    /// `trireg` (section 4.6.3): a bit no driver drives holds its last value
    /// at the charge strength, `Small`, `Medium` or `Large` (section 7.13.2),
    /// and after its charge decay time it decays to `x` (section 7.14.2).
    /// `None` holds the charge for ever (section 4.6.3.2).
    Trireg {
        charge: DigitalStrengthLevel,
        decay: Option<DigitalChargeDecay>,
    },
}

/// A `trireg`'s charge decay time: `ticks` of `10^exponent` seconds, the
/// precision of the design it was lowered in. Carried with its exponent so a
/// linked design, whose precision may be finer, reads it exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DigitalChargeDecay {
    pub ticks: u64,
    pub exponent: i8,
}

impl DigitalChargeDecay {
    /// The decay time in ticks of `10^precision` seconds, or `None` when it
    /// is not a whole number of them or does not fit.
    pub fn ticks_at(self, precision: i8) -> Option<u64> {
        let finer = u32::try_from(i32::from(self.exponent) - i32::from(precision)).ok()?;
        self.ticks.checked_mul(10_u64.checked_pow(finer)?)
    }
}

/// One net whose type is not `wire`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalTypedNet {
    pub signal: DigitalSignalId,
    pub net_type: DigitalNetType,
}

/// One driver written with a drive strength.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalDriverStrength {
    pub driver: DigitalDriverId,
    pub strength: DigitalDriveStrength,
}

/// How a gated driver turns its data and enable into a contribution.
///
/// The gate's own inversions are already in the operands: `notif` writes the
/// inverted data and the active-low gates write the inverted control, so an
/// enable of 1 always means "on".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DigitalGateKind {
    /// `bufif0`, `bufif1`, `notif0`, `notif1` (IEEE 1364-2005 section 7.5):
    /// the data at the driver's drive strength, `L`/`H` under an unknown
    /// enable, and a `z` data bit driving `x`.
    Tristate,
    /// `nmos`, `pmos` and their `r` forms (sections 7.6 and 7.12): the data at
    /// the strength it arrives with, reduced, and `z` passing as `z`.
    Mos { resistive: bool },
    /// One direction of `tran`, `tranif0`, `tranif1` and their `r` forms
    /// (sections 7.6 and 7.12). The two drivers of one switch join their net
    /// bits into a switch island, which the store resolves as a whole: each
    /// driver contributes what the island passes through it from its `source`,
    /// never the data it wrote.
    Tran { resistive: bool },
}

/// One driver written by a gate primitive with an enable.
///
/// Its driver write carries the enable (see `CfgValueKind::DigitalDriverWrite`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalGatedDriver {
    pub driver: DigitalDriverId,
    pub kind: DigitalGateKind,
    /// The net bit a MOS switch passes, when its data terminal names one; the
    /// switch passes that net's strength rather than a strong drive. Always
    /// present for a bidirectional switch, whose terminals are net bits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<DigitalWriteTarget>,
}

/// What the plan says about strengths and net types beyond `wire`.
///
/// Empty for a design that names neither, which is what keeps every net of such
/// a design on the store's four-state resolution.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DigitalStrengthPlan {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nets: Vec<DigitalTypedNet>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drivers: Vec<DigitalDriverStrength>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gates: Vec<DigitalGatedDriver>,
}

impl DigitalStrengthPlan {
    pub fn is_empty(&self) -> bool {
        self.nets.is_empty() && self.drivers.is_empty() && self.gates.is_empty()
    }
}

/// The delays of a driver or a net, one per transition (IEEE 1364-2005
/// section 7.14): ticks of `10^exponent` seconds, the precision of the design
/// it was lowered in, carried with its exponent so a linked design, whose
/// precision may be finer, reads them exactly.
///
/// A change to 1 takes `rise`, to 0 `fall`, to `z` `turn_off`, and to `x` the
/// least of the three. For a controlled bidirectional switch the change is
/// its control's: `rise` turns it on and `fall` off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DigitalTransitionDelay {
    pub rise: u64,
    pub fall: u64,
    pub turn_off: u64,
    pub exponent: i8,
    /// When present, evaluate this plan-local expression at the input
    /// transition in place of the fixed delays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expression: Option<u32>,
}

/// One gate, continuous assignment or net delay. All components are read
/// together at the transition and converted using the declaring module's
/// time scale, including after hierarchy linking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigitalDelayExpression {
    pub evaluator: CfgDigitalProcess,
    pub components: Vec<ValueId>,
}

impl DigitalTransitionDelay {
    /// The rise, fall and turn-off delays in ticks of `10^precision` seconds,
    /// or `None` when one is not a whole number of them or does not fit.
    pub fn ticks_at(self, precision: i8) -> Option<[u64; 3]> {
        let finer = u32::try_from(i32::from(self.exponent) - i32::from(precision)).ok()?;
        let scale = 10_u64.checked_pow(finer)?;
        Some([
            self.rise.checked_mul(scale)?,
            self.fall.checked_mul(scale)?,
            self.turn_off.checked_mul(scale)?,
        ])
    }
}

/// A continuous assignment's or a gate's delay on its driver (sections 6.1.3
/// and 7.14): an inertial delay, which drops a pulse shorter than itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalDriverDelay {
    pub driver: DigitalDriverId,
    pub delay: DigitalTransitionDelay,
}

/// A net delay (section 6.1.3): a second inertial stage, on the value the
/// net's drivers resolve to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalNetDelay {
    pub signal: DigitalSignalId,
    pub delay: DigitalTransitionDelay,
}

/// A module path delay (IEEE 1364-2005 section 14) from one source port to
/// one destination net.
///
/// A change of the destination's resolved value is due its transition's
/// delay after the source last changed, or at once when that is past: the
/// larger of the path delay and the distributed delays already behind the
/// value (section 14.4). Of several paths to one destination, those whose
/// source changed last decide, and among them the least delay (as Icarus
/// Verilog selects); a conditional path counts unless its condition net is
/// 0 (an `x` or `z` condition is true, section 14.2.4.1), and an `ifnone`
/// path only while no conditional path to its destination does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalModulePath {
    pub source: DigitalSignalId,
    pub destination: DigitalSignalId,
    /// Each destination bit has its own path from the corresponding source
    /// bit (IEEE 1364-2005 §14.2.5). Scalar paths need no distinction.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parallel: bool,
    /// An edge-sensitive path counts only this edge of its source bit
    /// (the least significant bit for a full connection).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge: Option<DigitalEdge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<DigitalSignalId>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ifnone: bool,
    pub delay: DigitalPathDelay,
    /// `PATHPULSE$` (section 14.6.1): a pulse on the destination narrower
    /// than the first limit is rejected, and one narrower than the second
    /// shows `x`, in the delay's ticks. `None` for the default, both the
    /// delay, which rejects every pulse narrower than it (inertial).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pulse_limits: Option<[u64; 2]>,
    /// `pulsestyle_ondetect` on the destination (section 14.6.4.1): a
    /// pulse shown as `x` starts when it is detected, not at its leading
    /// edge's due time.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub on_detect: bool,
    /// `showcancelled` on the destination (section 14.6.4.2): a trailing
    /// edge due before its leading edge shows `x` between them rather than
    /// cancelling both.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub show_cancelled: bool,
    /// The path that delays a timing check's delayed signal (section
    /// 15.8): it runs with timing checks, not with module path delays.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delayed_signal: bool,
}

/// A module path's delay for each transition of its destination (IEEE
/// 1364-2005 section 14.3, table 14-3), in the order 01, 10, 0z, z1, 1z, z0,
/// 0x, x1, 1x, x0, xz, zx: ticks of `10^exponent` seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DigitalPathDelay {
    pub transitions: [u64; 12],
    pub exponent: i8,
}

impl DigitalPathDelay {
    /// Expand the transition list shared by `specify` and SDF. A signed
    /// SDF increment uses the same transition rules as an absolute path.
    pub fn transition_values<T: Copy + Ord>(ticks: &[T]) -> Option<[T; 12]> {
        Some(match *ticks {
            [t01, t10, t0z, tz1, t1z, tz0, t0x, tx1, t1x, tx0, txz, tzx] => {
                [t01, t10, t0z, tz1, t1z, tz0, t0x, tx1, t1x, tx0, txz, tzx]
            }
            _ => {
                let [t01, t10, t0z, tz1, t1z, tz0] = match *ticks {
                    [t] => [t; 6],
                    [rise, fall] => [rise, fall, rise, rise, fall, fall],
                    [rise, fall, off] => [rise, fall, off, rise, off, fall],
                    [t01, t10, t0z, tz1, t1z, tz0] => [t01, t10, t0z, tz1, t1z, tz0],
                    _ => return None,
                };
                [
                    t01,
                    t10,
                    t0z,
                    tz1,
                    t1z,
                    tz0,
                    t01.min(t0z),
                    t01.max(tz1),
                    t10.min(t1z),
                    t10.max(tz0),
                    t0z.max(t1z),
                    tz1.min(tz0),
                ]
            }
        })
    }

    /// The twelve delays in ticks of `10^precision` seconds, or `None` when
    /// one is not a whole number of them or does not fit.
    pub fn ticks_at(self, precision: i8) -> Option<[u64; 12]> {
        let finer = u32::try_from(i32::from(self.exponent) - i32::from(precision)).ok()?;
        let scale = 10_u64.checked_pow(finer)?;
        let mut ticks = [0; 12];
        for (tick, delay) in ticks.iter_mut().zip(self.transitions) {
            *tick = delay.checked_mul(scale)?;
        }
        Some(ticks)
    }
}

/// The authored terminals and declaring scope survive port collapsing.
/// Back-annotation distinguishes two paths even when the same parent net
/// drives both input pins or a variable output drives a separate net.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalTimingSite {
    pub scope: DigitalScopeId,
    pub target: DigitalTimingTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DigitalTimingTarget {
    /// A point-to-point receiver stage. Its source is the connected net.
    Port { index: u32, pin: SmolStr },
    /// A named output port and the net it drives in the parent scope.
    Output {
        pin: SmolStr,
        signal: DigitalSignalId,
    },
    Path {
        index: u32,
        source: SmolStr,
        destination: SmolStr,
        /// A scalar condition written directly as a pin.
        condition: Option<SmolStr>,
    },
    Check {
        index: u32,
        reference: SmolStr,
        data: Option<SmolStr>,
    },
}

/// Every delayed driver and net, every module path and every timing check.
/// Empty for a design with none, which is every design that existed before
/// this table did.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DigitalDelayPlan {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drivers: Vec<DigitalDriverDelay>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nets: Vec<DigitalNetDelay>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expressions: Vec<DigitalDelayExpression>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<DigitalModulePath>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<DigitalTimingCheck>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sites: Vec<DigitalTimingSite>,
}

impl DigitalDelayPlan {
    /// Whether no driver, net or module path is delayed; timing checks
    /// delay nothing.
    pub fn is_empty(&self) -> bool {
        self.drivers.is_empty() && self.nets.is_empty() && self.paths.is_empty()
    }

    /// Whether a written plan may leave this table out. A table of timing
    /// checks alone delays nothing, but it still has its checks to keep.
    fn holds_nothing(&self) -> bool {
        self.is_empty() && self.checks.is_empty() && self.expressions.is_empty()
    }
}

/// A timing check (IEEE 1364-2005 section 15) on discrete signals, its
/// limits in ticks of `10^exponent` seconds. A negative limit of
/// `$setuphold`, `$recrem` or `$nochange` narrows its window from that side
/// (section 15.8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalTimingCheck {
    pub kind: DigitalTimingCheckKind,
    pub reference: DigitalCheckEvent,
    /// The data event; `$period` and `$width` have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<DigitalCheckEvent>,
    /// The limit, or `$setuphold`'s setup and hold, `$recrem`'s recovery
    /// and removal, `$nochange`'s start and end edge offsets, `$width`'s
    /// limit and threshold; 0 where a check has no second.
    pub limits: [i64; 2],
    pub exponent: i8,
    /// Whether a negative limit was taken as 0 because the two limits
    /// summed to no more than 0, which the host warns of.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub limit_zeroed: bool,
    /// `$setuphold`'s and `$recrem`'s delayed reference and data delays,
    /// in the limits' ticks (section 15.5.1): the least that leave every
    /// check naming the same delayed signals both limits non-negative. The
    /// delayed signals meet where the data event follows the reference
    /// event by `delays[0] - delays[1]`. Zero for every other check.
    #[serde(default, skip_serializing_if = "no_delays")]
    pub delays: [i64; 2],
    /// Whether a negative limit was taken as 0 because no delays satisfied
    /// it and the limits of the checks sharing its delayed signals (section
    /// 15.5.1), which the host warns of.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub limits_inconsistent: bool,
    /// `$setuphold`'s and `$recrem`'s timestamp and timecheck conditions
    /// (section 15.5.2): an event records its tick only while the first
    /// holds, and checks the other event's last tick only while the second
    /// does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp_condition: Option<DigitalCheckCondition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timecheck_condition: Option<DigitalCheckCondition>,
    /// The `reg` toggled on each violation (section 15.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notifier: Option<DigitalSignalId>,
    /// `$timeskew`'s and `$fullskew`'s `event_based_flag`: a violation is
    /// reported at the late event rather than when the limit elapses
    /// (section 15.3).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub event_based: bool,
    /// Their `remain_active_flag`: an event-based check stays active after
    /// a violation instead of going dormant until its next timestamp event.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remain_active: bool,
    /// The check as a violation names it: `u1: $setup(d, posedge c, 2)`.
    pub label: String,
    pub span: SourceSpanRef,
    /// Where the check was written, once a source map has resolved the span.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<DigitalSourceLine>,
}

fn no_delays(delays: &[i64; 2]) -> bool {
    *delays == [0, 0]
}

/// Which timing check (IEEE 1364-2005 sections 15.2 and 15.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DigitalTimingCheckKind {
    Setup,
    Hold,
    SetupHold,
    Recovery,
    Removal,
    RecRem,
    Skew,
    TimeSkew,
    FullSkew,
    Period,
    Width,
    NoChange,
}

/// A timing check's reference or data event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalCheckEvent {
    pub signal: DigitalSignalId,
    /// The transitions of the least significant bit of `bits` that count,
    /// one bit each in table 14-3's order; `None` counts every change of
    /// `bits`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edges: Option<u16>,
    /// The `&&&` condition: the event counts only while it holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<DigitalCheckCondition>,
    /// The bits a bit- or part-select of the terminal names (A.7.5.3);
    /// `None` for the whole signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bits: Option<DigitalCheckBits>,
}

/// Bits `low` up to `low + width` of a signal's storage, `low` its least
/// significant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalCheckBits {
    pub low: u32,
    pub width: u32,
}

/// A timing check condition (IEEE 1364-2005 section 15.6) on a signal's
/// least significant bit: it holds while the bit is `enabling`, and while it
/// is `x` or `z` only if `unknown_enables` (OVI Verilog LRM 1.0 B.9.10: the
/// nondeterministic `==` and `!=` only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalCheckCondition {
    pub signal: DigitalSignalId,
    pub enabling: bool,
    pub unknown_enables: bool,
}

/// A `%v` operand that names a whole net, so its strengths can be printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalOperandNet {
    pub operand: u32,
    pub signal: DigitalSignalId,
}

/// Exact elaboration value for a scalar parameter outside the analog numeric ABI.
/// Changing it requires source specialization, including all shapes and processes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalElaborationParameter {
    /// Explicit source assignment, including an assignment equal to the default.
    pub is_given: bool,
    pub name: SmolStr,
    pub aliases: Vec<SmolStr>,
    pub is_public: bool,
    pub scope: crate::semantic::ParameterScope,
    pub also_model: bool,
    pub value: super::digital_value::FourStateValue,
    pub signed: bool,
    #[serde(default)]
    pub bounds: Option<crate::semantic::VectorBounds>,
}

/// One bit in normalized storage order (zero is the least significant bit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DigitalNetBit {
    pub signal: DigitalSignalId,
    pub bit: u32,
}

/// An electrical identity between wire bits, not a value-copying driver.
/// Transitive aliases retain every original driver's independent contribution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalBitAlias {
    pub left: DigitalNetBit,
    pub right: DigitalNetBit,
    pub span: SourceSpanRef,
}

/// Two views of one real-valued net. Original drivers resolve together;
/// the connection does not add a continuous-assignment driver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalRealAlias {
    pub left: DigitalSignalId,
    pub right: DigitalSignalId,
    pub span: SourceSpanRef,
}

/// A port of an instance that a port connection joined to the net it
/// connects (IEEE 1364-2005 section 12.3.10): another name of that net, in
/// the port's own scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalSignalAlias {
    pub signal: DigitalSignalId,
    /// The port's hierarchical name, as a signal of the plan is named
    /// (`u1.a`).
    pub name: SmolStr,
}

/// An object with package lifetime. All module imports share this
/// storage, including unqualified aliases and separately linked roots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalPackageVariable {
    pub name: SmolStr,
    pub signal: DigitalSignalId,
    pub initializer: Option<DigitalProcessId>,
}

/// Successful elaboration retains the non-terminating checks so a cached
/// plan reports the same diagnostics as one freshly compiled from source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalElaborationMessage {
    pub severity: DigitalElaborationSeverity,
    pub scope: DigitalScopeId,
    pub text: String,
    pub span: SourceSpanRef,
    pub origin: Option<DigitalSourceLine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DigitalElaborationSeverity {
    Info,
    Warning,
}

/// The discrete-domain half of a module, lowered.
///
/// Lifted out beside the analog body rather than folded into it, for the same
/// reason [`CanonicalNoiseSourcePlan`] is: the two are evaluated by different
/// machinery at different times, and a consumer of one should not have to walk
/// past the other. A module with no digital content carries an empty plan and
/// serializes to nothing.
///
/// [`CanonicalNoiseSourcePlan`]: super::noise::CanonicalNoiseSourcePlan
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CanonicalDigitalPlan {
    /// Delays in this plan are already rounded and expressed in these ticks.
    pub timing: crate::time_scale::DigitalTiming,
    /// BLAKE3 identity of the complete lowered plan. Validate after decoding or
    /// editing an artifact, then keep it immutable throughout execution.
    #[serde(default)]
    pub content_identity: [u8; 32],
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub elaboration_parameters: Vec<DigitalElaborationParameter>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub elaboration_messages: Vec<DigitalElaborationMessage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub package_variables: Vec<DigitalPackageVariable>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<DigitalSignal>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arrays: Vec<DigitalArray>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bit_aliases: Vec<DigitalBitAlias>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub real_aliases: Vec<DigitalRealAlias>,
    /// The ports joined to the net their instance connects them to, which
    /// have no signal of their own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signal_aliases: Vec<DigitalSignalAlias>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub processes: Vec<CfgDigitalProcess>,
    /// Every continuous driver in the module, in declaration order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drivers: Vec<DigitalDriver>,
    /// Every continuous-domain potential or flow a process reads, in first-appearance
    /// order (Verilog-AMS LRM 2.4 section 7.3.3).
    ///
    /// Empty for a design with no cross-domain read, which is every design
    /// that existed before this table did, so an artifact serialized without
    /// it decodes unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub analog_probes: Vec<DigitalAnalogProbe>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub absdelta: Vec<DigitalAbsDeltaObserver>,
    /// A connect module's `driver_update` subscriptions, one per port a
    /// process waits on that way.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub driver_updates: Vec<DigitalDriverUpdate>,
    /// Hierarchical scopes a system call can name (`%m`), root first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<DigitalScope>,
    /// The scopes in `scopes` that stand for another top-level module or an
    /// instance in it (`$printtimescale(othertop)`): named here, held there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_scopes: Vec<DigitalScopeId>,
    /// Every parameter, local parameter and generate loop index of the
    /// design with its value, by the scope declaring it, when the design
    /// calls `$dumpvars`, which lists them; empty otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dump_parameters: Vec<DigitalDumpParameter>,
    /// Storage this plan gave a hierarchical name that starts at another
    /// top-level module (IEEE 1364-2005 section 12.5). Linking the roots
    /// joins each to the signal it names; a plan that keeps one unjoined is
    /// not a whole design.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_signals: Vec<DigitalExternalSignal>,
    /// Routines this plan calls in another top-level module (sections 10.2.2
    /// and 10.4.3), each a stand-in in `routines` that takes the call's
    /// arguments and does nothing. Linking the roots binds every call to the
    /// routine it stands for; a plan that keeps one unbound is not a whole
    /// design.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_routines: Vec<DigitalExternalRoutine>,
    /// The order a discrete testbench starts its processes at time zero:
    /// every process once, an instance's children before its own processes,
    /// as Icarus Verilog elaborates them. Empty when it is the id order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub start_order: Vec<DigitalProcessId>,
    /// One entry per system task or function call site (IEEE 1364-2005
    /// section 17), in lowering order. A call node names its entry here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub system_calls: Vec<DigitalSystemCall>,
    /// The argument functions of `$strobe` and `$monitor` sites, which the
    /// host evaluates in the monitor region rather than at the call.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observers: Vec<DigitalObserver>,
    /// Bounded concurrent assertions, evaluated after the active regions settle.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<super::digital_properties::DigitalProperty>,
    /// Clocking events and the input samples to publish before each event.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clocking: Vec<super::digital_clocking::DigitalClockingBlock>,
    /// Every task and function of the design, per instance, in elaboration
    /// order. A call names its entry here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routines: Vec<DigitalRoutine>,
    /// The resolution functions of the design's nettypes (IEEE 1800-2017
    /// section 6.6.7), in the order the nets first name them. A real net
    /// whose resolution is [`DigitalRealResolution::Function`] names its
    /// entry here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub real_resolvers: Vec<DigitalRealResolver>,
    /// One entry per `force`, `release`, procedural `assign` or `deassign`
    /// statement (IEEE 1364-2005 section 9.3), in lowering order. A
    /// [`CfgValueKind::DigitalOverride`](super::cfg::CfgValueKind::DigitalOverride)
    /// node names its entry here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overrides: Vec<DigitalOverride>,
    /// Pure digital operands of analog event controls, evaluated at the write.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub analog_event_expressions: Vec<AnalogEventExpression>,
    /// Net types and drive strengths (IEEE 1364-2005 sections 4.6 and 7.9).
    #[serde(default, skip_serializing_if = "DigitalStrengthPlan::is_empty")]
    pub strength: DigitalStrengthPlan,
    /// Delays on drivers and nets (IEEE 1364-2005 sections 6.1.3 and 7.14).
    #[serde(default, skip_serializing_if = "DigitalDelayPlan::holds_nothing")]
    pub delays: DigitalDelayPlan,
}

/// Dense identity of one procedural continuous assignment statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DigitalOverrideId(pub u32);

impl DigitalOverrideId {
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

impl std::fmt::Display for DigitalOverrideId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "override#{}", self.0)
    }
}

/// One bit range a procedural continuous assignment names: a whole variable,
/// a whole net, or a constant bit- or part-select of a net (IEEE 1364-2005
/// section 9.3.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalOverrideTarget {
    pub target: DigitalWriteTarget,
    /// Bits the target covers; zero for a real variable or net.
    pub width: u32,
}

/// A computed value shared across every analog guard observing it.
/// Each slot is a private address in the existing digital edge latch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnalogEventExpression {
    pub slots: Vec<DigitalSignalId>,
    pub value: DigitalOverrideValue,
}

/// The right-hand side of a `force` or procedural `assign`.
///
/// Continuous (sections 9.3.1 and 9.3.2): the host evaluates it when the
/// statement executes and again whenever one of its operands changes, for as
/// long as the override it installed is in effect. Like an observer it reads
/// only signals — every process-local it names was promoted to signal storage
/// — so it runs outside any activation of the process that wrote it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigitalOverrideValue {
    /// The function computing the value, carried as a process so a user
    /// function call inside it returns to a function the interpreter knows.
    /// It is not one of the plan's processes and never runs as one.
    pub evaluator: CfgDigitalProcess,
    /// The value the function leaves: the concatenated targets' total width,
    /// or a real for a real target.
    pub result: ValueId,
    /// Every signal the right-hand side reads, ascending.
    pub dependencies: Vec<DigitalSignalId>,
}

/// One `force`, `release`, procedural `assign` or `deassign` statement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigitalOverride {
    pub id: DigitalOverrideId,
    pub kind: crate::ast::ProceduralContinuousKind,
    /// The targets, most significant first, as a concatenation names them.
    pub targets: Vec<DigitalOverrideTarget>,
    /// `Some` exactly for `force` and `assign`.
    pub value: Option<DigitalOverrideValue>,
    pub span: SourceSpanRef,
}

impl DigitalOverride {
    /// The targets' total width.
    pub fn width(&self) -> u32 {
        self.targets.iter().map(|target| target.width).sum()
    }
}

/// Dense identity of one system task or function call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DigitalSystemCallId(pub u32);

impl DigitalSystemCallId {
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

impl std::fmt::Display for DigitalSystemCallId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "site#{}", self.0)
    }
}

/// Dense identity of one hierarchical scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DigitalScopeId(pub u32);

impl DigitalScopeId {
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// What kind of declarative region a scope is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DigitalScopeKind {
    /// A module instance (or the root module).
    Module,
    /// A named `begin : name` block (IEEE 1364-2005 section 9.8.3).
    Block,
    /// A generate block (section 12.4).
    Generate,
    /// A task's body (section 10.2).
    Task,
    /// A function's body (section 10.4).
    Function,
}

/// A signal of this plan that stands for one of another top-level module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalExternalSignal {
    pub signal: DigitalSignalId,
    /// The top-level module that holds the signal.
    pub root: SmolStr,
    /// The signal's name in that module's plan (`flag`, `u.flag`).
    pub name: SmolStr,
}

/// A routine of this plan that stands for one of another top-level module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalExternalRoutine {
    pub routine: DigitalRoutineId,
    /// The top-level module that holds the routine.
    pub root: SmolStr,
    /// The routine's scope below that module (`t`, `u.t`).
    pub name: SmolStr,
}

/// One hierarchical scope, named the way `%m` prints it (IEEE 1364-2005
/// section 17.1.1.4): the full path including the root module name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalScope {
    pub id: DigitalScopeId,
    pub parent: Option<DigitalScopeId>,
    pub path: SmolStr,
    /// The definition name of the module instance this scope belongs to.
    pub module: SmolStr,
    pub kind: DigitalScopeKind,
    /// That module's `timescale` (`$printtimescale`, `%t`).
    pub time_scale: crate::time_scale::ModuleTimeScale,
}

/// One parameter, local parameter or generate loop index in the scope that
/// declares it, with its elaborated value: what `$dumpvars` lists as a
/// `parameter` variable (IEEE 1364-2005 section 18.2.3.8).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigitalDumpParameter {
    pub scope: DigitalScopeId,
    pub name: SmolStr,
    pub value: DigitalParameterValue,
}

/// A parameter's elaborated value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DigitalParameterValue {
    FourState(super::digital_value::FourStateValue),
    Real(f64),
}

/// The radix a display-family task formats an unformatted argument in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DigitalRadix {
    Decimal,
    Binary,
    Octal,
    Hex,
}

impl DigitalRadix {
    const fn suffix(self) -> &'static str {
        match self {
            Self::Decimal => "",
            Self::Binary => "b",
            Self::Octal => "o",
            Self::Hex => "h",
        }
    }

    fn from_suffix(suffix: &str) -> Option<Self> {
        Some(match suffix {
            "" => Self::Decimal,
            "b" => Self::Binary,
            "o" => Self::Octal,
            "h" => Self::Hex,
            _ => return None,
        })
    }
}

/// The P2 lane that implements a system call kind's host behaviour.
///
/// Every kind of design P2 section 1.3 is registered and lowered now, so a
/// later lane changes only the host. A kind whose lane has not landed is
/// refused when it runs, naming the lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DigitalSystemLane {
    /// Display, control, severity, random and plusargs.
    Effects,
    /// File I/O, `$sformat`, `$readmem*` and VCD tasks.
    Files,
}

/// How a system call uses one argument position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigitalArgumentUse {
    /// Read (a value, a string literal, or an empty argument).
    Input,
    /// Written: the position must be a variable target.
    Output,
    /// Read and written back (`$random(seed)`).
    InOut,
    /// A whole unpacked array the host writes (`$readmemh`).
    ArrayOutput,
    /// A whole unpacked array, or else a variable written as an [`Output`]
    /// (`$fread`, IEEE 1364-2005 section 17.2.4.4, which loads a memory or
    /// a reg).
    ///
    /// [`Output`]: DigitalArgumentUse::Output
    ArrayOrOutput,
    /// A scope or signal named rather than read (`$dumpvars`, `$printtimescale`).
    Reference,
}

/// The side-effect-free actions supported on deferred immediate assertions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeferredDiagnostic {
    Info,
    Warning,
    Error,
}

impl DeferredDiagnostic {
    pub(crate) fn from_task(name: &str) -> Option<Self> {
        Some(match name {
            "$info" => Self::Info,
            "$warning" => Self::Warning,
            "$error" => Self::Error,
            _ => return None,
        })
    }

    fn task(self) -> &'static str {
        match self {
            Self::Info => "$info",
            Self::Warning => "$warning",
            Self::Error => "$error",
        }
    }
}

/// Every system task and function the digital subset registers (design P2
/// section 1.3). Pure functions (`$signed`, `$clog2`, math, conversions) are
/// not here: they are ordinary operators of the expression graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DigitalSystemCallKind {
    Display(DigitalRadix),
    Write(DigitalRadix),
    Strobe(DigitalRadix),
    Monitor(DigitalRadix),
    MonitorOn,
    MonitorOff,
    Finish,
    Stop,
    TimeFormat,
    PrintTimeScale,
    Info,
    Warning,
    Error,
    Fatal,
    Random,
    DistUniform,
    DistNormal,
    DistExponential,
    DistPoisson,
    DistChiSquare,
    DistT,
    DistErlang,
    Urandom,
    UrandomRange,
    TestPlusargs,
    ValuePlusargs,
    Fopen,
    Fclose,
    Fdisplay(DigitalRadix),
    Fwrite(DigitalRadix),
    Fstrobe(DigitalRadix),
    Fmonitor(DigitalRadix),
    Fflush,
    Fgetc,
    Ungetc,
    Fgets,
    Fscanf,
    Sscanf,
    Fread,
    Ftell,
    Fseek,
    Rewind,
    Feof,
    Ferror,
    Sformat,
    Swrite(DigitalRadix),
    Readmemb,
    Readmemh,
    Dumpfile,
    Dumpvars,
    Dumpon,
    Dumpoff,
    Dumpall,
    Dumplimit,
    Dumpflush,
    SdfAnnotate,
    /// Internal, operand-free report. The host defers publication until the
    /// active region set has settled (IEEE 1800-2017 12.4.2.1 and 12.5.3).
    DecisionViolation {
        qualifier: crate::ast::DecisionQualifier,
        conditional: bool,
        overlap: bool,
    },
    /// Report a captured assertion decision after the process has settled.
    DeferredReport {
        postponed: bool,
        diagnostic: DeferredDiagnostic,
    },
    /// Record one immediate cover observation and return success.
    ImmediateCover,
    /// Count a simple immediate assert or assume without emitting a report.
    ImmediateCheck {
        assumption: bool,
        labeled: bool,
    },
}

/// Whitespace prevents source text from spelling this internal function.
pub(crate) const IMMEDIATE_COVER: &str = "$rspice immediate cover";

impl DigitalSystemCallKind {
    /// The kind a `$name` spells, or `None` for a name outside the subset.
    pub fn from_name(name: &str) -> Option<Self> {
        // Whitespace keeps the parser's internal names out of HDL source.
        if let Some(action) = name.strip_prefix("$rspice deferred ") {
            let (phase, task) = action.split_once(' ')?;
            return Some(Self::DeferredReport {
                postponed: match phase {
                    "final" => true,
                    "#0" => false,
                    _ => return None,
                },
                diagnostic: DeferredDiagnostic::from_task(task)?,
            });
        }
        let radix = |prefix: &str| {
            name.strip_prefix(prefix)
                .and_then(DigitalRadix::from_suffix)
        };
        if let Some(radix) = radix("$display") {
            return Some(Self::Display(radix));
        }
        if let Some(radix) = radix("$write") {
            return Some(Self::Write(radix));
        }
        if let Some(radix) = radix("$strobe") {
            return Some(Self::Strobe(radix));
        }
        if let Some(radix) = radix("$monitor") {
            return Some(Self::Monitor(radix));
        }
        if let Some(radix) = radix("$fdisplay") {
            return Some(Self::Fdisplay(radix));
        }
        if let Some(radix) = radix("$fwrite") {
            return Some(Self::Fwrite(radix));
        }
        if let Some(radix) = radix("$fstrobe") {
            return Some(Self::Fstrobe(radix));
        }
        if let Some(radix) = radix("$fmonitor") {
            return Some(Self::Fmonitor(radix));
        }
        if let Some(radix) = radix("$swrite") {
            return Some(Self::Swrite(radix));
        }
        Some(match name {
            "$monitoron" => Self::MonitorOn,
            "$monitoroff" => Self::MonitorOff,
            "$finish" => Self::Finish,
            "$stop" => Self::Stop,
            "$timeformat" => Self::TimeFormat,
            "$printtimescale" => Self::PrintTimeScale,
            "$info" => Self::Info,
            "$warning" => Self::Warning,
            "$error" => Self::Error,
            "$fatal" => Self::Fatal,
            "$random" => Self::Random,
            "$dist_uniform" => Self::DistUniform,
            "$dist_normal" => Self::DistNormal,
            "$dist_exponential" => Self::DistExponential,
            "$dist_poisson" => Self::DistPoisson,
            "$dist_chi_square" => Self::DistChiSquare,
            "$dist_t" => Self::DistT,
            "$dist_erlang" => Self::DistErlang,
            "$urandom" => Self::Urandom,
            "$urandom_range" => Self::UrandomRange,
            "$test$plusargs" => Self::TestPlusargs,
            IMMEDIATE_COVER => Self::ImmediateCover,
            "$rspice immediate assert" => Self::ImmediateCheck {
                assumption: false,
                labeled: false,
            },
            "$rspice immediate assume" => Self::ImmediateCheck {
                assumption: true,
                labeled: false,
            },
            "$rspice labeled assert" => Self::ImmediateCheck {
                assumption: false,
                labeled: true,
            },
            "$rspice labeled assume" => Self::ImmediateCheck {
                assumption: true,
                labeled: true,
            },
            "$value$plusargs" => Self::ValuePlusargs,
            "$fopen" => Self::Fopen,
            "$fclose" => Self::Fclose,
            "$fflush" => Self::Fflush,
            "$fgetc" => Self::Fgetc,
            "$ungetc" => Self::Ungetc,
            "$fgets" => Self::Fgets,
            "$fscanf" => Self::Fscanf,
            "$sscanf" => Self::Sscanf,
            "$fread" => Self::Fread,
            "$ftell" => Self::Ftell,
            "$fseek" => Self::Fseek,
            "$rewind" => Self::Rewind,
            "$feof" => Self::Feof,
            "$ferror" => Self::Ferror,
            "$sformat" => Self::Sformat,
            "$readmemb" => Self::Readmemb,
            "$readmemh" => Self::Readmemh,
            "$dumpfile" => Self::Dumpfile,
            "$dumpvars" => Self::Dumpvars,
            "$dumpon" => Self::Dumpon,
            "$dumpoff" => Self::Dumpoff,
            "$dumpall" => Self::Dumpall,
            "$dumplimit" => Self::Dumplimit,
            "$dumpflush" => Self::Dumpflush,
            "$sdf_annotate" => Self::SdfAnnotate,
            _ => return None,
        })
    }

    /// The spelling a diagnostic names.
    pub fn name(self) -> String {
        let radix = |base: &str, radix: DigitalRadix| format!("{base}{}", radix.suffix());
        match self {
            Self::Display(r) => radix("$display", r),
            Self::Write(r) => radix("$write", r),
            Self::Strobe(r) => radix("$strobe", r),
            Self::Monitor(r) => radix("$monitor", r),
            Self::Fdisplay(r) => radix("$fdisplay", r),
            Self::Fwrite(r) => radix("$fwrite", r),
            Self::Fstrobe(r) => radix("$fstrobe", r),
            Self::Fmonitor(r) => radix("$fmonitor", r),
            Self::Swrite(r) => radix("$swrite", r),
            Self::MonitorOn => "$monitoron".into(),
            Self::MonitorOff => "$monitoroff".into(),
            Self::Finish => "$finish".into(),
            Self::Stop => "$stop".into(),
            Self::TimeFormat => "$timeformat".into(),
            Self::PrintTimeScale => "$printtimescale".into(),
            Self::Info => "$info".into(),
            Self::Warning => "$warning".into(),
            Self::Error => "$error".into(),
            Self::Fatal => "$fatal".into(),
            Self::Random => "$random".into(),
            Self::DistUniform => "$dist_uniform".into(),
            Self::DistNormal => "$dist_normal".into(),
            Self::DistExponential => "$dist_exponential".into(),
            Self::DistPoisson => "$dist_poisson".into(),
            Self::DistChiSquare => "$dist_chi_square".into(),
            Self::DistT => "$dist_t".into(),
            Self::DistErlang => "$dist_erlang".into(),
            Self::Urandom => "$urandom".into(),
            Self::UrandomRange => "$urandom_range".into(),
            Self::TestPlusargs => "$test$plusargs".into(),
            Self::DeferredReport {
                postponed,
                diagnostic,
            } => format!(
                "$rspice deferred {} {}",
                if postponed { "final" } else { "#0" },
                diagnostic.task()
            ),
            Self::ImmediateCover => IMMEDIATE_COVER.into(),
            Self::ImmediateCheck {
                assumption,
                labeled,
            } => format!(
                "$rspice {} {}",
                if labeled { "labeled" } else { "immediate" },
                if assumption { "assume" } else { "assert" }
            ),
            Self::ValuePlusargs => "$value$plusargs".into(),
            Self::Fopen => "$fopen".into(),
            Self::Fclose => "$fclose".into(),
            Self::Fflush => "$fflush".into(),
            Self::Fgetc => "$fgetc".into(),
            Self::Ungetc => "$ungetc".into(),
            Self::Fgets => "$fgets".into(),
            Self::Fscanf => "$fscanf".into(),
            Self::Sscanf => "$sscanf".into(),
            Self::Fread => "$fread".into(),
            Self::Ftell => "$ftell".into(),
            Self::Fseek => "$fseek".into(),
            Self::Rewind => "$rewind".into(),
            Self::Feof => "$feof".into(),
            Self::Ferror => "$ferror".into(),
            Self::Sformat => "$sformat".into(),
            Self::Readmemb => "$readmemb".into(),
            Self::Readmemh => "$readmemh".into(),
            Self::Dumpfile => "$dumpfile".into(),
            Self::Dumpvars => "$dumpvars".into(),
            Self::Dumpon => "$dumpon".into(),
            Self::Dumpoff => "$dumpoff".into(),
            Self::Dumpall => "$dumpall".into(),
            Self::Dumplimit => "$dumplimit".into(),
            Self::Dumpflush => "$dumpflush".into(),
            Self::SdfAnnotate => "$sdf_annotate".into(),
            Self::DecisionViolation {
                qualifier,
                conditional,
                overlap,
            } => {
                use crate::ast::DecisionQualifier;
                let qualifier = match qualifier {
                    DecisionQualifier::Unique => "unique",
                    DecisionQualifier::Unique0 => "unique0",
                    DecisionQualifier::Priority => "priority",
                };
                let decision = if conditional { "if" } else { "case" };
                let reason = if overlap {
                    "multiple matching branches"
                } else {
                    "no matching branch"
                };
                format!("{qualifier} {decision} violation: {reason}")
            }
        }
    }

    /// The lane whose host implements this kind.
    pub const fn lane(self) -> DigitalSystemLane {
        match self {
            Self::Fopen
            | Self::Fclose
            | Self::Fdisplay(_)
            | Self::Fwrite(_)
            | Self::Fstrobe(_)
            | Self::Fmonitor(_)
            | Self::Fflush
            | Self::Fgetc
            | Self::Ungetc
            | Self::Fgets
            | Self::Fscanf
            | Self::Sscanf
            | Self::Fread
            | Self::Ftell
            | Self::Fseek
            | Self::Rewind
            | Self::Feof
            | Self::Ferror
            | Self::Sformat
            | Self::Swrite(_)
            | Self::Readmemb
            | Self::Readmemh
            | Self::Dumpfile
            | Self::Dumpvars
            | Self::Dumpon
            | Self::Dumpoff
            | Self::Dumpall
            | Self::Dumplimit
            | Self::Dumpflush => DigitalSystemLane::Files,
            _ => DigitalSystemLane::Effects,
        }
    }

    /// Whether a call returns a value (IEEE 1364-2005 section 17's system
    /// *functions*). A function may also be enabled as a task, which discards
    /// its value but still performs its outputs.
    pub const fn is_function(self) -> bool {
        matches!(
            self,
            Self::Random
                | Self::DistUniform
                | Self::DistNormal
                | Self::DistExponential
                | Self::DistPoisson
                | Self::DistChiSquare
                | Self::DistT
                | Self::DistErlang
                | Self::Urandom
                | Self::UrandomRange
                | Self::TestPlusargs
                | Self::ImmediateCover
                | Self::ImmediateCheck { .. }
                | Self::ValuePlusargs
                | Self::Fopen
                | Self::Fgetc
                | Self::Ungetc
                | Self::Fgets
                | Self::Fscanf
                | Self::Sscanf
                | Self::Fread
                | Self::Ftell
                | Self::Fseek
                | Self::Rewind
                | Self::Feof
                | Self::Ferror
        )
    }

    /// Whether the value a function returns is signed (IEEE 1364-2005 section
    /// 17.9.1 makes `$random` a signed integer; 1800 section 18.13 makes
    /// `$urandom` unsigned). Every function returns 32 bits.
    pub const fn result_signed(self) -> bool {
        !matches!(self, Self::Urandom | Self::UrandomRange | Self::Fopen)
    }

    /// Whether the call's arguments are evaluated when the monitor region
    /// runs rather than when the call executes (IEEE 1364-2005 sections
    /// 17.1.2 and 17.1.3).
    pub const fn is_observer(self) -> bool {
        matches!(
            self,
            Self::Strobe(_) | Self::Monitor(_) | Self::Fstrobe(_) | Self::Fmonitor(_)
        )
    }

    /// Whether the call formats its arguments the way `$display` does.
    pub const fn formats(self) -> bool {
        matches!(
            self,
            Self::Display(_)
                | Self::Write(_)
                | Self::Strobe(_)
                | Self::Monitor(_)
                | Self::Fdisplay(_)
                | Self::Fwrite(_)
                | Self::Fstrobe(_)
                | Self::Fmonitor(_)
                | Self::Swrite(_)
                | Self::Sformat
                | Self::Info
                | Self::Warning
                | Self::Error
                | Self::Fatal
        )
    }

    /// First operand allowed to supply text through a nested $sformatf.
    /// Descriptors, destinations and $sformat's format are separate.
    pub(crate) const fn format_start(self) -> Option<usize> {
        match self {
            Self::Fdisplay(_)
            | Self::Fwrite(_)
            | Self::Fstrobe(_)
            | Self::Fmonitor(_)
            | Self::Swrite(_) => Some(1),
            Self::Sformat => Some(2),
            _ if self.formats() => Some(0),
            _ => None,
        }
    }

    /// Ends the calling thread (IEEE 1364-2005 section 17.4; 1800 section
    /// 20.10 for `$fatal`).
    pub const fn halts(self) -> bool {
        matches!(self, Self::Finish | Self::Stop | Self::Fatal)
    }

    /// The fewest and most arguments a call may be written with. `None` is
    /// unbounded.
    pub const fn arity(self) -> (usize, Option<usize>) {
        match self {
            Self::MonitorOn
            | Self::MonitorOff
            | Self::Dumpon
            | Self::Dumpoff
            | Self::Dumpall
            | Self::Dumpflush
            | Self::DecisionViolation { .. } => (0, Some(0)),
            Self::Finish | Self::Stop => (0, Some(1)),
            Self::TimeFormat => (0, Some(4)),
            Self::PrintTimeScale => (0, Some(1)),
            Self::SdfAnnotate => (1, Some(7)),
            Self::Random | Self::Urandom => (0, Some(1)),
            Self::DistUniform | Self::DistNormal | Self::DistErlang => (3, Some(3)),
            Self::DistExponential | Self::DistPoisson | Self::DistChiSquare | Self::DistT => {
                (2, Some(2))
            }
            Self::UrandomRange => (1, Some(2)),
            Self::TestPlusargs
            | Self::ImmediateCover
            | Self::ImmediateCheck { .. }
            | Self::DeferredReport { .. } => (1, Some(1)),
            Self::ValuePlusargs => (2, Some(2)),
            Self::Fopen => (1, Some(2)),
            Self::Fclose | Self::Fgetc | Self::Ftell | Self::Rewind | Self::Feof => (1, Some(1)),
            Self::Fflush => (0, Some(1)),
            Self::Ungetc | Self::Fgets | Self::Ferror => (2, Some(2)),
            Self::Fseek => (3, Some(3)),
            Self::Fscanf | Self::Sscanf | Self::Sformat => (2, None),
            Self::Fread => (2, Some(4)),
            Self::Readmemb | Self::Readmemh => (2, Some(4)),
            Self::Dumpfile | Self::Dumplimit => (1, Some(1)),
            Self::Fdisplay(_)
            | Self::Fwrite(_)
            | Self::Fstrobe(_)
            | Self::Fmonitor(_)
            | Self::Swrite(_) => (1, None),
            Self::Fatal => (0, None),
            Self::Display(_)
            | Self::Write(_)
            | Self::Strobe(_)
            | Self::Monitor(_)
            | Self::Info
            | Self::Warning
            | Self::Error
            | Self::Dumpvars => (0, None),
        }
    }

    /// How argument `index` is used.
    pub const fn argument_use(self, index: usize) -> DigitalArgumentUse {
        use DigitalArgumentUse::*;
        match (self, index) {
            (
                Self::Random
                | Self::DistUniform
                | Self::DistNormal
                | Self::DistExponential
                | Self::DistPoisson
                | Self::DistChiSquare
                | Self::DistT
                | Self::DistErlang,
                0,
            ) => InOut,
            (Self::ValuePlusargs, 1) => Output,
            (Self::Fgets | Self::Sformat | Self::Swrite(_), 0) => Output,
            (Self::Ferror, 1) => Output,
            (Self::Fscanf | Self::Sscanf, index) if index >= 2 => Output,
            (Self::Fread, 0) => ArrayOrOutput,
            (Self::Readmemb | Self::Readmemh, 1) => ArrayOutput,
            (Self::Dumpvars, index) if index >= 1 => Reference,
            (Self::PrintTimeScale, 0) | (Self::SdfAnnotate, 1) => Reference,
            _ => Input,
        }
    }
}

/// The type an argument or result value carries across the call boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DigitalValueClass {
    FourState { width: u32, signed: bool },
    Real,
}

/// One argument of a call site, as the host sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DigitalSystemArgument {
    /// An empty argument: `$display(a,,b)` prints a space for it.
    Empty,
    /// A string literal, escapes already decoded (a format or text argument).
    String(SmolStr),
    /// Fold the preceding inputs, including a literal format, into one
    /// string operand. Postfix order keeps nested calls in evaluation order.
    Format { inputs: u32 },
    /// An evaluated operand. `operand` indexes the call node's arguments.
    Value {
        operand: u32,
        class: DigitalValueClass,
    },
    /// A bare `$realtime` call among a formatting call's arguments: a real
    /// operand that, when no format specification consumes it, prints with as
    /// many decimals as the calling module's unit has over its precision
    /// (Icarus: `1.5` under `` `timescale 1ns/100ps ``).
    RealTime { operand: u32 },
    /// A variable written back through `DigitalCallOutput { index: output }`.
    /// `operand` is the value read first, for an in-out argument.
    Output {
        output: u32,
        operand: Option<u32>,
        class: DigitalValueClass,
    },
    /// A whole unpacked array the host writes element by element.
    Array {
        array: DigitalArrayRef,
        class: DigitalValueClass,
    },
    /// A module instance, generate block, named block, task or function
    /// named by a reference argument.
    Scope(DigitalScopeId),
    /// A net or variable named by a reference argument.
    Signal(DigitalSignalId),
    /// A port joined to another scope's net, named by a reference argument:
    /// an index into [`CanonicalDigitalPlan::signal_aliases`].
    Alias(u32),
    /// One unpacked memory word named by `$dumpvars`. The index is
    /// evaluated once when the call selects the word to follow.
    MemoryWord {
        array: DigitalArrayRef,
        operand: u32,
        class: DigitalValueClass,
    },
}

/// The source line a call was written on, for its diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalSourceLine {
    pub file: SmolStr,
    pub line: u32,
}

/// Where a located plan placed its signals, processes and system calls, and
/// where its compile placed the analog code's reads of discrete values, by the
/// byte offset of each one's span in the compiled document. Two sites at one
/// offset are on one line, so they share an entry.
///
/// A replay compiles the expanded text an artifact retained, not the
/// documents that text was expanded from, so it cannot place a site itself;
/// it places each where the artifact's own plan did, which keeps the
/// original's lines and the original's identity.
#[derive(Debug, Clone, Default)]
pub(crate) struct DigitalSourceOrigins(std::collections::BTreeMap<u32, Option<DigitalSourceLine>>);

impl DigitalSourceOrigins {
    pub(crate) fn of(plan: &CanonicalDigitalPlan) -> Self {
        let signals = plan
            .signals
            .iter()
            .map(|signal| (signal.span, &signal.origin));
        let processes = plan
            .processes
            .iter()
            .map(|process| (process.span, &process.origin));
        let calls = plan
            .system_calls
            .iter()
            .map(|call| (call.span, &call.origin));
        Self(
            signals
                .chain(processes)
                .chain(calls)
                .chain(
                    plan.elaboration_messages
                        .iter()
                        .map(|message| (message.span, &message.origin)),
                )
                .chain(
                    plan.properties
                        .iter()
                        .map(|property| (property.span, &property.origin)),
                )
                .filter(|(span, _)| span.source_file_id == 0)
                .map(|(span, origin)| (span.start, origin.clone()))
                .collect(),
        )
    }

    /// Add where the compile placed each analog read of a discrete value
    /// ([`HirModel::discrete_reads`](super::HirModel::discrete_reads)).
    pub(crate) fn with_reads(mut self, reads: &[super::HirDiscreteRead]) -> Self {
        for read in reads {
            if read.span.source_file_id == 0 {
                self.0
                    .entry(read.span.start)
                    .or_insert_with(|| Some(read.origin.clone()));
            }
        }
        self
    }

    /// The place the located plan gave a site at `span`, or `None` when it
    /// had no site there.
    pub(crate) fn get(&self, span: SourceSpanRef) -> Option<Option<DigitalSourceLine>> {
        if span.source_file_id != 0 {
            return None;
        }
        self.0.get(&span.start).cloned()
    }
}

/// One system task or function call site.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigitalSystemCall {
    pub id: DigitalSystemCallId,
    pub kind: DigitalSystemCallKind,
    pub arguments: Vec<DigitalSystemArgument>,
    /// How many `DigitalCallOutput` values the call produces.
    pub outputs: u32,
    /// The value a function call returns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<DigitalValueClass>,
    /// The innermost scope the call is written in (`%m`).
    pub scope: DigitalScopeId,
    /// The owning process's module time scale, which a `%t` argument and
    /// `$timeformat` read their operands in.
    pub time_scale: crate::time_scale::ModuleTimeScale,
    /// `$finish(n)`, `$stop(n)` and `$fatal(n, ...)`'s constant level; the
    /// default 1 when it is omitted. A `$fatal` level is not a display
    /// argument, so it is absent from `arguments`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u8>,
    /// The `$strobe`/`$monitor` argument function, for an observer kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observer: Option<u32>,
    pub span: SourceSpanRef,
    /// Where the call was written, once a source map has resolved the span.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<DigitalSourceLine>,
    /// Value operands that name a whole net, whose strengths `%v` prints
    /// (IEEE 1364-2005 section 17.1.1.5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nets: Vec<DigitalOperandNet>,
}

/// The argument function of a `$strobe` or `$monitor` site.
///
/// Its entry block evaluates the arguments and ends in the site's own
/// `DigitalSystemTask` node, then returns; it never suspends. Every value it
/// reads is a signal — a process-local the arguments name is promoted to
/// signal storage — so it can run outside its process's activation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigitalObserver {
    pub site: DigitalSystemCallId,
    pub process: DigitalProcessId,
    pub function: CfgFunction,
    /// Every signal the arguments read, ascending: a `$monitor` prints when
    /// one of them changes.
    pub dependencies: Vec<DigitalSignalId>,
}

/// An interpolated analog event site. Operands refer to normal analog evaluation
/// slots in expr, delta, time_tol, expr_tol, enable order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigitalAbsDeltaObserver {
    pub time_scale: crate::time_scale::ModuleTimeScale,
    pub signal: DigitalSignalId,
    pub operands: [DigitalAnalogProbeId; 5],
    /// Signed affine margins of the enable window, and whether zero is inside.
    pub enable_bounds: Vec<(DigitalAnalogProbeId, bool)>,
    /// The observer is enabled outside the intersection of the bounds.
    pub enable_outside: bool,
    pub span: SourceSpanRef,
}

impl CanonicalDigitalPlan {
    pub fn is_empty(&self) -> bool {
        self.elaboration_parameters.is_empty() && !self.has_executable_content()
    }

    /// Whether this plan needs a digital runtime. Retained constants still
    /// participate in serialization and identity even without executable work.
    pub fn has_executable_content(&self) -> bool {
        !self.elaboration_messages.is_empty()
            || !self.signals.is_empty()
            || !self.arrays.is_empty()
            || !self.bit_aliases.is_empty()
            || !self.real_aliases.is_empty()
            || !self.processes.is_empty()
            || !self.routines.is_empty()
            || !self.drivers.is_empty()
            || !self.analog_probes.is_empty()
            || !self.absdelta.is_empty()
            || !self.driver_updates.is_empty()
            || !self.analog_event_expressions.is_empty()
    }

    /// Stable representatives for real-net views, including transitive and
    /// repeated connections. Validate endpoint types before unioning them so
    /// decoded artifacts and the runtime use exactly the same identity rules.
    pub fn real_net_representatives(&self) -> Result<Vec<DigitalSignalId>, &'static str> {
        let mut parents: Vec<_> = (0..self.signals.len()).collect();
        fn root(parents: &mut [usize], mut index: usize) -> usize {
            while parents[index] != index {
                parents[index] = parents[parents[index]];
                index = parents[index];
            }
            index
        }
        for alias in &self.real_aliases {
            let left = self
                .signal(alias.left)
                .ok_or("real-net alias names an unknown signal")?;
            let right = self
                .signal(alias.right)
                .ok_or("real-net alias names an unknown signal")?;
            if !left.kind.is_real()
                || left.kind != right.kind
                || left.procedurally_assignable
                || right.procedurally_assignable
            {
                return Err("real-net aliases require nets with the same real resolution");
            }
            let a = root(&mut parents, usize::from(alias.left));
            let b = root(&mut parents, usize::from(alias.right));
            parents[a.max(b)] = a.min(b);
        }
        Ok((0..parents.len())
            .map(|index| DigitalSignalId::from(root(&mut parents, index)))
            .collect())
    }

    /// The probe an id names.
    pub fn analog_probe(&self, id: DigitalAnalogProbeId) -> Option<&DigitalAnalogProbe> {
        self.analog_probes.get(usize::from(id))
    }

    /// Every driver of one net, in declaration order.
    ///
    /// What a resolver iterates: a net with two of these needs both
    /// contributions combined, and a net with one needs no resolution at all.
    pub fn drivers_of(&self, signal: DigitalSignalId) -> impl Iterator<Item = &DigitalDriver> {
        self.drivers
            .iter()
            .filter(move |driver| driver.id.signal == signal)
    }

    pub fn signal(&self, id: DigitalSignalId) -> Option<&DigitalSignal> {
        self.signals.get(usize::from(id))
    }

    pub fn process(&self, id: DigitalProcessId) -> Option<&CfgDigitalProcess> {
        self.processes
            .get(usize::from(id))
            .filter(|process| process.id == id)
    }

    pub fn routine(&self, id: DigitalRoutineId) -> Option<&DigitalRoutine> {
        self.routines
            .get(id.index())
            .filter(|routine| routine.id == id)
    }

    pub fn real_resolver(&self, id: DigitalRealResolverId) -> Option<&DigitalRealResolver> {
        self.real_resolvers
            .get(id.index())
            .filter(|resolver| resolver.id == id)
    }
}

/// Dense identity of one real-net resolution function of the design.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DigitalRealResolverId(pub u32);

impl DigitalRealResolverId {
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

impl std::fmt::Display for DigitalRealResolverId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "resolver#{}", self.0)
    }
}

/// One nettype's resolution function, lowered (IEEE 1800-2017 section
/// 6.6.7).
///
/// Lowered on its own rather than as one of the design's [`DigitalRoutine`]s,
/// because it is not one: nothing calls it from a process, it reads no signal
/// of the design and writes nothing, and the kernel enters it while resolving
/// a net rather than while running a process. What it holds is what
/// [`crate::canonical_ir::evaluate_real_resolution`] needs to run it: the
/// entry function, the value its result lands in, and the functions its body
/// calls.
///
/// Its driver array is not an argument. The values of the net's drivers reach
/// the body through
/// [`CfgValueKind::DigitalResolverDriver`](super::cfg::CfgValueKind::DigitalResolverDriver)
/// and their count through `DigitalResolverDriverCount`, the way a connect
/// module's `$driver_state` reads the drivers of its port: the kernel owns
/// the drivers of a net, so it hands them over at the call rather than the
/// plan carrying storage for them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigitalRealResolver {
    pub id: DigitalRealResolverId,
    /// Driver elements and result use the same nominal record type.
    pub record: Option<std::sync::Arc<rspice_veriloga_runtime::packed_word::PackedWordLayout>>,
    /// The function's name, as the nettype's `with` clause wrote it: what a
    /// refusal about this resolution prints.
    pub name: SmolStr,
    /// The entry function, which calls `routines[0]` and yields its result.
    pub function: CfgFunction,
    /// The value of `function` that holds the resolved value.
    pub result: super::ids::ValueId,
    /// The scopes its own body declares: the blocks of its statements, which
    /// its routines name. Held here rather than in the plan's table because
    /// nothing of the design may name them, and the resolver's own plan is
    /// what its routines are run against.
    pub scopes: Vec<DigitalScope>,
    /// The function itself, first, and everything its body calls.
    pub routines: Vec<DigitalRoutine>,
    pub span: SourceSpanRef,
}

/// Dense identity of one task or function of the elaborated design.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DigitalRoutineId(pub u32);

impl DigitalRoutineId {
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

impl std::fmt::Display for DigitalRoutineId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "routine#{}", self.0)
    }
}

/// Whether a routine is a task or a function (IEEE 1364-2005 section 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DigitalRoutineKind {
    /// May suspend; enabled as a statement; returns nothing but its outputs.
    Task,
    /// Runs without suspending inside an expression and yields its result.
    Function,
    /// A zero-time statement call. Only its effects and output arguments
    /// survive, with no implicit result variable.
    VoidFunction,
}

/// Where one routine variable lives (IEEE 1364-2005 section 10.2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DigitalRoutineStorage {
    /// A static routine's one shared copy: an ordinary signal, which every
    /// concurrent activation of the routine reads and writes.
    Signal(DigitalSignalId),
    /// An automatic routine's per-activation frame slot.
    Slot(u32),
}

/// One argument of a routine, in declaration order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigitalRoutineParam {
    pub name: SmolStr,
    pub direction: crate::ast::PortDirection,
    pub storage: DigitalRoutineStorage,
    /// The value type the argument holds: four-state of its width, or real.
    pub value_type: super::cfg::CfgValueType,
    pub signed: bool,
    /// A two-state formal converts on copy-in and retains its return domain.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub two_state: bool,
}

impl DigitalRoutineParam {
    /// Copied in at the call (section 10.2.2).
    pub(crate) const fn is_input(&self) -> bool {
        matches!(
            self.direction,
            crate::ast::PortDirection::Input | crate::ast::PortDirection::Inout
        )
    }

    /// Copied back when the task or SystemVerilog function returns.
    pub(crate) const fn is_output(&self) -> bool {
        matches!(
            self.direction,
            crate::ast::PortDirection::Output | crate::ast::PortDirection::Inout
        )
    }
}

/// A task or function, lowered (IEEE 1364-2005 section 10, design P2 §4.1).
///
/// A call enters [`Self::function`] at its entry block with the inputs copied
/// into their storage, and a `Return` ends the activation: a task's outputs
/// and a function's result are read back out of storage then. Static routines
/// keep every variable in signals, so concurrent activations share them;
/// automatic routines keep theirs in the activation's frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigitalRoutine {
    pub id: DigitalRoutineId,
    pub name: SmolStr,
    pub kind: DigitalRoutineKind,
    pub automatic: bool,
    pub function: CfgFunction,
    pub params: Vec<DigitalRoutineParam>,
    /// A function's result variable, named by the function (section 10.4.2).
    pub result: Option<DigitalRoutineParam>,
    /// Storage representation of each automatic local.
    pub frame_slots: Vec<super::cfg::CfgValueType>,
    /// Empty for ordinary four-state/real frames. Otherwise one flag per
    /// slot, including every element of a two-state unpacked array.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub two_state_slots: Vec<bool>,
    /// The scope `%m` names inside the routine and `disable` targets.
    pub scope: DigitalScopeId,
    pub time_scale: crate::time_scale::ModuleTimeScale,
    pub span: SourceSpanRef,
}

impl DigitalRoutine {
    pub fn slot_is_two_state(&self, slot: u32) -> bool {
        self.two_state_slots
            .get(slot as usize)
            .copied()
            .unwrap_or(false)
    }

    /// The arguments copied back at return, in declaration order.
    pub fn outputs(&self) -> impl Iterator<Item = &DigitalRoutineParam> {
        self.params.iter().filter(|param| param.is_output())
    }

    /// The arguments a call supplies, in declaration order.
    pub fn inputs(&self) -> impl Iterator<Item = &DigitalRoutineParam> {
        self.params.iter().filter(|param| param.is_input())
    }
}
